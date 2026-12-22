//! What a run measures, and its summary.

use crate::{Sim, SimCore};
use chronoseq_types::*;

/// Collects what a run measures.
pub struct Metrics {
    /// Bytes sent in the measurement window, per node and message class.
    pub sent: Vec<[f64; NUM_CLASSES]>,
    pub msgs: [i64; NUM_KINDS],
    /// CPU seconds charged in the measurement window, per node.
    pub cpu: Vec<f64>,
    pub events: i64,
    pub invalid: i64,
    /// Transactions submitted in the measurement window.
    pub submitted: usize,
    lat: Vec<f64>,
    /// Per ingress node (only if Params.per_node).
    pub lat_node: Vec<Vec<f64>>,
    pub sub_node: Vec<usize>,
    /// Time epoch t became final at the first honest node.
    final_at: Vec<f64>,
    /// View-0 proposal times of honest leaders.
    prop_at: Vec<f64>,
    /// Epochs that needed a view change.
    pub view_epochs: usize,
    pub epochs: usize,
    /// Honest nodes that finalized or sequenced differently (must be 0).
    pub mismatch: usize,
    pub sequenced: i64,
    vdf_ends: Vec<Vec<f64>>,
    pub vdf_max: usize,
    carried: usize,
    dropped: usize,
}

impl Metrics {
    pub(crate) fn new(n: usize) -> Metrics {
        Metrics {
            sent: vec![[0.0; NUM_CLASSES]; n],
            msgs: [0; NUM_KINDS],
            cpu: vec![0.0; n],
            events: 0,
            invalid: 0,
            submitted: 0,
            lat: Vec::new(),
            lat_node: vec![Vec::new(); n],
            sub_node: vec![0; n],
            final_at: Vec::new(),
            prop_at: Vec::new(),
            view_epochs: 0,
            epochs: 0,
            mismatch: 0,
            sequenced: 0,
            vdf_ends: vec![Vec::new(); n],
            vdf_max: 0,
            carried: 0,
            dropped: 0,
        }
    }

    pub(crate) fn vdf_start(&mut self, node: usize, start: f64, end: f64) {
        let e = &mut self.vdf_ends[node];
        e.retain(|&x| x > start);
        e.push(end);
        if e.len() > self.vdf_max {
            self.vdf_max = e.len();
        }
    }
}

impl SimCore {
    pub(crate) fn proposed(&mut self, node: usize, _epoch: u32, view: u32) {
        if view == 0 && !self.is_byz[node] {
            self.m.prop_at.push(self.now);
        }
    }

    pub(crate) fn finalized(&mut self, node: usize, epoch: u32, view: u32, d: &Digest) {
        if self.is_byz[node] {
            return;
        }
        if let Some(prev) = self.final_dig.get(&epoch) {
            if prev != d {
                self.m.mismatch += 1;
            }
            return;
        }
        self.final_dig.insert(epoch, *d);
        self.final_view.insert(epoch, view);
        self.m.final_at.push(self.now);
        self.m.epochs += 1;
        if view > 0 {
            self.m.view_epochs += 1;
        }
    }

    /// The ingress node of a transaction now knows its final position.
    pub(crate) fn sequenced(&mut self, node: usize, epoch: u32, txs: &[Tx], order: &Digest, carried: usize, dropped: usize) {
        if !self.is_byz[node] {
            if let Some(prev) = self.order_dig.get(&epoch) {
                if prev != order {
                    self.m.mismatch += 1;
                }
            } else {
                self.order_dig.insert(epoch, *order);
                self.m.carried += carried;
                self.m.dropped += dropped;
            }
        }
        if let Some(hook) = &self.p.on_seq {
            hook(node, epoch, txs);
        }
        for tx in txs {
            if tx.client < 0 || self.home[tx.client as usize] != node {
                continue;
            }
            self.m.sequenced += 1;
            if tx.submit >= self.p.warmup && tx.submit <= self.p.duration - 0.5 {
                self.m.lat.push(self.now - tx.submit);
                if self.p.per_node {
                    self.m.lat_node[node].push(self.now - tx.submit);
                }
            }
        }
    }
}

/// Summarizes one run.
#[derive(Clone, Debug, Default)]
pub struct RunResult {
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub mean: f64,
    /// Fraction of window transactions sequenced.
    pub included: f64,
    pub cut_interval: f64,
    pub epochs: usize,
    pub view_epochs: usize,
    pub mismatch: usize,
    /// Mean bytes/s sent per node, by class.
    pub payload_mbps: f64,
    pub lane_mbps: f64,
    pub agree_mbps: f64,
    pub fetch_mbps: f64,
    /// Control bytes as a share of the link.
    pub ctrl_share: f64,
    /// The same for the busiest node.
    pub ctrl_max_share: f64,
    /// CPU cores in use in the measurement window (excluding the VDF).
    pub cores_mean: f64,
    pub cores_max: f64,
    pub vdf_max: usize,
    pub carried: usize,
    pub dropped: usize,
    pub events: i64,
    pub msgs: [i64; NUM_KINDS],
}

fn sort_floats(v: &mut [f64]) {
    v.sort_unstable_by(|a, b| a.partial_cmp(b).expect("no NaN among the samples"));
}

/// The "lower" percentile over all window transactions; transactions that were never
/// sequenced count as infinite, as in sim/experiments.py.
fn pct(sorted: &[f64], total: usize, q: f64) -> f64 {
    if total == 0 {
        return f64::NAN;
    }
    let idx = (q / 100.0 * ((total - 1) as f64)).floor() as usize;
    if idx >= sorted.len() {
        return f64::INFINITY;
    }
    sorted[idx]
}

impl Sim {
    /// A latency percentile over the clients of a group of ingress nodes.
    pub fn group_pct(&self, nodes: &[usize], q: f64) -> f64 {
        let c = self.core();
        let mut l = Vec::new();
        let mut total = 0;
        for &i in nodes {
            l.extend_from_slice(&c.m.lat_node[i]);
            total += c.m.sub_node[i];
        }
        sort_floats(&mut l);
        pct(&l, total, q)
    }

    /// The share of the transactions submitted to a group of ingress nodes (after the
    /// warm-up) that were sequenced by the end of the run.
    pub fn group_included(&self, nodes: &[usize]) -> f64 {
        let c = self.core();
        let (mut got, mut total) = (0usize, 0usize);
        for &i in nodes {
            got += c.m.lat_node[i].len();
            total += c.m.sub_node[i];
        }
        if total == 0 {
            return 1.0;
        }
        got as f64 / total as f64
    }

    pub fn result(&self) -> RunResult {
        let mut core = self.core_mut();
        let core = &mut *core;
        let p = &core.p;
        let m = &mut core.m;
        let mut r = RunResult::default();
        sort_floats(&mut m.lat);
        r.p50 = pct(&m.lat, m.submitted, 50.0);
        r.p95 = pct(&m.lat, m.submitted, 95.0);
        r.p99 = pct(&m.lat, m.submitted, 99.0);
        let mut sum = 0.0;
        for x in &m.lat {
            sum += x;
        }
        if !m.lat.is_empty() {
            r.mean = sum / m.lat.len() as f64;
        }
        if m.submitted > 0 {
            r.included = m.lat.len() as f64 / m.submitted as f64;
        }
        let mut d = Vec::new();
        for i in 1..m.prop_at.len() {
            if m.prop_at[i] > p.warmup && m.prop_at[i] < p.duration {
                d.push(m.prop_at[i] - m.prop_at[i - 1]);
            }
        }
        if !d.is_empty() {
            sort_floats(&mut d);
            r.cut_interval = d[d.len() / 2];
        }
        r.epochs = m.epochs;
        r.view_epochs = m.view_epochs;
        r.mismatch = m.mismatch;
        // rates are over the measurement window [warmup, duration), in which the load is
        // applied; the drain that follows would dilute them
        let t = p.duration - p.warmup;
        let mut honest = 0;
        for i in 0..p.n {
            if core.is_byz[i] {
                continue;
            }
            honest += 1;
            r.payload_mbps += m.sent[i][Class::Payload as usize] / t / 1e6;
            r.lane_mbps += m.sent[i][Class::Lane as usize] / t / 1e6;
            r.agree_mbps += m.sent[i][Class::Agree as usize] / t / 1e6;
            r.fetch_mbps += m.sent[i][Class::Fetch as usize] / t / 1e6;
            let bw = match &p.bw_node {
                Some(b) => b[i],
                None => p.bw,
            };
            let ctl = (m.sent[i][Class::Lane as usize] + m.sent[i][Class::Agree as usize] + m.sent[i][Class::Fetch as usize]) / t / bw;
            if ctl > r.ctrl_max_share {
                r.ctrl_max_share = ctl;
            }
            r.ctrl_share += ctl;
            let c = m.cpu[i] / t;
            r.cores_mean += c;
            if c > r.cores_max {
                r.cores_max = c;
            }
        }
        let h = honest as f64;
        r.payload_mbps /= h;
        r.lane_mbps /= h;
        r.agree_mbps /= h;
        r.fetch_mbps /= h;
        r.ctrl_share /= h;
        r.cores_mean /= h;
        r.vdf_max = m.vdf_max;
        r.carried = m.carried;
        r.dropped = m.dropped;
        r.events = m.events;
        r.msgs = m.msgs;
        r
    }
}
