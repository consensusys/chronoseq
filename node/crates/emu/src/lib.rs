//! Runs ChronoSeq nodes (crate `chronoseq-core`) in deterministic virtual time. The nodes
//! exchange exactly the messages of the deployment; the emulation supplies the wide-area
//! delays, charges every message's bytes to the sender's uplink and the receiver's
//! downlink, and charges measured CPU costs to a fixed number of cores per node.

use chronoseq_core::{pre_verify, same_pc, Behavior, Config, Cont, Costs, Env, Node, VdfCont};
use chronoseq_crypto::{Mock, Suite};
use chronoseq_gorand::{go_exp, GoRand};
use chronoseq_types::*;
use std::any::Any;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

pub mod adversary;
mod costs_bench;
pub mod experiments;
mod metrics;
mod workload;

pub use costs_bench::*;
pub use metrics::{Metrics, RunResult};

/// Median RTTs (ms) between AWS ap-southeast-2 (Sydney), ap-southeast-1 (Singapore) and
/// us-west-2 (Oregon); cloudping.co, p50 over one week, 2026-09-29 to 2026-10-06. Same
/// matrix as sim/core.py.
const RTT_MS: [[f64; 3]; 3] = [[1.16, 174.39, 144.57], [174.39, 1.22, 177.10], [144.57, 177.10, 9.13]];

pub type BehaviorFn = Arc<dyn Fn(&Sim, usize) -> Rc<dyn Behavior> + Send + Sync>;
pub type OnSeqFn = Arc<dyn Fn(usize, u32, &[Tx]) + Send + Sync>;

/// Configures one emulation run.
#[derive(Clone)]
pub struct Params {
    pub n: usize,
    pub seed: i64,
    /// Seconds of client submissions.
    pub duration: f64,
    pub warmup: f64,
    pub drain: f64,

    pub load_tps: f64,
    /// uniform | zipf | defi
    pub workload: String,
    pub clients: usize,
    pub tx_bytes: usize,

    pub mb_bytes: usize,
    pub mb_timeout: f64,

    pub access_ms: f64,
    pub jitter_sigma: f64,
    pub jitter_add_ms: f64,
    pub spike_prob: f64,
    pub spike_ms: f64,
    /// Scales all inter-node delays (1 = measured).
    pub delay_scale: f64,

    /// Uplink and downlink of every node, bytes/s.
    pub bw: f64,
    /// Optional per-node override.
    pub bw_node: Option<Vec<f64>>,
    /// Charge the bytes of control messages (false: payload only, as sim/).
    pub ctrl_bytes: bool,
    /// Control messages are not queued behind payload.
    pub priority: bool,
    /// Receivers enforce the lane rate limit B/(n-1).
    pub rate_limit: bool,

    pub delta: f64,
    pub tau_acc: f64,
    pub tau_vc: f64,
    pub tvdf: f64,
    pub use_vdf: bool,
    /// 0: unlimited.
    pub vdf_cores: usize,
    /// CPU cores per node for everything but the VDF; 0: CPU time is not charged.
    pub cores: usize,
    pub costs: Costs,
    pub cut_min: f64,
    pub k: usize,

    /// Extra bytes charged per vertex (sim/ charges a 512-byte header).
    pub vertex_pad: usize,
    /// Leaders rotate in index order (as sim/), not by a random permutation.
    pub round_robin: bool,
    /// Diagnosis: no commit-certificate forwarding (as sim/).
    pub no_forward: bool,
    /// Reproduce the Go implementation where this port corrected it (Config::as_reference).
    pub reference: bool,

    /// Faulty nodes.
    pub byz: Option<Vec<usize>>,
    /// If byz is none: this many faulty nodes, chosen at random.
    pub byz_count: usize,
    pub behavior: Option<BehaviorFn>,
    /// Test hook: every node's output.
    pub on_seq: Option<OnSeqFn>,
    /// Keep latencies per ingress node.
    pub per_node: bool,
}

impl Default for Params {
    /// The defaults of the paper's evaluation (Table II).
    fn default() -> Params {
        Params {
            n: 32,
            seed: 1,
            duration: 20.0,
            warmup: 2.0,
            drain: 6.0,
            load_tps: 20000.0,
            workload: "uniform".to_string(),
            clients: 999,
            tx_bytes: 512,
            mb_bytes: 64 * 1024,
            mb_timeout: 0.050,
            access_ms: 5.0,
            jitter_sigma: 0.05,
            jitter_add_ms: 1.0,
            spike_prob: 0.0,
            spike_ms: 50.0,
            delay_scale: 1.0,
            bw: 125e6,
            bw_node: None,
            ctrl_bytes: true,
            priority: true,
            rate_limit: true,
            delta: 0.120,
            tau_acc: 0.480,
            tau_vc: 0.730,
            tvdf: 0.750,
            use_vdf: true,
            vdf_cores: 0,
            cores: 16,
            costs: measured_costs(32),
            cut_min: 0.050,
            k: 32,
            vertex_pad: 0,
            round_robin: false,
            no_forward: false,
            reference: reference_mode(),
            byz: None,
            byz_count: 0,
            behavior: None,
            on_seq: None,
            per_node: false,
        }
    }
}

/// A table of measured CPU costs, in seconds.
#[derive(Clone, Debug)]
pub struct CostTable {
    pub sign: f64,
    pub verify: f64,
    pub recover: f64,
    pub hash64k: f64,
    pub order: f64,
    /// Quorum sizes at which the next three were measured.
    pub q: Vec<f64>,
    pub aggregate: Vec<f64>,
    pub common: Vec<f64>,
    pub distinct: Vec<f64>,
}

static COST_TABLE: OnceLock<CostTable> = OnceLock::new();
static REFERENCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Makes the default parameters reproduce the Go implementation where this port corrected
/// it (Params::reference), so that its runs can be repeated bit for bit.
pub fn set_reference_mode(on: bool) {
    REFERENCE.store(on, std::sync::atomic::Ordering::SeqCst);
}

pub fn reference_mode() -> bool {
    REFERENCE.load(std::sync::atomic::Ordering::SeqCst)
}

/// The cost table in use: the one measured for this implementation (costs_bench.rs),
/// unless another was set before the first run.
pub fn cost_table() -> &'static CostTable {
    COST_TABLE.get_or_init(|| CostTable {
        sign: BENCH_SIGN,
        verify: BENCH_VERIFY,
        recover: BENCH_RECOVER,
        hash64k: BENCH_HASH64K,
        order: BENCH_ORDER,
        q: BENCH_Q.to_vec(),
        aggregate: BENCH_AGGREGATE.to_vec(),
        common: BENCH_COMMON.to_vec(),
        distinct: BENCH_DISTINCT.to_vec(),
    })
}

/// Replaces the cost table for this process. Returns false if a run has already used one.
pub fn set_cost_table(t: CostTable) -> bool {
    COST_TABLE.set(t).is_ok()
}

impl CostTable {
    /// Reads the medians that scripts/gen_costs.py writes (columns primitive, q,
    /// median_us, ...) and rounds them as that script does for costs_bench.rs.
    pub fn from_csv(text: &str) -> Result<CostTable, String> {
        let mut med: HashMap<(String, u32), f64> = HashMap::new();
        for line in text.lines().skip(1) {
            let f: Vec<&str> = line.split(',').collect();
            if f.len() < 3 {
                continue;
            }
            let q: u32 = f[1].trim().parse().map_err(|_| format!("bad quorum size in {:?}", line))?;
            let us: f64 = f[2].trim().parse().map_err(|_| format!("bad value in {:?}", line))?;
            med.insert((f[0].trim().to_string(), q), us);
        }
        // microseconds with `digits` decimals, as the decimal literal of costs_bench.rs
        let lit = |name: &str, q: u32, digits: usize| -> Result<f64, String> {
            let us = med.get(&(name.to_string(), q)).ok_or_else(|| format!("no row {},{}", name, q))?;
            format!("{:.*}e-6", digits, us).parse::<f64>().map_err(|e| e.to_string())
        };
        let qs = [6u32, 11, 22, 43, 86];
        let row = |name: &str| -> Result<Vec<f64>, String> { qs.iter().map(|&q| lit(name, q, 1)).collect() };
        let order_m = med.keys().filter(|k| k.0 == "order_per_tx").map(|k| k.1).max().ok_or("no row order_per_tx")?;
        Ok(CostTable {
            sign: lit("bls_sign", 1, 1)?,
            verify: lit("bls_verify", 1, 1)?,
            recover: lit("secp256k1_recover", 1, 1)?,
            hash64k: lit("sha256_64KiB", 1, 1)?,
            order: lit("order_per_tx", order_m, 3)?,
            q: qs.iter().map(|&q| q as f64).collect(),
            aggregate: row("bls_aggregate")?,
            common: row("bls_verify_common")?,
            distinct: row("bls_verify_distinct")?,
        })
    }
}

/// The CPU costs of this implementation's primitives, measured single-threaded by the
/// bench tool (see costs_bench.rs for the machine): BLS12-381 signing, verification,
/// aggregation and aggregate verification for the quorum of n nodes (blst), secp256k1
/// sender recovery (libsecp256k1), SHA-256 and ordering. `small`, the bookkeeping charged
/// for a message without cryptography, is an assumption.
pub fn measured_costs(n: usize) -> Costs {
    let t = cost_table();
    let q = (n - (n - 1) / 3) as f64;
    Costs {
        sign: t.sign,
        verify: t.verify,
        agg_verify: interp(q, &t.common),
        agg_per_sig: interp(q, &t.aggregate) / q,
        e_verify: interp(q, &t.distinct),
        recover: t.recover,
        hash_byte: t.hash64k / 65536.0,
        order_per_tx: t.order,
        small: 2e-6,
    }
}

/// Interpolates a cost measured at the quorum sizes of the cost table.
pub fn interp(q: f64, ys: &[f64]) -> f64 {
    let xs = &cost_table().q;
    if q <= xs[0] {
        return ys[0] * q / xs[0];
    }
    for i in 1..xs.len() {
        if q <= xs[i] {
            return ys[i - 1] + (ys[i] - ys[i - 1]) * (q - xs[i - 1]) / (xs[i] - xs[i - 1]);
        }
    }
    let m = xs.len() - 1;
    ys[m] * q / xs[m]
}

fn fmax(a: f64, b: f64) -> f64 {
    if a > b {
        a
    } else {
        b
    }
}

/// What the event loop runs.
pub(crate) enum Ev {
    /// A step of a node (timer, work that cost CPU time, a faulty behavior's step).
    Node(usize, Cont),
    Vdf(usize, VdfCont, Digest),
    /// A message reaches the receiver's downlink.
    Arrive { from: usize, to: usize, m: Msg, charge: f64, ctl: bool },
    Deliver { from: usize, to: usize, m: Msg },
    /// A verified message is handed to the node.
    Handle { from: usize, to: usize, m: Msg, recv: f64 },
    ClientTx { node: usize, tx: Tx },
    NextArrival,
    DefiBurst,
    DefiSubmit(usize),
    Call(Box<dyn FnOnce(&Sim)>),
}

struct Event {
    t: f64,
    seq: u64,
    ev: Ev,
}

/// The state of one emulation run that nodes and events share.
pub struct SimCore {
    pub p: Params,
    pub cfg: Rc<Config>,
    now: f64,
    seq: u64,
    heap: Vec<Event>,

    region: Vec<usize>,
    one_way: [[f64; 3]; 3],
    net_rng: GoRand,
    wl_rng: GoRand,
    is_byz: Vec<bool>,

    up_free: Vec<f64>,
    up_ctl: Vec<f64>,
    down_free: Vec<f64>,
    down_ctl: Vec<f64>,
    /// Per connection: payload and control travel on separate connections.
    link_last: [Vec<Vec<f64>>; 2],
    cores: Vec<Vec<f64>>,
    vdf_cores: Vec<Vec<f64>>,
    /// Outcome of the stateless verification of each message object.
    verified: HashMap<(u8, usize), (bool, Msg)>,

    pub m: Metrics,
    // workload
    home: Vec<usize>,
    creg: Vec<usize>,
    nonce_of: Vec<u64>,
    zipf_cdf: Vec<f64>,
    tx_seq: u64,
    final_dig: HashMap<u32, Digest>,
    /// View in which each epoch was first finalized.
    final_view: HashMap<u32, u32>,
    order_dig: HashMap<u32, Digest>,
}

/// One emulation run. The handle is cheap to clone; faulty behaviors keep one.
#[derive(Clone)]
pub struct Sim {
    core: Rc<RefCell<SimCore>>,
    nodes: Rc<RefCell<Vec<Rc<RefCell<Node>>>>>,
    /// State shared by the faulty nodes of a run.
    shared: Rc<RefCell<HashMap<String, Rc<dyn Any>>>>,
}

impl SimCore {
    fn bw(&self, i: usize) -> f64 {
        match &self.p.bw_node {
            Some(b) => b[i],
            None => self.p.bw,
        }
    }

    /// Schedules an event at time t.
    pub(crate) fn at(&mut self, mut t: f64, ev: Ev) {
        if t < self.now {
            t = self.now;
        }
        self.seq += 1;
        self.heap.push(Event { t, seq: self.seq, ev });
        let h = &mut self.heap;
        let mut i = h.len() - 1;
        while i > 0 {
            let p = (i - 1) / 2;
            if h[p].t < h[i].t || (h[p].t == h[i].t && h[p].seq < h[i].seq) {
                break;
            }
            h.swap(p, i);
            i = p;
        }
    }

    fn pop(&mut self) -> Event {
        let h = &mut self.heap;
        let top = h.swap_remove(0);
        let last = h.len();
        let mut i = 0;
        loop {
            let (l, r) = (2 * i + 1, 2 * i + 2);
            let mut m = i;
            if l < last && (h[l].t < h[m].t || (h[l].t == h[m].t && h[l].seq < h[m].seq)) {
                m = l;
            }
            if r < last && (h[r].t < h[m].t || (h[r].t == h[m].t && h[r].seq < h[m].seq)) {
                m = r;
            }
            if m == i {
                break;
            }
            h.swap(i, m);
            i = m;
        }
        top
    }

    /// The one-way delay model of sim/core.py: multiplicative log-normal jitter, additive
    /// exponential jitter and optional spikes.
    fn sample_delay(&mut self, base: f64) -> f64 {
        let norm = self.net_rng.norm_float64();
        let exp = self.net_rng.exp_float64();
        let mut d = base * go_exp(self.p.jitter_sigma * norm) + exp * self.p.jitter_add_ms / 1000.0;
        if self.p.spike_prob > 0.0 && self.net_rng.float64() < self.p.spike_prob {
            d += self.net_rng.exp_float64() * self.p.spike_ms / 1000.0;
        }
        d
    }

    /// Carries a message from one node to another: uplink serialization, propagation,
    /// downlink serialization, CPU, then the node's handler.
    pub(crate) fn send(&mut self, from: usize, to: usize, m: Msg) {
        let size = m.bytes(self.p.n);
        let kind = m.kind();
        let class = kind.class();
        if self.in_window(self.now) {
            self.m.sent[from][class as usize] += size as f64;
        }
        self.m.msgs[kind as usize] += 1;
        let mut charge = size as f64;
        if class == Class::Payload {
            charge += self.p.vertex_pad as f64;
        } else if !self.p.ctrl_bytes {
            charge = 0.0;
        }
        let ctl = class != Class::Payload && self.p.priority;
        let mut depart = self.now;
        if charge > 0.0 {
            let dt = charge / self.bw(from);
            if ctl {
                // control messages are sent ahead of queued payload but use the same link
                depart = fmax(self.now, self.up_ctl[from]) + dt;
                self.up_ctl[from] = depart;
                self.up_free[from] = fmax(self.up_free[from], self.now) + dt;
            } else {
                depart = fmax(self.now, self.up_free[from]) + dt;
                self.up_free[from] = depart;
            }
        }
        let base = self.one_way[self.region[from]][self.region[to]];
        let mut arr = depart + self.sample_delay(base);
        let conn = if class != Class::Payload { 1 } else { 0 };
        if arr <= self.link_last[conn][from][to] {
            arr = self.link_last[conn][from][to] + 1e-9; // a connection delivers in order
        }
        self.link_last[conn][from][to] = arr;
        self.at(arr, Ev::Arrive { from, to, m, charge, ctl });
    }

    /// The downlink of the receiver. Returns the message if it is to be delivered at once.
    fn arrive(&mut self, from: usize, to: usize, m: Msg, charge: f64, ctl: bool) -> Option<Msg> {
        let mut done = self.now;
        if charge > 0.0 {
            let dt = charge / self.bw(to);
            if ctl {
                done = fmax(self.now, self.down_ctl[to]) + dt;
                self.down_ctl[to] = done;
                self.down_free[to] = fmax(self.down_free[to], self.now) + dt;
            } else {
                done = fmax(self.now, self.down_free[to]) + dt;
                self.down_free[to] = done;
            }
        }
        if done > self.now {
            self.at(done, Ev::Deliver { from, to, m });
            None
        } else {
            Some(m)
        }
    }

    /// Verifies a received message (once per message object).
    fn check(&mut self, from: usize, m: &Msg) -> bool {
        let key = (m.kind() as u8, m.addr());
        if let Some((ok, _)) = self.verified.get(&key) {
            return *ok;
        }
        let ok = pre_verify(&self.cfg, &Mock, from, m);
        self.verified.insert(key, (ok, m.clone()));
        if self.verified.len() > 1 << 18 {
            self.verified = HashMap::new();
        }
        ok
    }

    /// Reserves the earliest free core of the node for `cost` seconds. Returns the time at
    /// which the work is done, or none if it takes no time.
    fn work_slot(&mut self, node: usize, cost: f64) -> Option<f64> {
        let now = self.now;
        let cs = &mut self.cores[node];
        if cs.is_empty() || cost <= 0.0 {
            return None;
        }
        let mut k = 0;
        for i in 1..cs.len() {
            if cs[i] < cs[k] {
                k = i;
            }
        }
        let start = fmax(now, cs[k]);
        cs[k] = start + cost;
        let end = cs[k];
        if self.in_window(start) {
            self.m.cpu[node] += cost;
        }
        Some(end)
    }

    /// Reports whether t lies in the measurement window.
    fn in_window(&self, t: f64) -> bool {
        t >= self.p.warmup && t < self.p.duration
    }

    fn cost(&self, m: &Msg) -> f64 {
        let c = &self.cfg.costs;
        match m {
            // sender recovery, payload hash and the acknowledgment's signature
            Msg::Vertex(v) => (v.txs.len() as f64) * c.recover + (v.payload_bytes() as f64) * c.hash_byte + c.sign,
            Msg::Cert(_) => c.agg_verify,
            Msg::Endorse(_) => c.verify,
            // plus this node's PREPARE, COMMIT and ENDORSE signatures
            Msg::Propose(p) => self.propose_cost(p) + 3.0 * c.sign,
            Msg::QC(_) => c.agg_verify,
            Msg::ViewChange(x) => self.vc_cost(x),
            Msg::BundleResp(p) => self.propose_cost(p),
            Msg::VertexResp(x) => (x.v.txs.len() as f64) * c.recover + (x.v.payload_bytes() as f64) * c.hash_byte + c.agg_verify,
            _ => c.small,
        }
    }

    // propose_cost and vc_cost mirror the checks of chronoseq_core::pre_verify.
    fn propose_cost(&self, p: &ProposeMsg) -> f64 {
        let c = &self.cfg.costs;
        let mut k = c.verify;
        if p.epoch > 0 {
            k += c.e_verify;
        }
        if let Some(nv) = &p.nv {
            if !nv.vcs.is_empty() {
                // N_v is verified as two aggregates, and each distinct prepare certificate once
                let m = nv.vcs.len() as f64;
                k += 2.0 * m * c.agg_per_sig + c.agg_verify + interp(m, &cost_table().distinct);
                let mut pcs: Vec<&Arc<QC>> = Vec::new();
                for vc in &nv.vcs {
                    if let Some(pc) = &vc.pc {
                        if !pcs.iter().any(|o| same_pc(o, pc)) {
                            pcs.push(pc);
                            k += c.agg_verify;
                        }
                    }
                }
            }
        }
        k
    }

    fn vc_cost(&self, m: &ViewChangeMsg) -> f64 {
        let c = &self.cfg.costs;
        let mut k = 2.0 * c.verify;
        if m.pc.is_some() {
            k += c.agg_verify;
        }
        if let Some(l) = &m.locked {
            k += self.propose_cost(l);
        }
        k
    }
}

/// The driver side of one node.
struct SimEnv {
    core: Rc<RefCell<SimCore>>,
    id: usize,
    n: usize,
    rng: GoRand,
}

impl Env for SimEnv {
    fn now(&self) -> f64 {
        self.core.borrow().now
    }
    fn send(&mut self, to: usize, m: Msg) {
        self.core.borrow_mut().send(self.id, to, m);
    }
    fn broadcast(&mut self, m: Msg) {
        let mut c = self.core.borrow_mut();
        if m.kind() == Kind::Vertex {
            // the copies of a vertex leave in random order, as in sim/core.py
            for j in self.rng.perm(self.n) {
                if j != self.id {
                    c.send(self.id, j, m.clone());
                }
            }
            return;
        }
        for j in 0..self.n {
            if j != self.id {
                c.send(self.id, j, m.clone());
            }
        }
    }
    fn after(&mut self, d: f64, f: Cont) {
        let mut c = self.core.borrow_mut();
        let t = c.now + d;
        c.at(t, Ev::Node(self.id, f));
    }
    fn work(&mut self, cost: f64, f: Cont) -> Option<Cont> {
        let mut c = self.core.borrow_mut();
        match c.work_slot(self.id, cost) {
            None => Some(f),
            Some(t) => {
                c.at(t, Ev::Node(self.id, f));
                None
            }
        }
    }
    fn start_vdf(&mut self, input: Digest, done: VdfCont) {
        let mut c = self.core.borrow_mut();
        let tvdf = c.p.tvdf;
        let mut start = c.now;
        let now = c.now;
        let vc = &mut c.vdf_cores[self.id];
        if !vc.is_empty() {
            let mut k = 0;
            for i in 1..vc.len() {
                if vc[i] < vc[k] {
                    k = i;
                }
            }
            start = fmax(now, vc[k]);
            vc[k] = start + tvdf;
        }
        c.m.vdf_start(self.id, start, start + tvdf);
        // the emulated output is a fixed function of the input
        let out = adversary::vdf_out(input);
        c.at(start + tvdf, Ev::Vdf(self.id, done, out));
    }
    fn rand(&mut self) -> &mut GoRand {
        &mut self.rng
    }
}

/// Hands the node's decisions to the metrics of the run.
struct SimApp {
    core: Rc<RefCell<SimCore>>,
}

impl chronoseq_core::App for SimApp {
    fn proposed(&mut self, node: usize, epoch: u32, view: u32) {
        self.core.borrow_mut().proposed(node, epoch, view);
    }
    fn finalized(&mut self, node: usize, epoch: u32, view: u32, d: &Digest) {
        self.core.borrow_mut().finalized(node, epoch, view, d);
    }
    fn sequenced(&mut self, node: usize, epoch: u32, txs: &[Tx], order: &Digest, carried: usize, dropped: usize) {
        self.core.borrow_mut().sequenced(node, epoch, txs, order, carried, dropped);
    }
}

impl Sim {
    pub fn new(mut p: Params) -> Sim {
        let n = p.n;
        let f = (n - 1) / 3;
        if p.byz.is_none() && p.byz_count > 0 {
            let mut perm = GoRand::new(p.seed.wrapping_mul(611953).wrapping_add(5)).perm(n);
            perm.truncate(p.byz_count);
            p.byz = Some(perm);
        }
        let mut one_way = [[0.0; 3]; 3];
        for a in 0..3 {
            for b in 0..3 {
                one_way[a][b] = RTT_MS[a][b] / 2000.0 * p.delay_scale;
                if a == b {
                    one_way[a][b] = RTT_MS[a][b] / 2000.0;
                }
            }
        }
        // leader rotation: a random permutation fixed for the run
        let mut perm = GoRand::new(p.seed.wrapping_mul(31).wrapping_add(3)).perm(n);
        if p.round_robin {
            for (i, x) in perm.iter_mut().enumerate() {
                *x = i;
            }
        }
        let bw = |i: usize| match &p.bw_node {
            Some(b) => b[i],
            None => p.bw,
        };
        let down: Vec<f64> = (0..n).map(bw).collect();
        let cfg = Rc::new(Config {
            n,
            f,
            q: n - f,
            delta: p.delta,
            tau_acc: p.tau_acc,
            tau_lock: p.tau_acc + p.delta,
            tau_vc: p.tau_vc,
            cut_min: p.cut_min,
            mb_bytes: p.mb_bytes,
            mb_timeout: p.mb_timeout,
            k: p.k,
            batch_max: 128 * 1024,
            perm,
            down: if p.rate_limit { Some(down) } else { None },
            rate_burst: 0.5,
            lambda: 1,
            use_vdf: p.use_vdf,
            no_forward: p.no_forward,
            as_reference: p.reference,
            costs: p.costs.clone(),
        });
        let mut is_byz = vec![false; n];
        if let Some(byz) = &p.byz {
            for &b in byz {
                is_byz[b] = true;
            }
        }
        let core = SimCore {
            cfg: cfg.clone(),
            now: 0.0,
            seq: 0,
            heap: Vec::new(),
            region: (0..n).map(|i| i % 3).collect(),
            one_way,
            net_rng: GoRand::new(p.seed.wrapping_mul(7919).wrapping_add(1)),
            wl_rng: GoRand::new(p.seed.wrapping_mul(104729).wrapping_add(2)),
            is_byz: is_byz.clone(),
            up_free: vec![0.0; n],
            up_ctl: vec![0.0; n],
            down_free: vec![0.0; n],
            down_ctl: vec![0.0; n],
            link_last: [vec![vec![0.0; n]; n], vec![vec![0.0; n]; n]],
            cores: (0..n).map(|_| vec![0.0; p.cores]).collect(),
            vdf_cores: (0..n).map(|_| vec![0.0; p.vdf_cores]).collect(),
            verified: HashMap::new(),
            m: Metrics::new(n),
            home: Vec::new(),
            creg: Vec::new(),
            nonce_of: Vec::new(),
            zipf_cdf: Vec::new(),
            tx_seq: 0,
            final_dig: HashMap::new(),
            final_view: HashMap::new(),
            order_dig: HashMap::new(),
            p,
        };
        let s = Sim { core: Rc::new(RefCell::new(core)), nodes: Rc::new(RefCell::new(Vec::new())), shared: Rc::new(RefCell::new(HashMap::new())) };
        let suite: Arc<dyn Suite> = Arc::new(Mock);
        let (seed, behavior) = {
            let c = s.core.borrow();
            (c.p.seed, c.p.behavior.clone())
        };
        for i in 0..n {
            let env = SimEnv { core: s.core.clone(), id: i, n, rng: GoRand::new(seed.wrapping_mul(1000003).wrapping_add(i as i64)) };
            let mut nd = Node::new(i, cfg.clone(), Box::new(env), suite.clone(), Some(Box::new(SimApp { core: s.core.clone() })));
            if is_byz[i] {
                if let Some(b) = &behavior {
                    nd.beh = Some(b(&s, i));
                }
            }
            s.nodes.borrow_mut().push(Rc::new(RefCell::new(nd)));
        }
        s
    }

    /// The shared state of the run. It must not be borrowed across a call into a node.
    pub fn core(&self) -> std::cell::Ref<'_, SimCore> {
        self.core.borrow()
    }
    pub(crate) fn core_mut(&self) -> std::cell::RefMut<'_, SimCore> {
        self.core.borrow_mut()
    }
    pub fn node(&self, i: usize) -> Rc<RefCell<Node>> {
        self.nodes.borrow()[i].clone()
    }
    pub fn now(&self) -> f64 {
        self.core.borrow().now
    }
    pub fn is_byz(&self, i: usize) -> bool {
        self.core.borrow().is_byz[i]
    }
    pub fn region(&self, i: usize) -> usize {
        self.core.borrow().region[i]
    }
    pub fn params(&self) -> Params {
        self.core.borrow().p.clone()
    }
    pub fn cfg(&self) -> Rc<Config> {
        self.core.borrow().cfg.clone()
    }

    /// The run-wide object stored under key, created on first use.
    pub fn shared_state<T: 'static>(&self, key: &str, mk: impl FnOnce() -> Rc<T>) -> Rc<T> {
        if let Some(v) = self.shared.borrow().get(key) {
            return v.clone().downcast::<T>().expect("type of the shared state");
        }
        let v = mk();
        self.shared.borrow_mut().insert(key.to_string(), v.clone());
        v
    }
    pub fn shared<T: 'static>(&self, key: &str) -> Option<Rc<T>> {
        self.shared.borrow().get(key).and_then(|v| v.clone().downcast::<T>().ok())
    }

    /// The bundle digest that honest nodes finalized in each epoch.
    pub fn final_digests(&self) -> HashMap<u32, Digest> {
        self.core.borrow().final_dig.clone()
    }
    pub fn final_view(&self, t: u32) -> u32 {
        self.core.borrow().final_view.get(&t).copied().unwrap_or(0)
    }

    /// Schedules f at time t.
    pub fn at(&self, t: f64, f: impl FnOnce(&Sim) + 'static) {
        self.core.borrow_mut().at(t, Ev::Call(Box::new(f)));
    }

    /// Schedules a step of node `id` at time t.
    pub fn at_node(&self, t: f64, id: usize, f: impl FnOnce(&mut Node) + 'static) {
        self.core.borrow_mut().at(t, Ev::Node(id, Box::new(f)));
    }

    /// Sends a message from one node to another without the sender's involvement (faulty
    /// behaviors).
    pub fn send(&self, from: usize, to: usize, m: Msg) {
        self.core.borrow_mut().send(from, to, m);
    }

    /// Processes events up to time end.
    pub fn run_until(&self, end: f64) {
        loop {
            let ev = {
                let mut c = self.core.borrow_mut();
                if c.heap.is_empty() || c.heap[0].t > end {
                    break;
                }
                let e = c.pop();
                c.now = e.t;
                e.ev
            };
            self.dispatch(ev);
            self.core.borrow_mut().m.events += 1;
        }
        let mut c = self.core.borrow_mut();
        if c.now < end {
            c.now = end;
        }
    }

    fn dispatch(&self, ev: Ev) {
        match ev {
            Ev::Node(id, f) => {
                let nd = self.node(id);
                let mut n = nd.borrow_mut();
                f(&mut n);
            }
            Ev::Vdf(id, f, out) => {
                let nd = self.node(id);
                let mut n = nd.borrow_mut();
                f(&mut n, out);
            }
            Ev::Arrive { from, to, m, charge, ctl } => {
                let now = self.core.borrow_mut().arrive(from, to, m, charge, ctl);
                if let Some(m) = now {
                    self.deliver(from, to, m);
                }
            }
            Ev::Deliver { from, to, m } => self.deliver(from, to, m),
            Ev::Handle { from, to, m, recv } => {
                let nd = self.node(to);
                let mut n = nd.borrow_mut();
                n.on_msg_at(from, &m, recv);
            }
            Ev::ClientTx { node, tx } => {
                let nd = self.node(node);
                let mut n = nd.borrow_mut();
                n.on_client_tx(tx);
            }
            Ev::NextArrival => self.core.borrow_mut().next_arrival(),
            Ev::DefiBurst => self.core.borrow_mut().defi_burst(),
            Ev::DefiSubmit(c) => {
                let mut core = self.core.borrow_mut();
                let now = core.now;
                core.submit(c, now);
            }
            Ev::Call(f) => f(self),
        }
    }

    /// Verifies a received message, charges its CPU cost and hands it to the node.
    fn deliver(&self, from: usize, to: usize, m: Msg) {
        let (m, recv) = {
            let mut c = self.core.borrow_mut();
            if !c.check(from, &m) {
                c.m.invalid += 1;
                return;
            }
            let recv = c.now; // the message is stamped on arrival, before it is verified
            let cost = c.cost(&m);
            match c.work_slot(to, cost) {
                None => (m, recv),
                Some(t) => {
                    c.at(t, Ev::Handle { from, to, m, recv });
                    return;
                }
            }
        };
        let nd = self.node(to);
        let mut n = nd.borrow_mut();
        n.on_msg_at(from, &m, recv);
    }

    /// Places the clients, starts the nodes and schedules the client arrivals.
    pub fn start(&self) {
        self.core.borrow_mut().init_workload();
        let n = self.nodes.borrow().len();
        for i in 0..n {
            let nd = self.node(i);
            nd.borrow_mut().start();
        }
        self.core.borrow_mut().start_workload();
    }

    /// Releases what the run holds (pending events, faulty behaviors, shared state), which
    /// refer to each other.
    pub fn close(&self) {
        self.core.borrow_mut().heap.clear();
        self.core.borrow_mut().verified.clear();
        for nd in self.nodes.borrow().iter() {
            nd.borrow_mut().beh = None;
        }
        self.shared.borrow_mut().clear();
    }
}

/// Executes one emulation and returns its summary.
pub fn run(p: Params) -> (RunResult, Sim) {
    let s = Sim::new(p);
    s.start();
    let end = {
        let c = s.core.borrow();
        c.p.duration + c.p.drain
    };
    s.run_until(end);
    (s.result(), s)
}
