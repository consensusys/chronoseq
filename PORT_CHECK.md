# The Rust implementation checked against the Go implementation

The implementation in `node/` was first written in Go and then rewritten in Rust
(22 December 2026). This file records how the two were compared, what the comparison
showed, where the Rust code differs on purpose, and what the rewrite brought to light
about the Go code and its measurements of 20 December.

Both use the same libraries: blst 0.3.14 (BLS12-381), libsecp256k1 0.6.0 (the same
vendored sources) and chiavdf 1.2.6 (class-group VDF). Go was 1.24.7, Rust is 1.97.0.
All runs were made on one machine (Intel Xeon at 2.30 GHz, 2 vCPUs).

## 1. What was compared

**Outcome: every comparison below found the two implementations identical.**

| Comparison | Size | Result |
|---|---|---|
| Random numbers and arithmetic that the emulation takes from Go's library: the generator of `math/rand` with `Intn`, `Perm`, `Shuffle`, `Read`, `NormFloat64` and `ExpFloat64`; `math.Exp` and `math.Log`; the order in which `sort.Slice` leaves equal elements; the number formats of the CSV files | 9 seeds with 400,000 normal and exponential draws each; 600,000 values of exp and log; 320 sort inputs of up to 5,000 elements; 2,158 formatted numbers | identical, bit for bit |
| Wire format: encodings, lengths, vertex and bundle digests, new-view hashes and the byte strings that are signed | 680 random messages of every kind, for 4, 7, 32 and 128 nodes | identical |
| Signatures: the mock suite of the emulation, BLS signatures and aggregates on common and on distinct messages with the outcome of each verification, secp256k1 transactions with sender recovery | 23 reference lines | identical bytes and outcomes |
| Ordering step (de-duplication, nonce carry-over and expiry, tickets, batch digests) | 60 epochs with 6,003 sequenced transactions, 617 duplicates, 88 carried over and 18 expired | identical order digests in every epoch |
| Emulation: every run of the paper's experiments, with Go's cost table and the same seeds | 1,170 runs, 99,074 epochs, 5.16 billion events | every row identical in every column except the wall time |
| Emulation, final code with its corrections switched off (`emu -reference`) | 117 runs (one seed of every case; five of each veto case, two of each equivocation and hiding case) | every row identical |
| One committee of Go and Rust processes on real sockets | 4 runs: 2 + 2 processes (twice, with either client), 2 + 2 with the class-group VDF, 4 + 4 | every epoch finalized and sequenced identically at all nodes |

The first four comparisons are tests of the Rust workspace (`cargo test --release`): the
files in `node/crates/*/tests/vectors/` were written by the Go code, and the tests fail if
the Rust code produces anything else.

### Emulation runs

The Rust emulator was given Go's cost table (`results/port_check/bench_go.csv`) and run
on all experiments with the seeds of 20 December. Each of its rows was compared with
the row that Go wrote (`results/port_check/go_emu/`): latencies, epochs, view changes,
bytes per message class, CPU cores, the Byzantine experiments' extra columns, and the
number of events that the run processed.

| Experiment | Runs | Rows that differ | Go, seconds | Rust, seconds |
|---|---|---|---|---|
| validate_n | 150 | 0 | 1,416 | 822 |
| validate_load | 200 | 0 | 989 | 376 |
| byz_veto | 500 | 0 | 465 | 313 |
| byz_withhold | 50 | 0 | 141 | 74 |
| byz_equivocate | 40 | 0 | 38 | 21 |
| byz_hide | 40 | 0 | 39 | 22 |
| hetero | 100 | 0 | 316 | 118 |
| delayscale | 50 | 0 | 213 | 89 |
| novdf | 20 | 0 | 80 | 28 |
| local | 20 | 0 | 1 | under 1 |
| all | 1,170 | 0 | 3,698 | 1,863 |

The seconds are the time each experiment took on the two cores.

### Mixed committees

Half of the processes ran the Go node and half the Rust node, with injected wide-area
delays, 20 s of load and 8 s of drain. An epoch counts if all nodes logged it.

| Run | Go nodes | Rust nodes | Client | Epochs finalized identically | Epochs sequenced identically | Transactions sent, receipts |
|---|---|---|---|---|---|---|
| a | 0, 2 | 1, 3 | Rust | 104 of 104 | 101 of 101 | 4,096, 4,096 |
| b | 1, 3 | 0, 2 | Go | 102 of 102 | 100 of 100 | 3,963, 3,963 |
| c, class-group VDF with 5,000 squarings | 0, 2 | 1, 3 | Rust | 103 of 103 | 103 of 103 | 2,022, 2,022 |
| d | 0, 2, 4, 6 | 1, 3, 5, 7 | Rust | 81 of 81 | 80 of 80 | 3,973, 3,973 |

No run had a view change, an invalid message or a dropped frame. In run c the Go nodes
evaluated the VDF in Python worker processes and the Rust nodes in worker processes of
their own; identical order digests mean identical VDF outputs, and all 80 proofs that
the nodes checked were valid. The summaries are in `results/port_check/mixed/`.

## 2. Where the Rust code differs from the Go code

**Two corrections in the protocol core.** Both can be switched off (`as_reference` in the
configuration, `emu -reference`), and with them switched off the Rust code reproduces
Go's runs as shown above.

1. *A leader could send its view-0 proposal twice.* The proposal step checks the
   Endorse messages it holds and learns the certificates attached to them. Learning a
   certificate can start the proposal step again from inside, and that inner step can
   propose. The Go code did not look again when the outer step resumed, so it proposed
   a second time, sometimes with a different cut. The Rust code looks again. In Go's
   1,170 runs this happened in 1,110 runs: 7,066 times in 99,074 epochs (7.1%), and in
   16.5% of the epochs of validate_n. All nodes received the first proposal first and
   prepared it, so agreement was not affected; the second proposal cost its bytes and
   its verification, and it entered the measured cut interval as a gap of zero.
   Section 4 gives the effect on the results. On real sockets, where two messages of
   one sender can be verified in either order, two honest nodes could have prepared
   different proposals and the view would have failed.
2. *A request for a missing vertex could be addressed to the node itself*, in which case
   it was not sent and the vertex was requested again 0.24 s later. The second random
   choice now skips the node.

**One correction in the socket driver.** A node accepted a client transaction whose
stated length differed from its real length. The signature does not cover that field,
and the other nodes split a vertex into transactions by it, so they would have rejected
the vertex and the lane of the node that took the transaction would have stopped. The
Rust node drops such a transaction at the client port.

**Other differences, none of which changes the protocol.**

* blst works on one thread (crate feature `no-threads`). The Go binding spread a single
  aggregation or verification over the available cores; see the second finding below.
* The class-group VDF runs in worker processes that are the node's own executable
  (`chronoseq-node -vdf-worker`, chiavdf through its Rust crate). The Go node started a
  Python script. The line protocol between node and worker is the same.
* The node handles its start before any message that arrived earlier, and `-duration`
  also works without a start time in the configuration.
* The emulator can read a cost table (`-costs FILE`), which is how Go's runs were
  repeated.
* The emulator keeps one verification result per message, as Go did, but names a
  message by its content object, where Go named it by its wrapper. The result is the
  same for every message that the node code and the faulty strategies send.

## 3. What the rewrite showed about the Go code and its numbers

1. **Repeated proposals** (correction 1 above). They were in every Go result that the
   paper quoted on 20 December.
2. **Go's cost table was measured with two threads.** The paper states that the
   primitives were measured on one vCPU. Go ran its benchmark with its default of two
   threads, and blst's Go binding spreads one call over the available cores: it
   decompresses the signatures of an aggregate in parallel, computes the pairings of a
   verification on distinct messages in parallel, and checks the group of a signature
   beside its pairing. Repeated on the idle machine with one and with two threads
   (`results/port_check/bench_go_threads.csv`, medians of 3 runs, microseconds):

   | Entry | Go, one thread | Go, two threads | Go's table of 20 December | Rust |
   |---|---|---|---|---|
   | sign | 350.8 | 340.8 | 347.0 | 329.6 |
   | verify one signature | 984.8 | 769.3 | 853.6 | 965.4 |
   | aggregate 22 signatures | 632.5 | 363.0 | 481.8 | 629.9 |
   | aggregate 86 signatures | 2,469.0 | 1,299.9 | 1,461.9 | 2,461.8 |
   | verify a certificate of 22 signers | 985.8 | 828.3 | 1,119.6 | 979.4 |
   | verify a certificate of 86 signers | 1,027.2 | 845.7 | 1,002.1 | 1,007.0 |
   | verify 22 endorsements | 7,717.4 | 4,332.7 | 5,054.9 | 7,714.3 |
   | verify 86 endorsements | 28,976.9 | 14,866.6 | 17,897.3 | 28,945.5 |
   | recover the sender of a transaction | 37.3 | 31.7 | 38.7 | 31.8 |

   With one thread, Go's benchmark gives the values of the Rust benchmark: within 3% for
   aggregation and every verification. With two threads it gives 16% to 49% less for
   these entries, and the table of 20 December lies between the two for most of them
   (its five runs spread by 25% of the median for a typical entry, the Rust runs by 8%).
   The emulation of 20 December therefore charged less CPU time than one thread needs:
   62% to 66% of it for the endorsements of a proposal at 32 to 128 nodes, and 56% to
   76% for aggregating a quorum of signatures. The Rust benchmark runs on one thread
   throughout, so its table holds CPU times, and the sentence of the paper is now exact.
3. **Vertex requests to oneself** (correction 2) and **the unchecked length of a client
   transaction** (the correction in the socket driver).
4. **The paper cited chiavdf 1.1.14, but the benchmarks and the socket runs of
   20 December used chiavdf 1.2.6.** The reference now names 1.2.6.
5. In the Go node, `-duration` without a start time in the configuration ended the node
   at once. The scripts always set a start time.

## 4. What the corrections change in the results

The final code was run on all experiments with Go's cost table and the seeds of
20 December (`results/port_check/rust_go_costs/`), so that its rows differ from Go's
(`results/port_check/go_emu/`) only through the two corrections.
`results/port_check/corrections_effect.csv` compares the two for every experiment and
metric.

**Outcome: 1,109 of the 1,170 rows differ, no run has honest nodes that disagree, and
outside the experiments with equivocating or colluding leaders no median latency moves
by more than 0.08%.**

| Quantity | Largest change of a case mean | Where |
|---|---|---|
| Median latency | 0.39% | coalition as fast as honest nodes, f = 10 (1.727 s to 1.720 s); 0.10% with equivocating leaders and 0.08% at most elsewhere |
| 99th-percentile latency | 1.4% | equivocating leaders, f = 10 (2.115 s to 2.085 s); 1.1% with the coalition and 0.21% at most elsewhere |
| Cores per node | 0.52% less | 128 nodes (4.550 to 4.527) |
| Control traffic | 5.7% less | 128 nodes: 0.944% to 0.890% of a 1 Gbps link under the simulator's assumptions, 0.876% to 0.842% in the full emulation |
| Bytes of agreement messages | 13% less | 128 nodes |
| Measured cut interval | 17% longer | withholding nodes, f = 10 (0.818 s to 0.959 s): a repeated proposal had entered it as a gap of zero |
| Transactions sequenced within the run | 0.19% more | 16 slow nodes at 50k tx/s |

A case is one configuration of an experiment, and its mean is taken over its seeds.
The number of epochs that needed a view change is the same with withholding nodes
(220) and with hiding leaders (0), and 88 in place of 89 with equivocating leaders.

The share of epochs that end with a seed the coalition prefers (as fast as honest
nodes, f = 10) after one and two faulty leaders was 0.729 and 0.868 in Go's runs. It is
0.747 and 0.866 in these runs, and 0.771 and 0.842 in the runs with the Rust cost table
that the paper now reports. These are three samples: any change of timing changes the
bundles and with them the seeds. Each lies within its 95% interval (0.03 and 0.05) of
the bounds 0.75 and 0.875, so the paper now calls the shares consistent with the
bounds, where it said "just below" on 20 December.

What else moved in the paper's numbers comes from the cost table (finding 2 of
section 3 and the measurements of the day): 1.7 cores per node at 32 nodes in place of
1.9, a median latency of 1.32 s at 128 nodes in place of 1.30 s, and 1.30 s at 225k tx/s
in place of 1.32 s.

## 5. Repeating the check

    cd node
    cargo test --release                      # vectors of the Go code, and ten of its emulation rows
    REFERENCE=1 COSTS=../results/port_check/bench_go.csv OUT=/tmp/ref bash run_experiments.sh 10 2
    for f in ../results/port_check/go_emu/*_runs.csv; do
      python3 scripts/compare_rows.py "$f" /tmp/ref/$(basename "$f")
    done
    # section 4: the final code with Go's cost table, against Go's rows
    COSTS=../results/port_check/bench_go.csv OUT=/tmp/fixed bash run_experiments.sh 10 2
    python3 scripts/corrections_effect.py ../results/port_check/go_emu /tmp/fixed

Each of the two emulation commands takes about half an hour on two cores. The mixed
committees and the thread measurement of section 3 need the Go code, which is no longer
part of this repository.
