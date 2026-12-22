#!/usr/bin/env python3
"""Compares two CSV files of emulation runs column by column (all but wall_s)."""
import csv, sys
a = list(csv.reader(open(sys.argv[1])))
b = list(csv.reader(open(sys.argv[2])))
if a[0] != b[0]:
    print("HEADERS DIFFER", a[0], b[0]); sys.exit(1)
if len(a) != len(b):
    print("ROW COUNTS DIFFER", len(a), len(b)); sys.exit(1)
bad = 0
wa = wb = 0.0
for ra, rb in zip(a[1:], b[1:]):
    d = [(h, x, y) for h, x, y in zip(a[0], ra, rb) if x != y and h != "wall_s"]
    wa += float(ra[a[0].index("wall_s")]); wb += float(rb[a[0].index("wall_s")])
    if d:
        bad += 1
        if bad <= 5:
            print("DIFF", ra[:7], d[:6])
print("%s: %d rows, %d differ; wall time of the runs: %.1f s vs %.1f s" % (sys.argv[1].split("/")[-1], len(a) - 1, bad, wa, wb))
sys.exit(1 if bad else 0)
