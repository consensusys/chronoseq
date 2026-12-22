#!/bin/bash
# Functional checks on real sockets, all processes on this machine (see README):
#   A. 4 processes, 200 tx/s, 50 ms seal timeout, VDF delay emulated by a 0.75 s timer
#   B. 8 processes, 200 tx/s, 200 ms seal timeout, same
#   C. 4 processes, 100 tx/s, the real class-group VDF shortened to 5000 squarings,
#      because the evaluations of all nodes share this machine's cores
#   D. as A, with one process killed after 8 s: the other three must go on through view changes
# Wide-area delays (measured medians, with jitter) are injected by the senders.
set -e
cd "$(dirname "$0")/.."
cargo build --release -p chronoseq-rt
OUT=../results/local
REPS=${1:-3}
mkdir -p "$OUT"
if [ "$REPS" = reanalyse ]; then
  # recompute the summaries of the existing runs from their logs
  for d in "$OUT"/*_*/; do python3 scripts/local_cluster.py --analyse-only --out "$d"; done
  python3 scripts/collect_local.py "$OUT"
  exit 0
fi
for s in $(seq 1 "$REPS"); do
  python3 scripts/local_cluster.py --n 4 --rate 200 --duration 20 --drain 8 --seed "$s" --base-port 9100 --out "$OUT/A_n4_$s" > /dev/null
  python3 scripts/local_cluster.py --n 8 --rate 200 --duration 20 --drain 8 --mb-timeout 0.2 --seed "$s" --base-port 9200 --out "$OUT/B_n8_$s" > /dev/null
done
python3 scripts/local_cluster.py --n 4 --rate 100 --duration 20 --drain 8 --mb-timeout 0.2 --vdf chia --vdf-iters 5000 --vdf-workers 2 --seed 1 --base-port 9300 --out "$OUT/C_n4_chia_1" > /dev/null
python3 scripts/local_cluster.py --n 4 --rate 200 --duration 20 --drain 8 --crash 3@8 --seed 1 --base-port 9400 --out "$OUT/D_n4_crash_1" > /dev/null
python3 scripts/collect_local.py "$OUT"
