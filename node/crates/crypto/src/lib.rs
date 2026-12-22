//! The signature scheme behind a common interface. The mock suite is used by the
//! deterministic emulation, where signing and verification time is charged from measured
//! costs instead of being spent; the BLS suite is used by the deployment.

use chronoseq_types::{sha256, Sig};
use sha2::{Digest as _, Sha256};

pub mod bls;
pub mod txsig;

/// Signs and verifies on behalf of the committee members.
pub trait Suite: Send + Sync {
    fn sign(&self, node: usize, msg: &[u8]) -> Sig;
    fn verify(&self, node: usize, msg: &[u8], sig: &Sig) -> bool;
    fn aggregate(&self, sigs: &[Sig]) -> Sig;
    /// Checks an aggregate of signatures by `nodes` on one message.
    fn verify_common(&self, nodes: &[usize], msg: &[u8], agg: &Sig) -> bool;
    /// Checks an aggregate of signatures on one message per node.
    fn verify_distinct(&self, nodes: &[usize], msgs: &[Vec<u8>], agg: &Sig) -> bool;
}

/// A deterministic stand-in: a signature is a 16-byte keyed hash and an aggregate is the
/// XOR of its members. It is unforgeable only in the sense that the emulation never asks
/// it to sign for a node that would not.
#[derive(Clone, Copy, Default)]
pub struct Mock;

impl Mock {
    fn tag(node: usize, msg: &[u8]) -> [u8; 16] {
        let mut h = Sha256::new();
        h.update((node as u64).wrapping_add(0x9e37_79b9_7f4a_7c15).to_le_bytes());
        h.update(msg);
        let d: [u8; 32] = h.finalize().into();
        d[..16].try_into().unwrap()
    }
    fn wrap(t: [u8; 16]) -> Sig {
        let mut s = Sig::default();
        s.0[..16].copy_from_slice(&t);
        s
    }
}

impl Suite for Mock {
    fn sign(&self, node: usize, msg: &[u8]) -> Sig {
        Mock::wrap(Mock::tag(node, msg))
    }
    fn verify(&self, node: usize, msg: &[u8], sig: &Sig) -> bool {
        self.sign(node, msg) == *sig
    }
    fn aggregate(&self, sigs: &[Sig]) -> Sig {
        let mut a = Sig::default();
        for s in sigs {
            for k in 0..16 {
                a.0[k] ^= s.0[k];
            }
        }
        a
    }
    fn verify_common(&self, nodes: &[usize], msg: &[u8], agg: &Sig) -> bool {
        let mut a = [0u8; 16];
        for &j in nodes {
            let t = Mock::tag(j, msg);
            for k in 0..16 {
                a[k] ^= t[k];
            }
        }
        Mock::wrap(a) == *agg
    }
    fn verify_distinct(&self, nodes: &[usize], msgs: &[Vec<u8>], agg: &Sig) -> bool {
        let mut a = [0u8; 16];
        for (i, &j) in nodes.iter().enumerate() {
            let t = Mock::tag(j, &msgs[i]);
            for k in 0..16 {
                a[k] ^= t[k];
            }
        }
        Mock::wrap(a) == *agg
    }
}

pub(crate) fn derive(tag: &[u8], seed: &[u8], i: usize) -> [u8; 32] {
    let mut b = Vec::with_capacity(tag.len() + seed.len() + 8);
    b.extend_from_slice(tag);
    b.extend_from_slice(seed);
    b.extend_from_slice(&(i as u64).to_le_bytes());
    sha256(&b)
}
