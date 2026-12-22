use chronoseq_crypto::bls::BlsSuite;
use chronoseq_crypto::txsig::{recover, Key};
use chronoseq_crypto::Suite;

#[test]
fn bls_suite_and_transaction_signatures() {
    let s = BlsSuite::new(b"seed", 32, None);
    let msg = b"hello";
    let sig = s.sign(3, msg);
    assert!(s.verify(3, msg, &sig) && !s.verify(4, msg, &sig) && !s.verify(3, b"x", &sig), "single signature");
    let nodes = [0usize, 5, 7, 9, 30];
    let agg = s.aggregate(&nodes.map(|j| s.sign(j, msg)));
    assert!(s.verify_common(&nodes, msg, &agg) && !s.verify_common(&nodes[..4], msg, &agg), "common-message aggregate");
    let msgs = vec![b"a".to_vec(), b"b".to_vec(), b"c".to_vec()];
    let agg = s.aggregate(&[s.sign(1, &msgs[0]), s.sign(2, &msgs[1]), s.sign(3, &msgs[2])]);
    assert!(s.verify_distinct(&[1, 2, 3], &msgs, &agg) && !s.verify_distinct(&[1, 2, 4], &msgs, &agg), "distinct-message aggregate");
    let k = Key::new(b"seed", 1);
    let mut tx = k.sign(7, b"pay", 512);
    assert!(recover(&tx) == Ok(k.sender) && tx.len() == 512, "transaction signature");
    tx[100] ^= 1;
    assert!(recover(&tx) != Ok(k.sender), "tampered transaction accepted");
}
