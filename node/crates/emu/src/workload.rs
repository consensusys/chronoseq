//! The open-loop client workload.

use crate::{Ev, SimCore};
use chronoseq_types::Tx;

fn mix64(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

const BURST: usize = 20;

impl SimCore {
    /// Places the clients as sim/core.py does: client c lives in region c mod 3 and has a
    /// fixed home (ingress) node in that region.
    pub(crate) fn init_workload(&mut self) {
        let clients = self.p.clients;
        let mut reg_nodes: [Vec<usize>; 3] = [Vec::new(), Vec::new(), Vec::new()];
        for i in 0..self.p.n {
            reg_nodes[self.region[i]].push(i);
        }
        self.home = vec![0; clients];
        self.creg = vec![0; clients];
        self.nonce_of = vec![0; clients];
        for c in 0..clients {
            let r = c % 3;
            self.creg[c] = r;
            self.home[c] = reg_nodes[r][(mix64(c as u64 + 12345) % reg_nodes[r].len() as u64) as usize];
        }
        if self.p.workload == "zipf" {
            let w: Vec<f64> = (0..clients).map(|i| 1.0 / ((i + 1) as f64).powf(1.2)).collect();
            let mut sum = 0.0;
            for x in &w {
                sum += x;
            }
            self.zipf_cdf = vec![0.0; clients];
            let mut acc = 0.0;
            for i in 0..clients {
                acc += w[i] / sum;
                self.zipf_cdf[i] = acc;
            }
        }
    }

    fn pick_client(&mut self) -> usize {
        let clients = self.p.clients;
        match self.p.workload.as_str() {
            "zipf" => {
                let x = self.wl_rng.float64();
                return self.zipf_cdf.partition_point(|&v| v < x) % clients;
            }
            "defi" => {
                if self.wl_rng.float64() < 0.8 {
                    let mut top = clients / 20;
                    if top < 1 {
                        top = 1;
                    }
                    return self.wl_rng.intn(top);
                }
            }
            _ => {}
        }
        self.wl_rng.intn(clients)
    }

    /// Creates one transaction of client c at the current time and delivers it to its
    /// ingress node after the access delay.
    pub(crate) fn submit(&mut self, c: usize, at: f64) {
        self.tx_seq += 1;
        let tx = Tx { sender: c as u64, nonce: self.nonce_of[c], id: self.wl_rng.uint64(), size: self.p.tx_bytes as u32, client: c as i32, submit: at, raw: None };
        self.nonce_of[c] += 1;
        let ing = self.home[c];
        if at >= self.p.warmup && at <= self.p.duration - 0.5 {
            self.m.submitted += 1;
            self.m.sub_node[ing] += 1;
        }
        let base = self.one_way[self.creg[c]][self.region[ing]] + self.p.access_ms / 1000.0;
        let t = at + self.sample_delay(base);
        self.at(t, Ev::ClientTx { node: ing, tx });
    }

    /// Schedules the open-loop arrivals.
    pub(crate) fn start_workload(&mut self) {
        if self.p.load_tps <= 0.0 {
            return;
        }
        if self.p.workload == "defi" {
            let t = self.wl_rng.exp_float64() * BURST as f64 / self.p.load_tps;
            self.at(t, Ev::DefiBurst);
            return;
        }
        let t = self.wl_rng.exp_float64() / self.p.load_tps;
        self.at(t, Ev::NextArrival);
    }

    pub(crate) fn next_arrival(&mut self) {
        if self.now > self.p.duration {
            return;
        }
        let c = self.pick_client();
        let now = self.now;
        self.submit(c, now);
        let t = self.now + self.wl_rng.exp_float64() / self.p.load_tps;
        self.at(t, Ev::NextArrival);
    }

    pub(crate) fn defi_burst(&mut self) {
        if self.now > self.p.duration {
            return;
        }
        for _ in 0..BURST {
            let at = self.now + self.wl_rng.float64() * 0.02;
            let c = self.pick_client();
            self.at(at, Ev::DefiSubmit(c));
        }
        let t = self.now + self.wl_rng.exp_float64() * BURST as f64 / self.p.load_tps;
        self.at(t, Ev::DefiBurst);
    }
}
