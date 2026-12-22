//! The named experiments of the paper and their CSV output.

use crate::adversary::{good, Coalition, Equivocate, Hide, Withhold};
use crate::{measured_costs, run, Params, RunResult, Sim};
use chronoseq_gorand::{format_g, format_g_shortest};
use chronoseq_types::FRAME_BYTES;
use std::collections::{BTreeMap, VecDeque};
use std::io::Write;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub type PostFn = Arc<dyn Fn(&Sim, &RunResult) -> BTreeMap<String, f64> + Send + Sync>;

/// One configuration of an experiment.
#[derive(Clone)]
pub struct Case {
    /// How the run is configured (see the experiments below).
    pub mode: String,
    /// Experiment-specific label.
    pub extra: String,
    pub p: Params,
    /// Extra measurements.
    pub post: Option<PostFn>,
}

fn case(mode: &str, extra: String, p: Params, post: Option<PostFn>) -> Case {
    Case { mode: mode.to_string(), extra, p, post }
}

/// Makes the emulation follow the assumptions of the timing simulator in sim/: only
/// payload bytes are charged (with its 512-byte vertex header), CPU time is free, and
/// leaders rotate in index order.
pub fn ideal(mut p: Params) -> Params {
    p.ctrl_bytes = false;
    p.cores = 0;
    p.round_robin = true;
    p.rate_limit = false;
    p.vertex_pad = 512 - 42 - FRAME_BYTES;
    p
}

/// Loads of the capacity experiment (Fig. 3 of the paper).
pub const LOADS: [f64; 10] = [2500.0, 5000.0, 7500.0, 10000.0, 25000.0, 50000.0, 100000.0, 150000.0, 200000.0, 225000.0];

pub fn cases(name: &str) -> Result<Vec<Case>, String> {
    let mut cs = Vec::new();
    let base = Params::default();
    match name {
        "validate_n" => {
            // latency by committee size at 20k tx/s: the simulator's assumptions, then with
            // control bytes, then with CPU time on 16 cores
            for n in [8usize, 16, 32, 64, 128] {
                let mut p = base.clone();
                p.n = n;
                p.costs = measured_costs(n);
                cs.push(case("ideal", String::new(), ideal(p.clone()), None));
                let mut q = p.clone();
                q.cores = 0;
                cs.push(case("ctrl", String::new(), q, None));
                cs.push(case("full", String::new(), p, None));
            }
        }
        "validate_load" => {
            for l in LOADS {
                let mut p = base.clone();
                p.load_tps = l;
                p.duration = 8.0;
                p.warmup = 2.0;
                p.drain = 6.0;
                cs.push(case("ideal", String::new(), ideal(p.clone()), None));
                cs.push(case("full", String::new(), p, None));
            }
        }
        "smoke" => {
            let mut p = base.clone();
            p.n = 8;
            p.load_tps = 2000.0;
            p.duration = 6.0;
            p.costs = measured_costs(8);
            cs.push(case("full", String::new(), p, None));
        }
        _ => {
            if let Some(more) = byz_cases(name).or_else(|| more_cases(name)) {
                return Ok(more);
            }
            return Err(format!("unknown experiment \"{}\"", name));
        }
    }
    Ok(cs)
}

pub fn byz_cases(name: &str) -> Option<Vec<Case>> {
    let mut cs = Vec::new();
    let base = Params::default();
    match name {
        "byz_withhold" => {
            // faulty nodes neither propose, acknowledge, vote nor endorse (sim/: exp_withhold)
            for f in [0usize, 1, 4, 7, 10] {
                let mut p = base.clone();
                p.duration = 15.0;
                p.byz_count = f;
                p.behavior = Some(Arc::new(|_s: &Sim, _id: usize| Rc::new(Withhold) as Rc<dyn chronoseq_core::Behavior>));
                cs.push(case("withhold", String::new(), p, None));
            }
        }
        "byz_equivocate" => {
            for f in [4usize, 10] {
                let mut p = base.clone();
                p.duration = 30.0;
                p.load_tps = 2000.0;
                p.byz_count = f;
                p.mb_timeout = 0.2;
                p.behavior = Some(Arc::new(|s: &Sim, _id: usize| s.shared_state("eq", || Equivocate::new(s)) as Rc<dyn chronoseq_core::Behavior>));
                let post: PostFn = Arc::new(|s: &Sim, _r: &RunResult| {
                    let mut out = BTreeMap::new();
                    out.insert("equivocations".to_string(), s.shared::<Equivocate>("eq").map_or(0, |e| e.seen.get()) as f64);
                    out
                });
                cs.push(case("equivocate", String::new(), p, Some(post)));
            }
        }
        "byz_hide" => {
            // faulty leaders show their bundle to q-f honest nodes only (see Hide)
            for f in [4usize, 10] {
                let mut p = base.clone();
                p.duration = 30.0;
                p.load_tps = 2000.0;
                p.byz_count = f;
                p.mb_timeout = 0.2;
                p.behavior = Some(Arc::new(|s: &Sim, _id: usize| s.shared_state("hide", || Hide::new(s)) as Rc<dyn chronoseq_core::Behavior>));
                let post: PostFn = Arc::new(|s: &Sim, _r: &RunResult| {
                    let n = s.core().p.n;
                    let mut lag = 0;
                    for i in 0..n {
                        lag += s.node(i).borrow().stats.lag_endorses;
                    }
                    let mut out = BTreeMap::new();
                    out.insert("hidden".to_string(), s.shared::<Hide>("hide").map_or(0, |h| h.hidden.get()) as f64);
                    out.insert("lag_endorses".to_string(), lag as f64);
                    out
                });
                cs.push(case("hide", String::new(), p, Some(post)));
            }
        }
        "byz_veto" => {
            // A is the coalition's speedup over honest VDF evaluation; TVDF = 0.75 s tolerates A_max = 1.
            // A = 0.5: slower than honest nodes; A = 1: as assumed; A = 4: the timing condition fails.
            // A = 1e9: the coalition learns a candidate's seed at once, as it would if the
            // seed were a plain hash of the bundle.
            for f in [4usize, 10] {
                for a in [0.5, 1.0, 2.0, 4.0, 1e9] {
                    let mut p = base.clone();
                    p.duration = 40.0;
                    p.load_tps = 1000.0;
                    p.byz_count = f;
                    p.mb_timeout = 0.2;
                    p.behavior = Some(Arc::new(move |s: &Sim, _id: usize| s.shared_state("coal", || Coalition::new(s, a, 16)) as Rc<dyn chronoseq_core::Behavior>));
                    let post: PostFn = Arc::new(veto_post);
                    cs.push(case("veto", format!("A={}", format_g_shortest(a)), p, Some(post)));
                }
            }
        }
        _ => return None,
    }
    Some(cs)
}

/// Counts, for the epochs that start with r consecutive faulty leaders, how often the
/// finalized seed satisfies the coalition's predicate. Theorem 3(b) and Proposition 1
/// bound this frequency by 1 - 2^-(r+1).
pub fn veto_post(s: &Sim, _r: &RunResult) -> BTreeMap<String, f64> {
    let mut out: BTreeMap<String, f64> = BTreeMap::new();
    let (n, cfg) = {
        let c = s.core();
        (c.p.n, c.cfg.clone())
    };
    for (t, d) in s.final_digests() {
        if t == 0 {
            continue;
        }
        let mut k = 0;
        while k < n && s.is_byz(cfg.leader(t, k as u32)) {
            k += 1;
        }
        // finalized later than the first view with an honest leader (Theorem 2 excludes it)
        let late = s.final_view(t) as usize > k;
        if k > 3 {
            k = 3;
        }
        *out.entry(format!("epochs_r{}", k)).or_insert(0.0) += 1.0;
        *out.entry(format!("late_r{}", k)).or_insert(0.0) += 0.0;
        if late {
            *out.entry(format!("late_r{}", k)).or_insert(0.0) += 1.0;
        }
        if good(t, &d) {
            *out.entry(format!("good_r{}", k)).or_insert(0.0) += 1.0;
        }
    }
    let coal = s.shared::<Coalition>("coal");
    let tried: usize = coal.as_ref().map_or(0, |c| c.tried.borrow().values().sum());
    out.insert("candidates".to_string(), tried as f64);
    out.insert("ground".to_string(), coal.map_or(0, |c| c.ground.get()) as f64);
    out
}

pub fn more_cases(name: &str) -> Option<Vec<Case>> {
    let mut cs = Vec::new();
    let base = Params::default();
    match name {
        "novdf" => {
            // the same protocol with a hash instead of the VDF: what the VDF adds to latency
            for vdf in [true, false] {
                let mut p = base.clone();
                p.use_vdf = vdf;
                cs.push(case(if vdf { "vdf" } else { "hash" }, String::new(), p, None));
            }
        }
        "hetero" => {
            // mixed bandwidth: `slow` of the 32 nodes have 100 Mbps links, the others 1 Gbps.
            // f = 10: up to f slow nodes can be outvoted, more cannot.
            for load in [20000.0, 50000.0] {
                for slow in [0usize, 5, 10, 11, 16] {
                    let mut p = base.clone();
                    p.load_tps = load;
                    p.duration = 12.0;
                    p.drain = 8.0;
                    p.per_node = true;
                    // slow nodes are spread over the regions
                    let bw: Vec<f64> = (0..p.n).map(|i| if i < slow { 12.5e6 } else { 125e6 }).collect();
                    p.bw_node = Some(bw);
                    let sn: Vec<usize> = (0..slow).collect();
                    let fnodes: Vec<usize> = (slow..p.n).collect();
                    let post: PostFn = Arc::new(move |s: &Sim, _r: &RunResult| {
                        let mut out = BTreeMap::new();
                        out.insert("slow".to_string(), sn.len() as f64);
                        out.insert("fast_p50".to_string(), s.group_pct(&fnodes, 50.0));
                        out.insert("fast_p99".to_string(), s.group_pct(&fnodes, 99.0));
                        out.insert("fast_incl".to_string(), s.group_included(&fnodes));
                        if !sn.is_empty() {
                            out.insert("slow_p50".to_string(), s.group_pct(&sn, 50.0));
                            out.insert("slow_p99".to_string(), s.group_pct(&sn, 99.0));
                            out.insert("slow_incl".to_string(), s.group_included(&sn));
                        }
                        out
                    });
                    cs.push(case("hetero", format!("slow={}", slow), p, Some(post)));
                }
            }
        }
        "delayscale" => {
            // networks with lower or higher base latency: inter-node delays and all timing
            // parameters scale together; K is counted in cut intervals
            for sc in [0.1, 0.25, 0.5, 1.0, 2.0] {
                let mut p = base.clone();
                p.delay_scale = sc;
                p.delta = sc * base.delta;
                p.tau_acc = sc * base.tau_acc;
                p.tau_vc = sc * base.tau_vc;
                p.tvdf = sc * base.tvdf;
                p.cut_min = sc * base.cut_min;
                let post: PostFn = Arc::new(|s: &Sim, _r: &RunResult| {
                    let c = s.core();
                    let mut out = BTreeMap::new();
                    out.insert("scale".to_string(), c.p.delay_scale);
                    out.insert("delta".to_string(), c.p.delta);
                    out
                });
                cs.push(case("delayscale", format!("scale={}", format_g_shortest(sc)), p, Some(post)));
            }
        }
        "local" => {
            // the configurations of the runs on real sockets (scripts/local_cluster.py)
            for (n, mb) in [(4usize, 0.05), (8, 0.2)] {
                let mut p = base.clone();
                p.n = n;
                p.load_tps = 200.0;
                p.duration = 20.0;
                p.drain = 8.0;
                p.mb_timeout = mb;
                p.costs = measured_costs(n);
                cs.push(case("full", format!("mb={}", format_g_shortest(mb)), p, None));
            }
        }
        _ => return None,
    }
    Some(cs)
}

pub const HEADER: [&str; 30] = [
    "exp", "mode", "extra", "n", "load", "f", "seed", "tvdf", "p50", "p95", "p99", "mean", "included", "cut_interval", "epochs", "view_epochs", "mismatch", "payload_MBps",
    "lane_MBps", "agree_MBps", "fetch_MBps", "ctrl_share", "ctrl_max_share", "cores_mean", "cores_max", "vdf_max", "carried", "dropped", "events", "wall_s",
];

fn ff(x: f64) -> String {
    format_g(x, 7)
}

struct Row {
    row: Vec<String>,
    extra: BTreeMap<String, f64>,
}

/// The order of rows in the output: by the first seven columns, numerically where both
/// values are numbers.
fn row_less(a: &Row, b: &Row) -> bool {
    for i in 0..7 {
        if a.row[i] != b.row[i] {
            if let (Ok(x), Ok(y)) = (a.row[i].parse::<f64>(), b.row[i].parse::<f64>()) {
                return x < y;
            }
            return a.row[i] < b.row[i];
        }
    }
    false
}

/// One run of a case with a seed, as a row of the output.
pub fn run_case(name: &str, c: &Case, seed: usize) -> (Vec<String>, BTreeMap<String, f64>) {
    let mut p = c.p.clone();
    p.seed = seed as i64;
    let (n, load, tvdf) = (p.n, p.load_tps, p.tvdf);
    let w0 = Instant::now();
    let (r, s) = run(p);
    let f = s.core().p.byz.as_ref().map_or(0, |b| b.len());
    let row = vec![
        name.to_string(),
        c.mode.clone(),
        c.extra.clone(),
        n.to_string(),
        ff(load),
        f.to_string(),
        seed.to_string(),
        ff(tvdf),
        ff(r.p50),
        ff(r.p95),
        ff(r.p99),
        ff(r.mean),
        ff(r.included),
        ff(r.cut_interval),
        r.epochs.to_string(),
        r.view_epochs.to_string(),
        r.mismatch.to_string(),
        ff(r.payload_mbps),
        ff(r.lane_mbps),
        ff(r.agree_mbps),
        ff(r.fetch_mbps),
        ff(r.ctrl_share),
        ff(r.ctrl_max_share),
        ff(r.cores_mean),
        ff(r.cores_max),
        r.vdf_max.to_string(),
        r.carried.to_string(),
        r.dropped.to_string(),
        r.events.to_string(),
        ff(w0.elapsed().as_secs_f64()),
    ];
    if std::env::var_os("CHRONOSEQ_COUNT_REPEATS").is_some() {
        let reps: usize = (0..n).map(|i| s.node(i).borrow().stats.repeat_proposals).sum();
        if reps > 0 {
            eprintln!("repeat_proposals {} {} {} seed={} count={}", name, c.mode, c.extra, seed, reps);
        }
    }
    let extra = match &c.post {
        Some(post) => post(&s, &r),
        None => BTreeMap::new(),
    };
    s.close();
    (row, extra)
}

/// Runs every case of a named experiment with `seeds` seeds and writes one CSV row per run.
pub fn run_experiment(name: &str, seeds: usize, procs: usize, out: &str) -> Result<(), String> {
    let cs = cases(name)?;
    let total = cs.len() * seeds;
    let mut jobs = VecDeque::new();
    for c in &cs {
        for sd in 1..=seeds {
            jobs.push_back((c.clone(), sd));
        }
    }
    let jobs = Mutex::new(jobs);
    // rows are also appended to <out>.partial as runs finish, so that an interrupted
    // experiment keeps what it has computed
    let partial = if out.is_empty() { None } else { std::fs::File::create(format!("{}.partial", out)).ok() };
    let results: Mutex<(Vec<Row>, Option<std::fs::File>)> = Mutex::new((Vec::with_capacity(total), partial));
    let t0 = Instant::now();
    std::thread::scope(|scope| {
        for _ in 0..procs.max(1) {
            scope.spawn(|| loop {
                let job = jobs.lock().unwrap().pop_front();
                let (c, seed) = match job {
                    Some(j) => j,
                    None => break,
                };
                let (row, extra) = run_case(name, &c, seed);
                let mut g = results.lock().unwrap();
                if let Some(f) = g.1.as_mut() {
                    let mut line = row.join(",");
                    for (k, v) in &extra {
                        line += &format!(",{}={}", k, ff(*v));
                    }
                    let _ = writeln!(f, "{}", line);
                }
                g.0.push(Row { row, extra });
                if g.0.len() % 10 == 0 {
                    eprintln!("{}: {}/{} runs, {:.0}s", name, g.0.len(), total, t0.elapsed().as_secs_f64());
                }
            });
        }
    });
    let (mut results, partial) = results.into_inner().unwrap();
    drop(partial);
    // extra columns, in a stable order
    let mut keys: Vec<String> = Vec::new();
    for r in &results {
        for k in r.extra.keys() {
            if !keys.contains(k) {
                keys.push(k.clone());
            }
        }
    }
    keys.sort();
    let mut text = String::new();
    let mut head: Vec<String> = HEADER.iter().map(|s| s.to_string()).collect();
    head.extend(keys.iter().cloned());
    text += &head.join(",");
    text.push('\n');
    results.sort_by(|a, b| {
        if row_less(a, b) {
            std::cmp::Ordering::Less
        } else if row_less(b, a) {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        }
    });
    for r in &results {
        let mut row = r.row.clone();
        for k in &keys {
            row.push(r.extra.get(k).map_or(String::new(), |v| ff(*v)));
        }
        text += &row.join(",");
        text.push('\n');
    }
    if out.is_empty() {
        print!("{}", text);
    } else {
        std::fs::write(out, text).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(format!("{}.partial", out));
    }
    eprintln!("{}: {} runs in {:.0}s", name, results.len(), t0.elapsed().as_secs_f64());
    Ok(())
}
