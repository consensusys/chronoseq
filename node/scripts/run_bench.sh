#!/bin/bash
# Measures the CPU costs that the emulation charges (single thread, on an
# otherwise idle machine) and regenerates crates/emu/src/costs_bench.rs from them:
#   results/bench_rust_runs.csv   every run of chronoseq-bench
#   results/bench_rust.csv        medians over the runs
#   results/bench_newview.txt     verification of a view-change proposal (n = 32)
# Usage: bash node/scripts/run_bench.sh [runs]
set -e
cd "$(dirname "$0")/.."
RUNS=${1:-5}
RES=../results
cargo build --release -p chronoseq-rt
cargo test --release -p chronoseq-core --test newview --no-run 2>/dev/null
echo "run,primitive,q,microseconds" > "$RES/bench_rust_runs.csv"
: > "$RES/bench_newview.txt"
for r in $(seq 1 "$RUNS"); do
  ./target/release/chronoseq-bench | tail -n +2 | sed "s/^/$r,/" >> "$RES/bench_rust_runs.csv"
  cargo test --release -p chronoseq-core --test newview -- --nocapture 2>&1 | grep -o 'newview_verify_ms.*' >> "$RES/bench_newview.txt"
done
( echo "# $(rustc --version)"; grep -m1 "model name" /proc/cpuinfo; nproc; date -u +%FT%TZ ) > "$RES/bench_rust_info.txt"
python3 scripts/gen_costs.py
cargo build --release -p chronoseq-emu
