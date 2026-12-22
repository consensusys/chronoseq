//! Runs ChronoSeq nodes in deterministic virtual time.

use chronoseq_emu::experiments::run_experiment;
use chronoseq_emu::{measured_costs, run, set_cost_table, set_reference_mode, CostTable, Params};
use std::time::Instant;

const USAGE: &str = "usage: emu [-n N] [-seed S] [-duration SEC] [-drain SEC] [-load TPS] [-workload uniform|zipf|defi]
           [-tvdf SEC] [-cores K] [-ctrl=BOOL] [-prio=BOOL] [-rr] [-nofwd] [-bw BYTES_PER_S]
       emu -exp NAME [-seeds 10] [-procs 2] [-out FILE.csv]     (experiments: see src/experiments.rs)
       -costs FILE.csv    charge the CPU costs of this table (as written by scripts/gen_costs.py)
                          in place of the built-in one
       -reference         behave as the Go implementation did where this port corrected it
                          (with its cost table, this reproduces its runs: see PORT_CHECK.md)";

fn fail(msg: &str) -> ! {
    eprintln!("{}\n{}", msg, USAGE);
    std::process::exit(2)
}

fn main() {
    // the cost table must be set before the first use of the default parameters
    let all: Vec<String> = std::env::args().collect();
    for (i, a) in all.iter().enumerate() {
        let a = a.trim_start_matches('-');
        if a == "reference" || a == "reference=true" {
            set_reference_mode(true);
        }
        let file = if a == "costs" { all.get(i + 1).cloned() } else { a.strip_prefix("costs=").map(|s| s.to_string()) };
        if let Some(file) = file {
            let table = std::fs::read_to_string(&file).map_err(|e| e.to_string()).and_then(|t| CostTable::from_csv(&t));
            match table {
                Ok(t) => {
                    set_cost_table(t);
                }
                Err(e) => fail(&format!("-costs {}: {}", file, e)),
            }
        }
    }
    let mut p = Params::default();
    let (mut exp, mut out) = (String::new(), String::new());
    let (mut seeds, mut procs) = (10usize, 2usize);
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].trim_start_matches('-').to_string();
        if !args[i].starts_with('-') {
            fail(&format!("unexpected argument {}", args[i]));
        }
        let (name, mut val) = match a.split_once('=') {
            Some((n, v)) => (n.to_string(), Some(v.to_string())),
            None => (a, None),
        };
        let is_bool = matches!(name.as_str(), "ctrl" | "prio" | "rr" | "nofwd" | "reference");
        if val.is_none() && !is_bool {
            i += 1;
            if i >= args.len() {
                fail(&format!("flag -{} needs a value", name));
            }
            val = Some(args[i].clone());
        }
        let v = val.unwrap_or_else(|| "true".to_string());
        fn num<T: std::str::FromStr>(name: &str, v: &str) -> T {
            v.parse().unwrap_or_else(|_| fail(&format!("invalid value {:?} for -{}", v, name)))
        }
        match name.as_str() {
            "n" => p.n = num(&name, &v),
            "seed" => p.seed = num(&name, &v),
            "duration" => p.duration = num(&name, &v),
            "drain" => p.drain = num(&name, &v),
            "load" => p.load_tps = num(&name, &v),
            "workload" => p.workload = v,
            "tvdf" => p.tvdf = num(&name, &v),
            "cores" => p.cores = num(&name, &v),
            "ctrl" => p.ctrl_bytes = num(&name, &v),
            "prio" => p.priority = num(&name, &v),
            "rr" => p.round_robin = num(&name, &v),
            "nofwd" => p.no_forward = num(&name, &v),
            "bw" => p.bw = num(&name, &v),
            "exp" => exp = v,
            "seeds" => seeds = num(&name, &v),
            "procs" => procs = num(&name, &v),
            "out" => out = v,
            "costs" | "reference" => {}
            "h" | "help" => {
                println!("{}", USAGE);
                return;
            }
            _ => fail(&format!("unknown flag -{}", name)),
        }
        i += 1;
    }
    if !exp.is_empty() {
        if let Err(e) = run_experiment(&exp, seeds, procs, &out) {
            eprintln!("{}", e);
            std::process::exit(1);
        }
        return;
    }
    p.costs = measured_costs(p.n);
    let (n, load) = (p.n, p.load_tps);
    let t0 = Instant::now();
    let (r, sim) = run(p);
    sim.close();
    println!(
        "n={} load={:.0} p50={:.4} p95={:.4} p99={:.4} included={:.4} cut={:.4} epochs={} vc={} mismatch={}",
        n, load, r.p50, r.p95, r.p99, r.included, r.cut_interval, r.epochs, r.view_epochs, r.mismatch
    );
    println!(
        "bytes/s per node: payload={:.2}MB lane={:.3}MB agree={:.3}MB fetch={:.3}MB ctrl-share={:.2}% (max {:.2}%)",
        r.payload_mbps,
        r.lane_mbps,
        r.agree_mbps,
        r.fetch_mbps,
        100.0 * r.ctrl_share,
        100.0 * r.ctrl_max_share
    );
    println!(
        "cores mean={:.2} max={:.2} vdf-max={} carried={} dropped={} events={} wall={:.1}s",
        r.cores_mean,
        r.cores_max,
        r.vdf_max,
        r.carried,
        r.dropped,
        r.events,
        t0.elapsed().as_secs_f64()
    );
}
