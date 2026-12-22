//! Lanes: micro-blocks (vertices), acknowledgments and availability certificates.

use crate::Node;
use chronoseq_types::signbytes::ack_bytes;
use chronoseq_types::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

/// What a node knows about one lane.
#[derive(Default)]
pub(crate) struct LaneState {
    /// By height; none if not stored.
    pub(crate) verts: Vec<Option<Arc<Vertex>>>,
    /// By height; none if unknown.
    pub(crate) certs: Vec<Option<Arc<Cert>>>,
    /// Digest of the acknowledged vertex at each height.
    digs: Vec<Digest>,
    /// Heights below are stored and acknowledged.
    next_ack: u32,
    /// Number of certified vertices known.
    pub(crate) tip: u32,
    pending: HashMap<u32, Arc<Vertex>>,
    /// Rate limit: time until which the lane has used its share.
    budget: f64,
    /// Heights below have been sequenced and released.
    pub(crate) freed: u32,
}

impl LaneState {
    pub(crate) fn vert(&self, h: u32) -> Option<&Arc<Vertex>> {
        self.verts.get(h as usize).and_then(|v| v.as_ref())
    }

    pub(crate) fn cert(&self, h: u32) -> Option<&Arc<Cert>> {
        self.certs.get(h as usize).and_then(|c| c.as_ref())
    }

    fn set_vert(&mut self, h: u32, v: Arc<Vertex>) {
        while h as usize >= self.verts.len() {
            self.verts.push(None);
        }
        self.verts[h as usize] = Some(v);
    }
}

pub(crate) struct AckSet {
    digest: Digest,
    signers: Bitmap,
    sigs: Vec<Sig>,
    from: Vec<usize>,
    done: bool,
}

#[derive(Default)]
pub(crate) struct OwnLane {
    pend: Vec<Tx>,
    pend_bytes: usize,
    timer_set: bool,
    height: u32,
    parent: Digest,
    acks: HashMap<u32, Rc<RefCell<AckSet>>>,
}

impl Node {
    /// Called when a client transaction reaches this node, which thereby becomes its
    /// ingress node.
    pub fn on_client_tx(&mut self, tx: Tx) {
        self.own.pend_bytes += tx.size as usize;
        self.own.pend.push(tx);
        if self.own.pend_bytes >= self.cfg.mb_bytes {
            self.seal();
            return;
        }
        if !self.own.timer_set {
            self.own.timer_set = true;
            self.seal_timer();
        }
    }

    fn seal_timer(&mut self) {
        let h = self.own.height;
        let d = self.cfg.mb_timeout;
        self.env.after(
            d,
            Box::new(move |n: &mut Node| {
                if n.own.height == h && !n.own.pend.is_empty() {
                    n.seal();
                }
            }),
        );
    }

    /// Turns the pending transactions into the next vertex of the node's lane and sends it
    /// directly to all nodes.
    fn seal(&mut self) {
        let mb = self.cfg.mb_bytes;
        // a micro-block holds at most mb_bytes; the rest stays for the next one
        let (mut cut, mut bytes) = (0usize, 0usize);
        while cut < self.own.pend.len() && (cut == 0 || bytes + self.own.pend[cut].size as usize <= mb) {
            bytes += self.own.pend[cut].size as usize;
            cut += 1;
        }
        let rest = self.own.pend.split_off(cut);
        let txs = std::mem::replace(&mut self.own.pend, rest);
        self.own.pend_bytes -= bytes;
        self.own.timer_set = false;

        let mut payload = None;
        if !txs.is_empty() && txs[0].raw.is_some() {
            let mut p = Vec::with_capacity(bytes);
            for t in &txs {
                if let Some(r) = &t.raw {
                    p.extend_from_slice(r);
                }
            }
            payload = Some(p);
        }
        let v = Arc::new(Vertex::new(self.id as u16, self.own.height, self.own.parent, txs, payload));
        let d = v.digest();
        let id = self.id;
        let ls = &mut self.lanes[id];
        ls.set_vert(v.height, v.clone());
        ls.digs.push(d);
        ls.next_ack = v.height + 1;
        let mut acks = AckSet { digest: d, signers: Bitmap::new(self.cfg.n), sigs: Vec::new(), from: Vec::new(), done: false };
        acks.signers.set(id);
        acks.sigs.push(self.cr.sign(id, &ack_bytes(v.lane, v.height, &d)));
        acks.from.push(id);
        self.own.acks.insert(v.height, Rc::new(RefCell::new(acks)));
        self.own.height += 1;
        self.own.parent = d;
        self.bcast(Msg::Vertex(v.clone()));
        if !self.own.pend.is_empty() {
            if self.own.pend_bytes >= mb {
                self.seal();
            } else {
                self.own.timer_set = true;
                self.seal_timer();
            }
        }
        self.maybe_certify(v.height);
    }

    /// Stores and acknowledges a vertex received from its lane's owner. A node acknowledges
    /// (i, h) only if it stores the vertex, has acknowledged its parent, has acknowledged no
    /// other vertex at (i, h), and the lane is within its rate limit. Client signatures are
    /// checked by the driver.
    pub(crate) fn on_vertex(&mut self, from: usize, v: &Arc<Vertex>) {
        if v.lane as usize != from || from == self.id {
            return;
        }
        let lane = v.lane as usize;
        let next_ack = self.lanes[lane].next_ack;
        if v.height < next_ack {
            return; // duplicate, or a second vertex at an acknowledged height
        }
        if v.height > next_ack {
            self.lanes[lane].pending.entry(v.height).or_insert_with(|| v.clone());
            return;
        }
        self.accept_vertex(lane, v);
        loop {
            let na = self.lanes[lane].next_ack;
            let nx = match self.lanes[lane].pending.remove(&na) {
                Some(x) => x,
                None => break,
            };
            if !self.accept_vertex(lane, &nx) {
                break;
            }
        }
    }

    fn accept_vertex(&mut self, lane: usize, v: &Arc<Vertex>) -> bool {
        let h = v.height;
        if h > 0 && v.parent != self.lanes[lane].digs[(h - 1) as usize] {
            return false;
        }
        let d = v.digest();
        {
            let ls = &mut self.lanes[lane];
            if let Some(c) = ls.cert(h) {
                if c.digest != d {
                    return false; // a different vertex is certified at this height
                }
            }
            if ls.vert(h).is_none() {
                ls.set_vert(h, v.clone());
            }
            ls.digs.push(d);
            ls.next_ack = h + 1;
        }
        let ack = Arc::new(AckMsg { lane: v.lane, height: h, digest: d, sig: self.cr.sign(self.id, &ack_bytes(v.lane, h, &d)) });
        let mut wait = 0.0;
        if let Some(down) = &self.cfg.down {
            // rate limit R_max = B/(n-1) of this receiver's downlink
            let now = self.env.now();
            let rmax = down[self.id] / ((self.cfg.n - 1) as f64);
            let burst = self.cfg.rate_burst;
            let ls = &mut self.lanes[lane];
            if ls.budget < now - burst {
                ls.budget = now - burst;
            }
            ls.budget += (v.payload_bytes() as f64) / rmax;
            if ls.budget > now {
                wait = ls.budget - now;
            }
        }
        let owner = v.lane as usize;
        if wait > 0.0 {
            self.env.after(wait, Box::new(move |n: &mut Node| n.send(owner, Msg::Ack(ack))));
        } else {
            self.send(owner, Msg::Ack(ack));
        }
        if self.missing && v.lane as usize == self.miss_lane && h == self.miss_h {
            self.try_order();
        }
        true
    }

    /// Collects acknowledgments of the node's own vertices. Signatures are not checked one
    /// by one: the aggregate of q of them is verified once.
    pub(crate) fn on_ack(&mut self, from: usize, m: &Arc<AckMsg>) {
        if m.lane as usize != self.id {
            return;
        }
        let acks = match self.own.acks.get(&m.height) {
            Some(a) => a.clone(),
            None => return,
        };
        {
            let mut a = acks.borrow_mut();
            if a.done || a.digest != m.digest || a.signers.has(from) {
                return;
            }
            a.signers.set(from);
            a.sigs.push(m.sig);
            a.from.push(from);
        }
        self.maybe_certify(m.height);
    }

    fn maybe_certify(&mut self, h: u32) {
        let acks = match self.own.acks.get(&h) {
            Some(a) => a.clone(),
            None => return,
        };
        let k = {
            let a = acks.borrow();
            if a.done || a.sigs.len() < self.cfg.q {
                return;
            }
            a.sigs.len()
        };
        acks.borrow_mut().done = true;
        let cost = self.cfg.costs.agg_verify + self.cfg.costs.agg_per_sig * (k as f64);
        self.work(cost, move |n: &mut Node| {
            let cert = {
                let mut a = acks.borrow_mut();
                let msg = ack_bytes(n.id as u16, h, &a.digest);
                let mut agg = n.cr.aggregate(&a.sigs);
                if !n.cr.verify_common(&a.from, &msg, &agg) {
                    // a faulty node sent a bad acknowledgment: keep the valid ones and wait for more
                    let mut sigs = Vec::new();
                    let mut from = Vec::new();
                    let mut bm = Bitmap::new(n.cfg.n);
                    for (i, &j) in a.from.iter().enumerate() {
                        if n.cr.verify(j, &msg, &a.sigs[i]) {
                            sigs.push(a.sigs[i]);
                            from.push(j);
                            bm.set(j);
                        }
                    }
                    a.sigs = sigs;
                    a.from = from;
                    a.signers = bm;
                    a.done = false;
                    if a.sigs.len() < n.cfg.q {
                        return;
                    }
                    a.done = true;
                    agg = n.cr.aggregate(&a.sigs);
                }
                Arc::new(Cert { lane: n.id as u16, height: h, digest: a.digest, signers: a.signers.clone(), sig: agg })
            };
            n.own.acks.remove(&h);
            n.bcast(Msg::Cert(cert.clone()));
            n.store_cert(&cert);
        });
    }

    /// Records an availability certificate (already verified).
    pub(crate) fn store_cert(&mut self, c: &Arc<Cert>) {
        let ls = &mut self.lanes[c.lane as usize];
        if c.height < ls.freed {
            return;
        }
        let h = c.height as usize;
        while h >= ls.certs.len() {
            ls.certs.push(None);
        }
        if ls.certs[h].is_some() {
            return;
        }
        ls.certs[h] = Some(c.clone());
        let lost = match ls.vert(c.height) {
            Some(v) => v.digest() != c.digest,
            None => false,
        };
        if lost {
            // we hold a vertex that lost against the certified one
            ls.verts[h] = None;
        }
        if c.height.wrapping_add(1) > ls.tip {
            ls.tip = c.height.wrapping_add(1);
            self.tips_advanced();
        }
    }

    /// Reports whether the node holds the certificate of (lane, h) with digest d.
    pub(crate) fn known_cert(&self, lane: usize, h: u32, d: &Digest) -> bool {
        matches!(self.lanes[lane].cert(h), Some(c) if c.digest == *d)
    }

    /// Verifies and stores a certificate that came attached to another message, if it is
    /// news. Returns false if the certificate is invalid.
    pub fn learn_cert(&mut self, c: &Arc<Cert>) -> bool {
        let n = self.cfg.n;
        if c.lane as usize >= n {
            return false;
        }
        if self.known_cert(c.lane as usize, c.height, &c.digest) {
            return true;
        }
        if c.signers.count() < self.cfg.q || !self.cr.verify_common(&c.signers.members(n), &ack_bytes(c.lane, c.height, &c.digest), &c.sig) {
            return false;
        }
        let cost = self.cfg.costs.agg_verify;
        self.work(cost, |_| {}); // account for the verification
        self.store_cert(c);
        true
    }

    /// The certificates of the node's tips above the cut `base`.
    pub fn tip_certs(&self, base: &[u32]) -> Vec<Arc<Cert>> {
        let mut out = Vec::new();
        for (i, ls) in self.lanes.iter().enumerate() {
            if ls.tip > base[i] {
                if let Some(c) = ls.cert(ls.tip - 1) {
                    out.push(c.clone());
                }
            }
        }
        out
    }

    // -----------------------------------------------------------------------
    // Fetching vertices that a cut includes but this node does not store
    // -----------------------------------------------------------------------

    pub(crate) fn request_vertex(&mut self, lane: usize, h: u32) {
        // any node that acknowledged a later certified vertex stores this one
        let c = {
            let ls = &self.lanes[lane];
            let mut found = None;
            let mut hh = h as usize;
            while hh < ls.certs.len() {
                if let Some(c) = &ls.certs[hh] {
                    found = Some(c.clone());
                    break;
                }
                hh += 1;
            }
            found
        };
        let c = match c {
            Some(c) => c,
            None => return,
        };
        let mem = c.signers.members(self.cfg.n);
        let first = self.env.rand().intn(mem.len());
        let mut to = mem[first];
        if to == self.id {
            // another signer, chosen at random
            let k = self.env.rand().intn(mem.len() - 1) + 1;
            to = if self.cfg.as_reference { mem[k % mem.len()] } else { mem[(first + k) % mem.len()] };
        }
        self.stats.fetches += 1;
        self.send(to, Msg::VertexReq(Arc::new(VertexReq { lane: lane as u16, height: h })));
    }

    pub(crate) fn on_vertex_req(&mut self, from: usize, m: &Arc<VertexReq>) {
        if m.lane as usize >= self.cfg.n {
            return;
        }
        let ls = &self.lanes[m.lane as usize];
        if let Some(v) = ls.vert(m.height) {
            let resp = VertexResp { v: v.clone(), c: ls.cert(m.height).cloned() };
            self.send(from, Msg::VertexResp(Arc::new(resp)));
        }
    }

    pub(crate) fn on_vertex_resp(&mut self, m: &Arc<VertexResp>) {
        let v = &m.v;
        if v.lane as usize >= self.cfg.n {
            return;
        }
        let lane = v.lane as usize;
        {
            let ls = &self.lanes[lane];
            if ls.vert(v.height).is_some() || v.height < ls.freed {
                return;
            }
        }
        let d = v.digest();
        let known = self.lanes[lane].cert(v.height).map(|c| c.digest == d);
        let ok = if let Some(same) = known {
            same
        } else {
            match &m.c {
                Some(mc) if mc.digest == d && mc.lane == v.lane && mc.height == v.height => self.learn_cert(mc),
                _ => {
                    let ls = &self.lanes[lane];
                    match ls.vert(v.height.wrapping_add(1)) {
                        // ancestor of a certified vertex
                        Some(nx) if ls.cert(v.height.wrapping_add(1)).is_some() => nx.parent == d,
                        _ => false,
                    }
                }
            }
        };
        if !ok {
            return;
        }
        self.lanes[lane].set_vert(v.height, v.clone());
        self.try_order();
    }
}
