//! Round trip of every message through the wire format, and comparison of the encodings,
//! digests and sign-bytes with those of the Go implementation (tests/vectors/codec.txt,
//! written by cmd/vectors of the Go code with the same random stream).

use chronoseq_gorand::GoRand;
use chronoseq_types::codec::{decode, encode, parse_tx, TX_OVERHEAD};
use chronoseq_types::signbytes::*;
use chronoseq_types::*;
use std::sync::Arc;

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{:02x}", x)).collect()
}
fn hx(b: &[u8]) -> String {
    hex(&sha256(b)[..12])
}
fn rdig(r: &mut GoRand) -> Digest {
    let mut d = [0u8; 32];
    r.read(&mut d);
    d
}
fn rsig(r: &mut GoRand) -> Sig {
    let mut s = [0u8; 96];
    r.read(&mut s);
    Sig(s)
}
fn rbm(r: &mut GoRand, n: usize) -> Bitmap {
    let mut b = Bitmap::new(n);
    for i in 0..n {
        if r.intn(3) > 0 {
            b.set(i);
        }
    }
    b
}
fn rtips(r: &mut GoRand, n: usize) -> Vec<u8> {
    let mut t = vec![0u8; n];
    r.read(&mut t);
    t
}
fn rcert(r: &mut GoRand, n: usize) -> Arc<Cert> {
    Arc::new(Cert { lane: r.intn(n) as u16, height: r.uint32(), digest: rdig(r), signers: rbm(r, n), sig: rsig(r) })
}
fn rqc(r: &mut GoRand, n: usize) -> Arc<QC> {
    Arc::new(QC { epoch: r.uint32(), view: r.intn(5) as u32, digest: rdig(r), signers: rbm(r, n), sig: rsig(r) })
}
fn rvc(r: &mut GoRand, n: usize) -> ViewChangeMsg {
    let mut m = ViewChangeMsg {
        epoch: r.uint32(),
        view: 2,
        from: r.intn(n) as u16,
        lock_view: r.intn(3) as i32 - 1,
        lock_dig: rdig(r),
        pc: None,
        tips: rtips(r, n),
        sig_common: rsig(r),
        sig: rsig(r),
        certs: Vec::new(),
        locked: None,
    };
    if r.intn(2) == 0 {
        m.pc = Some(rqc(r, n));
    }
    m
}
fn rprop(r: &mut GoRand, n: usize, nv: bool) -> Arc<ProposeMsg> {
    let epoch = r.uint32();
    let prev = rdig(r);
    let lambda = r.uint64();
    let view = r.intn(3) as u32;
    let nv_hash = rdig(r);
    let nonce = r.intn(2) as u64;
    let mut cut = vec![0u32; n];
    let mut tip_dig = vec![[0u8; 32]; n];
    for i in 0..n {
        cut[i] = r.uint32();
        tip_dig[i] = rdig(r);
    }
    let mut e = EndorseCert { signers: rbm(r, n), tips: Vec::new(), sig: Sig::default() };
    e.signers.set(0);
    for _ in e.signers.members(n) {
        e.tips.push(rtips(r, tip_report_bytes(n)));
    }
    e.sig = rsig(r);
    let b = Arc::new(Bundle::new(epoch, prev, cut, tip_dig, e, lambda, view, nv_hash, nonce));
    let sig = rsig(r);
    let mut certs = Vec::new();
    // Go evaluates the loop bound r.Intn(n) again in every iteration
    let mut i = 0;
    while i < r.intn(n) {
        certs.push(rcert(r, n));
        i += 1;
    }
    let mut nvc = None;
    if nv {
        let mut vcs = Vec::new();
        let mut i = 0;
        while i < 1 + r.intn(n - 1) {
            vcs.push(Arc::new(rvc(r, n)));
            i += 1;
        }
        nvc = Some(Arc::new(NewView::new(epoch, 2, vcs)));
    }
    Arc::new(ProposeMsg { epoch, view, b, nv: nvc, certs, sig })
}
fn rvertex(r: &mut GoRand, n: usize) -> Arc<Vertex> {
    let lane = r.intn(n) as u16;
    let height = r.uint32();
    let parent = rdig(r);
    let mut payload = Vec::new();
    let mut txs = Vec::new();
    let mut i = 0;
    while i < 1 + r.intn(20) {
        let mut tx = vec![0u8; TX_OVERHEAD + r.intn(600)];
        r.read(&mut tx);
        tx[0] = tx.len() as u8;
        tx[1] = (tx.len() >> 8) as u8;
        payload.extend_from_slice(&tx);
        txs.push(parse_tx(&tx));
        i += 1;
    }
    Arc::new(Vertex::new(lane, height, parent, txs, Some(payload)))
}

fn extra(m: &Msg) -> String {
    match m {
        Msg::Vertex(v) => format!("vdig={} pb={}", hex(&v.digest()[..8]), v.payload_bytes()),
        Msg::Ack(x) => format!("sb={}", hx(&ack_bytes(x.lane, x.height, &x.digest))),
        Msg::Cert(c) => format!("sb={} cnt={}", hx(&ack_bytes(c.lane, c.height, &c.digest)), c.signers.count()),
        Msg::Endorse(x) => format!("sb={}", hx(&endorse_bytes(x.epoch, &x.bundle, &x.tips))),
        Msg::Propose(x) => {
            let d = x.b.digest();
            let mut s = format!("bdig={} sb={}", hex(&d[..8]), hx(&propose_bytes(x.epoch, x.view, &d)));
            if let Some(nv) = &x.nv {
                s += &format!(" nvh={}", hex(&nv.hash()[..8]));
                if let Some(pc) = nv.highest_pc() {
                    s += &format!(" hpc={}", pc.view);
                }
            }
            s
        }
        Msg::Vote(x) => format!("sb={}", hx(&vote_bytes(x.k, x.epoch, x.view, &x.digest))),
        Msg::QC(x) => {
            let mem: Vec<String> = x.qc.signers.members(8).iter().map(|i| i.to_string()).collect();
            format!("sb={} mem=[{}]", hx(&vc_common_bytes(x.qc.epoch, x.qc.view)), mem.join(" "))
        }
        Msg::ViewChange(x) => format!("sb={}", hx(&vc_bytes(x))),
        _ => "-".to_string(),
    }
}

fn messages(r: &mut GoRand, n: usize, it: usize) -> Vec<Msg> {
    let mut vc = rvc(r, n);
    vc.certs = vec![rcert(r, n), rcert(r, n)];
    if it % 2 == 0 {
        vc.locked = Some(rprop(r, n, it % 4 == 0));
    }
    let mut v: Vec<Msg> = Vec::new();
    v.push(Msg::Vertex(rvertex(r, n)));
    v.push(Msg::Ack(Arc::new(AckMsg { lane: r.intn(n) as u16, height: r.uint32(), digest: rdig(r), sig: rsig(r) })));
    v.push(Msg::Cert(rcert(r, n)));
    v.push(Msg::Endorse(Arc::new(EndorseMsg { epoch: r.uint32(), bundle: rdig(r), tips: rtips(r, tip_report_bytes(n)), sig: rsig(r), certs: vec![] })));
    {
        let epoch = r.uint32();
        let bundle = rdig(r);
        let tips = rtips(r, tip_report_bytes(n));
        let sig = rsig(r);
        let certs = vec![rcert(r, n), rcert(r, n), rcert(r, n)];
        v.push(Msg::Endorse(Arc::new(EndorseMsg { epoch, bundle, tips, sig, certs })));
    }
    v.push(Msg::Propose(rprop(r, n, false)));
    v.push(Msg::Propose(rprop(r, n, true)));
    v.push(Msg::Vote(Arc::new(VoteMsg { k: Kind::Prepare, epoch: r.uint32(), view: 1, digest: rdig(r), sig: rsig(r) })));
    v.push(Msg::Vote(Arc::new(VoteMsg { k: Kind::Commit, epoch: r.uint32(), view: 0, digest: rdig(r), sig: rsig(r) })));
    v.push(Msg::QC(Arc::new(QCMsg { k: Kind::CommitCert, qc: rqc(r, n) })));
    v.push(Msg::QC(Arc::new(QCMsg { k: Kind::VCCert, qc: rqc(r, n) })));
    v.push(Msg::ViewChange(Arc::new(vc)));
    v.push(Msg::BundleReq(Arc::new(BundleReq { epoch: r.uint32(), digest: rdig(r) })));
    v.push(Msg::BundleResp(rprop(r, n, true)));
    v.push(Msg::VertexReq(Arc::new(VertexReq { lane: 3, height: r.uint32() })));
    {
        let vx = rvertex(r, n);
        let c = rcert(r, n);
        v.push(Msg::VertexResp(Arc::new(VertexResp { v: vx, c: Some(c) })));
    }
    v.push(Msg::VertexResp(Arc::new(VertexResp { v: rvertex(r, n), c: None })));
    v
}

#[test]
fn round_trip_and_go_vectors() {
    let want = std::fs::read_to_string(format!("{}/tests/vectors/codec.txt", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let mut want = want.lines();
    let mut compared = 0;
    let mut r = GoRand::new(7);
    for n in [4usize, 7, 32, 128] {
        // the Go test runs 40 rounds per n; the reference file holds the first 10 of each n
        // in one stream, so the first 10 rounds are compared and all are round-tripped
        for it in 0..10 {
            for (i, m) in messages(&mut r, n, it).iter().enumerate() {
                let enc = encode(m, 3, n);
                assert_eq!(enc.len(), m.bytes(n), "n={} {}: encoded length and bytes()", n, m.kind().name());
                assert_eq!(enc[0], m.kind() as u8);
                let line = format!("msg {} {} {} {} {} {} {} {}", n, it, i, m.kind().name(), m.bytes(n), enc.len(), hex(&sha256(&enc)), extra(m));
                assert_eq!(line, want.next().unwrap());
                compared += 1;
                let dec = decode(enc[0], &enc[FRAME_BYTES..], n).unwrap_or_else(|e| panic!("n={} {}: {}", n, m.kind().name(), e));
                assert_eq!(encode(&dec, 3, n), enc, "n={} {}: re-encoding differs", n, m.kind().name());
                if let (Msg::Propose(a), Msg::Propose(b)) = (m, &dec) {
                    assert_eq!(a.b.digest(), b.b.digest(), "bundle digest changed in transit");
                }
                if let (Msg::Vertex(a), Msg::Vertex(b)) = (m, &dec) {
                    assert_eq!(a.digest(), b.digest(), "vertex digest changed in transit");
                }
                assert!(decode(enc[0], &enc[FRAME_BYTES..enc.len() - 1], n).is_err(), "n={} {}: truncated message accepted", n, m.kind().name());
            }
        }
    }
    assert!(want.next().is_none());
    assert_eq!(compared, 680);
}

#[test]
fn round_trip_more_rounds() {
    let mut r = GoRand::new(11);
    for n in [4usize, 7, 32, 128] {
        for it in 0..40 {
            for m in messages(&mut r, n, it) {
                let enc = encode(&m, 3, n);
                assert_eq!(enc.len(), m.bytes(n));
                let dec = decode(enc[0], &enc[FRAME_BYTES..], n).unwrap();
                assert_eq!(encode(&dec, 3, n), enc);
                assert!(decode(enc[0], &enc[FRAME_BYTES..enc.len() - 1], n).is_err());
            }
        }
    }
}
