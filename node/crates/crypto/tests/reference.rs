//! Signatures of the mock suite, of BLS (blst) and of secp256k1 compared with those of the
//! Go implementation (tests/vectors/crypto.txt, written by cmd/vectors of the Go code).

use chronoseq_crypto::bls::BlsSuite;
use chronoseq_crypto::txsig::{recover, Key};
use chronoseq_crypto::{Mock, Suite};
use chronoseq_types::codec::TX_OVERHEAD;
use chronoseq_types::{sha256, Sig};

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{:02x}", x)).collect()
}

#[test]
fn signatures_match_go() {
    let mut out = String::new();
    let msgs: Vec<Vec<u8>> = vec![b"".to_vec(), b"a".to_vec(), b"chronoseq".to_vec(), vec![0xab; 200], b"m4".to_vec(), b"m5".to_vec(), b"m6".to_vec()];
    let m = Mock;
    let nodes = [0usize, 1, 5, 127];
    let mut sigs: Vec<Sig> = Vec::new();
    for (i, &node) in nodes.iter().enumerate() {
        let s = m.sign(node, &msgs[i]);
        out += &format!("mock sign {} {}\n", node, hex(&s.0));
        sigs.push(s);
    }
    let a = m.aggregate(&sigs);
    out += &format!("mock agg {} {} {}\n", hex(&a.0), m.verify_distinct(&nodes, &msgs[..4], &a), m.verify_distinct(&[0, 1, 5, 126], &msgs[..4], &a));
    let sigs: Vec<Sig> = nodes.iter().map(|&n| m.sign(n, &msgs[2])).collect();
    let a = m.aggregate(&sigs);
    out += &format!("mock common {} {} {} {}\n", hex(&a.0), m.verify_common(&nodes, &msgs[2], &a), m.verify_common(&nodes[..3], &msgs[2], &a), m.verify(5, &msgs[2], &sigs[2]));

    let s = BlsSuite::new(b"chronoseq-test", 7, None);
    let mut all = Vec::new();
    for i in 0..7 {
        let sig = s.sign(i, &msgs[i]);
        let mut bad = sig;
        bad.0[5] ^= 1;
        out += &format!("bls sign {} {} {} {} {}\n", i, hex(&sig.0), s.verify(i, &msgs[i], &sig), s.verify((i + 1) % 7, &msgs[i], &sig), s.verify(i, &msgs[i], &bad));
        all.push(sig);
    }
    let dn = [1usize, 2, 4, 6];
    let dm = vec![msgs[1].clone(), msgs[2].clone(), msgs[4].clone(), msgs[6].clone()];
    let ag = s.aggregate(&[all[1], all[2], all[4], all[6]]);
    out += &format!(
        "bls distinct {} {} {} {}\n",
        hex(&ag.0),
        s.verify_distinct(&dn, &dm, &ag),
        s.verify_distinct(&dn, &[msgs[2].clone(), msgs[1].clone(), msgs[4].clone(), msgs[6].clone()], &ag),
        s.verify_distinct(&[1, 2, 4, 5], &dm, &ag)
    );
    let cn = [0usize, 2, 3, 5, 6];
    let cs: Vec<Sig> = cn.iter().map(|&j| s.sign(j, &msgs[3])).collect();
    let ag = s.aggregate(&cs);
    out += &format!("bls common {} {} {} {}\n", hex(&ag.0), s.verify_common(&cn, &msgs[3], &ag), s.verify_common(&cn[..4], &msgs[3], &ag), s.verify_common(&cn, &msgs[2], &ag));
    let zero = Sig::default();
    out += &format!("bls zero {} {} {}\n", s.verify(0, &msgs[0], &zero), s.verify_common(&cn, &msgs[3], &zero), s.verify_distinct(&dn, &dm, &zero));
    let own = BlsSuite::new(b"chronoseq-test", 7, Some(3));
    out += &format!("bls own {}\n", own.sign(3, &msgs[3]) == s.sign(3, &msgs[3]));

    for i in 0..5usize {
        let k = Key::new(b"seed", i);
        let body = vec![(i + 1) as u8; 40 * i];
        let size = TX_OVERHEAD + 30 * i + 7;
        let tx = k.sign(1000 + i as u64, &body, size);
        let snd = recover(&tx);
        let mut bad = tx.clone();
        let l = bad.len();
        bad[l - 1] ^= 1;
        let snd2 = recover(&bad);
        let mut bad2 = tx.clone();
        bad2[2 + 64] = 9;
        out += &format!(
            "tx {} {} {} {} {} {} {} {} {}\n",
            i,
            k.sender,
            tx.len(),
            hex(&tx[..75]),
            hex(&sha256(&tx)),
            snd.unwrap_or(0),
            snd.is_ok(),
            snd2.is_ok() && snd2 == snd,
            recover(&bad2).is_ok()
        );
    }
    out += &format!("tx short {}\n", recover(&[0u8; 20]).is_ok());

    let want = std::fs::read_to_string(format!("{}/tests/vectors/crypto.txt", env!("CARGO_MANIFEST_DIR"))).unwrap();
    for (i, (a, b)) in out.lines().zip(want.lines()).enumerate() {
        assert_eq!(a, b, "line {}", i + 1);
    }
    assert_eq!(out.lines().count(), want.lines().count());
}
