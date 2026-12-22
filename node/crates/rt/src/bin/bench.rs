//! Measures the cost of the cryptographic primitives and of the ordering step as this
//! implementation uses them (single thread). The emulation charges these costs.

use chronoseq_core::order_bench::order_cost;
use chronoseq_crypto::bls::BlsSuite;
use chronoseq_crypto::txsig::{recover, Key};
use chronoseq_crypto::Suite;
use chronoseq_rt::flags::Flags;
use chronoseq_rt::vdf::{Chia, Evaluator};
use chronoseq_types::{sha256, Sig};
use std::hint::black_box;
use std::time::Instant;

/// Median time per call over `rounds` rounds of `reps` calls, in microseconds.
fn measure(rounds: usize, reps: usize, mut f: impl FnMut()) -> f64 {
    let mut ts: Vec<f64> = (0..rounds)
        .map(|_| {
            let t0 = Instant::now();
            for _ in 0..reps {
                f();
            }
            t0.elapsed().as_nanos() as f64 / 1e3 / reps as f64
        })
        .collect();
    ts.sort_by(|a, b| a.partial_cmp(b).unwrap());
    ts[rounds / 2]
}

/// Class-group VDF cost on this machine (chiavdf, Wesolowski proofs), measured in worker
/// processes as the node runs them:
///   1. iterations per second of evaluation plus proof generation (calibration);
///   2. wall time and verification time at the smallest difficulties lambda_min for which
///      even the fastest observed rate needs more than A_max * W (W = 0.72 s, A_max = 1 and
///      2), with a 2% margin;
///   3. per-evaluation time with 1 or 2 evaluations running concurrently (the epoch
///      pipeline runs ceil(T_VDF / cut interval) of them).
fn vdf_bench() {
    let exe = std::env::current_exe().expect("path of this executable");
    let pool = Chia::new(&exe.to_string_lossy(), &["-vdf-worker".to_string()], 2, 0).expect("VDF workers");
    let run = |iters: u64, conc: usize| pool.bench(iters, conc).expect("VDF worker");
    println!("kind,target_s,iters,conc,rep,prove_s,verify_ms");
    let mut r_max = 0.0f64;
    for rep in 0..10 {
        let (dt, vt) = run(200_000, 1)[0];
        r_max = r_max.max(200_000.0 / dt);
        println!("calib,,200000,1,{},{:.4},{:.3}", rep, dt, vt);
    }
    // lambda_min: even at the fastest observed rate, evaluation must take longer than
    // A_max * W (W = 0.72 s), with a 2% margin
    let lambda = |target: f64| ((r_max * target * 1.02 / 1000.0).ceil() as u64) * 1000;
    for target in [0.72, 1.44] {
        let it = lambda(target);
        for rep in 0..10 {
            let (dt, vt) = run(it, 1)[0];
            println!("target,{},{},1,{},{:.4},{:.3}", target, it, rep, dt, vt);
        }
    }
    let it = lambda(0.72);
    for conc in [1usize, 2] {
        for rep in 0..5 {
            for (dt, vt) in run(it, conc) {
                println!("conc,0.72,{},{},{},{:.4},{:.3}", it, conc, rep, dt, vt);
            }
        }
    }
    pool.close();
}

fn main() {
    if std::env::args().nth(1).map_or(false, |a| a.trim_start_matches('-') == "vdf-worker") {
        chronoseq_rt::vdf::worker_main();
        return;
    }
    let f = Flags::parse(
        "chronoseq-bench [-rounds 7] | chronoseq-bench -vdf",
        &[("rounds", "7", "rounds per primitive (the median is reported)"), ("vdf", "false", "measure the class-group VDF instead")],
    );
    if f.get::<bool>("vdf") {
        vdf_bench();
        return;
    }
    let rounds: usize = f.get("rounds");
    let s = BlsSuite::new(b"bench", 128, None);
    let msg = vec![0u8; 42];
    let sig = s.sign(0, &msg);
    println!("primitive,q,microseconds");
    println!("bls_sign,1,{:.1}", measure(rounds, 200, || {
        black_box(s.sign(0, black_box(&msg)));
    }));
    println!("bls_verify,1,{:.1}", measure(rounds, 200, || {
        black_box(s.verify(0, black_box(&msg), &sig));
    }));
    for q in [6usize, 11, 22, 43, 86] {
        let nodes: Vec<usize> = (0..q).collect();
        let sigs: Vec<Sig> = nodes.iter().map(|&i| s.sign(i, &msg)).collect();
        let msgs: Vec<Vec<u8>> = nodes
            .iter()
            .map(|&i| {
                let mut m = vec![0u8; 41 + q];
                m[0] = i as u8;
                m
            })
            .collect();
        let dsigs: Vec<Sig> = nodes.iter().map(|&i| s.sign(i, &msgs[i])).collect();
        let (agg, dagg) = (s.aggregate(&sigs), s.aggregate(&dsigs));
        assert!(s.verify_common(&nodes, &msg, &agg) && s.verify_distinct(&nodes, &msgs, &dagg), "verification failed");
        println!("bls_aggregate,{},{:.1}", q, measure(rounds, 50, || {
            black_box(s.aggregate(black_box(&sigs)));
        }));
        println!("bls_verify_common,{},{:.1}", q, measure(rounds, 50, || {
            black_box(s.verify_common(&nodes, &msg, black_box(&agg)));
        }));
        println!("bls_verify_distinct,{},{:.1}", q, measure(rounds, 10, || {
            black_box(s.verify_distinct(&nodes, &msgs, black_box(&dagg)));
        }));
    }
    let k = Key::new(b"bench", 1);
    let tx = k.sign(1, &[], 512);
    println!("secp256k1_sign,1,{:.1}", measure(rounds, 200, || {
        black_box(k.sign(1, &[], 512));
    }));
    println!("secp256k1_recover,1,{:.1}", measure(rounds, 200, || {
        let _ = black_box(recover(black_box(&tx)));
    }));
    let buf = vec![0u8; 64 * 1024];
    println!("sha256_64KiB,1,{:.1}", measure(rounds, 200, || {
        black_box(sha256(black_box(&buf)));
    }));
    // the ordering step, per transaction, for epochs of the sizes that occur at 20k and 225k tx/s
    for m in [6480usize, 72900] {
        let (best, got, want) = order_cost(m);
        assert!(got == want, "sequenced {} of {}", got, want);
        println!("order_per_tx,{},{:.3}", m, best * 1e6);
    }
}
