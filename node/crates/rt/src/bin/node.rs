//! Runs one ChronoSeq sequencer node.

use chronoseq_crypto::bls::BlsSuite;
use chronoseq_rt::flags::Flags;
use chronoseq_rt::vdf::{self, Chia, Evaluator, Sleep};
use chronoseq_rt::{run_node, Cluster};
use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

fn die(msg: String) -> ! {
    eprintln!("{}", msg);
    std::process::exit(1)
}

fn main() {
    if std::env::args().nth(1).map_or(false, |a| a.trim_start_matches('-') == "vdf-worker") {
        vdf::worker_main();
        return;
    }
    let f = Flags::parse(
        "chronoseq-node -config cluster.json -id I [-log FILE] [-duration SECONDS]",
        &[
            ("config", "cluster.json", "cluster configuration"),
            ("id", "0", "this node's index in the configuration"),
            ("log", "", "log file (JSON lines); default stdout"),
            ("duration", "0", "exit after this many seconds (0: run until interrupted)"),
            ("calibrate", "0", "measure VDF squarings per second with this many iterations and exit"),
        ],
    );
    let c = Cluster::load(f.str("config")).unwrap_or_else(|e| die(e));
    let id: usize = f.get("id");
    let calib: u64 = f.get("calibrate");
    let chia = c.vdf == "chia" || calib > 0;
    let eval: Arc<dyn Evaluator> = if chia {
        // the workers are this executable, unless the configuration names a program and a script
        let (program, args) = if !c.vdf_script.is_empty() {
            (if c.python.is_empty() { "python3".to_string() } else { c.python.clone() }, vec!["-u".to_string(), c.vdf_script.clone()])
        } else {
            if !vdf::has_chia() {
                die("vdf: this build has no class-group VDF (feature \"chia\"); set vdf_script in the configuration".to_string());
            }
            let exe = std::env::current_exe().unwrap_or_else(|e| die(format!("vdf: {}", e)));
            (exe.to_string_lossy().to_string(), vec!["-vdf-worker".to_string()])
        };
        let ch = Chia::new(&program, &args, c.vdf_workers.max(1), c.vdf_iters).unwrap_or_else(|e| die(format!("vdf: {}", e)));
        if calib > 0 {
            match ch.calibrate(calib) {
                Ok(rate) => println!("{}", rate),
                Err(e) => println!("0 {}", e),
            }
            ch.close();
            return;
        }
        Arc::new(ch)
    } else {
        Arc::new(Sleep(Duration::from_secs_f64(c.t_vdf.max(0.0))))
    };
    let w: Box<dyn Write + Send> = if f.str("log").is_empty() {
        Box::new(std::io::stdout())
    } else {
        Box::new(std::fs::File::create(f.str("log")).unwrap_or_else(|e| die(format!("{}: {}", f.str("log"), e))))
    };
    let w = Box::new(std::io::BufWriter::with_capacity(1 << 16, w));
    let suite = Arc::new(BlsSuite::new(c.seed.as_bytes(), c.peers.len(), Some(id)));
    let run_for: f64 = f.get("duration");
    let res = run_node(c, id, suite, eval.clone(), w, if run_for > 0.0 { Some(run_for) } else { None });
    eval.close();
    if let Err(e) = res {
        die(e);
    }
    // the reader, writer and verifier threads end with the process
    std::process::exit(0);
}
