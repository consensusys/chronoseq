#!/usr/bin/env python3
"""Collects the summary.json of every run in a folder into local_runs.csv."""
import glob
import json
import os
import sys

out = sys.argv[1]
keys = ["n", "rate", "vdf", "mb_timeout", "epochs_final", "epochs_sequenced", "disagreements", "view_change_epochs",
        "cut_interval", "cpu_cores_mean", "sent_payload_kBps", "sent_lane_kBps", "sent_agree_kBps", "sent_fetch_kBps",
        "invalid", "dropped_frames", "vdf_mean_s", "vdf_evaluations", "vdf_proofs_checked", "vdf_proofs_valid",
        "crashed", "crash_at", "epochs_after_crash", "view_change_epochs_after_crash", "live_sent", "live_receipts"]
ck = ["sent", "receipts", "window", "sequenced_in_window", "p50", "p95", "p99"]
with open(os.path.join(out, "local_runs.csv"), "w") as f:
    f.write(",".join(["run"] + keys + ck) + "\n")
    for d in sorted(glob.glob(os.path.join(out, "*_*"))):
        p = os.path.join(d, "summary.json")
        if not os.path.exists(p):
            continue
        s = json.load(open(p))
        f.write(",".join([os.path.basename(d)] + [str(s.get(k, "") if s.get(k) is not None else "") for k in keys] + [str(s["client"].get(k, "")) for k in ck]) + "\n")
print(open(os.path.join(out, "local_runs.csv")).read())
