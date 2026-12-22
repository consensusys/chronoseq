# Running ChronoSeq on machines in three regions

The paper reports the implementation in emulation (8 to 128 nodes) and on sockets on one
machine (4 and 8 processes). This procedure adds the missing piece: the same binary on
16 to 32 machines in Sydney, Singapore and Oregon with the real class-group VDF. It needs
an AWS account (or any machines you can reach by ssh) and about three hours.

The script `node/scripts/aws/cluster.py` has been checked only with `--dry-run`, which
prints its commands; it has not yet been run against real machines. The local runs
(`node/scripts/local_cluster.py`) use the same binaries, configuration format and
analysis, so expect at most small fixes to the ssh steps on first use.

## 1. Machines

* Nodes: 16 instances (32 if the budget allows), `c5.4xlarge` (16 vCPUs: the VDF pipeline
  uses 3 to 4 of them, signature checks the rest), Ubuntu 24.04, spread evenly over
  `ap-southeast-2` (Sydney), `ap-southeast-1` (Singapore) and `us-west-2` (Oregon).
* Load generators: 3 instances, one per region, `c5.2xlarge`.
* Network: the instances reach each other over their public addresses. In each region's
  security group, allow inbound TCP 9100 and 9200 from the addresses of all instances,
  and ssh from your own address.
* Clocks: the default time synchronisation of the AMI is enough. The nodes only use the
  wall clock to start epoch 0 together.
* Cost: on-demand prices differ by region and change; with 16 nodes and 3 load
  generators for three hours expect tens of US dollars, plus inter-region data transfer
  (a 60 s run at 20k tx/s moves about 10 GB in total). Check the current price list
  before you start, and terminate the instances when you are done (step 6).

## 2. `node/scripts/aws/hosts.txt`

Copy `hosts.example.txt` to `hosts.txt` and list the machines: one `node` line per node
with its ssh target, the address the other nodes use, and its region (0 Sydney,
1 Singapore, 2 Oregon), in round-robin order of the regions (the emulation places node
`i` in region `i mod 3`), then one `client` line per load generator. You need
passwordless ssh to every machine (`ssh-add` your key, or `~/.ssh/config`).

## 3. Build and install

    python3 node/scripts/aws/cluster.py setup

On the first node machine this installs a C and C++ toolchain, cmake, libclang and the
GMP headers with apt, and Rust with the installer from `https://sh.rustup.rs` unless
`cargo` is already there. It builds the three programs on that machine with
`cargo build --release --locked` and copies them to all machines. The programs load the
GMP library when they start; Ubuntu has it by default, and the script installs it where
it is missing. The node evaluates the class-group VDF in worker processes of its own
executable, so nothing else is needed on the node machines. `--dry-run` prints every ssh
and scp command without running it.

## 4. Calibrate the VDF

    python3 node/scripts/aws/cluster.py calibrate

It prints the squarings per second of the first node machine (five measurements) and
the number of squarings for `A_max = 1` and `2`, chosen as in the paper: the delay must
exceed `A_max * W` (W = 0.72 s) at the fastest measured rate, with a 2% margin.

## 5. Runs

    I=<squarings for A_max = 1 from step 4>
    for s in 1 2 3; do
      python3 node/scripts/aws/cluster.py run --rate 2000  --duration 60 --vdf chia --vdf-iters $I --seed $s
      python3 node/scripts/aws/cluster.py run --rate 20000 --duration 60 --vdf chia --vdf-iters $I --seed $s
    done

Each run starts the nodes, then one load generator per region (the load is split in
proportion to the nodes of each region), waits, fetches one log per node and the
latencies, checks that every node finalized and sequenced the same thing in every epoch,
and appends one line to `results/aws/aws_runs.csv`. Read the line before the next run:
`disagreements` must be 0 and `receipts` must equal `sent`. If the 20k tx/s runs show
view changes or missing receipts, the node's single event thread is the likely limit
(it signs one acknowledgment per vertex); report the 2k tx/s runs and the highest load
that stays clean, and say so in the paper.

`--n 8` uses only the first 8 node machines, `--vdf sleep` replaces the VDF by a timer of
`--tvdf` seconds, which separates the cost of the VDF from the rest.

## 6. Put the result into the paper, then terminate the instances

    python3 -m sim.aggregate    --inp results --out paper/data
    python3 -m sim.paper_tables --inp results --out paper

`paper_tables` reads `results/aws/aws_runs.csv` (the runs with the highest load) and
writes the macros `\awsN`, `\awsRate`, `\awsP`, `\awsPn`, and the emulation's numbers for
the same committee size at 20k tx/s (`\awsEmuP`, `\awsEmuPn`). In `main.tex`, change
`\awsfalse` to `\awstrue`: the sentence in Section VII-B and the mentions in VII-A and
VIII appear, and two sentences on the single-machine runs that the deployment
supersedes (their latency against the emulation, and the run with the class-group VDF)
are left out. Read the new sentence against `aws_runs.csv` and adapt it if your runs
differ from what it says (for example a lower load), then rebuild and check that the
paper still has 11 pages. With the switch on and the AI disclosure confirmed, about one
line is free on the last page, so a longer sentence needs a cut elsewhere in the
single-machine paragraph.

What this run does not show: a recorded rollup workload, more than 32 nodes, or
Byzantine nodes on real machines. The paper's Limitations paragraph says so.
