//! Domain-separated byte strings that are signed.

use crate::{tips_hash, Digest, Kind, ViewChangeMsg};

pub fn ack_bytes(lane: u16, height: u32, d: &Digest) -> Vec<u8> {
    let mut b = Vec::with_capacity(4 + 2 + 4 + 32);
    b.extend_from_slice(b"ACK:");
    b.extend_from_slice(&lane.to_le_bytes());
    b.extend_from_slice(&height.to_le_bytes());
    b.extend_from_slice(d);
    b
}

pub fn endorse_bytes(epoch: u32, bundle: &Digest, tips: &[u8]) -> Vec<u8> {
    let th = tips_hash(tips);
    let mut b = Vec::with_capacity(4 + 4 + 64);
    b.extend_from_slice(b"END:");
    b.extend_from_slice(&epoch.to_le_bytes());
    b.extend_from_slice(bundle);
    b.extend_from_slice(&th);
    b
}

pub fn vote_bytes(k: Kind, epoch: u32, view: u32, d: &Digest) -> Vec<u8> {
    let mut b = Vec::with_capacity(4 + 1 + 8 + 32);
    b.extend_from_slice(b"VOT:");
    b.push(k as u8);
    b.extend_from_slice(&epoch.to_le_bytes());
    b.extend_from_slice(&view.to_le_bytes());
    b.extend_from_slice(d);
    b
}

pub fn propose_bytes(epoch: u32, view: u32, d: &Digest) -> Vec<u8> {
    let mut b = Vec::with_capacity(4 + 8 + 32);
    b.extend_from_slice(b"PRO:");
    b.extend_from_slice(&epoch.to_le_bytes());
    b.extend_from_slice(&view.to_le_bytes());
    b.extend_from_slice(d);
    b
}

/// The message all ViewChange(epoch, view) senders sign in common, so that f+1 signatures
/// aggregate into one certificate.
pub fn vc_common_bytes(epoch: u32, view: u32) -> Vec<u8> {
    let mut b = Vec::with_capacity(4 + 8);
    b.extend_from_slice(b"VCC:");
    b.extend_from_slice(&epoch.to_le_bytes());
    b.extend_from_slice(&view.to_le_bytes());
    b
}

pub fn vc_bytes(m: &ViewChangeMsg) -> Vec<u8> {
    let th = tips_hash(&m.tips);
    let mut b = Vec::with_capacity(4 + 8 + 2 + 4 + 32 + 32 + 32);
    b.extend_from_slice(b"VCH:");
    b.extend_from_slice(&m.epoch.to_le_bytes());
    b.extend_from_slice(&m.view.to_le_bytes());
    b.extend_from_slice(&m.from.to_le_bytes());
    b.extend_from_slice(&(m.lock_view as u32).to_le_bytes());
    b.extend_from_slice(&m.lock_dig);
    if let Some(pc) = &m.pc {
        b.extend_from_slice(&pc.view.to_le_bytes());
        b.extend_from_slice(&pc.digest);
    }
    b.extend_from_slice(&th);
    b
}
