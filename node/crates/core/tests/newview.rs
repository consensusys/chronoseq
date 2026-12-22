//! A view-change proposal with real BLS signatures: the new-view set is checked as two
//! aggregates, and a change to any member is detected.

use chronoseq_core::{pre_verify, Config};
use chronoseq_crypto::bls::BlsSuite;
use chronoseq_crypto::Suite;
use chronoseq_types::signbytes::*;
use chronoseq_types::*;
use std::sync::Arc;
use std::time::Instant;

#[test]
fn new_view_batch() {
    const N: usize = 32;
    let f = (N - 1) / 3;
    let q = N - f;
    let s = BlsSuite::new(b"seed", N, None);
    let cfg = Config { n: N, f, q, perm: (0..N).collect(), ..Config::default() };
    let (epoch, view) = (0u32, 1u32);
    // a bundle of view 0 with a prepare certificate, reported by two nodes
    let b0 = Arc::new(Bundle::new(epoch, [0u8; 32], vec![0; N], vec![[0u8; 32]; N], EndorseCert::default(), 0, 0, [0u8; 32], 0));
    let d0 = b0.digest();
    let mut bm = Bitmap::new(N);
    let mut prep = Vec::new();
    for j in 0..q {
        bm.set(j);
        prep.push(s.sign(j, &vote_bytes(Kind::Prepare, epoch, 0, &d0)));
    }
    let pc = Arc::new(QC { epoch, view: 0, digest: d0, signers: bm, sig: s.aggregate(&prep) });
    let leader = cfg.leader(epoch, view);
    // builds the proposal; `tamper` may change a ViewChange after it was signed
    let build = |tamper: &dyn Fn(usize, &mut ViewChangeMsg, &[Sig])| -> Msg {
        let mut vcs = Vec::new();
        let mut commons = Vec::new();
        for j in 0..N {
            let mut vc = ViewChangeMsg {
                epoch,
                view,
                from: j as u16,
                lock_view: -1,
                lock_dig: [0u8; 32],
                pc: None,
                tips: vec![0u8; N],
                sig_common: Sig::default(),
                sig: Sig::default(),
                certs: Vec::new(),
                locked: None,
            };
            vc.tips[j] = j as u8;
            if j < 2 {
                vc.pc = Some(pc.clone());
                vc.lock_view = 0;
                vc.lock_dig = d0;
            }
            vc.sig_common = s.sign(j, &vc_common_bytes(epoch, view));
            vc.sig = s.sign(j, &vc_bytes(&vc));
            commons.push(vc.sig_common);
            vcs.push(vc);
        }
        for (j, vc) in vcs.iter_mut().enumerate() {
            tamper(j, vc, &commons);
        }
        let nv = Arc::new(NewView::new(epoch, view, vcs.into_iter().map(Arc::new).collect()));
        Msg::Propose(Arc::new(ProposeMsg { epoch, view, b: b0.clone(), nv: Some(nv), certs: Vec::new(), sig: s.sign(leader, &propose_bytes(epoch, view, &d0)) }))
    };
    let p = build(&|_, _, _| {});
    let t0 = Instant::now();
    assert!(pre_verify(&cfg, &s, leader, &p), "valid view-change proposal rejected");
    let batch = t0.elapsed().as_secs_f64() * 1e3;
    let t0 = Instant::now();
    if let Msg::Propose(pm) = &p {
        for vc in &pm.nv.as_ref().unwrap().vcs {
            let j = vc.from as usize;
            assert!(s.verify(j, &vc_common_bytes(epoch, view), &vc.sig_common) && s.verify(j, &vc_bytes(vc), &vc.sig), "single verification");
        }
    }
    let single = t0.elapsed().as_secs_f64() * 1e3;
    println!("newview_verify_ms,n={},batched_proposal={:.2},one_by_one_viewchanges={:.2}", N, batch, single);

    let p = build(&|j, vc, _| {
        if j == 5 {
            vc.tips[3] ^= 1;
        }
    });
    assert!(!pre_verify(&cfg, &s, leader, &p), "changed tips accepted");
    let p = build(&|j, vc, commons| {
        if j == 7 {
            vc.sig_common = commons[8];
        }
    });
    assert!(!pre_verify(&cfg, &s, leader, &p), "wrong common signature accepted");
    let p = build(&|j, vc, _| {
        if j == 9 {
            vc.from = 10;
        }
    });
    assert!(!pre_verify(&cfg, &s, leader, &p), "duplicate sender accepted");
    let p = build(&|j, vc, _| {
        if j == 1 {
            let mut bad = (*pc).clone();
            bad.digest[0] ^= 1;
            vc.lock_dig = bad.digest;
            vc.pc = Some(Arc::new(bad));
            vc.sig = s.sign(1, &vc_bytes(vc));
        }
    });
    assert!(!pre_verify(&cfg, &s, leader, &p), "invalid prepare certificate accepted");
}
