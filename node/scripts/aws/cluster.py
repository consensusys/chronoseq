#!/usr/bin/env python3
"""Run ChronoSeq on a set of machines over ssh (one node per machine).

  hosts.txt        one machine per line:
                     node   <ssh target> <address the other nodes use> <region 0|1|2>
                     client <ssh target> <region 0|1|2>
  cluster.py setup       install the build tools on the first node machine, build the
                         binaries there with cargo and copy them to all machines
  cluster.py calibrate   measure the VDF speed on the first node machine and print the
                         number of squarings for A_max = 1 and 2
  cluster.py run ...     start the nodes and one load generator per region, wait, fetch
                         the logs, check that all nodes agree and append one line to
                         results/aws/aws_runs.csv

Every ssh and scp command is printed before it runs; --dry-run only prints them.
The script needs passwordless ssh (an agent or ~/.ssh/config) to every machine.
See AWS_RUN.md for the whole procedure.
"""
import argparse
import csv
import json
import math
import os
import shlex
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
NODE = os.path.abspath(os.path.join(HERE, "..", ".."))          # node/
REPO = os.path.abspath(os.path.join(NODE, ".."))
sys.path.insert(0, os.path.join(NODE, "scripts"))
from local_cluster import analyse  # noqa: E402

REMOTE = "chronoseq"       # working directory on every machine
PORT, CPORT = 9100, 9200   # node-to-node and client ports
W = 0.72                   # seed window (s)
DRY = False


def sh(cmd, check=True, capture=False):
    print("+", cmd if isinstance(cmd, str) else " ".join(shlex.quote(c) for c in cmd), flush=True)
    if DRY:
        return ""
    r = subprocess.run(cmd, shell=isinstance(cmd, str), check=check, text=True,
                       stdout=subprocess.PIPE if capture else None)
    return r.stdout if capture else ""


def ssh(host, cmd, **kw):
    return sh(["ssh", "-o", "StrictHostKeyChecking=accept-new", host, cmd], **kw)


def scp(src, dst):
    sh(["scp", "-q", "-o", "StrictHostKeyChecking=accept-new"] + (src if isinstance(src, list) else [src]) + [dst])


def read_hosts(path):
    nodes, clients = [], []
    for line in open(path):
        p = line.split("#")[0].split()
        if not p:
            continue
        if p[0] == "node":
            nodes.append(dict(ssh=p[1], addr=p[2], region=int(p[3])))
        elif p[0] == "client":
            clients.append(dict(ssh=p[1], region=int(p[2])))
        else:
            raise SystemExit(f"hosts file: unknown role {p[0]!r}")
    return nodes, clients


def setup(a):
    nodes, clients = read_hosts(a.hosts)
    b = nodes[0]["ssh"]
    # C and C++ compilers, cmake, libclang and GMP for the class-group VDF (chiavdf); Rust from rustup
    ssh(b, "sudo apt-get update -qq && sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq "
           "build-essential cmake clang libclang-dev libgmp-dev curl rsync")
    ssh(b, "command -v cargo >/dev/null || test -x $HOME/.cargo/bin/cargo || "
           "(curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal)")
    sh(["rsync", "-az", "--delete", "--exclude", "target", "-e", "ssh -o StrictHostKeyChecking=accept-new", NODE + "/", f"{b}:{REMOTE}-src/"])
    ssh(b, f"cd {REMOTE}-src && PATH=$HOME/.cargo/bin:$PATH cargo build --release --locked -p chronoseq-rt")
    os.makedirs(os.path.join(NODE, "target", "remote"), exist_ok=True)
    names = ("chronoseq-node", "chronoseq-client", "chronoseq-bench")
    scp([f"{b}:{REMOTE}-src/target/release/{f}" for f in names], os.path.join(NODE, "target", "remote") + "/")
    files = [os.path.join(NODE, "target", "remote", f) for f in names]
    for m in nodes + clients:
        # the binaries load GMP at run time (the node evaluates the class-group VDF in worker processes of its own)
        ssh(m["ssh"], f"mkdir -p {REMOTE}; ldconfig -p | grep -q libgmp.so.10 || "
                      "(sudo apt-get update -qq; sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq libgmp10)")
        scp(files, f"{m['ssh']}:{REMOTE}/")
    print("setup done")


def base_cluster(nodes, a, vdf, iters, start_at):
    return dict(
        peers=[dict(id=i, addr=f"{m['addr']}:{PORT}", client=f"{m['addr']}:{CPORT}", region=m["region"])
               for i, m in enumerate(nodes)],
        seed=f"aws-{a.seed}", delta=a.delta, tau_acc=4 * a.delta, tau_vc=6 * a.delta + 0.01, cut_min=0.05,
        mb_bytes=64 * 1024, mb_timeout=0.05, k=32, link_mbps=0,
        vdf=vdf, vdf_iters=iters, t_vdf=a.tvdf, vdf_workers=a.vdf_workers, start_at=start_at)


def calibrate(a):
    nodes, _ = read_hosts(a.hosts)
    cfg = base_cluster(nodes[:1], a, "chia", 100000, 0)
    path = "/tmp/chronoseq-calib.json"
    json.dump(cfg, open(path, "w"))
    scp(path, f"{nodes[0]['ssh']}:{REMOTE}/calib.json")
    rates = []
    for _ in range(a.reps):
        out = ssh(nodes[0]["ssh"], f"cd {REMOTE} && ./chronoseq-node -config calib.json -calibrate 200000", capture=True)
        if out:
            rates.append(float(out.split()[0]))
    if not rates:
        return
    r = max(rates)
    print(f"squarings/s: {[round(x) for x in rates]} (fastest {r:.0f})")
    for amax in (1, 2):
        it = int(math.ceil(r * amax * W * 1.02 / 1000.0)) * 1000
        print(f"A_max = {amax}: --vdf-iters {it}   (T_VDF about {it / r:.2f} s at the fastest rate)")


def run(a):
    nodes, clients = read_hosts(a.hosts)
    nodes = nodes[:a.n] if a.n else nodes
    n = len(nodes)
    if a.vdf == "chia" and not a.vdf_iters:
        raise SystemExit("--vdf-iters is required with --vdf chia (see `cluster.py calibrate`)")
    name = a.name or f"n{n}_r{int(a.rate)}_{a.vdf}_s{a.seed}"
    out = os.path.join(REPO, "results", "aws", name)
    os.makedirs(out, exist_ok=True)
    total = a.duration + a.drain
    cfg = base_cluster(nodes, a, a.vdf, a.vdf_iters, time.time() + a.lead)
    path = os.path.join(out, "cluster.json")
    json.dump(cfg, open(path, "w"), indent=1)
    for m in nodes + clients:
        scp(path, f"{m['ssh']}:{REMOTE}/cluster.json")
    for i, m in enumerate(nodes):
        ssh(m["ssh"], f"cd {REMOTE} && pkill chronoseq-node; rm -f node_*.jsonl; "
                      f"nohup ./chronoseq-node -config cluster.json -id {i} -log node_{i}.jsonl -duration {total + 2} "
                      f"> node_{i}.out 2>&1 < /dev/null &")
    regions = sorted({m["region"] for m in nodes})
    procs = []
    for c in clients:
        if c["region"] not in regions:
            continue
        share = a.rate * sum(1 for m in nodes if m["region"] == c["region"]) / n
        cmd = (f"cd {REMOTE} && ./chronoseq-client -config cluster.json -rate {share:.1f} -duration {a.duration} "
               f"-drain {a.drain} -nodes {c['region']} -seed {a.seed * 10 + c['region']} -accounts {a.accounts} "
               f"-out lat_{c['region']}.csv > client_{c['region']}.json")
        print("+ ssh", c["ssh"], cmd, flush=True)
        if not DRY:
            procs.append(subprocess.Popen(["ssh", "-o", "StrictHostKeyChecking=accept-new", c["ssh"], cmd]))
    for p in procs:
        p.wait()
    if not DRY:
        time.sleep(max(0.0, cfg["start_at"] + total + 4 - time.time()))
    for i, m in enumerate(nodes):
        scp(f"{m['ssh']}:{REMOTE}/node_{i}.jsonl", out + "/")
    lat = []
    for c in clients:
        if c["region"] in regions:
            scp(f"{c['ssh']}:{REMOTE}/client_{c['region']}.json", out + "/")
            scp(f"{c['ssh']}:{REMOTE}/lat_{c['region']}.csv", out + "/")
    if DRY:
        return
    summary = analyse(out, n, a.duration)
    sent = receipts = 0
    for c in clients:
        if c["region"] not in regions:
            continue
        cj = json.load(open(os.path.join(out, f"client_{c['region']}.json")))
        sent += cj["sent"]
        receipts += cj["receipts"]
        for row in csv.DictReader(open(os.path.join(out, f"lat_{c['region']}.csv"))):
            if a.warmup <= float(row["submit_s"]) <= a.duration - 0.5:
                lat.append(float(row["latency_s"]))
    lat.sort()
    pct = lambda q: lat[int(q / 100 * (len(lat) - 1))] if lat else float("nan")
    summary.update(run=name, n=n, rate=a.rate, vdf=a.vdf, vdf_iters=a.vdf_iters, sent=sent, receipts=receipts,
                   p50=pct(50), p95=pct(95), p99=pct(99))
    json.dump(summary, open(os.path.join(out, "summary.json"), "w"), indent=1)
    keys = ["run", "n", "rate", "vdf", "vdf_iters", "epochs_final", "epochs_sequenced", "disagreements",
            "view_change_epochs", "cut_interval", "cpu_cores_mean", "sent_payload_kBps", "sent_lane_kBps",
            "sent_agree_kBps", "sent_fetch_kBps", "invalid", "dropped_frames", "vdf_mean_s", "vdf_evaluations",
            "sent", "receipts", "p50", "p95", "p99"]
    table = os.path.join(REPO, "results", "aws", "aws_runs.csv")
    new = not os.path.exists(table)
    with open(table, "a") as f:
        if new:
            f.write(",".join(keys) + "\n")
        f.write(",".join(str(summary.get(k, "")) for k in keys) + "\n")
    print(json.dumps(summary, indent=1))


def main():
    global DRY
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--hosts", default=os.path.join(HERE, "hosts.txt"))
    ap.add_argument("--dry-run", action="store_true")
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("setup")
    c = sub.add_parser("calibrate")
    c.add_argument("--reps", type=int, default=5)
    r = sub.add_parser("run")
    r.add_argument("--n", type=int, default=0, help="use the first n node machines (default: all)")
    r.add_argument("--rate", type=float, default=2000, help="offered load in tx/s, split over the regions")
    r.add_argument("--duration", type=float, default=60)
    r.add_argument("--drain", type=float, default=15)
    r.add_argument("--warmup", type=float, default=5)
    r.add_argument("--vdf", default="chia", choices=["chia", "sleep"])
    r.add_argument("--vdf-iters", type=int, default=0)
    r.add_argument("--lead", type=float, default=20, help="seconds between now and the start of epoch 0")
    r.add_argument("--accounts", type=int, default=333)
    r.add_argument("--name", default="")
    for p in (c, r):
        p.add_argument("--delta", type=float, default=0.12)
        p.add_argument("--tvdf", type=float, default=0.75)
        p.add_argument("--vdf-workers", type=int, default=4)
        p.add_argument("--seed", type=int, default=1)
    a = ap.parse_args()
    DRY = a.dry_run
    {"setup": setup, "calibrate": calibrate, "run": run}[a.cmd](a)


if __name__ == "__main__":
    main()
