//! Signature checks that need no node state.

use crate::Config;
use chronoseq_crypto::Suite;
use chronoseq_types::signbytes::*;
use chronoseq_types::*;
use std::sync::Arc;

/// Checks the signatures of a message that can be checked without node state. Drivers call
/// it before `on_msg` (the deployment on worker threads). Acknowledgments and votes are not
/// checked one by one: the node verifies the aggregate of a quorum of them.
pub fn pre_verify(cfg: &Config, cr: &dyn Suite, from: usize, m: &Msg) -> bool {
    match m {
        Msg::Vertex(v) => v.lane as usize == from,
        Msg::Cert(c) => verify_cert(cfg, cr, c),
        Msg::Endorse(x) => x.tips.len() == tip_report_bytes(cfg.n) && cr.verify(from, &endorse_bytes(x.epoch, &x.bundle, &x.tips), &x.sig),
        Msg::Propose(p) => verify_propose(cfg, cr, p),
        Msg::QC(x) => {
            let qc = &x.qc;
            if x.k == Kind::CommitCert {
                return qc.signers.count() >= cfg.q && cr.verify_common(&qc.signers.members(cfg.n), &vote_bytes(Kind::Commit, qc.epoch, qc.view, &qc.digest), &qc.sig);
            }
            qc.signers.count() >= cfg.f + 1 && cr.verify_common(&qc.signers.members(cfg.n), &vc_common_bytes(qc.epoch, qc.view), &qc.sig)
        }
        Msg::ViewChange(x) => x.from as usize == from && verify_vc(cfg, cr, x),
        Msg::BundleResp(p) => verify_propose(cfg, cr, p),
        _ => true,
    }
}

fn verify_cert(cfg: &Config, cr: &dyn Suite, c: &Cert) -> bool {
    (c.lane as usize) < cfg.n && c.signers.count() >= cfg.q && cr.verify_common(&c.signers.members(cfg.n), &ack_bytes(c.lane, c.height, &c.digest), &c.sig)
}

fn verify_propose(cfg: &Config, cr: &dyn Suite, p: &ProposeMsg) -> bool {
    let b = &p.b;
    if b.epoch != p.epoch {
        return false;
    }
    if !cr.verify(cfg.leader(p.epoch, p.view), &propose_bytes(p.epoch, p.view, &b.digest()), &p.sig) {
        return false;
    }
    if p.epoch > 0 {
        let signers = b.e.signers.members(cfg.n);
        if signers.len() != b.e.tips.len() {
            return false;
        }
        let mut msgs = Vec::with_capacity(signers.len());
        for tips in &b.e.tips {
            if tips.len() != tip_report_bytes(cfg.n) {
                return false;
            }
            msgs.push(endorse_bytes(p.epoch - 1, &b.prev, tips));
        }
        if !cr.verify_distinct(&signers, &msgs, &b.e.sig) {
            return false;
        }
    }
    if p.view > 0 {
        return match &p.nv {
            Some(nv) => verify_new_view(cfg, cr, p, nv),
            None => false,
        };
    }
    true
}

/// Checks the ViewChange messages of a proposal's N_v as two aggregates: one over their
/// signatures on (t,v) and one over their own, distinct contents. Checked one by one they
/// cost two verifications each, which for a committee of 32 is most of delta and delays the
/// Prepare of every node by as much. A prepare certificate that several messages report is
/// checked once.
fn verify_new_view(cfg: &Config, cr: &dyn Suite, p: &ProposeMsg, nv: &NewView) -> bool {
    let vcs = &nv.vcs;
    if vcs.is_empty() {
        return true; // the node rejects a new-view set of fewer than q messages
    }
    let mut seen = Bitmap::new(cfg.n);
    let mut from = Vec::with_capacity(vcs.len());
    let mut msgs = Vec::with_capacity(vcs.len());
    let mut common = Vec::with_capacity(vcs.len());
    let mut own = Vec::with_capacity(vcs.len());
    let mut pcs: Vec<&Arc<QC>> = Vec::new();
    for vc in vcs {
        let j = vc.from as usize;
        if j >= cfg.n || seen.has(j) || vc.epoch != p.epoch || vc.view != p.view || vc.tips.len() != cfg.n || vc.locked.is_some() {
            return false;
        }
        seen.set(j);
        from.push(j);
        msgs.push(vc_bytes(vc));
        common.push(vc.sig_common);
        own.push(vc.sig);
        if let Some(pc) = &vc.pc {
            if !pcs.iter().any(|o| same_pc(o, pc)) {
                if !verify_pc(cfg, cr, pc, vc.epoch) {
                    return false;
                }
                pcs.push(pc);
            }
        }
    }
    cr.verify_common(&from, &vc_common_bytes(p.epoch, p.view), &cr.aggregate(&common)) && cr.verify_distinct(&from, &msgs, &cr.aggregate(&own))
}

/// Reports whether two prepare certificates are the same object on the wire.
pub fn same_pc(a: &Arc<QC>, b: &Arc<QC>) -> bool {
    Arc::ptr_eq(a, b) || (a.epoch == b.epoch && a.view == b.view && a.digest == b.digest && a.sig == b.sig && a.signers == b.signers)
}

fn verify_pc(cfg: &Config, cr: &dyn Suite, pc: &QC, epoch: u32) -> bool {
    pc.epoch == epoch && pc.signers.count() >= cfg.q && cr.verify_common(&pc.signers.members(cfg.n), &vote_bytes(Kind::Prepare, pc.epoch, pc.view, &pc.digest), &pc.sig)
}

fn verify_vc(cfg: &Config, cr: &dyn Suite, m: &ViewChangeMsg) -> bool {
    let from = m.from as usize;
    if from >= cfg.n || m.tips.len() != cfg.n {
        return false;
    }
    if !cr.verify(from, &vc_common_bytes(m.epoch, m.view), &m.sig_common) || !cr.verify(from, &vc_bytes(m), &m.sig) {
        return false;
    }
    if let Some(pc) = &m.pc {
        if !verify_pc(cfg, cr, pc, m.epoch) {
            return false;
        }
    }
    if let Some(l) = &m.locked {
        if !verify_propose(cfg, cr, l) {
            return false;
        }
    }
    true
}
