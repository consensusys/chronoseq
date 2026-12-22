//! Runs a ChronoSeq node (crate `chronoseq-core`) on real sockets: TCP connections to the
//! other nodes, signature verification on worker threads, VDF worker processes, and a
//! client port for transactions and receipts.
//!
//! The node itself runs on one thread. Readers, verifiers, writers and the VDF hand it
//! events through one queue; its timers are kept on its own thread.

use chronoseq_core::{pre_verify, App, Config, Cont, Env, Node, VdfCont};
use chronoseq_crypto::{txsig, Suite};
use chronoseq_gorand::{go_exp, GoRand};
use chronoseq_types::codec::{decode, encode, parse_tx, TX_OVERHEAD};
use chronoseq_types::*;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::cell::RefCell;
use std::collections::{BinaryHeap, HashMap};
use std::io::{BufReader, BufWriter, Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub mod flags;
pub mod vdf;

/// One node of the committee.
#[derive(Deserialize, Clone, Debug)]
pub struct Peer {
    pub id: usize,
    /// Node-to-node address.
    pub addr: String,
    /// Client address.
    pub client: String,
    #[serde(default)]
    pub region: usize,
}

/// The configuration file shared by all nodes and clients.
#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Cluster {
    pub peers: Vec<Peer>,
    /// Key-derivation seed (experiments only: every process can derive every key).
    pub seed: String,

    pub delta: f64,
    pub tau_acc: f64,
    pub tau_vc: f64,
    pub cut_min: f64,
    pub mb_bytes: usize,
    pub mb_timeout: f64,
    pub k: usize,
    /// Downlink used by the lane rate limit (0: off).
    pub link_mbps: f64,

    /// chia | sleep | hash
    pub vdf: String,
    /// chia: sequential squarings.
    pub vdf_iters: u64,
    /// sleep: evaluation time in seconds.
    pub t_vdf: f64,
    /// chia: concurrent evaluations.
    pub vdf_workers: usize,
    /// chia: a program to run as VDF worker in place of this executable (optional), ...
    pub python: String,
    /// ... and its script.
    pub vdf_script: String,

    /// Optional delay injection for runs on one machine: one-way delay in ms between
    /// regions, with the jitter model of the emulation.
    pub delay_ms: Option<Vec<Vec<f64>>>,
    pub jitter_sigma: f64,
    pub jitter_add_ms: f64,

    /// Unix time at which epoch 0 starts.
    pub start_at: f64,
}

impl Cluster {
    pub fn load(path: &str) -> Result<Cluster, String> {
        let b = std::fs::read(path).map_err(|e| format!("{}: {}", path, e))?;
        serde_json::from_slice(&b).map_err(|e| format!("{}: {}", path, e))
    }

    /// Derives the protocol configuration.
    pub fn config(&self) -> Config {
        let n = self.peers.len();
        let f = (n - 1) / 3;
        let mut h: i64 = 0;
        for b in self.seed.bytes() {
            h = h.wrapping_mul(131).wrapping_add(b as i64);
        }
        Config {
            n,
            f,
            q: n - f,
            delta: self.delta,
            tau_acc: self.tau_acc,
            tau_lock: self.tau_acc + self.delta,
            tau_vc: self.tau_vc,
            cut_min: self.cut_min,
            mb_bytes: self.mb_bytes,
            mb_timeout: self.mb_timeout,
            k: self.k,
            batch_max: 128 * 1024,
            perm: GoRand::new(h).perm(n),
            down: if self.link_mbps > 0.0 { Some(vec![self.link_mbps * 1e6 / 8.0; n]) } else { None },
            rate_burst: 0.5,
            lambda: 1,
            use_vdf: self.vdf != "hash",
            no_forward: false,
            as_reference: false,
            costs: Default::default(),
        }
    }

    /// The time left until epoch 0 starts.
    pub fn until_start(&self) -> Duration {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
        if self.start_at > now {
            Duration::from_secs_f64(self.start_at - now)
        } else {
            Duration::ZERO
        }
    }
}

struct Frame {
    b: Arc<Vec<u8>>,
    at: Instant,
}

struct OutQ {
    tx: SyncSender<Frame>,
    last: Mutex<Instant>,
}

struct Inbound {
    from: usize,
    m: Option<Msg>,
    /// When the message was read from the socket.
    at: f64,
    cc: Option<Arc<ClientConn>>,
    raw: Vec<u8>,
}

struct ClientConn {
    w: Mutex<BufWriter<TcpStream>>,
}

impl ClientConn {
    fn receipt(&self, id: u64, epoch: u32, pos: u32) {
        let mut b = [0u8; FRAME_BYTES + 16];
        b[0] = Kind::Receipt as u8;
        b[3..7].copy_from_slice(&16u32.to_le_bytes());
        b[7..15].copy_from_slice(&id.to_le_bytes());
        b[15..19].copy_from_slice(&epoch.to_le_bytes());
        b[19..23].copy_from_slice(&pos.to_le_bytes());
        let _ = self.w.lock().unwrap().write_all(&b);
    }
}

/// What the other threads hand to the node's thread.
enum Ext {
    Msg { from: usize, m: Msg, at: f64 },
    ClientTx(Tx),
    VdfDone { id: u64, out: Digest },
    Stat(Map<String, Value>),
}

/// The part of a running node that all its threads share.
struct Shared {
    c: Cluster,
    id: usize,
    cfg: Config,
    suite: Arc<dyn Suite>,
    start: OnceLock<Instant>,
    events: SyncSender<Ext>,
    out: Vec<Option<[OutQ; 2]>>,
    jrng: Mutex<GoRand>,
    /// Transaction id -> the connection of the client that sent it.
    clients: Mutex<HashMap<u64, Arc<ClientConn>>>,
    log: Mutex<Box<dyn Write + Send>>,

    sent: [AtomicI64; NUM_CLASSES],
    recv: [AtomicI64; NUM_CLASSES],
    msgs: [AtomicI64; NUM_KINDS],
    invalid: AtomicI64,
    dropped: AtomicI64,
    vdf_checks: AtomicI64,
    sequenced: AtomicI64,
    /// Events waiting for the node's thread.
    queued: AtomicI64,
}

impl Shared {
    fn now(&self) -> f64 {
        match self.start.get() {
            Some(s) => s.elapsed().as_secs_f64(),
            None => 1e18, // not started: a message read now is stamped when it is handled
        }
    }

    /// Hands an event to the node's thread; false if the node has stopped.
    fn push(&self, ev: Ext) -> bool {
        self.queued.fetch_add(1, Ordering::Relaxed);
        self.events.send(ev).is_ok()
    }

    /// Writes one JSON line to the node's log.
    fn log(&self, ev: &str, mut kv: Map<String, Value>) {
        let t = self.start.get().map_or(0.0, |s| s.elapsed().as_secs_f64());
        kv.insert("ev".to_string(), json!(ev));
        kv.insert("t".to_string(), json!((t * 1e6).round() / 1e6));
        kv.insert("node".to_string(), json!(self.id));
        let mut line = serde_json::to_vec(&Value::Object(kv)).unwrap_or_default();
        line.push(b'\n');
        let _ = self.log.lock().unwrap().write_all(&line);
    }

    fn enqueue(&self, to: usize, k: Kind, b: Arc<Vec<u8>>) {
        let class = k.class();
        self.sent[class as usize].fetch_add(b.len() as i64, Ordering::Relaxed);
        self.msgs[k as usize].fetch_add(1, Ordering::Relaxed);
        let conn = if class == Class::Payload { 0 } else { 1 };
        let q = match &self.out[to] {
            Some(q) => &q[conn],
            None => return,
        };
        let mut at = Instant::now();
        if let Some(delay) = &self.c.delay_ms {
            // injected wide-area delay; a connection still delivers in order
            let base = delay[self.c.peers[self.id].region][self.c.peers[to].region] / 1000.0;
            let d = {
                let mut r = self.jrng.lock().unwrap();
                let norm = r.norm_float64();
                let exp = r.exp_float64();
                base * go_exp(self.c.jitter_sigma * norm) + exp * self.c.jitter_add_ms / 1000.0
            };
            at += Duration::from_secs_f64(d.max(0.0));
            let mut last = q.last.lock().unwrap();
            if at < *last {
                at = *last;
            }
            *last = at;
        }
        match q.tx.try_send(Frame { b, at }) {
            Ok(()) => {}
            // the peer is not reading: do not stall the node
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

fn connect(addr: &str) -> Option<TcpStream> {
    for a in addr.to_socket_addrs().ok()? {
        if let Ok(c) = TcpStream::connect_timeout(&a, Duration::from_secs(3)) {
            return Some(c);
        }
    }
    None
}

/// Sends the frames of one connection (payload or control) to a peer.
fn writer(sh: Arc<Shared>, to: usize, conn: usize, rx: Receiver<Frame>) {
    let dial = || -> BufWriter<TcpStream> {
        loop {
            if let Some(c) = connect(&sh.c.peers[to].addr) {
                let _ = c.set_nodelay(true);
                let mut bw = BufWriter::with_capacity(1 << 18, c);
                let mut hs = [0u8; 4];
                hs[0..2].copy_from_slice(&(sh.id as u16).to_le_bytes());
                hs[2] = conn as u8;
                let _ = bw.write_all(&hs);
                return bw;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    };
    let mut bw = dial();
    let mut next: Option<Frame> = None;
    loop {
        let f = match next.take() {
            Some(f) => f,
            None => match rx.recv() {
                Ok(f) => f,
                Err(_) => return,
            },
        };
        let now = Instant::now();
        if f.at > now {
            let _ = bw.flush();
            std::thread::sleep(f.at - now);
        }
        if bw.write_all(&f.b).is_err() {
            bw = dial();
            let _ = bw.write_all(&f.b);
        }
        match rx.try_recv() {
            Ok(f) => next = Some(f),
            Err(TryRecvError::Empty) => {
                if bw.flush().is_err() {
                    bw = dial();
                }
            }
            Err(TryRecvError::Disconnected) => {
                let _ = bw.flush();
                return;
            }
        }
    }
}

fn listen(addr: &str) -> std::io::Result<TcpListener> {
    let port = addr.rsplit_once(':').map_or(addr, |(_, p)| p);
    TcpListener::bind(format!("[::]:{}", port)).or_else(|_| TcpListener::bind(format!("0.0.0.0:{}", port)))
}

fn accept(sh: Arc<Shared>, ln: TcpListener, client: bool, verify: SyncSender<Inbound>) {
    for c in ln.incoming() {
        let c = match c {
            Ok(c) => c,
            Err(_) => return,
        };
        let _ = c.set_nodelay(true);
        let (sh, verify) = (sh.clone(), verify.clone());
        std::thread::spawn(move || {
            if client {
                read_client(c, verify)
            } else {
                read_peer(sh, c, verify)
            }
        });
    }
}

/// Reads one frame: its kind byte, its sender and its payload.
fn read_frame(br: &mut impl Read, max: u32) -> Option<(u8, usize, Vec<u8>)> {
    let mut h = [0u8; FRAME_BYTES];
    br.read_exact(&mut h).ok()?;
    let l = u32::from_le_bytes(h[3..7].try_into().unwrap());
    if l > max {
        return None;
    }
    let mut p = vec![0u8; l as usize];
    br.read_exact(&mut p).ok()?;
    Some((h[0], u16::from_le_bytes([h[1], h[2]]) as usize, p))
}

fn read_peer(sh: Arc<Shared>, c: TcpStream, verify: SyncSender<Inbound>) {
    let mut br = BufReader::with_capacity(1 << 18, c);
    let mut hs = [0u8; 4];
    if br.read_exact(&mut hs).is_err() {
        return;
    }
    let from = u16::from_le_bytes([hs[0], hs[1]]) as usize;
    if from >= sh.cfg.n || from == sh.id {
        return;
    }
    let max = (4 * sh.cfg.mb_bytes + (1 << 20)) as u32;
    loop {
        let (k, _, p) = match read_frame(&mut br, max) {
            Some(x) if x.1 == from => x,
            _ => return,
        };
        let class = Kind::from_u8(k).map_or(Class::Agree, |k| k.class());
        sh.recv[class as usize].fetch_add((p.len() + FRAME_BYTES) as i64, Ordering::Relaxed);
        match decode(k, &p, sh.cfg.n) {
            Ok(m) => {
                if verify.send(Inbound { from, m: Some(m), at: sh.now(), cc: None, raw: Vec::new() }).is_err() {
                    return;
                }
            }
            Err(_) => {
                sh.invalid.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

/// Checks every client signature of a vertex and fills in the senders.
fn recover_senders(v: &mut Arc<Vertex>) -> bool {
    let v = match Arc::get_mut(v) {
        Some(v) => v,
        None => return false,
    };
    for tx in v.txs.iter_mut() {
        let sender = match &tx.raw {
            Some(raw) => txsig::recover(raw),
            None => return false,
        };
        match sender {
            Ok(u) => tx.sender = u,
            Err(_) => return false,
        }
    }
    true
}

/// Checks signatures off the node's thread.
fn verifier(sh: Arc<Shared>, rx: Arc<Mutex<Receiver<Inbound>>>) {
    loop {
        let inb = match rx.lock().unwrap().recv() {
            Ok(x) => x,
            Err(_) => return,
        };
        if let Some(cc) = inb.cc {
            let mut tx = parse_tx(&inb.raw);
            match txsig::recover(&inb.raw) {
                Ok(u) => tx.sender = u,
                Err(_) => {
                    sh.invalid.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
            }
            sh.clients.lock().unwrap().insert(tx.id, cc);
            if !sh.push(Ext::ClientTx(tx)) {
                return;
            }
            continue;
        }
        let mut m = match inb.m {
            Some(m) => m,
            None => continue,
        };
        let ok = match &mut m {
            Msg::Vertex(v) => recover_senders(v),
            Msg::VertexResp(x) => match Arc::get_mut(x) {
                Some(x) => recover_senders(&mut x.v),
                None => false,
            },
            _ => true,
        };
        if !ok || !pre_verify(&sh.cfg, sh.suite.as_ref(), inb.from, &m) {
            sh.invalid.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        if !sh.push(Ext::Msg { from: inb.from, m, at: inb.at }) {
            return;
        }
    }
}

fn read_client(c: TcpStream, verify: SyncSender<Inbound>) {
    let w = match c.try_clone() {
        Ok(w) => w,
        Err(_) => return,
    };
    let cc = Arc::new(ClientConn { w: Mutex::new(BufWriter::with_capacity(1 << 16, w)) });
    let mut br = BufReader::with_capacity(1 << 16, c);
    loop {
        let (k, _, p) = match read_frame(&mut br, 1 << 16) {
            Some(x) => x,
            None => return,
        };
        // the length that a transaction states must be its length: vertices are split by it
        if k != Kind::ClientTx as u8 || p.len() < TX_OVERHEAD || u16::from_le_bytes([p[0], p[1]]) as usize != p.len() {
            continue;
        }
        if verify.send(Inbound { from: 0, m: None, at: 0.0, cc: Some(cc.clone()), raw: p }).is_err() {
            return;
        }
    }
}

struct Timer {
    at: Instant,
    seq: u64,
    f: Cont,
}

impl PartialEq for Timer {
    fn eq(&self, o: &Timer) -> bool {
        self.at == o.at && self.seq == o.seq
    }
}
impl Eq for Timer {}
impl PartialOrd for Timer {
    fn partial_cmp(&self, o: &Timer) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Timer {
    // the earliest timer is the greatest element of the heap
    fn cmp(&self, o: &Timer) -> std::cmp::Ordering {
        o.at.cmp(&self.at).then(o.seq.cmp(&self.seq))
    }
}

/// What the node's thread keeps for the node: its timers and the VDF evaluations it
/// waits for.
#[derive(Default)]
struct Local {
    timers: BinaryHeap<Timer>,
    seq: u64,
    vdf: HashMap<u64, VdfCont>,
    vdf_seq: u64,
}

struct RtEnv {
    sh: Arc<Shared>,
    local: Rc<RefCell<Local>>,
    eval: Arc<dyn vdf::Evaluator>,
    rng: GoRand,
}

impl Env for RtEnv {
    fn now(&self) -> f64 {
        self.sh.start.get().map_or(0.0, |s| s.elapsed().as_secs_f64())
    }

    fn send(&mut self, to: usize, m: Msg) {
        let b = Arc::new(encode(&m, self.sh.id, self.sh.cfg.n));
        self.sh.enqueue(to, m.kind(), b);
    }

    fn broadcast(&mut self, m: Msg) {
        let b = Arc::new(encode(&m, self.sh.id, self.sh.cfg.n));
        for j in 0..self.sh.cfg.n {
            if j != self.sh.id {
                self.sh.enqueue(j, m.kind(), b.clone());
            }
        }
    }

    fn after(&mut self, d: f64, f: Cont) {
        let mut l = self.local.borrow_mut();
        l.seq += 1;
        let seq = l.seq;
        let d = if d > 0.0 { Duration::from_secs_f64(d) } else { Duration::ZERO };
        l.timers.push(Timer { at: Instant::now() + d, seq, f });
    }

    fn work(&mut self, _cost: f64, f: Cont) -> Option<Cont> {
        Some(f) // the real time is spent
    }

    fn rand(&mut self) -> &mut GoRand {
        &mut self.rng
    }

    fn start_vdf(&mut self, input: Digest, done: VdfCont) {
        let id = {
            let mut l = self.local.borrow_mut();
            l.vdf_seq += 1;
            let id = l.vdf_seq;
            l.vdf.insert(id, done);
            id
        };
        let t0 = Instant::now();
        let (sh, eval) = (self.sh.clone(), self.eval.clone());
        self.eval.eval(
            input,
            Box::new(move |out: Digest, proof: Vec<u8>| {
                let mut kv = Map::new();
                kv.insert("took".to_string(), json!(t0.elapsed().as_secs_f64()));
                // a node that evaluated the VDF itself need not check its own proof; the
                // first evaluations are checked to exercise and time the verifier
                if !proof.is_empty() && sh.vdf_checks.fetch_add(1, Ordering::Relaxed) < 20 {
                    let t1 = Instant::now();
                    if let Some(ok) = eval.verify(&input, &proof) {
                        kv.insert("proof_ok".to_string(), json!(ok));
                        kv.insert("verify_ms".to_string(), json!(t1.elapsed().as_secs_f64() * 1e3));
                    }
                }
                sh.log("vdf", kv);
                sh.push(Ext::VdfDone { id, out });
            }),
        );
    }
}

struct RtApp {
    sh: Arc<Shared>,
}

fn hex8(d: &Digest) -> String {
    d[..8].iter().map(|b| format!("{:02x}", b)).collect()
}

impl App for RtApp {
    fn proposed(&mut self, _node: usize, epoch: u32, view: u32) {
        let mut kv = Map::new();
        kv.insert("epoch".to_string(), json!(epoch));
        kv.insert("view".to_string(), json!(view));
        self.sh.log("propose", kv);
    }

    fn finalized(&mut self, _node: usize, epoch: u32, view: u32, d: &Digest) {
        let mut kv = Map::new();
        kv.insert("epoch".to_string(), json!(epoch));
        kv.insert("view".to_string(), json!(view));
        kv.insert("bundle".to_string(), json!(hex8(d)));
        self.sh.log("final", kv);
    }

    /// Returns receipts to the clients whose transactions entered here.
    fn sequenced(&mut self, _node: usize, epoch: u32, txs: &[Tx], order: &Digest, carried: usize, dropped: usize) {
        let mut touched: Vec<Arc<ClientConn>> = Vec::new();
        {
            let mut clients = self.sh.clients.lock().unwrap();
            for (i, tx) in txs.iter().enumerate() {
                if let Some(cc) = clients.remove(&tx.id) {
                    cc.receipt(tx.id, epoch, i as u32);
                    if !touched.iter().any(|t| Arc::ptr_eq(t, &cc)) {
                        touched.push(cc);
                    }
                }
            }
        }
        for cc in touched {
            let _ = cc.w.lock().unwrap().flush();
        }
        self.sh.sequenced.fetch_add(txs.len() as i64, Ordering::Relaxed);
        let mut kv = Map::new();
        kv.insert("epoch".to_string(), json!(epoch));
        kv.insert("ntx".to_string(), json!(txs.len()));
        kv.insert("order".to_string(), json!(hex8(order)));
        kv.insert("carried".to_string(), json!(carried));
        kv.insert("dropped".to_string(), json!(dropped));
        self.sh.log("seq", kv);
    }
}

/// CPU time of this process (user and system), in seconds.
fn cpu_seconds() -> f64 {
    // SAFETY: getrusage fills the struct that it is given.
    unsafe {
        let mut ru: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut ru);
        (ru.ru_utime.tv_sec + ru.ru_stime.tv_sec) as f64 + (ru.ru_utime.tv_usec + ru.ru_stime.tv_usec) as f64 / 1e6
    }
}

/// Logs CPU time and traffic once per second.
fn stat_loop(sh: Arc<Shared>) {
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let mut kv = Map::new();
        kv.insert("cpu_s".to_string(), json!(cpu_seconds()));
        kv.insert("sequenced".to_string(), json!(sh.sequenced.load(Ordering::Relaxed)));
        kv.insert("invalid".to_string(), json!(sh.invalid.load(Ordering::Relaxed)));
        kv.insert("dropped".to_string(), json!(sh.dropped.load(Ordering::Relaxed)));
        for c in 0..NUM_CLASSES {
            kv.insert(format!("sent{}", c), json!(sh.sent[c].load(Ordering::Relaxed)));
            kv.insert(format!("recv{}", c), json!(sh.recv[c].load(Ordering::Relaxed)));
        }
        kv.insert("queue".to_string(), json!(sh.queued.load(Ordering::Relaxed)));
        if !sh.push(Ext::Stat(kv)) {
            return;
        }
    }
}

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_sig: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

/// Runs node `id` of the cluster until `run_for` seconds after the start (none: until the
/// process is interrupted). The log receives one JSON object per line.
pub fn run_node(c: Cluster, id: usize, suite: Arc<dyn Suite>, eval: Arc<dyn vdf::Evaluator>, logw: Box<dyn Write + Send>, run_for: Option<f64>) -> Result<(), String> {
    let cfg = c.config();
    let n = cfg.n;
    if id >= n {
        return Err(format!("node {} is not in the configuration of {} nodes", id, n));
    }
    let me = c.peers[id].clone();
    let ln = listen(&me.addr).map_err(|e| format!("listen {}: {}", me.addr, e))?;
    let cl = listen(&me.client).map_err(|e| format!("listen {}: {}", me.client, e))?;
    let (events, inbox) = sync_channel::<Ext>(1 << 16);
    let (verify_tx, verify_rx) = sync_channel::<Inbound>(1 << 14);
    let mut out = Vec::with_capacity(n);
    let mut out_rx = Vec::new();
    for j in 0..n {
        if j == id {
            out.push(None);
            continue;
        }
        let (t0, r0) = sync_channel::<Frame>(1 << 13);
        let (t1, r1) = sync_channel::<Frame>(1 << 13);
        out.push(Some([OutQ { tx: t0, last: Mutex::new(Instant::now()) }, OutQ { tx: t1, last: Mutex::new(Instant::now()) }]));
        out_rx.push((j, 0, r0));
        out_rx.push((j, 1, r1));
    }
    let sh = Arc::new(Shared {
        c: c.clone(),
        id,
        cfg: cfg.clone(),
        suite: suite.clone(),
        start: OnceLock::new(),
        events,
        out,
        jrng: Mutex::new(GoRand::new(id as i64 * 104729 + 3)),
        clients: Mutex::new(HashMap::new()),
        log: Mutex::new(logw),
        sent: Default::default(),
        recv: Default::default(),
        msgs: Default::default(),
        invalid: AtomicI64::new(0),
        dropped: AtomicI64::new(0),
        vdf_checks: AtomicI64::new(0),
        sequenced: AtomicI64::new(0),
        queued: AtomicI64::new(0),
    });
    {
        let (s, v) = (sh.clone(), verify_tx.clone());
        std::thread::spawn(move || accept(s, ln, false, v));
        let (s, v) = (sh.clone(), verify_tx.clone());
        std::thread::spawn(move || accept(s, cl, true, v));
    }
    for (j, conn, rx) in out_rx {
        let s = sh.clone();
        std::thread::spawn(move || writer(s, j, conn, rx));
    }
    let threads = std::thread::available_parallelism().map_or(1, |x| x.get());
    let verify_rx = Arc::new(Mutex::new(verify_rx));
    for _ in 0..threads {
        let (s, rx) = (sh.clone(), verify_rx.clone());
        std::thread::spawn(move || verifier(s, rx));
    }
    // SAFETY: the handlers only set a flag.
    unsafe {
        libc::signal(libc::SIGINT, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t);
        libc::signal(libc::SIGTERM, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t);
    }
    // epoch 0 starts at the agreed wall-clock time
    let wait = c.until_start();
    let deadline = run_for.map(|d| {
        // counted from the agreed start
        let wall = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |x| x.as_secs_f64());
        let left = if c.start_at > 0.0 { c.start_at - wall + d } else { d };
        Instant::now() + Duration::from_secs_f64(left.max(0.0))
    });
    std::thread::sleep(wait);
    let _ = sh.start.set(Instant::now());
    let mut kv = Map::new();
    kv.insert("n".to_string(), json!(n));
    kv.insert("vdf".to_string(), json!(c.vdf));
    kv.insert("threads".to_string(), json!(threads));
    sh.log("start", kv);

    let local = Rc::new(RefCell::new(Local::default()));
    let env = RtEnv { sh: sh.clone(), local: local.clone(), eval, rng: GoRand::new(id as i64 * 7919 + 17) };
    let mut node = Node::new(id, Rc::new(cfg), Box::new(env), suite, Some(Box::new(RtApp { sh: sh.clone() })));
    node.start();
    {
        let s = sh.clone();
        std::thread::spawn(move || stat_loop(s));
    }
    loop {
        // timers that are due, in the order of their deadlines
        loop {
            let due = {
                let mut l = local.borrow_mut();
                match l.timers.peek() {
                    Some(t) if t.at <= Instant::now() => l.timers.pop(),
                    _ => None,
                }
            };
            match due {
                Some(t) => (t.f)(&mut node),
                None => break,
            }
        }
        let now = Instant::now();
        if STOP.load(Ordering::SeqCst) || deadline.map_or(false, |d| now >= d) {
            break;
        }
        let mut wait = Duration::from_millis(100);
        if let Some(t) = local.borrow().timers.peek() {
            wait = wait.min(t.at.saturating_duration_since(now));
        }
        if let Some(d) = deadline {
            wait = wait.min(d.saturating_duration_since(now));
        }
        let ev = inbox.recv_timeout(wait);
        if ev.is_ok() {
            sh.queued.fetch_sub(1, Ordering::Relaxed);
        }
        match ev {
            Ok(Ext::Msg { from, m, at }) => node.on_msg_at(from, &m, at),
            Ok(Ext::ClientTx(tx)) => node.on_client_tx(tx),
            Ok(Ext::VdfDone { id, out }) => {
                let done = local.borrow_mut().vdf.remove(&id);
                if let Some(done) = done {
                    done(&mut node, out);
                }
            }
            Ok(Ext::Stat(mut kv)) => {
                kv.insert("view_changes".to_string(), json!(node.stats.view_changes));
                kv.insert("fetches".to_string(), json!(node.stats.fetches));
                kv.insert("carried".to_string(), json!(node.stats.carried));
                kv.insert("duplicates".to_string(), json!(node.stats.duplicates));
                sh.log("stat", kv);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    let _ = sh.log.lock().unwrap().flush();
    Ok(())
}
