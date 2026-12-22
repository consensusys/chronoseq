//! Data structures and messages of ChronoSeq and their exact wire sizes. The same
//! definitions are used by the deterministic emulation and by the TCP deployment.

use sha2::{Digest as _, Sha256};
use std::sync::{Arc, OnceLock};

pub mod codec;
pub mod signbytes;

pub type Digest = [u8; 32];

pub const SIG_BYTES: usize = 96;
pub const DIGEST_BYTES: usize = 32;
/// Message type (1) + sender (2) + length (4).
pub const FRAME_BYTES: usize = 7;

/// A BLS12-381 signature in the minimal-public-key variant (96 bytes).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Sig(pub [u8; SIG_BYTES]);

impl Default for Sig {
    fn default() -> Sig {
        Sig([0u8; SIG_BYTES])
    }
}

impl std::fmt::Debug for Sig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Sig({:02x}{:02x}{:02x}{:02x}..)", self.0[0], self.0[1], self.0[2], self.0[3])
    }
}

pub fn sha256(data: &[u8]) -> Digest {
    Sha256::digest(data).into()
}

/// Marks a set of nodes.
#[derive(Clone, PartialEq, Eq, Hash, Default, Debug)]
pub struct Bitmap(pub Vec<u8>);

impl Bitmap {
    pub fn new(n: usize) -> Bitmap {
        Bitmap(vec![0u8; (n + 7) / 8])
    }
    pub fn set(&mut self, i: usize) {
        self.0[i >> 3] |= 1 << (i & 7);
    }
    pub fn has(&self, i: usize) -> bool {
        (i >> 3) < self.0.len() && self.0[i >> 3] & (1 << (i & 7)) != 0
    }
    pub fn count(&self) -> usize {
        self.0.iter().map(|x| x.count_ones() as usize).sum()
    }
    pub fn members(&self, n: usize) -> Vec<usize> {
        (0..n).filter(|&i| self.has(i)).collect()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// A client transaction. Sender, nonce and id determine its position; size is its wire
/// size. Submit and client are bookkeeping of the emulation and of the load generator and
/// are not part of the wire format.
#[derive(Clone, Debug)]
pub struct Tx {
    pub sender: u64,
    pub nonce: u64,
    pub id: u64,
    pub size: u32,
    pub client: i32,
    pub submit: f64,
    /// Encoded transaction (deployment only).
    pub raw: Option<Arc<[u8]>>,
}

/// One micro-block of a lane.
#[derive(Debug)]
pub struct Vertex {
    pub lane: u16,
    pub height: u32,
    pub parent: Digest,
    pub txs: Vec<Tx>,
    /// Signed transaction bytes (deployment only).
    pub payload: Option<Vec<u8>>,
    digest: OnceLock<Digest>,
    bytes: OnceLock<usize>,
}

pub const VERTEX_HEADER: usize = 2 + 4 + DIGEST_BYTES + 4;

impl Vertex {
    pub fn new(lane: u16, height: u32, parent: Digest, txs: Vec<Tx>, payload: Option<Vec<u8>>) -> Vertex {
        Vertex { lane, height, parent, txs, payload, digest: OnceLock::new(), bytes: OnceLock::new() }
    }

    pub fn payload_bytes(&self) -> usize {
        *self.bytes.get_or_init(|| self.txs.iter().map(|t| t.size as usize).sum())
    }

    pub fn digest(&self) -> Digest {
        *self.digest.get_or_init(|| {
            let mut h = Sha256::new();
            let mut hdr = [0u8; VERTEX_HEADER];
            hdr[0..2].copy_from_slice(&self.lane.to_le_bytes());
            hdr[2..6].copy_from_slice(&self.height.to_le_bytes());
            hdr[6..38].copy_from_slice(&self.parent);
            hdr[38..42].copy_from_slice(&(self.txs.len() as u32).to_le_bytes());
            h.update(hdr);
            if let Some(p) = &self.payload {
                h.update(sha256(p));
            } else {
                let mut b = [0u8; 24];
                for t in &self.txs {
                    b[0..8].copy_from_slice(&t.sender.to_le_bytes());
                    b[8..16].copy_from_slice(&t.nonce.to_le_bytes());
                    b[16..24].copy_from_slice(&t.id.to_le_bytes());
                    h.update(b);
                }
            }
            h.finalize().into()
        })
    }
}

/// An availability certificate: q acknowledgments of (lane, height, digest).
#[derive(Clone, Debug)]
pub struct Cert {
    pub lane: u16,
    pub height: u32,
    pub digest: Digest,
    pub signers: Bitmap,
    pub sig: Sig,
}

pub fn cert_bytes(n: usize) -> usize {
    2 + 4 + DIGEST_BYTES + (n + 7) / 8 + SIG_BYTES
}

/// A quorum certificate on (kind, epoch, view, digest): a prepare certificate, a commit
/// certificate, or the f+1 common ViewChange signatures.
#[derive(Clone, Debug)]
pub struct QC {
    pub epoch: u32,
    pub view: u32,
    pub digest: Digest,
    pub signers: Bitmap,
    pub sig: Sig,
}

pub fn qc_bytes(n: usize) -> usize {
    4 + 4 + DIGEST_BYTES + (n + 7) / 8 + SIG_BYTES
}

/// E: at least q signed Endorse messages for the previous epoch. Each signer signs its own
/// tip vector, so the signatures are on distinct messages and are verified as one aggregate.
#[derive(Clone, Debug, Default)]
pub struct EndorseCert {
    pub signers: Bitmap,
    /// Tip report of each signer (`tip_report_bytes`), in the order of the signers.
    pub tips: Vec<Vec<u8>>,
    pub sig: Sig,
}

impl EndorseCert {
    pub fn bytes(&self, n: usize) -> usize {
        2 + (n + 7) / 8 + self.tips.len() * tip_report_bytes(n) + SIG_BYTES
    }
}

/// A tip report lists, for every lane, how many certified vertices the signer holds beyond
/// a cut it knows (one byte per lane, saturating at 255), followed by one byte that names
/// that cut: it is the cut of the endorsed epoch minus lag epochs. The lag is 0 unless the
/// signer finalized the epoch from a commit certificate before it obtained the bundle.
pub fn tip_report_bytes(n: usize) -> usize {
    n + 1
}

/// What the nodes agree on in an epoch.
#[derive(Debug)]
pub struct Bundle {
    pub epoch: u32,
    /// Digest of the previous epoch's bundle, which E endorses.
    pub prev: Digest,
    /// Number of certified vertices included per lane.
    pub cut: Vec<u32>,
    /// Digest of the tip vertex of each lane (zero if none).
    pub tip_dig: Vec<Digest>,
    pub e: EndorseCert,
    pub lambda: u64,
    /// View in which the bundle was first proposed.
    pub view: u32,
    /// Digest of that view's new-view certificate (zero in view 0).
    pub nv_hash: Digest,
    /// Distinguishes otherwise equal bundles of an equivocating leader (tests only).
    pub nonce: u64,
    digest: OnceLock<Digest>,
}

impl Bundle {
    #[allow(clippy::too_many_arguments)]
    pub fn new(epoch: u32, prev: Digest, cut: Vec<u32>, tip_dig: Vec<Digest>, e: EndorseCert, lambda: u64, view: u32, nv_hash: Digest, nonce: u64) -> Bundle {
        Bundle { epoch, prev, cut, tip_dig, e, lambda, view, nv_hash, nonce, digest: OnceLock::new() }
    }

    pub fn bytes(&self, n: usize) -> usize {
        4 + DIGEST_BYTES + n * (4 + DIGEST_BYTES) + self.e.bytes(n) + 8 + 4 + DIGEST_BYTES + 8
    }

    pub fn digest(&self) -> Digest {
        *self.digest.get_or_init(|| {
            let mut h = Sha256::new();
            h.update(self.epoch.to_le_bytes());
            h.update(self.prev);
            for (i, c) in self.cut.iter().enumerate() {
                h.update(c.to_le_bytes());
                h.update(self.tip_dig[i]);
            }
            h.update(&self.e.signers.0);
            for t in &self.e.tips {
                h.update(t);
            }
            h.update(self.e.sig.0);
            h.update(self.lambda.to_le_bytes());
            h.update(self.view.to_le_bytes());
            h.update(self.nv_hash);
            h.update(self.nonce.to_le_bytes());
            h.finalize().into()
        })
    }

    /// A copy of the bundle that differs only in the nonce (an equivocating leader in
    /// tests proposes two such bundles).
    pub fn variant(&self, nonce: u64) -> Bundle {
        Bundle::new(self.epoch, self.prev, self.cut.clone(), self.tip_dig.clone(), self.e.clone(), self.lambda, self.view, self.nv_hash, nonce)
    }
}

/// The digest of a tip vector that Endorse and ViewChange sign.
pub fn tips_hash(tips: &[u8]) -> Digest {
    sha256(tips)
}

// ---------------------------------------------------------------------------
// Messages
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
#[repr(u8)]
pub enum Kind {
    Vertex = 1,
    Ack,
    Cert,
    Endorse,
    Propose,
    Prepare,
    Commit,
    CommitCert,
    ViewChange,
    VCCert,
    BundleReq,
    BundleResp,
    VertexReq,
    VertexResp,
    ClientTx,
    Receipt,
}

pub const NUM_KINDS: usize = 17;

const KIND_NAMES: [&str; NUM_KINDS] = [
    "", "vertex", "ack", "cert", "endorse", "propose", "prepare", "commit", "commitcert", "viewchange", "vccert", "bundlereq", "bundleresp",
    "vertexreq", "vertexresp", "clienttx", "receipt",
];

/// Groups message kinds for bandwidth accounting.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Class {
    /// Vertices.
    Payload = 0,
    /// Acknowledgments and availability certificates.
    Lane,
    /// Agreement, endorsement and view-change messages.
    Agree,
    Fetch,
}

pub const NUM_CLASSES: usize = 4;

impl Kind {
    pub fn from_u8(x: u8) -> Option<Kind> {
        if (1..NUM_KINDS as u8).contains(&x) {
            // the discriminants are 1..=16 without gaps
            Some(unsafe { std::mem::transmute::<u8, Kind>(x) })
        } else {
            None
        }
    }
    pub fn name(self) -> &'static str {
        KIND_NAMES[self as usize]
    }
    pub fn class(self) -> Class {
        match self {
            Kind::Vertex => Class::Payload,
            Kind::Ack | Kind::Cert => Class::Lane,
            Kind::BundleReq | Kind::BundleResp | Kind::VertexReq | Kind::VertexResp => Class::Fetch,
            _ => Class::Agree,
        }
    }
}

#[derive(Clone, Debug)]
pub struct AckMsg {
    pub lane: u16,
    pub height: u32,
    pub digest: Digest,
    pub sig: Sig,
}

/// Sent when a node finalizes an epoch. Tips is the sender's tip report; certs (only in
/// the copy for the next leader) are the certificates of those tips.
#[derive(Clone, Debug)]
pub struct EndorseMsg {
    /// The finalized epoch.
    pub epoch: u32,
    pub bundle: Digest,
    pub tips: Vec<u8>,
    pub sig: Sig,
    pub certs: Vec<Arc<Cert>>,
}

#[derive(Clone, Debug)]
pub struct ProposeMsg {
    pub epoch: u32,
    pub view: u32,
    pub b: Arc<Bundle>,
    /// New-view certificate of the view (none in view 0).
    pub nv: Option<Arc<NewView>>,
    /// Tip certificates of the lanes that advance.
    pub certs: Vec<Arc<Cert>>,
    pub sig: Sig,
}

impl ProposeMsg {
    pub fn bytes(&self, n: usize) -> usize {
        let mut b = FRAME_BYTES + 8 + self.b.bytes(n) + 1 + 2 + self.certs.len() * cert_bytes(n) + SIG_BYTES;
        if let Some(nv) = &self.nv {
            b += nv.bytes(n);
        }
        b
    }
}

#[derive(Clone, Debug)]
pub struct VoteMsg {
    /// `Kind::Prepare` or `Kind::Commit`.
    pub k: Kind,
    pub epoch: u32,
    pub view: u32,
    pub digest: Digest,
    pub sig: Sig,
}

#[derive(Clone, Debug)]
pub struct QCMsg {
    /// `Kind::CommitCert` or `Kind::VCCert`.
    pub k: Kind,
    pub qc: Arc<QC>,
}

/// Asks for view `view` of epoch `epoch`. It reports the sender's lock, its highest prepare
/// certificate and its tips. `sig_common` signs (epoch, view) only, so that f+1 of them
/// aggregate into one certificate.
#[derive(Clone, Debug)]
pub struct ViewChangeMsg {
    pub epoch: u32,
    pub view: u32,
    pub from: u16,
    /// -1 if unlocked.
    pub lock_view: i32,
    pub lock_dig: Digest,
    pub pc: Option<Arc<QC>>,
    pub tips: Vec<u8>,
    pub sig_common: Sig,
    pub sig: Sig,
    /// Leader copy only.
    pub certs: Vec<Arc<Cert>>,
    /// Leader copy only: the bundle of the prepare certificate.
    pub locked: Option<Arc<ProposeMsg>>,
}

impl ViewChangeMsg {
    pub fn core_bytes(&self, n: usize) -> usize {
        let mut b = 4 + 4 + 2 + 4 + DIGEST_BYTES + 1 + n + 2 * SIG_BYTES;
        if self.pc.is_some() {
            b += qc_bytes(n);
        }
        b
    }
    pub fn bytes(&self, n: usize) -> usize {
        let mut b = FRAME_BYTES + self.core_bytes(n) + 2 + self.certs.len() * cert_bytes(n) + 1;
        if let Some(l) = &self.locked {
            b += l.bytes(n) - FRAME_BYTES;
        }
        b
    }
}

/// N_v: the ViewChange messages that the leader of a view collected.
#[derive(Debug)]
pub struct NewView {
    pub epoch: u32,
    pub view: u32,
    pub vcs: Vec<Arc<ViewChangeMsg>>,
    hash: OnceLock<Digest>,
}

impl NewView {
    pub fn new(epoch: u32, view: u32, vcs: Vec<Arc<ViewChangeMsg>>) -> NewView {
        NewView { epoch, view, vcs, hash: OnceLock::new() }
    }

    pub fn bytes(&self, n: usize) -> usize {
        10 + self.vcs.iter().map(|v| v.core_bytes(n)).sum::<usize>()
    }

    pub fn hash(&self) -> Digest {
        *self.hash.get_or_init(|| {
            let mut h = Sha256::new();
            h.update(self.epoch.to_le_bytes());
            h.update(self.view.to_le_bytes());
            for v in &self.vcs {
                h.update(v.from.to_le_bytes());
                h.update(v.sig.0);
            }
            h.finalize().into()
        })
    }

    /// The prepare certificate of the highest view reported in N_v.
    pub fn highest_pc(&self) -> Option<Arc<QC>> {
        let mut best: Option<&Arc<QC>> = None;
        for v in &self.vcs {
            if let Some(pc) = &v.pc {
                if best.map_or(true, |b| pc.view > b.view) {
                    best = Some(pc);
                }
            }
        }
        best.cloned()
    }
}

#[derive(Clone, Debug)]
pub struct BundleReq {
    pub epoch: u32,
    pub digest: Digest,
}

#[derive(Clone, Debug)]
pub struct VertexReq {
    pub lane: u16,
    pub height: u32,
}

#[derive(Clone, Debug)]
pub struct VertexResp {
    pub v: Arc<Vertex>,
    pub c: Option<Arc<Cert>>,
}

/// A protocol message. Every variant holds a shared, immutable object, so a broadcast
/// hands the same object to every recipient.
#[derive(Clone, Debug)]
pub enum Msg {
    Vertex(Arc<Vertex>),
    Ack(Arc<AckMsg>),
    Cert(Arc<Cert>),
    Endorse(Arc<EndorseMsg>),
    Propose(Arc<ProposeMsg>),
    Vote(Arc<VoteMsg>),
    QC(Arc<QCMsg>),
    ViewChange(Arc<ViewChangeMsg>),
    BundleReq(Arc<BundleReq>),
    BundleResp(Arc<ProposeMsg>),
    VertexReq(Arc<VertexReq>),
    VertexResp(Arc<VertexResp>),
}

impl Msg {
    pub fn kind(&self) -> Kind {
        match self {
            Msg::Vertex(_) => Kind::Vertex,
            Msg::Ack(_) => Kind::Ack,
            Msg::Cert(_) => Kind::Cert,
            Msg::Endorse(_) => Kind::Endorse,
            Msg::Propose(_) => Kind::Propose,
            Msg::Vote(v) => v.k,
            Msg::QC(q) => q.k,
            Msg::ViewChange(_) => Kind::ViewChange,
            Msg::BundleReq(_) => Kind::BundleReq,
            Msg::BundleResp(_) => Kind::BundleResp,
            Msg::VertexReq(_) => Kind::VertexReq,
            Msg::VertexResp(_) => Kind::VertexResp,
        }
    }

    /// The exact wire size, including framing.
    pub fn bytes(&self, n: usize) -> usize {
        match self {
            Msg::Vertex(v) => FRAME_BYTES + VERTEX_HEADER + v.payload_bytes(),
            Msg::Ack(_) => FRAME_BYTES + 2 + 4 + DIGEST_BYTES + SIG_BYTES,
            Msg::Cert(_) => FRAME_BYTES + cert_bytes(n),
            Msg::Endorse(m) => FRAME_BYTES + 4 + DIGEST_BYTES + tip_report_bytes(n) + SIG_BYTES + 2 + m.certs.len() * cert_bytes(n),
            Msg::Propose(m) => m.bytes(n),
            Msg::Vote(_) => FRAME_BYTES + 8 + DIGEST_BYTES + SIG_BYTES,
            Msg::QC(_) => FRAME_BYTES + qc_bytes(n),
            Msg::ViewChange(m) => m.bytes(n),
            Msg::BundleReq(_) => FRAME_BYTES + 4 + DIGEST_BYTES,
            Msg::BundleResp(p) => p.bytes(n),
            Msg::VertexReq(_) => FRAME_BYTES + 6,
            Msg::VertexResp(m) => {
                let mut b = FRAME_BYTES + 1 + VERTEX_HEADER + m.v.payload_bytes();
                if m.c.is_some() {
                    b += cert_bytes(n);
                }
                b
            }
        }
    }

    /// The address of the shared object, which identifies it while it is alive.
    pub fn addr(&self) -> usize {
        match self {
            Msg::Vertex(x) => Arc::as_ptr(x) as usize,
            Msg::Ack(x) => Arc::as_ptr(x) as usize,
            Msg::Cert(x) => Arc::as_ptr(x) as usize,
            Msg::Endorse(x) => Arc::as_ptr(x) as usize,
            Msg::Propose(x) => Arc::as_ptr(x) as usize,
            Msg::Vote(x) => Arc::as_ptr(x) as usize,
            Msg::QC(x) => Arc::as_ptr(x) as usize,
            Msg::ViewChange(x) => Arc::as_ptr(x) as usize,
            Msg::BundleReq(x) => Arc::as_ptr(x) as usize,
            Msg::BundleResp(x) => Arc::as_ptr(x) as usize,
            Msg::VertexReq(x) => Arc::as_ptr(x) as usize,
            Msg::VertexResp(x) => Arc::as_ptr(x) as usize,
        }
    }
}
