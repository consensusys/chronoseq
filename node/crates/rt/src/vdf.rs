//! Evaluates the VDF for the deployment. The class-group VDF is computed by worker
//! processes (this executable started with `-vdf-worker`, or a script that speaks the same
//! protocol), one evaluation per worker at a time, so that evaluations of successive
//! epochs run in parallel on separate cores.

use chronoseq_types::{sha256, Digest};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

pub type Done = Box<dyn FnOnce(Digest, Vec<u8>) + Send>;

/// Evaluates the VDF on an input and calls `done` with the output and its proof.
pub trait Evaluator: Send + Sync {
    fn eval(&self, input: Digest, done: Done);
    /// Checks an output and proof received from another node (none: not supported).
    fn verify(&self, _input: &Digest, _proof: &[u8]) -> Option<bool> {
        None
    }
    fn close(&self) {}
}

/// Waits for a fixed time and returns a hash. It reproduces the timing of a VDF but none
/// of its security; it is for experiments on machines with too few cores for the real
/// evaluation.
pub struct Sleep(pub Duration);

impl Evaluator for Sleep {
    fn eval(&self, input: Digest, done: Done) {
        let d = self.0;
        std::thread::spawn(move || {
            std::thread::sleep(d);
            done(sha256(&input), Vec::new());
        });
    }
}

struct Worker {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Worker {
    fn ask(&mut self, req: &str) -> std::io::Result<String> {
        self.stdin.write_all(req.as_bytes())?;
        self.stdin.write_all(b"\n")?;
        self.stdin.flush()?;
        let mut line = String::new();
        self.stdout.read_line(&mut line)?;
        Ok(line.trim().to_string())
    }
}

struct Pool {
    free: Mutex<Vec<Worker>>,
    cv: Condvar,
}

impl Pool {
    /// Waits if every worker is busy.
    fn take(&self) -> Worker {
        let mut g = self.free.lock().unwrap();
        loop {
            if let Some(w) = g.pop() {
                return w;
            }
            g = self.cv.wait(g).unwrap();
        }
    }
    fn give(&self, w: Worker) {
        self.free.lock().unwrap().push(w);
        self.cv.notify_one();
    }
}

/// Runs `workers` class-group VDF processes.
pub struct Chia {
    pub iters: u64,
    pool: Arc<Pool>,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{:02x}", x)).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len() / 2).map(|i| u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()).collect()
}

impl Chia {
    /// Starts the workers: `program args...`, e.g. this executable with `-vdf-worker`.
    pub fn new(program: &str, args: &[String], workers: usize, iters: u64) -> std::io::Result<Chia> {
        let mut free = Vec::new();
        for _ in 0..workers {
            let mut child = Command::new(program).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
            let stdin = child.stdin.take().unwrap();
            let stdout = BufReader::with_capacity(1 << 16, child.stdout.take().unwrap());
            free.push(Worker { child, stdin, stdout });
        }
        Ok(Chia { iters, pool: Arc::new(Pool { free: Mutex::new(free), cv: Condvar::new() }) })
    }

    /// Times one evaluation with proof on a random input and its verification in every
    /// worker at once: (seconds to evaluate and prove, milliseconds to verify) per worker.
    pub fn bench(&self, iters: u64, workers: usize) -> std::io::Result<Vec<(f64, f64)>> {
        let ws: Vec<Worker> = (0..workers).map(|_| self.pool.take()).collect();
        let handles: Vec<_> = ws
            .into_iter()
            .map(|mut w| {
                std::thread::spawn(move || {
                    let s = w.ask(&format!("B {}", iters));
                    (w, s)
                })
            })
            .collect();
        let mut out = Vec::new();
        for h in handles {
            let (w, s) = h.join().expect("worker thread");
            self.pool.give(w);
            let s = s?;
            let f: Vec<&str> = s.split_whitespace().collect();
            let bad = || std::io::Error::new(std::io::ErrorKind::InvalidData, format!("worker answered {:?}", s));
            if f.len() != 3 || f[2] != "1" {
                return Err(bad());
            }
            out.push((f[0].parse().map_err(|_| bad())?, f[1].parse().map_err(|_| bad())?));
        }
        Ok(out)
    }

    /// The squarings per second of one worker.
    pub fn calibrate(&self, iters: u64) -> std::io::Result<f64> {
        let mut w = self.pool.take();
        let s = w.ask(&format!("C {}", iters));
        self.pool.give(w);
        s?.parse::<f64>().map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }
}

impl Evaluator for Chia {
    fn eval(&self, input: Digest, done: Done) {
        let (pool, iters) = (self.pool.clone(), self.iters);
        std::thread::spawn(move || {
            let mut w = pool.take();
            let s = w.ask(&format!("E {} {}", hex(&input), iters));
            pool.give(w);
            if let Ok(s) = s {
                let proof = unhex(&s).unwrap_or_default();
                done(sha256(&proof), proof);
            }
        });
    }

    fn verify(&self, input: &Digest, proof: &[u8]) -> Option<bool> {
        let mut w = self.pool.take();
        let s = w.ask(&format!("V {} {} {}", hex(input), self.iters, hex(proof)));
        self.pool.give(w);
        Some(matches!(s.as_deref(), Ok("1")))
    }

    fn close(&self) {
        for mut w in self.pool.free.lock().unwrap().drain(..) {
            let _ = w.child.kill();
            let _ = w.child.wait();
        }
    }
}

/// Reports whether this build can evaluate the class-group VDF itself.
pub fn has_chia() -> bool {
    cfg!(feature = "chia")
}

/// The VDF worker: evaluates and verifies a class-group VDF with Wesolowski proofs
/// (chiavdf). One request per line on stdin, one answer per line on stdout.
///
///   E <input hex> <iterations>            -> <output and proof, hex>
///   V <input hex> <iterations> <hex>      -> 1 or 0
///   C <iterations>                        -> squarings per second (calibration)
///   B <iterations>                        -> seconds to evaluate and prove, ms to verify, 1 or 0
///
/// The discriminant is derived from the input, so nothing can be precomputed.
#[cfg(feature = "chia")]
pub fn worker_main() {
    const BITS: usize = 1024;
    // class-group generator form
    let mut x0 = [0u8; 100];
    x0[0] = 0x08;
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        let p: Vec<&str> = line.split_whitespace().collect();
        if p.is_empty() {
            continue;
        }
        let answer = match (p[0], p.len()) {
            ("E", 3) => match (unhex(p[1]), p[2].parse::<u64>()) {
                (Some(ch), Ok(it)) => chiavdf::prove(&ch, &x0, BITS, it).map(|r| hex(&r)).unwrap_or_default(),
                _ => String::new(),
            },
            ("V", 4) => match (unhex(p[1]), p[2].parse::<u64>(), unhex(p[3])) {
                (Some(ch), Ok(it), Some(r)) => {
                    let mut disc = [0u8; BITS / 8];
                    let ok = chiavdf::create_discriminant(&ch, &mut disc) && chiavdf::verify_n_wesolowski(&disc, &x0, &r, it, 0);
                    (if ok { "1" } else { "0" }).to_string()
                }
                _ => "0".to_string(),
            },
            // benchmark: one evaluation with proof on a fresh random input, then its verification
            ("B", 2) => match p[1].parse::<u64>() {
                Ok(it) => {
                    let mut ch = [0u8; 32];
                    let random = std::fs::File::open("/dev/urandom").and_then(|mut f| std::io::Read::read_exact(&mut f, &mut ch));
                    if random.is_err() {
                        String::new()
                    } else {
                        let t = std::time::Instant::now();
                        let r = chiavdf::prove(&ch, &x0, BITS, it).unwrap_or_default();
                        let prove_s = t.elapsed().as_secs_f64();
                        let mut disc = [0u8; BITS / 8];
                        let made = chiavdf::create_discriminant(&ch, &mut disc);
                        let t = std::time::Instant::now();
                        let ok = made && chiavdf::verify_n_wesolowski(&disc, &x0, &r, it, 0);
                        format!("{:.4} {:.3} {}", prove_s, t.elapsed().as_secs_f64() * 1e3, if ok { 1 } else { 0 })
                    }
                }
                _ => String::new(),
            },
            ("C", 2) => match p[1].parse::<u64>() {
                Ok(it) => {
                    // a fresh challenge for every calibration
                    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
                    let ch = sha256(format!("calibrate {} {}", nanos, std::process::id()).as_bytes());
                    let t = std::time::Instant::now();
                    let _ = chiavdf::prove(&ch, &x0, BITS, it);
                    format!("{:.0}", it as f64 / t.elapsed().as_secs_f64())
                }
                _ => String::new(),
            },
            _ => String::new(),
        };
        if writeln!(out, "{}", answer).is_err() || out.flush().is_err() {
            break;
        }
    }
}

#[cfg(not(feature = "chia"))]
pub fn worker_main() {
    eprintln!("this build has no class-group VDF (feature \"chia\")");
    std::process::exit(1);
}
