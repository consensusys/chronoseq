# ChronoSeq

Artifact of "ChronoSeq: A Decentralized Layer-2 Sequencer with Commit-then-Randomize
Ordering" (anonymized for double-anonymous review).

It contains the Rust implementation of the protocol with its two drivers (TCP sockets and
deterministic emulation), the wide-area timing simulator with the four baseline
sequencers, the benchmarks, the raw per-seed results behind every number in the paper,
the script that turns them into the paper's tables and number macros, and an extended
version of the paper with the protocol rules and full proofs (`extended_version.pdf`).

## Layout

| Path | Content |
|---|---|
| `node/crates/core` | protocol state machine: lanes, epoch agreement with view changes, bundle and vertex fetching, de-duplication, carry-over, tickets, batches |
| `node/crates/types` | messages, their exact wire sizes and the binary codec |
| `node/crates/crypto` | BLS12-381 (blst), secp256k1 sender recovery (libsecp256k1 v0.6.0, vendored and compiled in) and the mock signatures of the emulation |
| `node/crates/rt` | socket driver and its programs: `chronoseq-node` (which is also the VDF worker: class-group VDF with Wesolowski proofs, chiavdf), the open-loop load generator `chronoseq-client`, and `chronoseq-bench`, which measures the primitives as the implementation uses them |
| `node/crates/emu` | emulation driver, Byzantine strategies, experiments; program `emu` |
| `node/crates/gorand` | the random numbers, `exp`, `log`, sort order and number formats of Go's library, bit for bit (see "The earlier Go implementation" below) |
| `node/scripts` | benchmarks (`run_bench.sh`, `gen_costs.py`), runs on one machine (`local_cluster.py`, `run_local_checks.sh`) and on several (`aws/`, see `AWS_RUN.md`), and the two comparison scripts of `PORT_CHECK.md` |
| `sim/` | timing simulator (numpy): ChronoSeq, FIFO, Leader-BFT, DAG+BFT, Median-TS and the ablations |
| `bench/` | the simulator's vertex rates, and the script that runs the VDF benchmark |
| `results/` | raw results: `*_runs.csv` (simulator), `emu/` (emulation), `local/` (sockets), `bench_*.csv`, and `port_check/` (the results of the earlier Go implementation and the runs that compare the two) |
| `tests/` | tests of the simulator |

## Requirements

Rust (tested with 1.97; `cargo` downloads the crates named in `node/Cargo.lock`), a C
and C++ compiler, cmake, libclang and the GMP headers for the class-group VDF (on Ubuntu:
`apt-get install build-essential cmake clang libclang-dev libgmp-dev`), and Python 3.10
or later with `numpy`, `pandas` and `scipy`. Without GMP, everything but the socket
driver builds with `cargo build --release --workspace --exclude chronoseq-rt`.
Everything below was run on a machine with two cores and 8 GB of memory.

## Tests

    cd node && cargo test --release   # codec, cryptography, ordering, protocol under benign and Byzantine runs
    python3 -m unittest tests.test_sim

The emulation tests cover benign runs of 4 to 32 nodes, jitter stress, withholding
nodes, equivocating leaders, leaders that hide their bundle from part of the honest
nodes, a veto-seeking coalition (the frequency of seeds it prefers must stay within
the bound of Theorem 3, and no view with an honest leader may fail), de-duplication
and nonce carry-over. `crates/core/tests/newview.rs` checks the batch verification of a
view-change proposal with real signatures. Further tests compare encodings, signatures,
the ordering step and ten emulation runs with the output of the earlier Go implementation.

## Reproducing the paper

    # benchmarks (on an otherwise idle machine); the first regenerates
    # node/crates/emu/src/costs_bench.rs, the CPU costs that the emulation charges, so run it
    # before the emulation
    bash node/scripts/run_bench.sh 5                  # -> results/bench_rust*.csv, bench_newview.txt
    bash bench/run_all.sh                             # VDF and vertex rates
    # emulation of the implementation: about 30 minutes on two cores
    bash node/run_experiments.sh 10 2                 # -> results/emu/*_runs.csv
    # timing simulator: about 6 minutes
    python3 -m sim.experiments --out results --seeds 10 --procs 2
    # sockets on this machine: 4 and 8 processes, the class-group VDF, one crash; about 5 minutes
    bash node/scripts/run_local_checks.sh 3           # -> results/local/
    # tables and numbers of the paper
    python3 -m sim.aggregate    --inp results --out <paper>/data
    python3 -m sim.paper_tables --inp results --out <paper>

`sim/paper_tables.py` computes every number in the paper's text and tables from the raw
results (mean and 95% Student-t confidence interval over seeds) and writes
`numbers.tex`, `tables/*.tex` and `data/load_emu.csv`.

| Paper | Experiment | Raw results |
|---|---|---|
| Table IV, control traffic, cores | `validate_n` (emulation), `latency` (simulator) | `emu/validate_n_runs.csv`, `latency_runs.csv` |
| Fig. 2 | `load` (simulator), `validate_load` (emulation) | `load_runs.csv`, `emu/validate_load_runs.csv` |
| Cost of unbiasability | `latency` (VDF sweep) | `vdf_sweep_runs.csv` |
| Sockets on one machine | `run_local_checks.sh`, `local` (emulation) | `local/local_runs.csv`, `emu/local_runs.csv` |
| Primitive costs | `scripts/run_bench.sh` (`chronoseq-bench`, the test `new_view_batch`), `chronoseq-bench -vdf` | `bench_rust.csv`, `bench_newview.txt`, `bench_vdf.csv` |
| Unequal links | `hetero` | `emu/hetero_runs.csv` |
| Table V (race) | `race` | `race_runs.csv` |
| Equivocation, hidden bundles, withholding | `byz_equivocate`, `byz_hide`, `byz_withhold`, `withhold` | `emu/byz_*_runs.csv`, `withhold_runs.csv` |
| Table VI (coalition) | `byz_veto` | `emu/byz_veto_runs.csv` |
| Frontrunning, censorship | `frontrun`, `censor` | `frontrun_runs.csv`, `censor_runs.csv` |
| Carry-over expiry | `kscale` | `kscale_runs.csv` |
| Local ready sets, inversions | `consistency`, `fairness` | `consistency_runs.csv`, `inversion_runs.csv` |

Further experiments in `results/` that the paper does not report: micro-block size
(`microblock`), service equity (`jain`), the protocol without a VDF (`emu/novdf`) and
with scaled delays (`emu/delayscale`).

## The emulation

`node/crates/emu` runs the `n` state machines of `node/crates/core` in one process in
virtual time. Every message has the size of its wire encoding (`codec::encode` and
`Msg::bytes` agree, which a test checks), is serialized over the sender's uplink and the receiver's downlink
(payload and control messages on separate connections), and is delayed by a sampled
propagation time between Sydney, Singapore and Oregon. Signature checks, sender
recovery, hashing and ordering are charged to one of the receiver's cores at the costs
in `results/bench_rust.csv` (`crates/emu/src/costs_bench.rs` is generated from that file,
and `emu -costs FILE` charges another table); networking
and runtime overhead are not charged. A message is stamped when it arrives, before it
is verified, and a proposal is judged against its acceptance window by that stamp. The
VDF is a fixed function of its input that a node learns `T_VDF` after it starts. A run
is a deterministic function of its seed.

    cd node && cargo build --release
    ./target/release/emu -n 32 -load 20000 -duration 20          # one run, summary on stdout
    ./target/release/emu -exp byz_veto -seeds 50 -procs 2 -out veto.csv

The Byzantine strategies are in `node/crates/emu/src/adversary.rs`: `Withhold`, `Equivocate`,
`Hide` and `Coalition` (private prepare certificates, grinding of candidate bundles
when the coalition's VDF is fast enough, vetoes with knowledge of the seed).

## Sockets

    cd node && cargo build --release
    python3 scripts/local_cluster.py --n 4 --rate 200 --duration 20 --out /tmp/run
    python3 scripts/local_cluster.py --n 4 --rate 100 --vdf chia --vdf-iters 5000 --mb-timeout 0.2 --out /tmp/run-vdf

Each node is one process; signatures are real, and the sender injects the measured
wide-area delays. With `--vdf sleep` (the default) a timer stands in for the VDF, since
the pipelines of several nodes do not fit on one small machine; `--vdf chia` evaluates
the class-group VDF in worker processes of the node's own executable. `--crash 3@8` kills node 3 after 8 s; the others
must go on through view changes. The script checks that all nodes finalized and
sequenced the same thing in every epoch. `AWS_RUN.md` describes runs on machines in
three regions.

## The earlier Go implementation

The implementation was first written in Go, and the experiments were first run with
it. The Rust code was checked against it: encodings, signatures and the ordering step
are identical, a committee of Go and Rust processes finalizes and sequences identically,
and with Go's cost table and the option `-reference` the Rust emulator reproduces every
one of Go's 1,170 emulation runs row for row. This is why the emulation draws its random
numbers as Go's library does (`node/crates/gorand`). `PORT_CHECK.md` gives the
comparison, the two corrections that `-reference` switches off and the commands that
repeat the check; `results/port_check/` holds Go's results.

## What the prototype leaves out

Persistent storage, committee reconfiguration, state transfer for nodes that fall far
behind, L1 adapters and authenticated transport (a connection is identified by the node
index it announces). Keys are derived from a seed in the cluster configuration, which
is only acceptable in experiments.

## What the simulator leaves out

See the module docstring of `sim/__init__.py`: control-message bytes, CPU time,
view-change internals, de-duplication, carry-over and equivocation are not modeled
there; they are part of `node/`. The paper validates the simulator against the
emulation (`validate_n`, `validate_load`).
