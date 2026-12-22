//! Signs client transactions with secp256k1 and recovers the sender from the signature, as
//! Ethereum does. libsecp256k1 (v0.6.0, in libsecp256k1/) is compiled into the binary.
//!
//! Encoded transaction: length (2 bytes, of the whole encoding), recoverable signature
//! (65 bytes), nonce (8 bytes), body.

use crate::derive;
use chronoseq_types::codec::TX_OVERHEAD;
use chronoseq_types::sha256;
use std::os::raw::{c_int, c_uchar, c_void};
use std::sync::OnceLock;

extern "C" {
    fn cs_ctx() -> *mut c_void;
    fn cs_sign(ctx: *const c_void, hash: *const c_uchar, key: *const c_uchar, out: *mut c_uchar) -> c_int;
    fn cs_recover(ctx: *const c_void, hash: *const c_uchar, sig: *const c_uchar, pk: *mut c_uchar) -> c_int;
}

struct Ctx(*mut c_void);
// the context is read-only after creation and may be shared by threads
unsafe impl Send for Ctx {}
unsafe impl Sync for Ctx {}

fn ctx() -> *const c_void {
    static CTX: OnceLock<Ctx> = OnceLock::new();
    CTX.get_or_init(|| Ctx(unsafe { cs_ctx() })).0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxError {
    Short,
    InvalidSignature,
}

impl std::fmt::Display for TxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            TxError::Short => "short transaction",
            TxError::InvalidSignature => "invalid signature",
        })
    }
}

impl std::error::Error for TxError {}

fn sign(hash: &[u8; 32], key: &[u8; 32]) -> [u8; 65] {
    let mut out = [0u8; 65];
    let ok = unsafe { cs_sign(ctx(), hash.as_ptr(), key.as_ptr(), out.as_mut_ptr()) };
    assert!(ok == 1, "signing failed");
    out
}

fn recover_pubkey(hash: &[u8; 32], sig: &[u8]) -> Result<[u8; 65], TxError> {
    debug_assert!(sig.len() == 65);
    let mut pk = [0u8; 65];
    if unsafe { cs_recover(ctx(), hash.as_ptr(), sig.as_ptr(), pk.as_mut_ptr()) } != 1 {
        return Err(TxError::InvalidSignature);
    }
    Ok(pk)
}

fn sender_of(pk: &[u8; 65]) -> u64 {
    u64::from_le_bytes(sha256(pk)[..8].try_into().unwrap())
}

pub struct Key {
    secret: [u8; 32],
    pub sender: u64,
}

impl Key {
    /// Derives an account key from a seed and an index.
    pub fn new(seed: &[u8], i: usize) -> Key {
        let secret = derive(b"chronoseq-account", seed, i);
        // the sender is derived from the public key; recover it from a signature
        let probe = sha256(b"probe");
        let sig = sign(&probe, &secret);
        let pk = recover_pubkey(&probe, &sig).expect("own signature");
        Key { secret, sender: sender_of(&pk) }
    }

    /// An encoded transaction of exactly `size` bytes.
    pub fn sign(&self, nonce: u64, body: &[u8], size: usize) -> Vec<u8> {
        let mut b = vec![0u8; size];
        b[0..2].copy_from_slice(&(size as u16).to_le_bytes());
        b[2 + 65..2 + 65 + 8].copy_from_slice(&nonce.to_le_bytes());
        let k = body.len().min(size - TX_OVERHEAD);
        b[TX_OVERHEAD..TX_OVERHEAD + k].copy_from_slice(&body[..k]);
        let h = sha256(&b[2 + 65..]);
        let sig = sign(&h, &self.secret);
        b[2..2 + 65].copy_from_slice(&sig);
        b
    }
}

/// Checks the signature of an encoded transaction and returns its sender.
pub fn recover(b: &[u8]) -> Result<u64, TxError> {
    if b.len() < TX_OVERHEAD {
        return Err(TxError::Short);
    }
    let h = sha256(&b[2 + 65..]);
    let pk = recover_pubkey(&h, &b[2..2 + 65])?;
    Ok(sender_of(&pk))
}
