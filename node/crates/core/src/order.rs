//! The ordering step: the VDF seed, per-sender tickets, de-duplication and carry-over.

use crate::Node;
use chronoseq_types::*;
use sha2::{Digest as _, Sha256};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

pub(crate) struct VdfState {
    #[allow(dead_code)]
    t: u32,
    done: bool,
    out: Digest,
}

pub(crate) struct Carried {
    tx: Tx,
    since: u32,
}

/// x(beta) = H(SEED || t || D(beta)).
pub fn vdf_input(t: u32, d: &Digest) -> Digest {
    let mut h = Sha256::new();
    h.update(b"SEED");
    h.update(t.to_le_bytes());
    h.update(d);
    h.finalize().into()
}

/// s_t = H(BEACON || t || y_t).
pub fn seed(t: u32, y: &Digest) -> Digest {
    let mut h = Sha256::new();
    h.update(b"BEACON");
    h.update(t.to_le_bytes());
    h.update(y);
    h.finalize().into()
}

/// tau(u) = H(TICKET || s_t || u), truncated to 64 bits.
pub fn ticket(seed: &Digest, sender: u64) -> u64 {
    let mut buf = [0u8; 6 + 32 + 8];
    buf[..6].copy_from_slice(b"TICKET");
    buf[6..38].copy_from_slice(seed);
    buf[38..].copy_from_slice(&sender.to_le_bytes());
    let d = sha256(&buf);
    u64::from_be_bytes(d[..8].try_into().unwrap())
}

struct Run {
    ticket: u64,
    sender: u64,
    lo: usize,
    hi: usize,
}

impl Node {
    /// Starts evaluating the VDF on a bundle (speculatively when the node accepts its
    /// proposal, at the latest when it is final).
    pub(crate) fn start_vdf(&mut self, t: u32, d: Digest) {
        if self.vdf.contains_key(&d) {
            return;
        }
        let st = Rc::new(RefCell::new(VdfState { t, done: false, out: [0u8; 32] }));
        self.vdf.insert(d, st.clone());
        self.stats.vdf_started += 1;
        let input = vdf_input(t, &d);
        if !self.cfg.use_vdf {
            let mut s = st.borrow_mut();
            s.done = true;
            s.out = sha256(&input);
            return;
        }
        self.env.start_vdf(
            input,
            Box::new(move |n: &mut Node, out: Digest| {
                {
                    let mut s = st.borrow_mut();
                    s.done = true;
                    s.out = out;
                }
                n.try_order();
            }),
        );
    }

    /// Sequences the next epoch once it is final, its VDF output is known and all vertices
    /// of its delta are stored.
    pub(crate) fn try_order(&mut self) {
        if self.ordering {
            return;
        }
        let t = self.next_out;
        if t as usize >= self.finals.len() {
            return;
        }
        let b = self.finals[t as usize].clone();
        let st = match self.vdf.get(&b.digest()) {
            Some(st) if st.borrow().done => st.clone(),
            _ => return,
        };
        let mut m = self.carry.len();
        for i in 0..self.lanes.len() {
            let mut h = self.prev_cut[i];
            while h < b.cut[i] {
                let k = match self.lanes[i].vert(h) {
                    Some(v) => v.txs.len(),
                    None => {
                        // probably in flight: wait a little, then fetch it from a node that stores it
                        let now = self.env.now();
                        if !self.missing || self.miss_lane != i || self.miss_h != h {
                            self.missing = true;
                            self.miss_lane = i;
                            self.miss_h = h;
                            self.miss_since = now;
                            self.last_fetch = -1e9;
                        }
                        if now - self.miss_since >= self.cfg.delta / 4.0 && now - self.last_fetch >= 2.0 * self.cfg.delta {
                            self.last_fetch = now;
                            self.request_vertex(i, h);
                        }
                        if !self.retry {
                            self.retry = true;
                            let d = self.cfg.delta / 4.0;
                            self.env.after(
                                d,
                                Box::new(|n: &mut Node| {
                                    n.retry = false;
                                    n.try_order();
                                }),
                            );
                        }
                        return;
                    }
                };
                m += k;
                h += 1;
            }
        }
        self.missing = false;
        self.ordering = true;
        let cost = (m as f64) * self.cfg.costs.order_per_tx;
        self.work(cost, move |n: &mut Node| {
            let y = st.borrow().out;
            n.order(t, &b, &y);
            n.ordering = false;
            n.try_order();
        });
    }

    /// Algorithm 2: de-duplication by (sender, nonce), nonce carry-over, per-sender tickets
    /// and batches.
    fn order(&mut self, t: u32, b: &Arc<Bundle>, y: &Digest) {
        let k_max = self.cfg.k;
        let batch_max = self.cfg.batch_max;
        let seed = seed(t, y);
        // T <- transactions of the delta and of the carry-over set
        let mut all: Vec<Tx> = Vec::with_capacity(1024);
        // (carried) transaction id -> epoch it entered the carry-over set
        let mut since: HashMap<u64, u32> = HashMap::new();
        for c in self.carry.drain(..) {
            since.insert(c.tx.id, c.since);
            all.push(c.tx);
        }
        for (i, ls) in self.lanes.iter().enumerate() {
            let mut h = self.prev_cut[i];
            while h < b.cut[i] {
                let v = ls.verts[h as usize].as_ref().expect("vertex of the delta");
                all.extend(v.txs.iter().cloned());
                h += 1;
            }
        }
        all.sort_unstable_by(|x, y| x.sender.cmp(&y.sender).then(x.nonce.cmp(&y.nonce)).then(x.id.cmp(&y.id)));
        // accepted transactions are moved to the front of `all`: all[..out]
        let mut out = 0usize;
        let mut runs: Vec<Run> = Vec::new();
        let (mut dropped, mut dups) = (0usize, 0usize);
        let mut i = 0;
        while i < all.len() {
            let u = all[i].sender;
            let mut next = self.nonce.get(&u).copied().unwrap_or(0);
            let lo = out;
            let mut gap = false;
            let mut prev_nonce = 0u64;
            let mut j = i;
            while j < all.len() && all[j].sender == u {
                let nonce = all[j].nonce;
                let first = j == i;
                let same = !first && nonce == prev_nonce;
                prev_nonce = nonce;
                if same {
                    dups += 1; // same (sender, nonce): the smaller hash was kept
                } else if nonce < next {
                    dups += 1; // already sequenced
                } else if !gap && nonce == next {
                    all.swap(out, j);
                    out += 1;
                    next += 1;
                } else {
                    // the predecessor nonce is not sequenced yet: carry over
                    gap = true;
                    let s = since.get(&all[j].id).copied().unwrap_or(t);
                    if (t.wrapping_sub(s) as usize) >= k_max {
                        dropped += 1;
                    } else {
                        self.carry.push(Carried { tx: all[j].clone(), since: s });
                    }
                }
                j += 1;
            }
            if out > lo {
                self.nonce.insert(u, next);
                runs.push(Run { ticket: ticket(&seed, u), sender: u, lo, hi: out });
            }
            i = j;
        }
        // each sender's transactions are contiguous, in nonce order, at its ticket's position
        runs.sort_unstable_by(|a, c| a.ticket.cmp(&c.ticket).then(a.sender.cmp(&c.sender)));
        let mut ordered: Vec<Tx> = Vec::with_capacity(out);
        for r in &runs {
            ordered.extend(all[r.lo..r.hi].iter().cloned());
        }
        // batches of at most batch_max bytes, chained by digest
        let mut h = Sha256::new();
        h.update(self.batch_dig);
        h.update(t.to_le_bytes());
        let (mut size, mut k) = (0usize, 0u32);
        for tx in &ordered {
            if size > 0 && size + tx.size as usize > batch_max {
                h.update(k.to_le_bytes());
                size = 0;
                k += 1;
            }
            size += tx.size as usize;
            h.update(tx.id.to_le_bytes());
        }
        self.batch_dig = h.finalize().into();
        // release the data of the cut before the previous one
        for (i, ls) in self.lanes.iter_mut().enumerate() {
            let mut hh = ls.freed;
            while hh < self.prev_cut[i] {
                ls.verts[hh as usize] = None;
                if (hh as usize) < ls.certs.len() && hh + 1 < self.prev_cut[i] {
                    ls.certs[hh as usize] = None;
                }
                hh += 1;
            }
            ls.freed = self.prev_cut[i];
        }
        self.prev_cut = b.cut.clone();
        self.vdf.remove(&b.digest());
        self.next_out = t + 1;
        self.stats.carried += self.carry.len();
        self.stats.dropped += dropped;
        self.stats.duplicates += dups;
        let (id, carried) = (self.id, self.carry.len());
        let dig = self.batch_dig;
        if let Some(app) = self.app.as_mut() {
            app.sequenced(id, t, &ordered, &dig, carried, dropped);
        }
    }
}

/// Measurement of the ordering step for the bench tool and the tests.
#[doc(hidden)]
pub mod bench {
    use super::*;
    use crate::{App, Config, Cont, Env, VdfCont};
    use chronoseq_crypto::Mock;
    use chronoseq_gorand::GoRand;
    use std::cell::{Cell, RefCell};
    use std::time::Instant;

    struct NullEnv {
        rng: GoRand,
    }

    impl Env for NullEnv {
        fn now(&self) -> f64 {
            0.0
        }
        fn send(&mut self, _to: usize, _m: Msg) {}
        fn broadcast(&mut self, _m: Msg) {}
        fn after(&mut self, _d: f64, _f: Cont) {}
        fn work(&mut self, _cost: f64, f: Cont) -> Option<Cont> {
            Some(f)
        }
        fn start_vdf(&mut self, _input: Digest, _done: VdfCont) {}
        fn rand(&mut self) -> &mut GoRand {
            &mut self.rng
        }
    }

    struct CountApp {
        n: Rc<Cell<usize>>,
    }

    impl App for CountApp {
        fn proposed(&mut self, _node: usize, _epoch: u32, _view: u32) {}
        fn finalized(&mut self, _node: usize, _epoch: u32, _view: u32, _d: &Digest) {}
        fn sequenced(&mut self, _node: usize, _epoch: u32, txs: &[Tx], _order: &Digest, _carried: usize, _dropped: usize) {
            self.n.set(self.n.get() + txs.len());
        }
    }

    struct PrintApp {
        out: Rc<RefCell<String>>,
    }

    impl App for PrintApp {
        fn proposed(&mut self, _node: usize, _epoch: u32, _view: u32) {}
        fn finalized(&mut self, _node: usize, _epoch: u32, _view: u32, _d: &Digest) {}
        fn sequenced(&mut self, _node: usize, epoch: u32, txs: &[Tx], order: &Digest, carried: usize, dropped: usize) {
            let hex: String = order.iter().map(|b| format!("{:02x}", b)).collect();
            let mut line = format!("order {} {} {} {} {}", epoch, txs.len(), hex, carried, dropped);
            for tx in txs.iter().take(8) {
                line += &format!(" {}:{}", tx.nonce, tx.id);
            }
            line.push('\n');
            self.out.borrow_mut().push_str(&line);
        }
    }

    fn set_vert(nd: &mut Node, lane: usize, h: u32, v: Arc<Vertex>) {
        let ls = &mut nd.lanes[lane];
        while ls.verts.len() <= h as usize {
            ls.verts.push(None);
        }
        ls.verts[h as usize] = Some(v);
    }

    /// Drives the ordering step with transactions that include duplicates, same-nonce
    /// variants, nonce gaps and expiries, and returns what it sequenced (the same
    /// scenario as OrderVectors of the Go implementation, whose output is the reference).
    pub fn order_vectors() -> String {
        let hx = |d: &Digest| -> String { d.iter().map(|b| format!("{:02x}", b)).collect() };
        let out = Rc::new(RefCell::new(String::new()));
        let mut d = [0u8; 32];
        for (i, b) in d.iter_mut().enumerate() {
            *b = (i * 3) as u8;
        }
        let x = vdf_input(77, &d);
        let s = seed(77, &x);
        out.borrow_mut().push_str(&format!("hash {} {} {} {}\n", hx(&x), hx(&s), ticket(&s, 0), ticket(&s, (1u64 << 63) + 12345)));
        let n = 7;
        let cfg = Rc::new(Config { n, f: 2, q: 5, k: 3, batch_max: 4096, lambda: 1, use_vdf: true, perm: (0..n).collect(), ..Config::default() });
        let mut nd = Node::new(0, cfg, Box::new(NullEnv { rng: GoRand::new(1) }), Arc::new(Mock), Some(Box::new(PrintApp { out: out.clone() })));
        let mut rng = GoRand::new(42);
        const SENDERS: usize = 300;
        // next fresh nonce of each sender
        let mut next = vec![0u64; SENDERS];
        // withheld to create nonce gaps; released later or never
        let mut held: Vec<Tx> = Vec::new();
        let mut cut = vec![0u32; n];
        for e in 0..60u32 {
            for i in 0..n {
                let mut txs = Vec::new();
                let k = rng.intn(30);
                for _ in 0..k {
                    let a = rng.intn(SENDERS);
                    let id = rng.uint64();
                    let size = (100 + rng.intn(900)) as u32;
                    let tx = Tx { sender: (a as u64).wrapping_mul(2654435761).wrapping_add(7), nonce: next[a], id, size, client: 0, submit: 0.0, raw: None };
                    next[a] += 1;
                    match rng.intn(20) {
                        // withheld: later nonces of this sender must be carried over
                        0 => held.push(tx),
                        // a second transaction with the same sender and nonce
                        1 => {
                            let mut tx2 = tx.clone();
                            tx2.id = rng.uint64();
                            txs.push(tx);
                            txs.push(tx2);
                        }
                        // the same transaction twice (as through a second lane)
                        2 => {
                            txs.push(tx.clone());
                            txs.push(tx);
                        }
                        _ => txs.push(tx),
                    }
                }
                while !held.is_empty() && rng.intn(2) == 0 {
                    let x = rng.intn(held.len());
                    txs.push(held.remove(x));
                }
                set_vert(&mut nd, i, cut[i], Arc::new(Vertex::new(i as u16, cut[i], [0u8; 32], txs, None)));
                cut[i] += 1;
            }
            let b = Arc::new(Bundle::new(e, [0u8; 32], cut.clone(), vec![[0u8; 32]; n], EndorseCert::default(), 0, 0, [0u8; 32], 0));
            let mut y = [0u8; 32];
            y[0] = e as u8;
            y[1] = (e * 7) as u8;
            nd.order(e, &b, &y);
        }
        out.borrow_mut().push_str(&format!("stats carried={} dropped={} duplicates={} held={}\n", nd.stats.carried, nd.stats.dropped, nd.stats.duplicates, held.len()));
        let text = out.borrow().clone();
        text
    }

    /// The time Algorithm 2 takes per transaction (de-duplication, nonce check, tickets,
    /// sort and batch digests) for epochs of m transactions of 999 senders on 32 lanes:
    /// the best of epochs 5 to 29, in seconds. Also returns the number of transactions
    /// sequenced and the number generated.
    pub fn order_cost(m: usize) -> (f64, usize, usize) {
        let n = 32;
        let cfg = Rc::new(Config { n, f: 10, q: 22, k: 32, batch_max: 128 * 1024, lambda: 1, use_vdf: true, perm: (0..n).collect(), ..Config::default() });
        let count = Rc::new(Cell::new(0));
        let mut nd = Node::new(0, cfg, Box::new(NullEnv { rng: GoRand::new(1) }), Arc::new(Mock), Some(Box::new(CountApp { n: count.clone() })));
        let mut rng = GoRand::new(2);
        let mut nonce = vec![0u64; 999];
        let mut best = 0.0;
        const EPOCHS: usize = 30;
        let mut cut = vec![0u32; n];
        let per = m / n;
        for e in 0..EPOCHS {
            for i in 0..n {
                let mut txs = Vec::with_capacity(per);
                for _ in 0..per {
                    let a = rng.intn(999);
                    txs.push(Tx { sender: (a as u64).wrapping_mul(2654435761).wrapping_add(7), nonce: nonce[a], id: rng.uint64(), size: 512, client: 0, submit: 0.0, raw: None });
                    nonce[a] += 1;
                }
                set_vert(&mut nd, i, cut[i], Arc::new(Vertex::new(i as u16, cut[i], [0u8; 32], txs, None)));
                cut[i] += 1;
            }
            let b = Arc::new(Bundle::new(e as u32, [0u8; 32], cut.clone(), vec![[0u8; 32]; n], EndorseCert::default(), 0, 0, [0u8; 32], 0));
            let mut y = [0u8; 32];
            y[0] = e as u8;
            let t0 = Instant::now();
            nd.order(e as u32, &b, &y);
            let d = t0.elapsed().as_secs_f64() / (per * n) as f64;
            if e >= 5 && (best == 0.0 || d < best) {
                best = d;
            }
        }
        (best, count.get(), EPOCHS * per * n)
    }
}

#[cfg(test)]
mod tests {
    /// Reports the time of the ordering step per transaction for epochs of the sizes that
    /// occur at 20k and 225k tx/s (run with --nocapture).
    #[test]
    fn order_cost() {
        for m in [6480usize, 72900] {
            let (best, got, want) = super::bench::order_cost(m);
            println!("order_per_tx,{},{:.3}", m, best * 1e6);
            assert_eq!(got, want, "sequenced {} of {}", got, want);
        }
    }

    /// The ordering step sequences the same transactions in the same order as the Go
    /// implementation (tests/vectors/order.txt, written by its OrderVectors).
    #[test]
    fn order_matches_go() {
        let want = std::fs::read_to_string(format!("{}/tests/vectors/order.txt", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let got = super::bench::order_vectors();
        for (i, (a, b)) in got.lines().zip(want.lines()).enumerate() {
            assert_eq!(a, b, "line {}", i + 1);
        }
        assert_eq!(got.lines().count(), want.lines().count());
    }
}
