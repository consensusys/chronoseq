//! One ChronoSeq sequencer node as a state machine without I/O. A driver (the
//! deterministic emulation, or the TCP transport) delivers messages and timers and carries
//! out the node's sends, so the same protocol code runs in both.
//!
//! The node hands the driver continuations (`Cont`) for timers, for work that costs CPU
//! time and for the VDF; the driver calls them later with the node.

use chronoseq_crypto::Suite;
use chronoseq_gorand::GoRand;
use chronoseq_types::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

mod agree;
mod lanes;
mod order;
mod verify;

pub use agree::{EpochRef, EpochState};
#[doc(hidden)]
pub use order::bench as order_bench;
pub use order::{seed, ticket, vdf_input};
pub use verify::{pre_verify, same_pc};

/// CPU times in seconds. The emulation charges them to a node's cores; the deployment
/// ignores them because it spends the real time.
#[derive(Clone, Debug, Default)]
pub struct Costs {
    /// One BLS signature.
    pub sign: f64,
    /// One BLS verification.
    pub verify: f64,
    /// Verification of a quorum certificate.
    pub agg_verify: f64,
    /// Aggregation, per signature.
    pub agg_per_sig: f64,
    /// Verification of the q endorsements in a proposal (distinct messages).
    pub e_verify: f64,
    /// Sender recovery of one client signature.
    pub recover: f64,
    /// Hashing, per payload byte.
    pub hash_byte: f64,
    /// De-duplication, tickets, sort and Merkle root, per transaction.
    pub order_per_tx: f64,
    /// Bookkeeping for a message that needs no cryptography.
    pub small: f64,
}

/// The protocol parameters shared by all nodes.
#[derive(Clone, Debug, Default)]
pub struct Config {
    pub n: usize,
    pub f: usize,
    pub q: usize,

    /// Bound on message delay after GST.
    pub delta: f64,
    /// Acceptance window (>= 4*delta).
    pub tau_acc: f64,
    /// Lock deadline (tau_acc + delta).
    pub tau_lock: f64,
    /// View-change timeout (> tau_acc + 2*delta).
    pub tau_vc: f64,
    /// Minimum time between two proposals.
    pub cut_min: f64,

    /// Micro-block payload cap.
    pub mb_bytes: usize,
    /// Micro-block seal timeout.
    pub mb_timeout: f64,
    /// Carry-over bound in epochs.
    pub k: usize,
    /// Batch size limit in bytes.
    pub batch_max: usize,

    /// Leader rotation: L(t,v) = perm[(t+v) mod n].
    pub perm: Vec<usize>,
    /// Downlink bandwidth of each node in bytes/s (none: no rate limit).
    pub down: Option<Vec<f64>>,
    /// Burst allowance of the lane rate limit, in seconds.
    pub rate_burst: f64,
    /// VDF difficulty (constant).
    pub lambda: u64,
    /// false: the seed is a hash of the bundle (DAG+BFT baseline, plain-hash ablation).
    pub use_vdf: bool,
    /// Diagnosis only: do not forward commit certificates.
    pub no_forward: bool,
    /// Reproduce two behaviours of the Go implementation that this port corrected (see
    /// PORT_CHECK.md): a leader could send its view-0 proposal twice, and a request for a
    /// missing vertex could be addressed to the node itself. Set only to reproduce runs of
    /// that implementation.
    pub as_reference: bool,

    pub costs: Costs,
}

impl Config {
    pub fn leader(&self, t: u32, v: u32) -> usize {
        self.perm[(t as usize + v as usize) % self.n]
    }
}

/// A step of the node that the driver runs later.
pub type Cont = Box<dyn FnOnce(&mut Node)>;
/// The step that receives the output of the VDF.
pub type VdfCont = Box<dyn FnOnce(&mut Node, Digest)>;

/// What a node needs from its driver.
pub trait Env {
    fn now(&self) -> f64;
    fn send(&mut self, to: usize, m: Msg);
    /// To every other node.
    fn broadcast(&mut self, m: Msg);
    fn after(&mut self, d: f64, f: Cont);
    /// Runs `f` after the node has spent `cost` seconds of CPU. A driver that does not
    /// defer the step returns it, and the node runs it at once.
    fn work(&mut self, cost: f64, f: Cont) -> Option<Cont>;
    /// Evaluates the VDF on `input` and calls `done` with its output.
    fn start_vdf(&mut self, input: Digest, done: VdfCont);
    fn rand(&mut self) -> &mut GoRand;
}

/// Receives what a node decides.
pub trait App {
    fn proposed(&mut self, node: usize, epoch: u32, view: u32);
    fn finalized(&mut self, node: usize, epoch: u32, view: u32, d: &Digest);
    fn sequenced(&mut self, node: usize, epoch: u32, txs: &[Tx], order: &Digest, carried: usize, dropped: usize);
}

/// Lets tests and experiments make a node faulty. Honest nodes have none.
pub trait Behavior {
    /// Consulted for every message a faulty node sends; false drops it.
    fn filter(&self, n: &mut Node, to: usize, m: &Msg) -> bool;
    /// Given the proposal an honest leader would broadcast; returns true if it sent
    /// something else (or nothing) instead.
    fn propose(&self, n: &mut Node, es: &EpochRef, p: &Arc<ProposeMsg>) -> bool;
    /// May edit a faulty node's ViewChange before it is signed and sent; false suppresses it.
    fn view_change(&self, n: &mut Node, es: &EpochRef, vc: &mut ViewChangeMsg) -> bool;
}

#[derive(Clone, Debug, Default)]
pub struct NodeStats {
    pub view_changes: usize,
    pub fetches: usize,
    pub carried: usize,
    pub dropped: usize,
    pub duplicates: usize,
    pub vdf_started: usize,
    pub vdf_wasted: usize,
    pub late_proposals: usize,
    /// Endorses sent before the node held the final bundle.
    pub lag_endorses: usize,
    /// View-0 proposals sent in an epoch in which the node had already sent one.
    pub repeat_proposals: usize,
}

pub struct Node {
    pub id: usize,
    pub cfg: Rc<Config>,
    env: Box<dyn Env>,
    cr: Arc<dyn Suite>,
    app: Option<Box<dyn App>>,
    pub beh: Option<Rc<dyn Behavior>>,

    lanes: Vec<lanes::LaneState>,
    own: lanes::OwnLane,

    epochs: HashMap<u32, EpochRef>,
    /// First epoch that is not final at this node.
    cur: u32,
    /// Finalized bundles by epoch.
    finals: Vec<Arc<Bundle>>,
    fprops: Vec<Arc<ProposeMsg>>,

    /// Arrival of the previous epoch's final proposal (pacing).
    last_prop: f64,
    /// When the driver received the message being handled.
    recv_at: f64,
    has_recv: bool,
    /// A proposal step waiting for certificates.
    wait_tips: Option<EpochRef>,

    // ordering
    last_fetch: f64,
    /// The next epoch waits for a vertex of its delta.
    missing: bool,
    miss_lane: usize,
    miss_h: u32,
    miss_since: f64,
    retry: bool,
    next_out: u32,
    ordering: bool,
    vdf: HashMap<Digest, Rc<RefCell<order::VdfState>>>,
    /// Next nonce of each sender.
    nonce: HashMap<u64, u64>,
    carry: Vec<order::Carried>,
    /// Cut of epoch next_out-1.
    prev_cut: Vec<u32>,
    batch_dig: Digest,

    pub stats: NodeStats,
}

impl Node {
    pub fn new(id: usize, cfg: Rc<Config>, env: Box<dyn Env>, cr: Arc<dyn Suite>, app: Option<Box<dyn App>>) -> Node {
        let n = cfg.n;
        Node {
            id,
            env,
            cr,
            app,
            beh: None,
            lanes: (0..n).map(|_| lanes::LaneState::default()).collect(),
            own: lanes::OwnLane::default(),
            epochs: HashMap::new(),
            cur: 0,
            finals: Vec::new(),
            fprops: Vec::new(),
            last_prop: -1e9,
            recv_at: 0.0,
            has_recv: false,
            wait_tips: None,
            last_fetch: -1e9,
            missing: false,
            miss_lane: 0,
            miss_h: 0,
            miss_since: 0.0,
            retry: false,
            next_out: 0,
            ordering: false,
            vdf: HashMap::new(),
            nonce: HashMap::new(),
            carry: Vec::new(),
            prev_cut: vec![0; n],
            batch_dig: [0u8; 32],
            stats: NodeStats::default(),
            cfg,
        }
    }

    /// Begins epoch 0, whose endorsement certificate is a genesis constant.
    pub fn start(&mut self) {
        let es = self.epoch(0);
        let now = self.env.now();
        es.borrow_mut().set_ref(0, now);
        self.start_view_timer(&es, 0);
        self.try_propose(&es);
    }

    pub fn now(&self) -> f64 {
        self.env.now()
    }

    /// Runs `f` after `cost` seconds of CPU (at once if the driver does not defer it).
    pub(crate) fn work(&mut self, cost: f64, f: impl FnOnce(&mut Node) + 'static) {
        if let Some(c) = self.env.work(cost, Box::new(f)) {
            c(self)
        }
    }

    // send and bcast route every outgoing message through the node's behavior.
    pub(crate) fn send(&mut self, to: usize, m: Msg) {
        if to == self.id {
            return;
        }
        if let Some(b) = self.beh.clone() {
            if !b.filter(self, to, &m) {
                return;
            }
        }
        self.env.send(to, m);
    }

    pub(crate) fn bcast(&mut self, m: Msg) {
        match self.beh.clone() {
            None => self.env.broadcast(m),
            Some(b) => {
                for j in 0..self.cfg.n {
                    if j != self.id && b.filter(self, j, &m) {
                        self.env.send(j, m.clone());
                    }
                }
            }
        }
    }

    /// Lets a faulty behavior send a message of its own making.
    pub fn send_raw(&mut self, to: usize, m: Msg) {
        self.env.send(to, m);
    }
    pub fn suite(&self) -> &Arc<dyn Suite> {
        &self.cr
    }
    pub fn env(&mut self) -> &mut dyn Env {
        self.env.as_mut()
    }

    /// Handles a message that the driver received at time `recv` and has since verified.
    /// A proposal is judged against the acceptance window (V1) by its time of receipt, so
    /// the time spent verifying it does not count.
    pub fn on_msg_at(&mut self, from: usize, m: &Msg, recv: f64) {
        self.recv_at = recv;
        self.has_recv = true;
        self.on_msg(from, m);
        self.has_recv = false;
    }

    /// The time of receipt of the message being handled.
    pub(crate) fn recv_time(&self) -> f64 {
        let now = self.env.now();
        if !self.has_recv || self.recv_at > now {
            return now;
        }
        self.recv_at
    }

    /// Handles a message whose stateless signatures the driver has checked with
    /// `pre_verify`.
    pub fn on_msg(&mut self, from: usize, m: &Msg) {
        match m {
            Msg::Vertex(v) => self.on_vertex(from, v),
            Msg::Ack(x) => self.on_ack(from, x),
            Msg::Cert(c) => self.store_cert(c),
            Msg::Endorse(x) => self.on_endorse(from, x),
            Msg::Propose(p) => self.on_propose(from, p),
            Msg::Vote(x) => self.on_vote(from, x),
            Msg::QC(x) => {
                if x.k == Kind::CommitCert {
                    self.on_commit_cert(&x.qc)
                } else {
                    self.on_vc_cert(x)
                }
            }
            Msg::ViewChange(x) => self.on_view_change(from, x),
            Msg::BundleReq(x) => self.on_bundle_req(from, x),
            Msg::BundleResp(p) => self.on_bundle_resp(from, p),
            Msg::VertexReq(x) => self.on_vertex_req(from, x),
            Msg::VertexResp(x) => self.on_vertex_resp(x),
        }
    }

    /// The node's tip vector: for each lane, the number of certified vertices it knows of.
    pub fn tips(&self) -> Vec<u32> {
        self.lanes.iter().map(|ls| ls.tip).collect()
    }

    /// The first epoch that is not yet final at this node.
    pub fn cur(&self) -> u32 {
        self.cur
    }

    /// The finalized bundle of an epoch, if any.
    pub fn final_bundle(&self, t: u32) -> Option<&Arc<Bundle>> {
        self.finals.get(t as usize)
    }

    /// The number of the next epoch to be sequenced.
    pub fn next_out(&self) -> u32 {
        self.next_out
    }
}
