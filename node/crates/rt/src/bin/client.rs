//! An open-loop load generator: it signs transactions, submits each to its account's
//! ingress node and measures the time until that node returns the receipt with the
//! transaction's final position.

use chronoseq_crypto::txsig::Key;
use chronoseq_gorand::GoRand;
use chronoseq_rt::flags::Flags;
use chronoseq_rt::Cluster;
use chronoseq_types::codec::{parse_tx, TX_OVERHEAD};
use chronoseq_types::{Kind, FRAME_BYTES};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufReader, BufWriter, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Pending {
    at: Instant,
    node: usize,
}

struct Sample {
    submit: f64,
    lat: f64,
    node: usize,
    epoch: u32,
}

#[derive(Default)]
struct State {
    pend: HashMap<u64, Pending>,
    samples: Vec<Sample>,
}

fn main() {
    let f = Flags::parse(
        "chronoseq-client -config cluster.json [-rate TPS] [-duration SECONDS] [-out FILE.csv]",
        &[
            ("config", "cluster.json", "cluster configuration"),
            ("rate", "1000", "transactions per second"),
            ("duration", "20", "seconds of submissions"),
            ("warmup", "2", "seconds excluded from the statistics"),
            ("drain", "8", "seconds to wait for receipts after the last submission"),
            ("accounts", "999", "sender accounts"),
            ("txbytes", "512", "transaction size"),
            ("seed", "1", "seed"),
            ("nodes", "", "a region number to use only that region's nodes (default: all nodes)"),
            ("out", "", "CSV of per-transaction latencies"),
        ],
    );
    let (rate, dur, warm, drain): (f64, f64, f64, f64) = (f.get("rate"), f.get("duration"), f.get("warmup"), f.get("drain"));
    let (accounts, tx_bytes, seed): (usize, usize, i64) = (f.get("accounts"), f.get("txbytes"), f.get("seed"));
    let c = Cluster::load(f.str("config")).unwrap_or_else(|e| {
        eprintln!("{}", e);
        std::process::exit(1)
    });
    let nodes = f.str("nodes");
    let peers: Vec<usize> = c.peers.iter().filter(|p| nodes.is_empty() || p.region.to_string() == nodes).map(|p| p.id).collect();
    let mut rng = GoRand::new(seed);
    let acct_seed = format!("acct{}", seed);
    let keys: Vec<Key> = (0..accounts).map(|i| Key::new(acct_seed.as_bytes(), i)).collect();
    let home: Vec<usize> = (0..accounts).map(|i| peers[i % peers.len()]).collect();
    let mut nonce = vec![0u64; accounts];
    let st = Arc::new(Mutex::new(State::default()));
    let wait = c.until_start();
    if c.start_at > 0.0 && !wait.is_zero() {
        std::thread::sleep(wait);
    }
    let start = Instant::now();
    let mut writers: HashMap<usize, BufWriter<TcpStream>> = HashMap::new();
    let mut conns = Vec::new();
    let mut readers = Vec::new();
    for &id in &peers {
        let addr = c.peers[id].client.to_socket_addrs().ok().and_then(|mut a| a.next());
        let conn = addr.and_then(|a| TcpStream::connect_timeout(&a, Duration::from_secs(5)).ok()).unwrap_or_else(|| {
            eprintln!("connect: {}", c.peers[id].client);
            std::process::exit(1)
        });
        let _ = conn.set_nodelay(true);
        let rd = conn.try_clone().expect("socket");
        conns.push(conn.try_clone().expect("socket"));
        writers.insert(id, BufWriter::with_capacity(1 << 16, conn));
        let st = st.clone();
        readers.push(std::thread::spawn(move || {
            let mut br = BufReader::with_capacity(1 << 16, rd);
            let mut b = [0u8; FRAME_BYTES + 16];
            while br.read_exact(&mut b).is_ok() {
                let id = u64::from_le_bytes(b[7..15].try_into().unwrap());
                let ep = u32::from_le_bytes(b[15..19].try_into().unwrap());
                let now = Instant::now();
                let mut g = st.lock().unwrap();
                if let Some(p) = g.pend.remove(&id) {
                    g.samples.push(Sample { submit: (p.at - start).as_secs_f64(), lat: (now - p.at).as_secs_f64(), node: p.node, epoch: ep });
                }
            }
        }));
    }
    let mut body = vec![0u8; tx_bytes - TX_OVERHEAD];
    let mut sent = 0usize;
    // per ingress node
    let mut sent_by = vec![0usize; c.peers.len()];
    let mut next = start;
    let end = start + Duration::from_secs_f64(dur);
    loop {
        next += Duration::from_secs_f64(rng.exp_float64() / rate);
        if next > end {
            break;
        }
        let now = Instant::now();
        if next > now {
            for w in writers.values_mut() {
                let _ = w.flush();
            }
            std::thread::sleep(next - Instant::now().min(next));
        }
        let a = rng.intn(accounts);
        rng.read(&mut body[..8.min(tx_bytes - TX_OVERHEAD)]);
        let tx = keys[a].sign(nonce[a], &body, tx_bytes);
        nonce[a] += 1;
        let t = parse_tx(&tx);
        let mut h = [0u8; FRAME_BYTES];
        h[0] = Kind::ClientTx as u8;
        h[3..7].copy_from_slice(&(tx.len() as u32).to_le_bytes());
        st.lock().unwrap().pend.insert(t.id, Pending { at: Instant::now(), node: home[a] });
        let w = writers.get_mut(&home[a]).unwrap();
        let _ = w.write_all(&h);
        let _ = w.write_all(&tx);
        sent += 1;
        sent_by[home[a]] += 1;
    }
    for w in writers.values_mut() {
        let _ = w.flush();
    }
    std::thread::sleep(Duration::from_secs_f64(drain));
    for conn in &conns {
        let _ = conn.shutdown(Shutdown::Both);
    }
    for r in readers {
        let _ = r.join();
    }
    let g = st.lock().unwrap();
    let mut lat: Vec<f64> = g.samples.iter().filter(|s| s.submit >= warm && s.submit <= dur - 0.5).map(|s| s.lat).collect();
    let mut window = g.pend.values().filter(|p| { let t = (p.at - start).as_secs_f64(); t >= warm && t <= dur - 0.5 }).count();
    window += lat.len();
    lat.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let pct = |q: f64| -> Value {
        if window == 0 {
            return Value::Null;
        }
        let i = (q / 100.0 * (window - 1) as f64).floor() as usize;
        if i >= lat.len() {
            return json!("inf");
        }
        json!(lat[i])
    };
    let mut recv_by = vec![0usize; c.peers.len()];
    for s in &g.samples {
        recv_by[s.node] += 1;
    }
    let res = json!({"sent": sent, "receipts": g.samples.len(), "window": window, "sequenced_in_window": lat.len(),
        "p50": pct(50.0), "p95": pct(95.0), "p99": pct(99.0), "rate": rate, "duration": dur,
        "sent_by_node": sent_by, "receipts_by_node": recv_by});
    println!("{}", res);
    if !f.str("out").is_empty() {
        if let Ok(file) = std::fs::File::create(f.str("out")) {
            let mut w = BufWriter::new(file);
            let _ = writeln!(w, "submit_s,latency_s,node,epoch");
            for s in &g.samples {
                let _ = writeln!(w, "{:.6},{:.6},{},{}", s.submit, s.lat, s.node, s.epoch);
            }
            let _ = w.flush();
        }
    }
}
