#!/bin/bash
# Runs the emulation experiments of the paper and writes one CSV per experiment
# to results/emu/. Usage: bash node/run_experiments.sh [seeds] [procs] [experiment ...]
# Environment: OUT (output folder), COSTS (a cost table for emu -costs), REFERENCE=1 (emu -reference).
set -e
cd "$(dirname "$0")"
SEEDS=${1:-10}
PROCS=${2:-2}
shift 2 2>/dev/null || true
EXPS=${@:-"validate_n validate_load byz_veto byz_withhold byz_equivocate byz_hide hetero delayscale novdf local"}
OUT=${OUT:-../results/emu}
mkdir -p "$OUT"
cargo build --release -p chronoseq-emu
for e in $EXPS; do
  s=$SEEDS
  case $e in
    byz_equivocate|byz_hide) s=$((SEEDS * 2));;
    byz_veto) s=$((SEEDS * 5));;
  esac
  ./target/release/emu ${COSTS:+-costs "$COSTS"} ${REFERENCE:+-reference} -exp "$e" -seeds "$s" -procs "$PROCS" -out "$OUT/${e}_runs.csv"
done
( rustc --version; cargo --version; git -C .. rev-parse --short HEAD 2>/dev/null || true; date -u +%FT%TZ ) > "$OUT/RUN_INFO.txt"
