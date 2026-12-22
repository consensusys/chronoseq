//! Faulty behaviors for tests and experiments.

use crate::Sim;
use chronoseq_core::{seed, vdf_input, Behavior, EpochRef, Node};
use chronoseq_gorand::sort_slice;
use chronoseq_types::signbytes::vote_bytes;
use chronoseq_types::*;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::Arc;

/// The emulated VDF: a fixed function of the input that honest nodes learn TVDF after they
/// start evaluating.
pub fn vdf_out(mut input: Digest) -> Digest {
    input[0] ^= 0x5a;
    input
}

fn is_reproposal(p: &ProposeMsg) -> bool {
    p.nv.as_ref().map_or(false, |nv| nv.highest_pc().is_some())
}

// ---------------------------------------------------------------------------
// Silent, withholding nodes: they disseminate their lanes but neither acknowledge, vote
// nor endorse, and never propose (sim/: byz_withhold with byz_silent).
// ---------------------------------------------------------------------------

pub struct Withhold;

impl Behavior for Withhold {
    fn filter(&self, _n: &mut Node, _to: usize, m: &Msg) -> bool {
        matches!(m.kind(), Kind::Vertex | Kind::Cert | Kind::VertexResp | Kind::BundleResp)
    }
    fn propose(&self, _n: &mut Node, _es: &EpochRef, _p: &Arc<ProposeMsg>) -> bool {
        true
    }
    fn view_change(&self, _n: &mut Node, _es: &EpochRef, _vc: &mut ViewChangeMsg) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------
// Hiding leaders: a faulty leader shows its bundle only to the faulty nodes and to q-f
// honest nodes, enough for it to be finalized. The other honest nodes learn of it from the
// commit certificate, endorse at once with a tip report relative to an older cut, and
// fetch the bundle; faulty nodes do not answer their requests. The next epoch must not
// suffer from this.
// ---------------------------------------------------------------------------

pub struct Hide {
    s: Sim,
    /// Proposals shown to a part of the honest nodes only.
    pub hidden: Cell<usize>,
}

impl Hide {
    pub fn new(s: &Sim) -> Rc<Hide> {
        Rc::new(Hide { s: s.clone(), hidden: Cell::new(0) })
    }
}

impl Behavior for Hide {
    fn filter(&self, _n: &mut Node, _to: usize, m: &Msg) -> bool {
        m.kind() != Kind::BundleResp
    }
    fn view_change(&self, _n: &mut Node, _es: &EpochRef, _vc: &mut ViewChangeMsg) -> bool {
        true
    }
    fn propose(&self, n: &mut Node, _es: &EpochRef, p: &Arc<ProposeMsg>) -> bool {
        if is_reproposal(p) {
            return false;
        }
        self.hidden.set(self.hidden.get() + 1);
        let (is_byz, show) = {
            let c = self.s.core();
            (c.is_byz.clone(), c.cfg.q - c.p.byz.as_ref().map_or(0, |b| b.len()))
        };
        let mut honest = Vec::new();
        for (j, &byz) in is_byz.iter().enumerate() {
            if byz {
                n.send_raw(j, Msg::Propose(p.clone()));
            } else {
                honest.push(j);
            }
        }
        n.env().rand().shuffle(&mut honest);
        for &j in &honest[..show] {
            n.send_raw(j, Msg::Propose(p.clone()));
        }
        true
    }
}

// ---------------------------------------------------------------------------
// Equivocating leaders: a faulty leader proposes two different valid bundles to two random
// groups of honest nodes, and every faulty node votes for both.
// ---------------------------------------------------------------------------

pub struct Equivocate {
    s: Sim,
    /// Epochs in which a faulty leader equivocated.
    pub seen: Cell<usize>,
}

impl Equivocate {
    pub fn new(s: &Sim) -> Rc<Equivocate> {
        Rc::new(Equivocate { s: s.clone(), seen: Cell::new(0) })
    }
}

impl Behavior for Equivocate {
    fn filter(&self, _n: &mut Node, _to: usize, _m: &Msg) -> bool {
        true
    }
    fn view_change(&self, _n: &mut Node, _es: &EpochRef, _vc: &mut ViewChangeMsg) -> bool {
        true
    }
    fn propose(&self, n: &mut Node, _es: &EpochRef, p: &Arc<ProposeMsg>) -> bool {
        if is_reproposal(p) {
            return false; // a re-proposal: nothing to equivocate about
        }
        self.seen.set(self.seen.get() + 1);
        let mut p2 = (**p).clone();
        p2.b = Arc::new(p.b.variant(1));
        n.sign_proposal(&mut p2);
        let props = [p.clone(), Arc::new(p2)];
        let is_byz = self.s.core().is_byz.clone();
        // random split of the honest nodes
        let mut group: [Vec<usize>; 2] = [Vec::new(), Vec::new()];
        let cutoff = n.env().rand().float64();
        for (j, &byz) in is_byz.iter().enumerate() {
            if byz {
                continue;
            }
            let g = if n.env().rand().float64() < cutoff { 1 } else { 0 };
            group[g].push(j);
        }
        let cr = n.suite().clone();
        for g in 0..2 {
            let d = props[g].b.digest();
            for &j in &group[g] {
                n.send_raw(j, Msg::Propose(props[g].clone()));
            }
            // every faulty node prepares and commits both bundles towards "their" group
            for (b, &byz) in is_byz.iter().enumerate() {
                if !byz {
                    continue;
                }
                for k in [Kind::Prepare, Kind::Commit] {
                    let v = Arc::new(VoteMsg { k, epoch: p.epoch, view: p.view, digest: d, sig: cr.sign(b, &vote_bytes(k, p.epoch, p.view, &d)) });
                    for &j in &group[g] {
                        self.s.send(b, j, Msg::Vote(v.clone()));
                    }
                }
            }
        }
        true
    }
}

// ---------------------------------------------------------------------------
// Veto-seeking coalition (Theorem 3(b)). The faulty nodes want the seed of each epoch to
// satisfy a predicate that a random seed satisfies with probability 1/2. A faulty leader
// shows its bundle to exactly q-f honest nodes, the faulty nodes keep their Prepare
// messages to themselves, so the coalition holds a prepare certificate while no honest
// node locks. When the view times out the coalition knows the seed (it evaluates the VDF
// A times faster than honest nodes) and reports the certificate only if the seed is good;
// otherwise the next leader proposes a fresh bundle.
// ---------------------------------------------------------------------------

pub struct Coalition {
    s: Sim,
    me: Weak<Coalition>,
    /// Speedup of the coalition's VDF evaluation.
    a: f64,
    /// Candidate bundles a faulty leader evaluates in parallel when the VDF is fast enough.
    grind: usize,
    /// Epochs in which grinding succeeded.
    pub ground: Cell<usize>,
    state: RefCell<HashMap<u32, Rc<CoalEpoch>>>,
    /// Candidate bundles the coalition created, per epoch.
    pub tried: RefCell<HashMap<u32, usize>>,
}

struct CoalEpoch {
    /// The withheld bundle of the current attempt.
    p: Arc<ProposeMsg>,
    view: u32,
    /// When the coalition knows its seed.
    know_at: f64,
    good: bool,
    /// Honest nodes that received it.
    shown: RefCell<Vec<usize>>,
}

/// The coalition's objective: a predicate on the seed of a bundle that holds with
/// probability 1/2.
pub fn good(t: u32, d: &Digest) -> bool {
    let s = seed(t, &vdf_out(vdf_input(t, d)));
    s[0] & 1 == 0
}

impl Coalition {
    pub fn new(s: &Sim, speedup: f64, grind: usize) -> Rc<Coalition> {
        Rc::new_cyclic(|me| Coalition {
            s: s.clone(),
            me: me.clone(),
            a: speedup,
            grind,
            ground: Cell::new(0),
            state: RefCell::new(HashMap::new()),
            tried: RefCell::new(HashMap::new()),
        })
    }

    fn me(&self) -> Rc<Coalition> {
        self.me.upgrade().expect("the coalition is alive while its nodes run")
    }

    /// A variant of the proposal with a good seed, if the coalition can evaluate the VDF
    /// before the honest nodes' acceptance windows close.
    fn grind(&self, n: &mut Node, p: &Arc<ProposeMsg>) -> Option<Arc<ProposeMsg>> {
        if self.grind < 2 {
            return None;
        }
        let (now, tvdf, delta, tau_acc, is_byz) = {
            let c = self.s.core();
            (c.now, c.p.tvdf, c.p.delta, c.cfg.tau_acc, c.is_byz.clone())
        };
        let mut first = 1e18;
        for (j, &byz) in is_byz.iter().enumerate() {
            if byz {
                continue;
            }
            // not set yet: it will not be earlier than now
            let r = self.s.node(j).borrow().ref_time(p.epoch, p.view).unwrap_or(now);
            if r + tau_acc < first {
                first = r + tau_acc;
            }
        }
        if now + tvdf / self.a + delta > first {
            return None; // too slow: an honest node would reject the late proposal
        }
        for k in 1..=self.grind {
            let b = p.b.variant(k as u64);
            if good(p.epoch, &b.digest()) {
                let mut g = (**p).clone();
                g.b = Arc::new(b);
                n.sign_proposal(&mut g);
                return Some(Arc::new(g));
            }
        }
        None
    }

    /// Delivers the bundle to all but the honest nodes with the earliest acceptance
    /// deadlines, and to each just before its deadline. Fewer than q honest nodes then
    /// prepare it, and the others, which fetch it once they see f+1 Prepare messages,
    /// obtain it too late to prepare. The coalition reads the honest reference times
    /// directly, which only makes it stronger.
    fn show_late(&self, n: &mut Node, ce: &Rc<CoalEpoch>, tries: usize) {
        let (now, tau_acc, q, sigma, is_byz, one_way, region) = {
            let c = self.s.core();
            (c.now, c.cfg.tau_acc, c.cfg.q, c.p.jitter_sigma, c.is_byz.clone(), c.one_way, c.region.clone())
        };
        // (node, acceptance deadline)
        let mut hs: Vec<(usize, f64)> = Vec::new();
        for (j, &byz) in is_byz.iter().enumerate() {
            if byz {
                continue;
            }
            let r = self.s.node(j).borrow().ref_time(ce.p.epoch, ce.view);
            match r {
                Some(r) => hs.push((j, r + tau_acc)),
                None => {
                    if tries < 400 {
                        let (me, ce2) = (self.me(), ce.clone());
                        self.s.at_node(now + 0.005, n.id, move |n: &mut Node| me.show_late(n, &ce2, tries + 1));
                    }
                    return;
                }
            }
        }
        sort_slice(&mut hs, |a, b| a.1 > b.1);
        let mut m = q - 1;
        if m > hs.len() - 1 {
            m = hs.len() - 1;
        }
        for h in &hs[..m] {
            let base = one_way[region[n.id]][region[h.0]];
            let at = h.1 - base * (1.0 + 3.0 * sigma) - 0.008;
            let j = h.0;
            ce.shown.borrow_mut().push(j);
            let p = ce.p.clone();
            self.s.at_node(at, n.id, move |n: &mut Node| n.send_raw(j, Msg::Propose(p)));
        }
    }

    /// Builds the coalition's private prepare certificate from the honest Prepare messages
    /// one of its nodes received and the faulty nodes' own.
    fn pc(&self, n: &Node, es: &EpochRef, ce: &CoalEpoch) -> Option<Arc<QC>> {
        let (nn, q, is_byz, byz) = {
            let c = self.s.core();
            (c.p.n, c.cfg.q, c.is_byz.clone(), c.p.byz.clone().unwrap_or_default())
        };
        let d = ce.p.b.digest();
        let (from, sigs) = es.borrow().votes(Kind::Prepare, ce.view, &d);
        let mut bm = Bitmap::new(nn);
        let mut usable = Vec::new();
        for (i, &j) in from.iter().enumerate() {
            if !is_byz[j] {
                bm.set(j);
                usable.push(sigs[i]);
            }
        }
        let msg = vote_bytes(Kind::Prepare, ce.p.epoch, ce.view, &d);
        for &b in &byz {
            bm.set(b);
            usable.push(n.suite().sign(b, &msg));
        }
        if usable.len() < q {
            return None;
        }
        Some(Arc::new(QC { epoch: ce.p.epoch, view: ce.view, digest: d, signers: bm, sig: n.suite().aggregate(&usable) }))
    }

    /// Decides once the seed is known (the informed veto).
    fn emit(&self, n: &mut Node, es: &EpochRef, mut vc: ViewChangeMsg, ce: &CoalEpoch) {
        if es.borrow().has_final() {
            return;
        }
        vc.pc = None;
        vc.lock_view = -1;
        vc.lock_dig = [0u8; 32];
        if ce.good {
            if let Some(pc) = self.pc(n, es, ce) {
                es.borrow_mut().props.insert(pc.digest, ce.p.clone());
                vc.pc = Some(pc);
            }
        }
        n.emit_view_change(es, vc);
    }
}

impl Behavior for Coalition {
    fn filter(&self, _n: &mut Node, to: usize, m: &Msg) -> bool {
        // faulty nodes never help honest nodes to lock or finalize
        match m.kind() {
            Kind::Prepare | Kind::Commit | Kind::CommitCert => self.s.is_byz(to),
            _ => true,
        }
    }

    fn propose(&self, n: &mut Node, es: &EpochRef, p: &Arc<ProposeMsg>) -> bool {
        if is_reproposal(p) {
            return false; // re-proposal of the bundle the coalition chose to keep: let it pass
        }
        let (now, tvdf, byz) = {
            let c = self.s.core();
            (c.now, c.p.tvdf, c.p.byz.clone().unwrap_or_default())
        };
        if let Some(g) = self.grind(n, p) {
            // the VDF is faster than the acceptance window: evaluate many candidate bundles
            // in parallel and propose one with a good seed to everybody
            *self.tried.borrow_mut().entry(p.epoch).or_insert(0) += self.grind;
            self.ground.set(self.ground.get() + 1);
            let es2 = es.clone();
            self.s.at_node(now + tvdf / self.a, n.id, move |n: &mut Node| n.send_proposal(&es2, g));
            return true;
        }
        let d = p.b.digest();
        // the coalition starts evaluating the VDF as soon as the bundle exists
        let ce = Rc::new(CoalEpoch { p: p.clone(), view: p.view, know_at: now + tvdf / self.a, good: good(p.epoch, &d), shown: RefCell::new(Vec::new()) });
        self.state.borrow_mut().insert(p.epoch, ce.clone());
        *self.tried.borrow_mut().entry(p.epoch).or_insert(0) += 1;
        for &b in &byz {
            if b != n.id {
                n.send_raw(b, Msg::Propose(p.clone()));
            }
        }
        let id = n.id;
        n.on_msg(id, &Msg::Propose(p.clone()));
        self.show_late(n, &ce, 0);
        true
    }

    fn view_change(&self, n: &mut Node, es: &EpochRef, vc: &mut ViewChangeMsg) -> bool {
        let ce = match self.state.borrow().get(&vc.epoch) {
            Some(ce) if ce.view.wrapping_add(1) == vc.view => ce.clone(),
            _ => return true, // no withheld bundle in the previous view: behave honestly
        };
        let now = self.s.now();
        if now >= ce.know_at {
            self.emit(n, es, vc.clone(), &ce);
        } else {
            let (me, es2, vc2) = (self.me(), es.clone(), vc.clone());
            let ce2 = ce.clone();
            self.s.at_node(ce.know_at, n.id, move |n: &mut Node| me.emit(n, &es2, vc2, &ce2));
        }
        false
    }
}
