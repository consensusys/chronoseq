#!/usr/bin/env python3
"""Run a ChronoSeq committee as separate processes on this machine.

Every node is its own OS process and talks to the others over TCP with real
BLS and secp256k1 signatures. Wide-area delays are injected by the sender
(measured one-way delays between Sydney, Singapore and Oregon, with the
jitter model of the emulation) unless --no-delay is given.

  python3 scripts/local_cluster.py --n 4 --rate 300 --duration 20 --out /tmp/run

The script writes cluster.json, one JSON-lines log per node, the client's
latencies and summary.json, and checks that all nodes finalized and sequenced
the same thing in every epoch.
"""
import argparse
import collections
import json
import os
import statistics
import subprocess
import sys
import threading
import time

RTT_MS = [[1.16, 174.39, 144.57], [174.39, 1.22, 177.10], [144.57, 177.10, 9.13]]
HERE = os.path.dirname(os.path.abspath(__file__))
BIN = os.path.join(HERE, "..", "target", "release")
WARMUP = 2.0  # seconds excluded from the statistics, as in chronoseq-client


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--n", type=int, default=4)
    ap.add_argument("--rate", type=float, default=300)
    ap.add_argument("--duration", type=float, default=20)
    ap.add_argument("--drain", type=float, default=8)
    ap.add_argument("--vdf", default="sleep", choices=["sleep", "chia", "hash"])
    ap.add_argument("--tvdf", type=float, default=0.75)
    ap.add_argument("--vdf-iters", type=int, default=0)
    ap.add_argument("--vdf-workers", type=int, default=3)
    ap.add_argument("--mb-timeout", type=float, default=0.05)
    ap.add_argument("--cut-min", type=float, default=0.05, help="minimum time between two proposals (s)")
    ap.add_argument("--no-delay", action="store_true")
    ap.add_argument("--delta", type=float, default=0.12)
    ap.add_argument("--base-port", type=int, default=9100)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--out", default="/tmp/chronoseq-local")
    ap.add_argument("--analyse-only", action="store_true", help="recompute summary.json from the logs in --out")
    ap.add_argument("--crash", default="", help="ID@T: kill node ID T seconds after the start (a crash fault)")
    a = ap.parse_args()
    if a.analyse_only:
        path = os.path.join(a.out, "summary.json")
        old = json.load(open(path))
        old.update(analyse(a.out, old["n"], old["client"]["duration"], old.get("crashed"), old.get("crash_at")))
        json.dump(old, open(path, "w"), indent=1)
        return
    os.makedirs(a.out, exist_ok=True)
    n = a.n
    cluster = dict(
        peers=[dict(id=i, addr=f"127.0.0.1:{a.base_port + i}", client=f"127.0.0.1:{a.base_port + 1000 + i}", region=i % 3)
               for i in range(n)],
        seed=f"local-{a.seed}", delta=a.delta, tau_acc=4 * a.delta, tau_vc=6 * a.delta + 0.01, cut_min=a.cut_min,
        mb_bytes=64 * 1024, mb_timeout=a.mb_timeout, k=32, link_mbps=0,
        vdf=a.vdf, vdf_iters=a.vdf_iters, t_vdf=a.tvdf, vdf_workers=a.vdf_workers,
        start_at=time.time() + 3.0,
    )
    if not a.no_delay:
        cluster.update(delay_ms=[[x / 2 for x in row] for row in RTT_MS], jitter_sigma=0.05, jitter_add_ms=1.0)
    cfg = os.path.join(a.out, "cluster.json")
    json.dump(cluster, open(cfg, "w"), indent=1)
    total = a.duration + a.drain
    procs = []
    for i in range(n):
        procs.append(subprocess.Popen([os.path.join(BIN, "chronoseq-node"), "-config", cfg, "-id", str(i),
                                       "-log", os.path.join(a.out, f"node_{i}.jsonl"), "-duration", str(total + 1)]))
    crashed, crash_at = None, None
    if a.crash:
        crashed, crash_at = int(a.crash.split("@")[0]), float(a.crash.split("@")[1])
        threading.Timer(max(0.0, cluster["start_at"] + crash_at - time.time()), procs[crashed].kill).start()
    cl = subprocess.run([os.path.join(BIN, "chronoseq-client"), "-config", cfg, "-rate", str(a.rate),
                         "-duration", str(a.duration), "-drain", str(a.drain), "-seed", str(a.seed),
                         "-out", os.path.join(a.out, "latencies.csv")], capture_output=True, text=True)
    for p in procs:
        p.wait()
    client = json.loads(cl.stdout.strip().splitlines()[-1]) if cl.stdout.strip() else {"error": cl.stderr[-400:]}
    summary = analyse(a.out, n, a.duration, crashed, crash_at)
    summary.update(client=client, n=n, rate=a.rate, vdf=a.vdf, t_vdf=a.tvdf, vdf_iters=a.vdf_iters, delays=not a.no_delay,
                   mb_timeout=a.mb_timeout, cut_min=a.cut_min, crashed=crashed, crash_at=crash_at)
    if crashed is not None and "sent_by_node" in client:
        # transactions submitted to the nodes that stayed up, and the receipts for them
        summary["live_sent"] = sum(x for i, x in enumerate(client["sent_by_node"]) if i != crashed)
        summary["live_receipts"] = sum(x for i, x in enumerate(client["receipts_by_node"]) if i != crashed)
    json.dump(summary, open(os.path.join(a.out, "summary.json"), "w"), indent=1)
    print(json.dumps(summary, indent=1))


def analyse(out, n, duration, crashed=None, crash_at=None):
    final = collections.defaultdict(dict)   # epoch -> node -> bundle digest
    order = collections.defaultdict(dict)   # epoch -> node -> order digest
    props, views, stats, first, vdf, vfy, vok = [], 0, {}, {}, [], [], []
    ftime, fview = {}, {}                   # at the watched node: when and in which view each epoch became final
    live_n = n - (crashed is not None)
    watch = 0 if crashed != 0 else 1        # the node whose log counts the view changes
    for i in range(n):
        last = None
        for line in open(os.path.join(out, f"node_{i}.jsonl")):
            try:
                e = json.loads(line)
            except ValueError:
                continue
            if e["ev"] == "final":
                final[e["epoch"]][i] = e["bundle"]
                if i == watch:
                    ftime[e["epoch"]], fview[e["epoch"]] = e["t"], e["view"]
                    views += e["view"] > 0
            elif e["ev"] == "seq":
                order[e["epoch"]][i] = e["order"]
            elif e["ev"] == "propose" and e["view"] == 0:
                props.append(e["t"])
            elif e["ev"] == "vdf":
                vdf.append(e["took"])
                if "verify_ms" in e:
                    vfy.append(e["verify_ms"])
                    vok.append(bool(e["proof_ok"]))
            elif e["ev"] == "stat":
                # counters at the start and at the end of the measurement window
                if e["t"] >= WARMUP - 0.5 and i not in first:
                    first[i] = e
                if e["t"] <= duration + 0.5:
                    last = e
        stats[i] = last
    mism = sum(1 for d in list(final.values()) + list(order.values()) if len(set(d.values())) > 1)
    props.sort()
    gaps = [b - x for x, b in zip(props, props[1:]) if 2 < b < duration]
    if crashed is not None:
        # epochs that every node which stayed up finalized, and those among them after the crash
        res_live = [e for e, d in final.items() if sum(1 for i in d if i != crashed) == live_n]
        after = [e for e in res_live if ftime.get(e, 0) > crash_at]
    res = dict(epochs_final=len(final), epochs_sequenced=sum(1 for d in order.values() if len([i for i in d if i != crashed]) == live_n),
               disagreements=mism, view_change_epochs=views,
               cut_interval=statistics.median(gaps) if gaps else None,
               vdf_mean_s=statistics.mean(vdf) if vdf else None, vdf_evaluations=len(vdf),
               vdf_proofs_checked=len(vfy), vdf_proofs_valid=sum(vok),
               vdf_verify_ms=statistics.median(vfy) if vfy else None)
    if crashed is not None:
        res["epochs_after_crash"] = len(after)
        res["view_change_epochs_after_crash"] = sum(1 for e in after if fview.get(e, 0) > 0)
        res["epochs_final_live"] = len(res_live)
    live = [i for i in stats if stats[i] and i in first and stats[i]["t"] > first[i]["t"] and i != crashed]
    if live:
        # rates over the measurement window (after the warm-up, while the load is applied), as in the emulation
        rate = lambda key: statistics.mean((stats[i][key] - first[i][key]) / (stats[i]["t"] - first[i]["t"]) for i in live)
        res["cpu_cores_mean"] = rate("cpu_s")
        for c, name in enumerate(["payload", "lane", "agree", "fetch"]):
            res[f"sent_{name}_kBps"] = rate(f"sent{c}") / 1e3
        live = [stats[i] for i in live]
        res["invalid"] = sum(s["invalid"] for s in live)
        res["dropped_frames"] = sum(s["dropped"] for s in live)
        res["view_changes_sent"] = sum(s["view_changes"] for s in live)
    return res


if __name__ == "__main__":
    main()
