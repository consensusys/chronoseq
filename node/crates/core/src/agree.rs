//! Agreement on one bundle per epoch: endorsements, proposals, votes, finalization and
//! the view change.
//!
//! An epoch's state is shared (`EpochRef`) between the node's table of epochs and the
//! steps it has scheduled, which may outlive the table entry. No borrow of a state is held
//! across a call that can re-enter the node.

use crate::Node;
use chronoseq_types::signbytes::*;
use chronoseq_types::*;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

pub type EpochRef = Rc<RefCell<EpochState>>;

/// A node's state for the agreement of one epoch.
pub struct EpochState {
    pub t: u32,
    /// Digest of the bundle of epoch t-1.
    pub prev: Digest,
    /// Cut of epoch t-1 (empty until that epoch is final at this node).
    pub c_prev: Vec<u32>,
    /// Epoch t-1 is final at this node.
    pub ready: bool,
    /// Current view: the highest view this node has entered.
    pub view: u32,

    /// Reference time of each view.
    refs: BTreeMap<u32, f64>,

    /// Endorse(t-1), in arrival order.
    endorses: Vec<Arc<EndorseMsg>>,
    end_by: Vec<usize>,
    /// 0 unchecked, 1 certificates learned, -1 invalid.
    end_ok: Vec<i8>,
    end_from: Bitmap,
    end_count: HashMap<Digest, usize>,

    /// Bundles of this epoch known to the node.
    pub props: HashMap<Digest, Arc<ProposeMsg>>,
    prop_arr: HashMap<Digest, f64>,
    /// When each bundle was first received (V1).
    prop_recv: HashMap<Digest, f64>,
    /// The bundle this node sent Prepare for in each view.
    prepared: BTreeMap<u32, Digest>,
    votes: HashMap<VoteKey, Rc<RefCell<VoteSet>>>,
    pcs: BTreeMap<u32, Arc<QC>>,

    pub lock_view: i32,
    pub lock_dig: Digest,
    /// Highest-view prepare certificate held.
    pub high_pc: Option<Arc<QC>>,

    sent_vc: BTreeSet<u32>,
    vcs: BTreeMap<u32, Vec<Arc<ViewChangeMsg>>>,
    vc_from: BTreeMap<u32, Bitmap>,
    vc_fwd: BTreeSet<u32>,
    proposed: BTreeSet<u32>,

    has_final: bool,
    pub final_dig: Digest,
    final_view: u32,
    /// When this node first held the commit certificate.
    final_at: f64,
    pub final_bundle: Option<Arc<Bundle>>,
    /// This node's Endorse for the epoch, once sent ...
    my_endorse: Option<Arc<EndorseMsg>>,
    /// ... and counted among the Endorses of epoch t+1.
    self_end: bool,

    buffered: Vec<BufProp>,
    pace_timer: bool,
    fetching: HashSet<Digest>,
}

struct BufProp {
    #[allow(dead_code)]
    from: usize,
    p: Arc<ProposeMsg>,
    arr: f64,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct VoteKey {
    k: Kind,
    view: u32,
    d: Digest,
}

pub(crate) struct VoteSet {
    signers: Bitmap,
    sigs: Vec<Sig>,
    from: Vec<usize>,
    done: bool,
}

struct FetchState {
    es: EpochRef,
    d: Digest,
    cand: Vec<usize>,
    k: usize,
}

impl EpochState {
    fn new(t: u32, n: usize) -> EpochState {
        EpochState {
            t,
            prev: [0u8; 32],
            c_prev: Vec::new(),
            ready: false,
            view: 0,
            refs: BTreeMap::new(),
            endorses: Vec::new(),
            end_by: Vec::new(),
            end_ok: Vec::new(),
            end_from: Bitmap::new(n),
            end_count: HashMap::new(),
            props: HashMap::new(),
            prop_arr: HashMap::new(),
            prop_recv: HashMap::new(),
            prepared: BTreeMap::new(),
            votes: HashMap::new(),
            pcs: BTreeMap::new(),
            lock_view: -1,
            lock_dig: [0u8; 32],
            high_pc: None,
            sent_vc: BTreeSet::new(),
            vcs: BTreeMap::new(),
            vc_from: BTreeMap::new(),
            vc_fwd: BTreeSet::new(),
            proposed: BTreeSet::new(),
            has_final: false,
            final_dig: [0u8; 32],
            final_view: 0,
            final_at: 0.0,
            final_bundle: None,
            my_endorse: None,
            self_end: false,
            buffered: Vec::new(),
            pace_timer: false,
            fetching: HashSet::new(),
        }
    }

    pub(crate) fn set_ref(&mut self, v: u32, at: f64) {
        self.refs.insert(v, at);
    }

    /// The node's reference time for a view of the epoch.
    pub fn ref_time(&self, v: u32) -> Option<f64> {
        self.refs.get(&v).copied()
    }

    /// The ViewChange messages held for a view.
    pub fn vcs(&self, v: u32) -> &[Arc<ViewChangeMsg>] {
        self.vcs.get(&v).map_or(&[], |x| &x[..])
    }

    /// Reports whether a commit certificate for the epoch is held.
    pub fn has_final(&self) -> bool {
        self.has_final
    }

    /// The senders and signatures of the votes held for a bundle.
    pub fn votes(&self, k: Kind, view: u32, d: &Digest) -> (Vec<usize>, Vec<Sig>) {
        match self.votes.get(&VoteKey { k, view, d: *d }) {
            Some(vs) => {
                let s = vs.borrow();
                (s.from.clone(), s.sigs.clone())
            }
            None => (Vec::new(), Vec::new()),
        }
    }

    /// The node that sent each Endorse held for the previous epoch, in arrival order.
    pub fn endorsers(&self) -> &[usize] {
        &self.end_by
    }
}

/// Encodes a tip vector relative to a cut.
pub(crate) fn tip_deltas(tips: &[u32], base: &[u32]) -> Vec<u8> {
    let mut d = vec![0u8; tips.len()];
    for i in 0..tips.len() {
        if tips[i] > base[i] {
            let x = tips[i] - base[i];
            d[i] = if x > 255 { 255 } else { x as u8 };
        }
    }
    d
}

/// Reports whether a reported tip vector (relative to base) is included in cut.
pub(crate) fn tips_within(delta: &[u8], base: &[u32], cut: &[u32]) -> bool {
    for (i, &d) in delta.iter().enumerate() {
        if base[i].wrapping_add(d as u32) > cut[i] {
            return false;
        }
    }
    true
}

fn go_min(a: f64, b: f64) -> f64 {
    if a < b {
        a
    } else {
        b
    }
}

impl Node {
    /// Records a bundle and the times at which the node first received and first handled
    /// it.
    fn note_prop(&mut self, es: &EpochRef, p: &Arc<ProposeMsg>) {
        let d = p.b.digest();
        let now = self.env.now();
        let recv = self.recv_time();
        let mut e = es.borrow_mut();
        if !e.props.contains_key(&d) {
            e.props.insert(d, p.clone());
            e.prop_arr.insert(d, now);
            e.prop_recv.insert(d, recv);
        }
    }

    pub(crate) fn epoch(&mut self, t: u32) -> EpochRef {
        if let Some(es) = self.epochs.get(&t) {
            return es.clone();
        }
        let mut es = EpochState::new(t, self.cfg.n);
        if t == 0 {
            es.ready = true;
            es.c_prev = vec![0; self.cfg.n];
        }
        let es = Rc::new(RefCell::new(es));
        self.epochs.insert(t, es.clone());
        es
    }

    /// The node's state for an epoch, if it holds one.
    pub fn epoch_state(&self, t: u32) -> Option<EpochRef> {
        self.epochs.get(&t).cloned()
    }

    /// The node's reference time for view v of epoch t, if set.
    pub fn ref_time(&self, t: u32, v: u32) -> Option<f64> {
        self.epochs.get(&t).and_then(|es| es.borrow().ref_time(v))
    }

    /// Reports whether a tip report in an Endorse for epoch t-1 is included in cut. Its
    /// last byte is the lag: the report is relative to the cut of epoch t-1-lag (the empty
    /// cut before epoch 0).
    fn report_within(&self, es: &EpochRef, rep: &[u8], cut: &[u32]) -> bool {
        let n = self.cfg.n;
        if rep.len() != tip_report_bytes(n) {
            return false;
        }
        let e = es.borrow();
        let lag = rep[n] as u32;
        if lag == 0 {
            return tips_within(&rep[..n], &e.c_prev, cut);
        }
        if lag > e.t {
            return false;
        }
        if lag == e.t {
            return tips_within(&rep[..n], &vec![0u32; n], cut);
        }
        tips_within(&rep[..n], &self.finals[(e.t - 1 - lag) as usize].cut, cut)
    }

    // -----------------------------------------------------------------------
    // Endorsements and the view-0 proposal
    // -----------------------------------------------------------------------

    pub(crate) fn on_endorse(&mut self, from: usize, m: &Arc<EndorseMsg>) {
        let t = m.epoch.wrapping_add(1);
        if t < self.cur || m.tips.len() != tip_report_bytes(self.cfg.n) {
            return;
        }
        let es = self.epoch(t);
        let now = self.env.now();
        let start = {
            let mut e = es.borrow_mut();
            if e.end_from.has(from) {
                return;
            }
            e.end_from.set(from);
            e.endorses.push(m.clone());
            e.end_by.push(from);
            e.end_ok.push(0);
            let c = e.end_count.entry(m.bundle).or_insert(0);
            *c += 1;
            let c = *c;
            // reference time of view 0: the first time the node holds f+1 Endorse messages
            if !e.refs.contains_key(&0) && c >= self.cfg.f + 1 {
                e.refs.insert(0, now);
                true
            } else {
                false
            }
        };
        if start {
            self.start_view_timer(&es, 0);
        }
        self.try_propose(&es);
    }

    /// q Endorse messages for the previous bundle whose reported tips this node can
    /// certify, or none if it does not hold q yet.
    fn usable_endorses(&mut self, es: &EpochRef) -> Option<Vec<usize>> {
        let mut tips = self.tips();
        let mut usable = Vec::new();
        let len = es.borrow().endorses.len();
        for i in 0..len {
            let (e, ok, prev) = {
                let s = es.borrow();
                (s.endorses[i].clone(), s.end_ok[i], s.prev)
            };
            if e.bundle != prev || ok < 0 {
                continue;
            }
            if ok == 0 {
                es.borrow_mut().end_ok[i] = 1;
                for c in &e.certs {
                    if !self.learn_cert(c) {
                        es.borrow_mut().end_ok[i] = -1;
                        break;
                    }
                }
                if es.borrow().end_ok[i] < 0 {
                    continue;
                }
                tips = self.tips();
            }
            if self.report_within(es, &e.tips, &tips) {
                usable.push(i);
                if usable.len() == self.cfg.q {
                    return Some(usable);
                }
            }
        }
        None
    }

    pub(crate) fn try_propose(&mut self, es: &EpochRef) {
        let cfg = self.cfg.clone();
        {
            let e = es.borrow();
            if cfg.leader(e.t, 0) != self.id || e.proposed.contains(&0) || !e.ready || e.view != 0 || e.has_final {
                return;
            }
        }
        let now = self.env.now();
        let w = self.last_prop + cfg.cut_min - now;
        if w > 1e-9 {
            if !es.borrow().pace_timer {
                es.borrow_mut().pace_timer = true;
                let es2 = es.clone();
                self.env.after(
                    w,
                    Box::new(move |n: &mut Node| {
                        es2.borrow_mut().pace_timer = false;
                        n.try_propose(&es2);
                    }),
                );
            }
            return;
        }
        let mut usable = Vec::new();
        if es.borrow().t > 0 {
            match self.usable_endorses(es) {
                Some(u) => usable = u,
                None => {
                    self.wait_tips = Some(es.clone());
                    return;
                }
            }
        }
        // Learning a certificate in the check above can re-enter this step (tips_advanced),
        // and the nested attempt may have proposed already.
        let again = {
            let e = es.borrow();
            e.proposed.contains(&0) || e.has_final || e.view != 0
        };
        if again {
            if !self.cfg.as_reference {
                return;
            }
            if es.borrow().proposed.contains(&0) {
                self.stats.repeat_proposals += 1;
            }
        }
        es.borrow_mut().proposed.insert(0);
        let p = self.build_proposal(es, 0, None, usable);
        self.propose(es, p);
    }

    fn propose(&mut self, es: &EpochRef, p: Arc<ProposeMsg>) {
        if let Some(b) = self.beh.clone() {
            if b.propose(self, es, &p) {
                return;
            }
        }
        self.send_proposal(es, p);
    }

    /// Signs a proposal as this node (used by faulty behaviors that alter a bundle).
    pub fn sign_proposal(&self, p: &mut ProposeMsg) {
        p.sig = self.cr.sign(self.id, &propose_bytes(p.epoch, p.view, &p.b.digest()));
    }

    /// Builds a fresh bundle for view v from the node's tips: the cut includes every
    /// certificate the node holds, hence every tip reported in the endorsements `usable`
    /// and in the new-view certificate nv.
    pub fn build_proposal(&self, es: &EpochRef, v: u32, nv: Option<Arc<NewView>>, mut usable: Vec<usize>) -> Arc<ProposeMsg> {
        let n = self.cfg.n;
        let e = es.borrow();
        let prev = if e.t > 0 { Some(self.finals[(e.t - 1) as usize].clone()) } else { None };
        let mut cut = vec![0u32; n];
        let mut tip_dig = vec![[0u8; 32]; n];
        let mut certs = Vec::new();
        for (i, ls) in self.lanes.iter().enumerate() {
            let c = ls.tip;
            if c <= e.c_prev[i] {
                cut[i] = e.c_prev[i];
                if let Some(p) = &prev {
                    tip_dig[i] = p.tip_dig[i];
                }
                continue;
            }
            let cert = ls.cert(c - 1).expect("certificate of a tip").clone();
            cut[i] = c;
            tip_dig[i] = cert.digest;
            certs.push(cert);
        }
        let mut ec = EndorseCert::default();
        if !usable.is_empty() {
            usable.sort_by_key(|&i| e.end_by[i]);
            ec.signers = Bitmap::new(n);
            let mut sigs = Vec::with_capacity(usable.len());
            for &i in &usable {
                ec.signers.set(e.end_by[i]);
                ec.tips.push(e.endorses[i].tips.clone());
                sigs.push(e.endorses[i].sig);
            }
            ec.sig = self.cr.aggregate(&sigs);
        }
        let nv_hash = nv.as_ref().map_or([0u8; 32], |x| x.hash());
        let b = Arc::new(Bundle::new(e.t, e.prev, cut, tip_dig, ec, self.cfg.lambda, v, nv_hash, 0));
        let sig = self.cr.sign(self.id, &propose_bytes(e.t, v, &b.digest()));
        Arc::new(ProposeMsg { epoch: e.t, view: v, b, nv, certs, sig })
    }

    /// Broadcasts a proposal and handles it locally.
    pub fn send_proposal(&mut self, _es: &EpochRef, p: Arc<ProposeMsg>) {
        let id = self.id;
        if let Some(app) = self.app.as_mut() {
            app.proposed(id, p.epoch, p.view);
        }
        self.bcast(Msg::Propose(p.clone()));
        self.on_propose(id, &p);
    }

    // -----------------------------------------------------------------------
    // Proposals, votes and finalization
    // -----------------------------------------------------------------------

    pub(crate) fn on_propose(&mut self, from: usize, p: &Arc<ProposeMsg>) {
        if p.epoch < self.cur {
            return;
        }
        let es = self.epoch(p.epoch);
        let now = self.env.now();
        self.note_prop(&es, p);
        if !es.borrow().ready {
            es.borrow_mut().buffered.push(BufProp { from, p: p.clone(), arr: now });
            return;
        }
        self.consider_proposal(&es, p, now);
    }

    fn consider_proposal(&mut self, es: &EpochRef, p: &Arc<ProposeMsg>, arr: f64) {
        let cfg = self.cfg.clone();
        let v = p.view;
        if es.borrow().has_final {
            self.advance();
            return;
        }
        if v < es.borrow().view {
            return;
        }
        // the certificates carried by a proposal count toward the reference time
        if v == 0 {
            let set = {
                let mut e = es.borrow_mut();
                if !e.refs.contains_key(&0) && p.b.prev == e.prev && p.b.e.signers.count() > cfg.f {
                    e.refs.insert(0, arr);
                    true
                } else {
                    false
                }
            };
            if set {
                self.start_view_timer(es, 0);
            }
        } else {
            let t = es.borrow().t;
            match &p.nv {
                Some(nv) if nv.epoch == t && nv.view == v && nv.vcs.len() >= cfg.q => {}
                _ => return,
            }
            self.view_evidence(es, v, arr, None);
        }
        if v != es.borrow().view || !self.valid_proposal(es, p, arr) {
            return;
        }
        let d = p.b.digest();
        let t = {
            let mut e = es.borrow_mut();
            e.prepared.insert(v, d);
            e.t
        };
        self.start_vdf(t, d); // speculative
        let vote = Arc::new(VoteMsg { k: Kind::Prepare, epoch: t, view: v, digest: d, sig: self.cr.sign(self.id, &vote_bytes(Kind::Prepare, t, v, &d)) });
        self.bcast(Msg::Vote(vote.clone()));
        self.on_vote(self.id, &vote);
    }

    /// Checks the validity conditions V1 to V5.
    fn valid_proposal(&mut self, es: &EpochRef, p: &Arc<ProposeMsg>, mut arr: f64) -> bool {
        let cfg = self.cfg.clone();
        let b = &p.b;
        let v = p.view;
        let d = b.digest();
        // V1: acceptance window
        let (r, rc, t) = {
            let e = es.borrow();
            (e.refs.get(&v).copied(), e.prop_recv.get(&d).copied(), e.t)
        };
        let r = match r {
            Some(r) => r,
            None => return false,
        };
        // (the proposal counts as arrived when it was received, not when its
        // verification finished)
        if let Some(rc) = rc {
            if rc < arr {
                arr = rc;
            }
        }
        if arr > r + cfg.tau_acc + 1e-9 {
            self.stats.late_proposals += 1;
            return false;
        }
        // V4 (first part): one Prepare per view
        if es.borrow().prepared.contains_key(&v) {
            return false;
        }
        if b.epoch != t || b.cut.len() != cfg.n || b.tip_dig.len() != cfg.n {
            return false;
        }
        let just = if v > 0 { p.nv.as_ref().and_then(|nv| nv.highest_pc()) } else { None };
        if let Some(j) = &just {
            // a prepare certificate was reported: only its bundle may be proposed
            // (justified re-proposal; its validity follows from the certificate)
            if j.digest != d || j.epoch != t {
                return false;
            }
        } else {
            // V2: well-formedness of a fresh bundle
            let (prev_dig, c_prev) = {
                let e = es.borrow();
                (e.prev, e.c_prev.clone())
            };
            if b.view != v || b.prev != prev_dig {
                return false;
            }
            if v == 0 {
                if b.nv_hash != [0u8; 32] {
                    return false;
                }
            } else if p.nv.as_ref().map_or(true, |nv| b.nv_hash != nv.hash()) {
                return false;
            }
            if t > 0 && (b.e.signers.count() < cfg.q || b.e.tips.len() != b.e.signers.count()) {
                return false;
            }
            let prev = if t > 0 { Some(self.finals[(t - 1) as usize].clone()) } else { None };
            let mut att: HashMap<u16, &Arc<Cert>> = HashMap::new();
            for c in &p.certs {
                att.insert(c.lane, c);
            }
            for i in 0..cfg.n {
                if b.cut[i] < c_prev[i] {
                    return false;
                }
                if b.cut[i] == c_prev[i] {
                    if let Some(pv) = &prev {
                        if b.tip_dig[i] != pv.tip_dig[i] {
                            return false;
                        }
                    }
                    continue;
                }
                let h = b.cut[i] - 1;
                if self.known_cert(i, h, &b.tip_dig[i]) {
                    continue;
                }
                match att.get(&(i as u16)) {
                    Some(c) if c.height == h && c.digest == b.tip_dig[i] => {
                        if !self.learn_cert(c) {
                            return false;
                        }
                    }
                    _ => return false,
                }
            }
            // V3: floor rule. The cut includes every tip reported in E and in N.
            for tips in &b.e.tips {
                if !self.report_within(es, tips, &b.cut) {
                    return false;
                }
            }
            if v > 0 {
                if let Some(nv) = &p.nv {
                    for vc in &nv.vcs {
                        if !tips_within(&vc.tips, &c_prev, &b.cut) {
                            return false;
                        }
                    }
                }
            }
            // V5: difficulty
            if b.lambda != cfg.lambda {
                return false;
            }
        }
        // V4: locking
        let e = es.borrow();
        if e.lock_view >= 0 && e.lock_dig != d {
            match &just {
                Some(j) if (j.view as i32) > e.lock_view => {}
                _ => return false,
            }
        }
        true
    }

    pub(crate) fn on_vote(&mut self, from: usize, m: &Arc<VoteMsg>) {
        if m.epoch < self.cur || (m.k != Kind::Prepare && m.k != Kind::Commit) {
            return;
        }
        let cfg = self.cfg.clone();
        let es = self.epoch(m.epoch);
        let key = VoteKey { k: m.k, view: m.view, d: m.digest };
        let vs = es
            .borrow_mut()
            .votes
            .entry(key)
            .or_insert_with(|| Rc::new(RefCell::new(VoteSet { signers: Bitmap::new(cfg.n), sigs: Vec::new(), from: Vec::new(), done: false })))
            .clone();
        let len = {
            let mut s = vs.borrow_mut();
            if s.signers.has(from) {
                return;
            }
            s.signers.set(from);
            s.sigs.push(m.sig);
            s.from.push(from);
            s.sigs.len()
        };
        if m.k == Kind::Prepare && len == cfg.f + 1 && !es.borrow().props.contains_key(&m.digest) {
            // f+1 nodes prepared a bundle this node lacks: fetch it unless it arrives shortly
            let d = m.digest;
            let (es2, vs2) = (es.clone(), vs.clone());
            self.env.after(
                cfg.delta / 4.0,
                Box::new(move |n: &mut Node| {
                    if !es2.borrow().props.contains_key(&d) {
                        let from = vs2.borrow().from.clone();
                        n.fetch_bundle(&es2, d, &from);
                    }
                }),
            );
        }
        if len >= cfg.q && !vs.borrow().done {
            vs.borrow_mut().done = true;
            self.form_qc(&es, key, &vs);
        }
    }

    /// Aggregates q votes and verifies the aggregate once.
    fn form_qc(&mut self, es: &EpochRef, key: VoteKey, vs: &Rc<RefCell<VoteSet>>) {
        let cost = self.cfg.costs.agg_verify + self.cfg.costs.agg_per_sig * (vs.borrow().sigs.len() as f64);
        let (es, vs) = (es.clone(), vs.clone());
        self.work(cost, move |n: &mut Node| {
            let t = es.borrow().t;
            let qc = {
                let mut s = vs.borrow_mut();
                let msg = vote_bytes(key.k, t, key.view, &key.d);
                let mut agg = n.cr.aggregate(&s.sigs);
                if !n.cr.verify_common(&s.from, &msg, &agg) {
                    let mut sigs = Vec::new();
                    let mut from = Vec::new();
                    let mut bm = Bitmap::new(n.cfg.n);
                    for (i, &j) in s.from.iter().enumerate() {
                        if n.cr.verify(j, &msg, &s.sigs[i]) {
                            sigs.push(s.sigs[i]);
                            from.push(j);
                            bm.set(j);
                        }
                    }
                    s.sigs = sigs;
                    s.from = from;
                    s.signers = bm;
                    if s.sigs.len() < n.cfg.q {
                        s.done = false;
                        return;
                    }
                    agg = n.cr.aggregate(&s.sigs);
                }
                Arc::new(QC { epoch: t, view: key.view, digest: key.d, signers: s.signers.clone(), sig: agg })
            };
            if key.k == Kind::Prepare {
                let fresh = {
                    let mut e = es.borrow_mut();
                    if e.pcs.contains_key(&key.view) {
                        false
                    } else {
                        e.pcs.insert(key.view, qc.clone());
                        if e.high_pc.as_ref().map_or(true, |h| key.view > h.view) {
                            e.high_pc = Some(qc.clone());
                        }
                        true
                    }
                };
                if fresh {
                    n.try_lock(&es, key.view);
                }
            } else {
                n.finalize_digest(&es, &qc);
            }
        });
    }

    /// Locks the prepared bundle and sends Commit if q Prepare messages arrived by the lock
    /// deadline and before the node left the view.
    fn try_lock(&mut self, es: &EpochRef, v: u32) {
        let (qc, r, t) = {
            let e = es.borrow();
            let qc = match e.pcs.get(&v) {
                Some(qc) => qc.clone(),
                None => return,
            };
            if e.has_final || e.view != v || e.lock_view == v as i32 {
                return;
            }
            (qc, e.refs.get(&v).copied(), e.t)
        };
        let r = match r {
            Some(r) => r,
            None => return,
        };
        if self.env.now() > r + self.cfg.tau_lock + 1e-9 {
            return;
        }
        if !es.borrow().props.contains_key(&qc.digest) {
            let mem = qc.signers.members(self.cfg.n);
            self.fetch_bundle(es, qc.digest, &mem);
            return;
        }
        {
            let mut e = es.borrow_mut();
            e.lock_view = v as i32;
            e.lock_dig = qc.digest;
        }
        let vote = Arc::new(VoteMsg { k: Kind::Commit, epoch: t, view: v, digest: qc.digest, sig: self.cr.sign(self.id, &vote_bytes(Kind::Commit, t, v, &qc.digest)) });
        self.bcast(Msg::Vote(vote.clone()));
        self.on_vote(self.id, &vote);
    }

    pub(crate) fn on_commit_cert(&mut self, qc: &Arc<QC>) {
        if qc.epoch < self.cur {
            return;
        }
        let es = self.epoch(qc.epoch);
        self.finalize_digest(&es, qc);
    }

    /// Records that q Commit messages of one view exist for a bundle and forwards them as
    /// one certificate.
    fn finalize_digest(&mut self, es: &EpochRef, qc: &Arc<QC>) {
        let now = self.env.now();
        {
            let mut e = es.borrow_mut();
            if e.has_final {
                return;
            }
            e.has_final = true;
            e.final_dig = qc.digest;
            e.final_view = qc.view;
            e.final_at = now;
        }
        if !self.cfg.no_forward {
            self.bcast(Msg::QC(Arc::new(QCMsg { k: Kind::CommitCert, qc: qc.clone() })));
        }
        self.endorse(es);
        if !es.borrow().props.contains_key(&qc.digest) {
            let mem = qc.signers.members(self.cfg.n);
            self.fetch_bundle(es, qc.digest, &mem);
        }
        self.advance();
    }

    /// Sends this node's Endorse for a final epoch as soon as it holds the commit
    /// certificate, so that all honest nodes endorse within one message delay of the first.
    /// The tip report is relative to the newest cut the node knows: the final bundle's, or
    /// that of an earlier epoch if a faulty leader has kept the bundle from this node.
    fn endorse(&mut self, es: &EpochRef) {
        if es.borrow().my_endorse.is_some() {
            return;
        }
        let cfg = self.cfg.clone();
        let (t, final_dig, p) = {
            let e = es.borrow();
            (e.t, e.final_dig, e.props.get(&e.final_dig).cloned())
        };
        let base: Vec<u32>;
        let mut lag: i64 = 0;
        if let Some(p) = &p {
            for c in &p.certs {
                self.learn_cert(c);
            }
            base = p.b.cut.clone();
        } else if self.finals.is_empty() {
            base = vec![0; cfg.n];
            lag = t as i64 + 1;
        } else {
            let k = self.finals.len();
            base = self.finals[k - 1].cut.clone();
            lag = t as i64 - (k as i64 - 1);
        }
        let mut rep = tip_deltas(&self.tips(), &base);
        if lag > 0 {
            self.stats.lag_endorses += 1;
        }
        if lag > 255 {
            // too far behind to name the cut: report nothing
            rep = vec![0u8; cfg.n];
            lag = 0;
        }
        rep.push(lag as u8);
        let sig = self.cr.sign(self.id, &endorse_bytes(t, &final_dig, &rep));
        let e = Arc::new(EndorseMsg { epoch: t, bundle: final_dig, tips: rep.clone(), sig, certs: Vec::new() });
        let full = Arc::new(EndorseMsg { epoch: t, bundle: final_dig, tips: rep, sig, certs: self.tip_certs(&base) });
        let leader = cfg.leader(t.wrapping_add(1), 0);
        for j in 0..cfg.n {
            if j == self.id {
                continue;
            }
            if j == leader {
                self.send(j, Msg::Endorse(full.clone()));
            } else {
                self.send(j, Msg::Endorse(e.clone()));
            }
        }
        es.borrow_mut().my_endorse = Some(full.clone());
        if !es.borrow().props.contains_key(&final_dig) {
            es.borrow_mut().self_end = true;
            self.on_endorse(self.id, &full);
        }
    }

    /// Completes the finalization of consecutive epochs.
    pub(crate) fn advance(&mut self) {
        loop {
            let es = match self.epochs.get(&self.cur) {
                Some(es) => es.clone(),
                None => return,
            };
            {
                let e = es.borrow();
                if !e.has_final || !e.ready || !e.props.contains_key(&e.final_dig) {
                    return;
                }
            }
            self.complete_final(&es);
        }
    }

    fn complete_final(&mut self, es: &EpochRef) {
        let (p, t) = {
            let e = es.borrow();
            (e.props[&e.final_dig].clone(), e.t)
        };
        let b = p.b.clone();
        for c in &p.certs {
            self.learn_cert(c);
        }
        let (final_dig, final_view) = {
            let mut e = es.borrow_mut();
            e.final_bundle = Some(b.clone());
            (e.final_dig, e.final_view)
        };
        self.finals.push(b.clone());
        self.fprops.push(p.clone());
        // pacing counts from the time this node first knew the final bundle or its certificate
        {
            let e = es.borrow();
            self.last_prop = go_min(e.prop_arr.get(&final_dig).copied().unwrap_or(0.0), e.final_at);
        }
        self.cur = t + 1;
        let id = self.id;
        if let Some(app) = self.app.as_mut() {
            app.finalized(id, t, final_view, &final_dig);
        }
        self.endorse(es); // already sent when the commit certificate arrived
        let next = self.epoch(t + 1);
        {
            let mut x = next.borrow_mut();
            x.prev = final_dig;
            x.c_prev = b.cut.clone();
            x.ready = true;
        }
        self.start_vdf(t, final_dig);
        if !es.borrow().self_end {
            es.borrow_mut().self_end = true;
            let mine = es.borrow().my_endorse.clone();
            if let Some(mine) = mine {
                self.on_endorse(id, &mine);
            }
        }
        let buf = std::mem::take(&mut next.borrow_mut().buffered);
        for bp in buf {
            self.consider_proposal(&next, &bp.p, bp.arr);
        }
        self.try_propose(&next);
        if t >= 2 {
            self.epochs.remove(&(t - 2));
        }
        self.try_order();
    }

    // -----------------------------------------------------------------------
    // View change
    // -----------------------------------------------------------------------

    pub(crate) fn start_view_timer(&mut self, es: &EpochRef, v: u32) {
        let r = es.borrow().refs.get(&v).copied().unwrap_or(0.0);
        let mut d = r + self.cfg.tau_vc - self.env.now();
        if d < 0.0 {
            d = 0.0;
        }
        let es2 = es.clone();
        self.env.after(
            d,
            Box::new(move |n: &mut Node| {
                {
                    let e = es2.borrow();
                    if e.has_final || e.view != v || n.cur > e.t {
                        return;
                    }
                }
                n.send_vc(&es2, v + 1);
            }),
        );
    }

    fn send_vc(&mut self, es: &EpochRef, v: u32) {
        let n = self.cfg.n;
        let mut vc = {
            let mut e = es.borrow_mut();
            if e.sent_vc.contains(&v) {
                return;
            }
            e.sent_vc.insert(v);
            if v > e.view {
                e.view = v;
            }
            ViewChangeMsg {
                epoch: e.t,
                view: v,
                from: self.id as u16,
                lock_view: e.lock_view,
                lock_dig: e.lock_dig,
                pc: e.high_pc.clone(),
                tips: vec![0u8; n],
                sig_common: Sig::default(),
                sig: Sig::default(),
                certs: Vec::new(),
                locked: None,
            }
        };
        self.stats.view_changes += 1;
        {
            let e = es.borrow();
            if e.ready {
                vc.tips = tip_deltas(&self.tips(), &e.c_prev);
            }
        }
        if let Some(b) = self.beh.clone() {
            if !b.view_change(self, es, &mut vc) {
                return;
            }
        }
        self.emit_view_change(es, vc);
    }

    /// Signs and sends a ViewChange message; the copy for the leader of the view carries
    /// the tip certificates and the reported bundle.
    pub fn emit_view_change(&mut self, es: &EpochRef, mut vc: ViewChangeMsg) {
        let cfg = self.cfg.clone();
        let v = vc.view;
        let (t, base, locked) = {
            let e = es.borrow();
            let base = if e.c_prev.is_empty() { vec![0u32; cfg.n] } else { e.c_prev.clone() };
            let locked = vc.pc.as_ref().and_then(|pc| e.props.get(&pc.digest).cloned());
            (e.t, base, locked)
        };
        vc.sig_common = self.cr.sign(self.id, &vc_common_bytes(t, v));
        vc.sig = self.cr.sign(self.id, &vc_bytes(&vc));
        let mut full = vc.clone();
        full.certs = self.tip_certs(&base);
        full.locked = locked;
        let vc = Arc::new(vc);
        let full = Arc::new(full);
        let leader = cfg.leader(t, v);
        for j in 0..cfg.n {
            if j == self.id {
                continue;
            }
            if j == leader {
                self.send(j, Msg::ViewChange(full.clone()));
            } else {
                self.send(j, Msg::ViewChange(vc.clone()));
            }
        }
        self.on_view_change(self.id, &full);
    }

    pub(crate) fn on_view_change(&mut self, from: usize, m: &Arc<ViewChangeMsg>) {
        let cfg = self.cfg.clone();
        if m.epoch < self.cur || m.view == 0 || m.from as usize != from || m.tips.len() != cfg.n {
            return;
        }
        let es = self.epoch(m.epoch);
        let v = m.view;
        {
            let mut e = es.borrow_mut();
            let bm = e.vc_from.entry(v).or_insert_with(|| Bitmap::new(cfg.n));
            if bm.has(from) {
                return;
            }
            bm.set(from);
            e.vcs.entry(v).or_default().push(m.clone());
        }
        if let Some(l) = &m.locked {
            self.note_prop(&es, l);
        }
        let (held, t) = {
            let e = es.borrow();
            (e.vcs.get(&v).map_or(0, |x| x.len()), e.t)
        };
        if held >= cfg.f + 1 {
            let now = self.env.now();
            self.view_evidence(&es, v, now, None);
        }
        if cfg.leader(t, v) == self.id {
            self.try_propose_vc(&es, v);
        }
    }

    pub(crate) fn on_vc_cert(&mut self, m: &Arc<QCMsg>) {
        if m.qc.epoch < self.cur || m.qc.view == 0 {
            return;
        }
        let es = self.epoch(m.qc.epoch);
        let now = self.env.now();
        self.view_evidence(&es, m.qc.view, now, Some(m));
    }

    /// Called the first time the node holds f+1 ViewChange messages for a view (directly,
    /// in a forwarded certificate or in a proposal). This is its reference time for the
    /// view: it forwards the evidence, sends its own ViewChange unless the epoch is final,
    /// and thereby enters the view.
    fn view_evidence(&mut self, es: &EpochRef, v: u32, at: f64, got: Option<&Arc<QCMsg>>) {
        let cfg = self.cfg.clone();
        let (t, forward) = {
            let mut e = es.borrow_mut();
            if e.refs.contains_key(&v) {
                return;
            }
            e.refs.insert(v, at);
            (e.t, e.vc_fwd.insert(v))
        };
        if forward {
            if let Some(g) = got {
                self.bcast(Msg::QC(g.clone()));
            } else {
                let vcs = es.borrow().vcs.get(&v).cloned().unwrap_or_default();
                if vcs.len() >= cfg.f + 1 {
                    let mut bm = Bitmap::new(cfg.n);
                    let mut sigs = Vec::with_capacity(cfg.f + 1);
                    for vc in &vcs[..cfg.f + 1] {
                        bm.set(vc.from as usize);
                        sigs.push(vc.sig_common);
                    }
                    let qc = QC { epoch: t, view: v, digest: [0u8; 32], signers: bm, sig: self.cr.aggregate(&sigs) };
                    self.bcast(Msg::QC(Arc::new(QCMsg { k: Kind::VCCert, qc: Arc::new(qc) })));
                }
            }
        }
        if !es.borrow().has_final {
            self.send_vc(es, v);
        }
        {
            let mut e = es.borrow_mut();
            if v > e.view {
                e.view = v;
            }
        }
        self.start_view_timer(es, v);
        if cfg.leader(t, v) == self.id {
            let mut w = at + 2.0 * cfg.delta - self.env.now();
            if w < 0.0 {
                w = 0.0;
            }
            let es2 = es.clone();
            self.env.after(w, Box::new(move |n: &mut Node| n.try_propose_vc(&es2, v)));
        }
    }

    /// The proposal step of the leader of a view v >= 1. It waits for q ViewChange messages
    /// and until 2*delta after its reference time, so that it holds every honest
    /// ViewChange.
    pub(crate) fn try_propose_vc(&mut self, es: &EpochRef, v: u32) {
        let cfg = self.cfg.clone();
        let (r, t, c_prev) = {
            let e = es.borrow();
            if cfg.leader(e.t, v) != self.id || e.proposed.contains(&v) || e.has_final || !e.ready || e.view != v {
                return;
            }
            let r = match e.refs.get(&v) {
                Some(r) if e.vcs.get(&v).map_or(0, |x| x.len()) >= cfg.q => *r,
                _ => return,
            };
            (r, e.t, e.c_prev.clone())
        };
        // (a faulty leader need not wait: it may propose as soon as it holds q messages)
        if self.beh.is_none() && self.env.now() < r + 2.0 * cfg.delta - 1e-9 {
            return;
        }
        es.borrow_mut().proposed.insert(v);
        // learn the certificates attached to the ViewChange messages
        let held: Vec<Arc<ViewChangeMsg>> = es.borrow().vcs.get(&v).cloned().unwrap_or_default();
        for vc in &held {
            for c in &vc.certs {
                self.learn_cert(c);
            }
        }
        let tips = self.tips();
        let mut vcs: Vec<Arc<ViewChangeMsg>> = Vec::new();
        let mut has_pc = false;
        // A ViewChange that reports a prepare certificate without its bundle is used only
        // if q messages cannot be had without it: every honest node attaches the bundle,
        // so an honest leader never waits for a fetch because of a faulty reporter.
        let mut pass = 0;
        while pass < 2 && vcs.len() < cfg.q {
            vcs.clear();
            has_pc = false;
            for vc in &held {
                if vc.pc.is_none() && !tips_within(&vc.tips, &c_prev, &tips) {
                    continue; // tips that this node cannot certify
                }
                if pass == 0 {
                    if let Some(pc) = &vc.pc {
                        if !es.borrow().props.contains_key(&pc.digest) {
                            continue;
                        }
                    }
                }
                let mut core = (**vc).clone();
                core.certs = Vec::new();
                core.locked = None;
                vcs.push(Arc::new(core));
                has_pc = has_pc || vc.pc.is_some();
            }
            pass += 1;
        }
        if vcs.len() < cfg.q {
            es.borrow_mut().proposed.remove(&v);
            self.wait_tips = Some(es.clone());
            return;
        }
        vcs.sort_by_key(|x| x.from);
        let nv = Arc::new(NewView::new(t, v, vcs));
        if has_pc {
            let pc = nv.highest_pc().expect("a reported prepare certificate");
            let p0 = es.borrow().props.get(&pc.digest).cloned();
            let p0 = match p0 {
                Some(p0) => p0,
                None => {
                    es.borrow_mut().proposed.remove(&v);
                    let mem = pc.signers.members(cfg.n);
                    self.fetch_bundle(es, pc.digest, &mem);
                    let es2 = es.clone();
                    self.env.after(cfg.delta / 4.0, Box::new(move |n: &mut Node| n.try_propose_vc(&es2, v)));
                    return;
                }
            };
            let sig = self.cr.sign(self.id, &propose_bytes(t, v, &p0.b.digest()));
            let p = Arc::new(ProposeMsg { epoch: t, view: v, b: p0.b.clone(), nv: Some(nv), certs: p0.certs.clone(), sig });
            self.propose(es, p);
            return;
        }
        let mut usable = Vec::new();
        if t > 0 {
            match self.usable_endorses(es) {
                Some(u) => usable = u,
                None => {
                    es.borrow_mut().proposed.remove(&v);
                    self.wait_tips = Some(es.clone());
                    return;
                }
            }
        }
        let p = self.build_proposal(es, v, Some(nv), usable);
        self.propose(es, p);
    }

    /// Called when the node learns a higher certificate.
    pub(crate) fn tips_advanced(&mut self) {
        if let Some(es) = self.wait_tips.take() {
            let view = es.borrow().view;
            if view == 0 {
                self.try_propose(&es);
            } else {
                self.try_propose_vc(&es, view);
            }
        }
    }

    // -----------------------------------------------------------------------
    // Fetching bundles
    // -----------------------------------------------------------------------

    /// Asks the given nodes in turn for a bundle until it arrives. Callers pass the signers
    /// of a certificate on the bundle, of which at least q-f are honest and hold it.
    fn fetch_bundle(&mut self, es: &EpochRef, d: Digest, from: &[usize]) {
        {
            let mut e = es.borrow_mut();
            if e.props.contains_key(&d) || e.fetching.contains(&d) || from.is_empty() {
                return;
            }
            e.fetching.insert(d);
        }
        let cand = from.to_vec();
        let k = self.env.rand().intn(cand.len());
        if cand.len() == 1 && cand[0] == self.id {
            es.borrow_mut().fetching.remove(&d);
            return;
        }
        self.fetch_try(FetchState { es: es.clone(), d, cand, k });
    }

    fn fetch_try(&mut self, mut st: FetchState) {
        let t = {
            let mut e = st.es.borrow_mut();
            if e.props.contains_key(&st.d) || self.cur > e.t.wrapping_add(1) {
                e.fetching.remove(&st.d);
                return;
            }
            e.t
        };
        // ask f+1 signers at once, so that an honest one answers within two delays
        let mut a = 0;
        while a < self.cfg.f + 1 && a < st.cand.len() {
            let to = st.cand[st.k % st.cand.len()];
            st.k += 1;
            if to != self.id {
                self.stats.fetches += 1;
                self.send(to, Msg::BundleReq(Arc::new(BundleReq { epoch: t, digest: st.d })));
            }
            a += 1;
        }
        let d = 2.0 * self.cfg.delta;
        self.env.after(d, Box::new(move |n: &mut Node| n.fetch_try(st)));
    }

    pub(crate) fn on_bundle_req(&mut self, from: usize, m: &Arc<BundleReq>) {
        if (m.epoch as usize) < self.fprops.len() {
            let p = self.fprops[m.epoch as usize].clone();
            if p.b.digest() == m.digest {
                self.send(from, Msg::BundleResp(p));
            }
            return;
        }
        let p = match self.epochs.get(&m.epoch) {
            Some(es) => es.borrow().props.get(&m.digest).cloned(),
            None => None,
        };
        if let Some(p) = p {
            self.send(from, Msg::BundleResp(p));
        }
    }

    pub(crate) fn on_bundle_resp(&mut self, _from: usize, p: &Arc<ProposeMsg>) {
        if p.epoch < self.cur {
            return;
        }
        let es = self.epoch(p.epoch);
        let d = p.b.digest();
        let now = self.env.now();
        self.note_prop(&es, p);
        let open = {
            let e = es.borrow();
            e.ready && !e.has_final
        };
        if open {
            self.consider_proposal(&es, p, now);
        }
        let views: Vec<u32> = es.borrow().pcs.iter().filter(|(_, qc)| qc.digest == d).map(|(v, _)| *v).collect();
        for v in views {
            self.try_lock(&es, v);
        }
        self.advance();
    }

    /// Describes the node's agreement state (tests).
    pub fn debug(&self) -> String {
        let es = match self.epochs.get(&self.cur) {
            Some(es) => es.borrow(),
            None => return format!("node {}: cur={} (no state)", self.id, self.cur),
        };
        let refs: String = es.refs.iter().map(|(v, r)| format!(" v{}@{:.3}", v, r)).collect();
        let vcs: String = es.vcs.iter().map(|(v, l)| format!(" v{}:{}", v, l.len())).collect();
        format!(
            "node {}: cur={} view={} ready={} hasFinal={} lock={} props={} prepared={} refs[{}] vcs[{}] endorses={} proposed={:?} nextOut={}",
            self.id,
            self.cur,
            es.view,
            es.ready,
            es.has_final,
            es.lock_view,
            es.props.len(),
            es.prepared.len(),
            refs,
            vcs,
            es.endorses.len(),
            es.proposed,
            self.next_out
        )
    }
}
