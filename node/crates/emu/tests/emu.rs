use chronoseq_core::{Behavior, Node};
use chronoseq_emu::adversary::{Coalition, Equivocate, Hide, Withhold};
use chronoseq_emu::experiments::{byz_cases, veto_post};
use chronoseq_emu::{measured_costs, run, Params, RunResult, Sim};
use chronoseq_types::Tx;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

fn small(n: usize, seed: i64) -> Params {
    Params { n, seed, load_tps: 400.0, duration: 8.0, drain: 8.0, costs: measured_costs(n), ..Params::default() }
}

fn check(name: &str, r: &RunResult) {
    assert!(r.mismatch == 0, "{}: {} honest nodes disagree", name, r.mismatch);
    assert!(r.included == 1.0, "{}: only {:.4} of the transactions were sequenced", name, r.included);
}

#[test]
fn benign() {
    for n in [4usize, 7, 10, 32] {
        let (r, s) = run(small(n, 1));
        s.close();
        check(&format!("n={}", n), &r);
        assert!(r.view_epochs == 0, "n={}: {} view changes in a benign run", n, r.view_epochs);
        assert!(r.p50 >= 0.9 && r.p50 <= 1.6, "n={}: implausible median latency {:.3}", n, r.p50);
    }
}

#[test]
fn deterministic() {
    let (a, sa) = run(small(7, 3));
    let (b, sb) = run(small(7, 3));
    assert!(a.p50 == b.p50 && a.events == b.events, "two runs with one seed differ: {} vs {}", a.p50, b.p50);
    assert_eq!(sa.final_digests(), sb.final_digests());
}

// Heavy jitter and delay spikes: delays exceed Delta, so views may fail, but honest nodes
// must still agree and every transaction must be sequenced.
#[test]
fn jitter_stress() {
    for seed in 1..=4 {
        let mut p = small(10, seed);
        p.jitter_sigma = 0.5;
        p.spike_prob = 0.05;
        p.spike_ms = 80.0;
        p.drain = 15.0;
        let (r, s) = run(p);
        s.close();
        check(&format!("seed={}", seed), &r);
    }
}

#[test]
fn withhold() {
    for seed in 1..=3 {
        let mut p = small(10, seed);
        p.byz_count = 3;
        p.drain = 15.0;
        p.behavior = Some(Arc::new(|_s: &Sim, _id: usize| Rc::new(Withhold) as Rc<dyn Behavior>));
        let (r, s) = run(p);
        s.close();
        check(&format!("seed={}", seed), &r);
        assert!(r.view_epochs > 0, "seed={}: withholding leaders caused no view change", seed);
    }
}

#[test]
fn equivocate() {
    let mut seen = 0;
    for n in [7usize, 10, 16] {
        for seed in 1..=4 {
            let mut p = small(n, seed);
            p.byz_count = (n - 1) / 3;
            p.duration = 15.0;
            p.drain = 15.0;
            p.behavior = Some(Arc::new(|s: &Sim, _id: usize| s.shared_state("eq", || Equivocate::new(s)) as Rc<dyn Behavior>));
            let (r, s) = run(p);
            check(&format!("n={} seed={}", n, seed), &r);
            seen += s.shared::<Equivocate>("eq").unwrap().seen.get();
            s.close();
        }
    }
    assert!(seen > 0, "no leader equivocated");
}

// A leader that hides its bundle from f honest nodes must not disturb the next epoch:
// those nodes endorse from the commit certificate, and no view change is needed.
#[test]
fn hidden_bundle() {
    let (mut hidden, mut lagged) = (0, 0);
    for n in [7usize, 10, 16] {
        for seed in 1..=4 {
            let mut p = small(n, seed);
            p.byz_count = (n - 1) / 3;
            p.duration = 15.0;
            p.drain = 15.0;
            p.behavior = Some(Arc::new(|s: &Sim, _id: usize| s.shared_state("hide", || Hide::new(s)) as Rc<dyn Behavior>));
            let (r, s) = run(p);
            let name = format!("n={} seed={}", n, seed);
            check(&name, &r);
            assert!(r.view_epochs == 0, "{}: {} epochs needed a view change", name, r.view_epochs);
            hidden += s.shared::<Hide>("hide").unwrap().hidden.get();
            for i in 0..n {
                lagged += s.node(i).borrow().stats.lag_endorses;
            }
            s.close();
        }
    }
    assert!(hidden > 0 && lagged > 0, "hidden bundles: {}, endorsements before the bundle: {}", hidden, lagged);
    println!("hidden bundles: {}, endorsements before the bundle: {}", hidden, lagged);
}

// The veto-seeking coalition must not bias epochs that start with an honest leader, and
// with r faulty leaders its success stays within 1 - 2^-(r+1).
#[test]
fn veto_bound() {
    let (mut ep, mut good, mut late) = ([0.0f64; 4], [0.0f64; 4], [0.0f64; 4]);
    // more seeds for a tighter estimate
    let seeds: i64 = std::env::var("VETO_SEEDS").ok().and_then(|v| v.parse().ok()).filter(|v| *v > 0).unwrap_or(6);
    for seed in 1..=seeds {
        let mut p = small(10, seed);
        p.byz_count = 3;
        p.duration = 60.0;
        p.load_tps = 100.0;
        p.drain = 10.0;
        p.behavior = Some(Arc::new(|s: &Sim, _id: usize| s.shared_state("coal", || Coalition::new(s, 1.0, 0)) as Rc<dyn Behavior>));
        let (r, s) = run(p);
        check(&format!("seed={}", seed), &r);
        for (k, v) in veto_post(&s, &r) {
            if let Some(i) = k.strip_prefix("epochs_r") {
                ep[i.parse::<usize>().unwrap()] += v;
            } else if let Some(i) = k.strip_prefix("good_r") {
                good[i.parse::<usize>().unwrap()] += v;
            } else if let Some(i) = k.strip_prefix("late_r") {
                late[i.parse::<usize>().unwrap()] += v;
            }
        }
        s.close();
    }
    println!("epochs by leading faulty leaders: {:?}, good seeds: {:?}, finalized after the first honest-led view: {:?}", ep, good, late);
    assert!(late.iter().sum::<f64>() == 0.0, "a view with an honest leader failed: {:?}", late);
    let f = good[0] / ep[0];
    assert!((0.42..=0.58).contains(&f), "honest-led epochs are biased: {:.3}", f);
    assert!(ep[1] >= 50.0, "too few epochs with one faulty leader: {}", ep[1]);
    let f = good[1] / ep[1];
    assert!((0.60..=0.84).contains(&f), "one informed veto should give about 3/4: {:.3}", f);
}

// Duplicate submissions, same-nonce variants and nonce gaps.
#[test]
fn dedup_and_carry_over() {
    let mut p = small(7, 2);
    p.load_tps = 0.0;
    p.k = 8;
    let n = p.n;
    let seqs: Arc<Mutex<HashMap<usize, Vec<u64>>>> = Arc::new(Mutex::new(HashMap::new()));
    let hook = seqs.clone();
    p.on_seq = Some(Arc::new(move |node: usize, _epoch: u32, txs: &[Tx]| hook.lock().unwrap().entry(node).or_default().extend(txs.iter().map(|t| t.id))));
    let s = Sim::new(p);
    s.start();
    let tx = |sender: u64, nonce: u64, id: u64| Tx { sender, nonce, id, size: 512, client: -1, submit: 0.0, raw: None };
    let at = |t: f64, node: usize, x: Tx| s.at_node(t, node, move |n: &mut Node| n.on_client_tx(x));
    // sender 1: the same transaction through three ingress nodes
    for nd in [0, 1, 2] {
        at(1.0, nd, tx(1, 0, 100));
    }
    // sender 2: two variants of nonce 0; the smaller hash must win everywhere
    at(1.0, 3, tx(2, 0, 900));
    at(1.0, 4, tx(2, 0, 800));
    // sender 3: nonce 1 arrives 0.8 s before nonce 0 and is carried over
    at(1.0, 5, tx(3, 1, 301));
    at(1.8, 6, tx(3, 0, 300));
    // sender 4: nonce 1 without nonce 0 expires after K epochs
    at(1.0, 0, tx(4, 1, 401));
    // sender 5: three nonces through three nodes, out of order
    at(1.0, 1, tx(5, 2, 502));
    at(1.0, 2, tx(5, 0, 500));
    at(1.0, 3, tx(5, 1, 501));
    s.run_until(12.0);
    let seqs = seqs.lock().unwrap();
    let reference = seqs.get(&0).cloned().unwrap_or_default();
    assert!(!reference.is_empty(), "nothing was sequenced");
    for nd in 1..n {
        assert_eq!(seqs.get(&nd), Some(&reference), "node {} differs from node 0", nd);
    }
    let count = |id: u64| reference.iter().filter(|x| **x == id).count();
    let pos = |id: u64| reference.iter().position(|x| *x == id).unwrap();
    for id in [100u64, 800, 300, 301, 500, 501, 502] {
        assert_eq!(count(id), 1, "transaction {} sequenced {} times", id, count(id));
    }
    for id in [900u64, 401] {
        assert_eq!(count(id), 0, "transaction {} must not be sequenced", id);
    }
    assert!(pos(300) < pos(301) && pos(501) == pos(500) + 1 && pos(502) == pos(501) + 1, "nonce order or contiguity violated: {:?}", reference);
    assert_eq!(s.node(0).borrow().stats.dropped, 1, "expected one expired transaction");
    s.close();
}

// With the measured verification costs of 32 nodes, a view whose leader is honest must not
// fail while a coalition forces view changes: proposals are stamped on receipt and the
// new-view set is verified as two aggregates.
#[test]
fn honest_views_under_coalition() {
    for c in byz_cases("byz_veto").unwrap() {
        if c.extra != "A=1" {
            continue;
        }
        for seed in 1..=2 {
            let mut p = c.p.clone();
            p.seed = seed;
            p.duration = 15.0;
            let name = format!("f={} seed={}", p.byz_count, seed);
            let (r, s) = run(p);
            check(&name, &r);
            assert!(r.view_epochs > 0, "{}: the coalition forced no view change", name);
            for (k, v) in veto_post(&s, &r) {
                assert!(!(k.starts_with("late_") && v > 0.0), "{}: {} epochs finalized after their first view with an honest leader ({})", name, v, k);
            }
            s.close();
        }
    }
}
