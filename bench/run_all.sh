#!/usr/bin/env bash
# Benchmarks behind the paper's computational-cost numbers. Run them on an
# otherwise idle machine. The costs of the signature primitives and of the
# ordering are measured by node/scripts/run_bench.sh (-> results/bench_rust.csv);
# this script covers the class-group VDF (chiavdf, measured in the worker
# processes of the node) and the simulator's vertex rates.
set -euo pipefail
cd "$(dirname "$0")/.."
PY=${PYTHON:-python3}
(cd node && cargo build --release -p chronoseq-rt)
./node/target/release/chronoseq-bench -vdf > results/bench_vdf.csv
PYTHONPATH=. $PY -m bench.sim_rates > results/bench_rates.csv
echo "benchmarks -> results/bench_vdf.csv, results/bench_rates.csv"
