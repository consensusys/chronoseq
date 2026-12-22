#!/usr/bin/env python3
"""What the two corrections change: Go's rows of 20 December against the rows of the
final Rust code run with Go's cost table (same seeds). Per experiment: rows that differ,
and for the main metrics the mean over all runs in both and the largest relative
difference of a case mean (case = all columns that identify a configuration but the seed)."""
import csv, sys, os, collections, math
A, B = sys.argv[1], sys.argv[2]
METRICS = ["p50", "p99", "cut_interval", "epochs", "view_epochs", "agree_MBps", "ctrl_share", "cores_mean", "cores_max", "carried", "included"]
KEY = ["exp", "mode", "extra", "n", "load", "f", "tvdf"]
tot_rows = tot_diff = 0
print("experiment,rows,rows_differ,metric,mean_go,mean_rust_corrected,rel_diff_of_means_pct,max_rel_diff_of_case_means_pct")
worst = collections.defaultdict(float)
for fn in sorted(os.listdir(A)):
    if not fn.endswith("_runs.csv"):
        continue
    a = list(csv.DictReader(open(os.path.join(A, fn))))
    b = list(csv.DictReader(open(os.path.join(B, fn))))
    assert len(a) == len(b), (fn, len(a), len(b))
    nd = 0
    for ra, rb in zip(a, b):
        assert all(ra[k] == rb[k] for k in KEY + ["seed"]), (fn, ra, rb)
        if any(ra[h] != rb[h] for h in ra if h != "wall_s"):
            nd += 1
    tot_rows += len(a); tot_diff += nd
    exp = fn[:-9]
    for m in METRICS:
        xa = [float(r[m]) for r in a]; xb = [float(r[m]) for r in b]
        ma = sum(xa) / len(xa); mb = sum(xb) / len(xb)
        rel = 100 * (mb - ma) / ma if ma else (0.0 if mb == 0 else float("inf"))
        ca = collections.defaultdict(list); cb = collections.defaultdict(list)
        for ra, rb in zip(a, b):
            k = tuple(ra[x] for x in KEY)
            ca[k].append(float(ra[m])); cb[k].append(float(rb[m]))
        mx = 0.0
        for k in ca:
            u = sum(ca[k]) / len(ca[k]); v = sum(cb[k]) / len(cb[k])
            if u:
                mx = max(mx, abs(100 * (v - u) / u))
            elif v:
                mx = float("inf")
        worst[m] = max(worst[m], mx)
        print("%s,%d,%d,%s,%.6g,%.6g,%+.3f,%.3f" % (exp, len(a), nd, m, ma, mb, rel, mx))
    # mismatches must stay zero
    print("%s,%d,%d,mismatch_sum,%d,%d,," % (exp, len(a), nd, sum(int(r["mismatch"]) for r in a), sum(int(r["mismatch"]) for r in b)))
print("TOTAL rows %d, differ %d" % (tot_rows, tot_diff), file=sys.stderr)
print("largest relative difference of a case mean, per metric (%):", {m: round(v, 3) for m, v in worst.items()}, file=sys.stderr)
