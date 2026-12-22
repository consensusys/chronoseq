//! Wire format. Every message is framed as kind (1 byte), sender (2 bytes) and payload
//! length (4 bytes), followed by the payload. All integers are little-endian. `bytes(n)` of
//! every message equals the length of its encoding.

use crate::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodecError {
    Short,
    UnknownKind,
    Trailing,
}

impl std::fmt::Display for CodecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            CodecError::Short => "truncated message",
            CodecError::UnknownKind => "unknown message kind",
            CodecError::Trailing => "trailing bytes",
        })
    }
}

impl std::error::Error for CodecError {}

/// The fixed part of an encoded transaction: length (2), recoverable secp256k1 signature
/// (65) and nonce (8).
pub const TX_OVERHEAD: usize = 2 + 65 + 8;

struct Wr {
    b: Vec<u8>,
}

impl Wr {
    fn u8(&mut self, x: u8) {
        self.b.push(x);
    }
    fn u16(&mut self, x: u16) {
        self.b.extend_from_slice(&x.to_le_bytes());
    }
    fn u32(&mut self, x: u32) {
        self.b.extend_from_slice(&x.to_le_bytes());
    }
    fn u64(&mut self, x: u64) {
        self.b.extend_from_slice(&x.to_le_bytes());
    }
    fn raw(&mut self, x: &[u8]) {
        self.b.extend_from_slice(x);
    }
    fn cert(&mut self, c: &Cert) {
        self.u16(c.lane);
        self.u32(c.height);
        self.raw(&c.digest);
        self.raw(&c.signers.0);
        self.raw(&c.sig.0);
    }
    fn certs(&mut self, cs: &[Arc<Cert>]) {
        self.u16(cs.len() as u16);
        for c in cs {
            self.cert(c);
        }
    }
    fn qc(&mut self, q: &QC) {
        self.u32(q.epoch);
        self.u32(q.view);
        self.raw(&q.digest);
        self.raw(&q.signers.0);
        self.raw(&q.sig.0);
    }
    fn bundle(&mut self, b: &Bundle) {
        self.u32(b.epoch);
        self.raw(&b.prev);
        for (i, c) in b.cut.iter().enumerate() {
            self.u32(*c);
            self.raw(&b.tip_dig[i]);
        }
        self.u16(b.e.tips.len() as u16);
        if b.e.signers.is_empty() {
            self.raw(&Bitmap::new(b.cut.len()).0);
        } else {
            self.raw(&b.e.signers.0);
        }
        for t in &b.e.tips {
            self.raw(t);
        }
        self.raw(&b.e.sig.0);
        self.u64(b.lambda);
        self.u32(b.view);
        self.raw(&b.nv_hash);
        self.u64(b.nonce);
    }
    fn vc_core(&mut self, m: &ViewChangeMsg) {
        self.u32(m.epoch);
        self.u32(m.view);
        self.u16(m.from);
        self.u32(m.lock_view as u32);
        self.raw(&m.lock_dig);
        if let Some(pc) = &m.pc {
            self.u8(1);
            self.qc(pc);
        } else {
            self.u8(0);
        }
        self.raw(&m.tips);
        self.raw(&m.sig_common.0);
        self.raw(&m.sig.0);
    }
    fn propose(&mut self, m: &ProposeMsg) {
        self.u32(m.epoch);
        self.u32(m.view);
        self.bundle(&m.b);
        if let Some(nv) = &m.nv {
            self.u8(1);
            self.u32(nv.epoch);
            self.u32(nv.view);
            self.u16(nv.vcs.len() as u16);
            for v in &nv.vcs {
                self.vc_core(v);
            }
        } else {
            self.u8(0);
        }
        self.certs(&m.certs);
        self.raw(&m.sig.0);
    }
    fn vertex(&mut self, v: &Vertex) {
        self.u16(v.lane);
        self.u32(v.height);
        self.raw(&v.parent);
        self.u32(v.txs.len() as u32);
        if let Some(p) = &v.payload {
            self.raw(p);
        }
    }
}

type R<T> = Result<T, CodecError>;

struct Rd<'a> {
    b: &'a [u8],
}

impl<'a> Rd<'a> {
    fn take(&mut self, k: usize) -> R<&'a [u8]> {
        if self.b.len() < k {
            return Err(CodecError::Short);
        }
        let (x, rest) = self.b.split_at(k);
        self.b = rest;
        Ok(x)
    }
    fn u8(&mut self) -> R<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> R<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> R<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> R<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn dig(&mut self) -> R<Digest> {
        Ok(self.take(DIGEST_BYTES)?.try_into().unwrap())
    }
    fn sig(&mut self) -> R<Sig> {
        Ok(Sig(self.take(SIG_BYTES)?.try_into().unwrap()))
    }
    fn bitmap(&mut self, n: usize) -> R<Bitmap> {
        Ok(Bitmap(self.take((n + 7) / 8)?.to_vec()))
    }
    fn cert(&mut self, n: usize) -> R<Cert> {
        Ok(Cert { lane: self.u16()?, height: self.u32()?, digest: self.dig()?, signers: self.bitmap(n)?, sig: self.sig()? })
    }
    fn certs(&mut self, n: usize) -> R<Vec<Arc<Cert>>> {
        let k = self.u16()? as usize;
        if k > n {
            return Err(CodecError::Short);
        }
        let mut cs = Vec::with_capacity(k);
        for _ in 0..k {
            cs.push(Arc::new(self.cert(n)?));
        }
        Ok(cs)
    }
    fn qc(&mut self, n: usize) -> R<QC> {
        Ok(QC { epoch: self.u32()?, view: self.u32()?, digest: self.dig()?, signers: self.bitmap(n)?, sig: self.sig()? })
    }
    fn bundle(&mut self, n: usize) -> R<Bundle> {
        let epoch = self.u32()?;
        let prev = self.dig()?;
        let mut cut = vec![0u32; n];
        let mut tip_dig = vec![[0u8; 32]; n];
        for i in 0..n {
            cut[i] = self.u32()?;
            tip_dig[i] = self.dig()?;
        }
        let k = self.u16()? as usize;
        if k > n {
            return Err(CodecError::Short);
        }
        let mut e = EndorseCert { signers: self.bitmap(n)?, tips: Vec::with_capacity(k), sig: Sig::default() };
        for _ in 0..k {
            e.tips.push(self.take(tip_report_bytes(n))?.to_vec());
        }
        if k == 0 {
            e.signers = Bitmap::default();
        }
        e.sig = self.sig()?;
        let lambda = self.u64()?;
        let view = self.u32()?;
        let nv_hash = self.dig()?;
        let nonce = self.u64()?;
        Ok(Bundle::new(epoch, prev, cut, tip_dig, e, lambda, view, nv_hash, nonce))
    }
    fn vc_core(&mut self, n: usize) -> R<ViewChangeMsg> {
        let epoch = self.u32()?;
        let view = self.u32()?;
        let from = self.u16()?;
        let lock_view = self.u32()? as i32;
        let lock_dig = self.dig()?;
        let pc = if self.u8()? == 1 { Some(Arc::new(self.qc(n)?)) } else { None };
        let tips = self.take(n)?.to_vec();
        let sig_common = self.sig()?;
        let sig = self.sig()?;
        Ok(ViewChangeMsg { epoch, view, from, lock_view, lock_dig, pc, tips, sig_common, sig, certs: Vec::new(), locked: None })
    }
    fn propose(&mut self, n: usize) -> R<ProposeMsg> {
        let epoch = self.u32()?;
        let view = self.u32()?;
        let b = Arc::new(self.bundle(n)?);
        let nv = if self.u8()? == 1 {
            let (e, v) = (self.u32()?, self.u32()?);
            let k = self.u16()? as usize;
            if k > n {
                return Err(CodecError::Short);
            }
            let mut vcs = Vec::with_capacity(k);
            for _ in 0..k {
                vcs.push(Arc::new(self.vc_core(n)?));
            }
            Some(Arc::new(NewView::new(e, v, vcs)))
        } else {
            None
        };
        let certs = self.certs(n)?;
        let sig = self.sig()?;
        Ok(ProposeMsg { epoch, view, b, nv, certs, sig })
    }
    fn vertex(&mut self) -> R<Vertex> {
        let lane = self.u16()?;
        let height = self.u32()?;
        let parent = self.dig()?;
        let k = self.u32()? as usize;
        if k > self.b.len() / TX_OVERHEAD + 1 {
            return Err(CodecError::Short);
        }
        let start = self.b;
        let mut txs = Vec::with_capacity(k);
        for _ in 0..k {
            if self.b.len() < TX_OVERHEAD {
                return Err(CodecError::Short);
            }
            let l = u16::from_le_bytes([self.b[0], self.b[1]]) as usize;
            if l < TX_OVERHEAD || l > self.b.len() {
                return Err(CodecError::Short);
            }
            txs.push(parse_tx(&self.b[..l]));
            self.b = &self.b[l..];
        }
        let payload = start[..start.len() - self.b.len()].to_vec();
        Ok(Vertex::new(lane, height, parent, txs, Some(payload)))
    }
}

/// Reads the fields of an encoded transaction that need no cryptography; the sender is
/// recovered from the signature separately.
pub fn parse_tx(b: &[u8]) -> Tx {
    let h = sha256(b);
    Tx {
        sender: 0,
        nonce: u64::from_le_bytes(b[2 + 65..2 + 65 + 8].try_into().unwrap()),
        id: u64::from_le_bytes(h[..8].try_into().unwrap()),
        size: b.len() as u32,
        client: -1,
        submit: 0.0,
        raw: Some(Arc::from(b)),
    }
}

/// The framed encoding of a message sent by node `from`.
pub fn encode(m: &Msg, from: usize, n: usize) -> Vec<u8> {
    let mut w = Wr { b: Vec::with_capacity(m.bytes(n)) };
    w.u8(m.kind() as u8);
    w.u16(from as u16);
    w.u32(0);
    match m {
        Msg::Vertex(v) => w.vertex(v),
        Msg::Ack(x) => {
            w.u16(x.lane);
            w.u32(x.height);
            w.raw(&x.digest);
            w.raw(&x.sig.0);
        }
        Msg::Cert(c) => w.cert(c),
        Msg::Endorse(x) => {
            w.u32(x.epoch);
            w.raw(&x.bundle);
            w.raw(&x.tips);
            w.raw(&x.sig.0);
            w.certs(&x.certs);
        }
        Msg::Propose(p) => w.propose(p),
        Msg::Vote(x) => {
            w.u32(x.epoch);
            w.u32(x.view);
            w.raw(&x.digest);
            w.raw(&x.sig.0);
        }
        Msg::QC(x) => w.qc(&x.qc),
        Msg::ViewChange(x) => {
            w.vc_core(x);
            w.certs(&x.certs);
            if let Some(l) = &x.locked {
                w.u8(1);
                w.propose(l);
            } else {
                w.u8(0);
            }
        }
        Msg::BundleReq(x) => {
            w.u32(x.epoch);
            w.raw(&x.digest);
        }
        Msg::BundleResp(p) => w.propose(p),
        Msg::VertexReq(x) => {
            w.u16(x.lane);
            w.u32(x.height);
        }
        Msg::VertexResp(x) => {
            if let Some(c) = &x.c {
                w.u8(1);
                w.cert(c);
            } else {
                w.u8(0);
            }
            w.vertex(&x.v);
        }
    }
    let len = (w.b.len() - FRAME_BYTES) as u32;
    w.b[3..7].copy_from_slice(&len.to_le_bytes());
    w.b
}

/// Parses the payload of a framed message.
pub fn decode(kind: u8, payload: &[u8], n: usize) -> R<Msg> {
    let kind = Kind::from_u8(kind).ok_or(CodecError::UnknownKind)?;
    let mut r = Rd { b: payload };
    let m = match kind {
        Kind::Vertex => Msg::Vertex(Arc::new(r.vertex()?)),
        Kind::Ack => Msg::Ack(Arc::new(AckMsg { lane: r.u16()?, height: r.u32()?, digest: r.dig()?, sig: r.sig()? })),
        Kind::Cert => Msg::Cert(Arc::new(r.cert(n)?)),
        Kind::Endorse => {
            let epoch = r.u32()?;
            let bundle = r.dig()?;
            let tips = r.take(tip_report_bytes(n))?.to_vec();
            let sig = r.sig()?;
            let certs = r.certs(n)?;
            Msg::Endorse(Arc::new(EndorseMsg { epoch, bundle, tips, sig, certs }))
        }
        Kind::Propose => Msg::Propose(Arc::new(r.propose(n)?)),
        Kind::Prepare | Kind::Commit => Msg::Vote(Arc::new(VoteMsg { k: kind, epoch: r.u32()?, view: r.u32()?, digest: r.dig()?, sig: r.sig()? })),
        Kind::CommitCert | Kind::VCCert => Msg::QC(Arc::new(QCMsg { k: kind, qc: Arc::new(r.qc(n)?) })),
        Kind::ViewChange => {
            let mut x = r.vc_core(n)?;
            x.certs = r.certs(n)?;
            if r.u8()? == 1 {
                x.locked = Some(Arc::new(r.propose(n)?));
            }
            Msg::ViewChange(Arc::new(x))
        }
        Kind::BundleReq => Msg::BundleReq(Arc::new(BundleReq { epoch: r.u32()?, digest: r.dig()? })),
        Kind::BundleResp => Msg::BundleResp(Arc::new(r.propose(n)?)),
        Kind::VertexReq => Msg::VertexReq(Arc::new(VertexReq { lane: r.u16()?, height: r.u32()? })),
        Kind::VertexResp => {
            let c = if r.u8()? == 1 { Some(Arc::new(r.cert(n)?)) } else { None };
            let v = Arc::new(r.vertex()?);
            Msg::VertexResp(Arc::new(VertexResp { v, c }))
        }
        Kind::ClientTx | Kind::Receipt => return Err(CodecError::UnknownKind),
    };
    if !r.b.is_empty() {
        return Err(CodecError::Trailing);
    }
    Ok(m)
}
