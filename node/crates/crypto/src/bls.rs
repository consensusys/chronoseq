//! `Suite` with BLS12-381 signatures (minimal-public-key variant, proof-of-possession
//! ciphersuite) using blst.

use crate::{derive, Suite};
use blst::min_pk::{AggregateSignature, PublicKey, SecretKey, Signature};
use blst::BLST_ERROR;
use chronoseq_types::Sig;

const DST: &[u8] = b"BLS_SIG_BLS12381G2_XMD:SHA-256_SSWU_RO_POP_";

pub struct BlsSuite {
    /// Secret keys this process holds (none for other nodes).
    sks: Vec<Option<SecretKey>>,
    pks: Vec<PublicKey>,
}

/// Derives the key pair of node i from a shared seed. This is for experiments only: every
/// process can derive every key.
pub fn key_gen(seed: &[u8], i: usize) -> SecretKey {
    let ikm = derive(b"chronoseq-key", seed, i);
    SecretKey::key_gen(&ikm, &[]).expect("32 bytes of key material")
}

impl BlsSuite {
    /// A suite for a committee of n nodes whose keys derive from seed. If `own` is given,
    /// only that node's secret key is kept.
    pub fn new(seed: &[u8], n: usize, own: Option<usize>) -> BlsSuite {
        let mut s = BlsSuite { sks: Vec::with_capacity(n), pks: Vec::with_capacity(n) };
        for i in 0..n {
            let sk = key_gen(seed, i);
            s.pks.push(sk.sk_to_pk());
            s.sks.push(if own.map_or(true, |o| o == i) { Some(sk) } else { None });
        }
        s
    }

    fn keys(&self, nodes: &[usize]) -> Vec<&PublicKey> {
        nodes.iter().map(|&j| &self.pks[j]).collect()
    }
}

impl Suite for BlsSuite {
    fn sign(&self, node: usize, msg: &[u8]) -> Sig {
        let sk = self.sks[node].as_ref().expect("no secret key for this node");
        Sig(sk.sign(msg, DST, &[]).compress())
    }

    fn verify(&self, node: usize, msg: &[u8], sig: &Sig) -> bool {
        match Signature::uncompress(&sig.0) {
            Ok(a) => a.verify(true, msg, DST, &[], &self.pks[node], false) == BLST_ERROR::BLST_SUCCESS,
            Err(_) => false,
        }
    }

    fn aggregate(&self, sigs: &[Sig]) -> Sig {
        let v: Vec<&[u8]> = sigs.iter().map(|s| &s.0[..]).collect();
        match AggregateSignature::aggregate_serialized(&v, false) {
            Ok(a) => Sig(a.to_signature().compress()),
            Err(_) => Sig::default(),
        }
    }

    fn verify_common(&self, nodes: &[usize], msg: &[u8], agg: &Sig) -> bool {
        if nodes.is_empty() {
            return false;
        }
        match Signature::uncompress(&agg.0) {
            Ok(a) => a.fast_aggregate_verify(true, msg, DST, &self.keys(nodes)) == BLST_ERROR::BLST_SUCCESS,
            Err(_) => false,
        }
    }

    fn verify_distinct(&self, nodes: &[usize], msgs: &[Vec<u8>], agg: &Sig) -> bool {
        if nodes.is_empty() {
            return false;
        }
        let m: Vec<&[u8]> = msgs.iter().map(|x| &x[..]).collect();
        match Signature::uncompress(&agg.0) {
            Ok(a) => a.aggregate_verify(true, &m, DST, &self.keys(nodes), false) == BLST_ERROR::BLST_SUCCESS,
            Err(_) => false,
        }
    }
}
