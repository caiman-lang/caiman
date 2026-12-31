# Reproducing the benchmarks

Status: current
Area: user-facing
Covers: kafka-subset, broker/broker.cm, broker/build.sh, broker/run_all.sh, bench/tuned-rust, bench/loadgen, bench/loadgen2, bench/run_paired.py, bench/run_v2.py, bench/ceiling.py, bench/wslc/compare_builds.py, bench/primitives/run_all.py, bench/docker/build_wslc3.sh, bench/local_leak_check.sh, prototype/tools/bench_front.py, prototype/tools/bench_c.py

Everything here is a **prototype benchmark kit**. It reports numbers; it does not declare a winner. Results on host W are methodology v1 (closed loop, 7 rounds, no confidence intervals, relative standard deviation up to 25 percent, a working laptop under WSLC containers); read only the within-run paired ratios. The Caiman backend used is "C via gcc -O2". No statement here says Caiman is faster than Rust: the best measured ratio to the tuned Rust twin is 0.985 of its throughput per core (H1), and below 1.0 elsewhere except fsync, which is disk-bound (`bench/wslc/COMPARISON_B0_B3.md`).

## The three brokers (same Kafka subset: ApiVersions v0, Metadata v1, Produce v3, Fetch v4)
| Letter | What | Source |
|---|---|---|
| A | naive Rust reference: thread per connection, one mutex (called "naive Rust" in the tables) | `kafka-subset/` |
| B | Caiman broker, C via gcc -O2 | `broker/broker.cm` built by `broker/build.sh` |
| C | tuned Rust twin: single-threaded, epoll (called "tuned Rust twin") | `bench/tuned-rust/` |

Load generators: `bench/loadgen` (v1, used for the first results), `bench/loadgen2` (multi-threaded, pipelined, epoll; Linux only). `bench/nullserver` is an echo server that measures the load generator's own ceiling.

## One command per series
Run from the repository root. Toolchain needed: Rust (cargo), gcc, python3; the host-W series also needs Windows with WSLC.

| Series | Where | Command | Writes | Committed result |
|---|---|---|---|---|
| Correctness: Caiman broker K and D (100 trials) | local | `bash broker/run_all.sh` | stdout | `docs/GATE_RUN.txt` |
| Correctness: naive Rust reference K, D, N | local | `bash kafka-subset/tests/run_all.sh` | stdout | `kafka-subset/RESULTS.md` |
| Naive Rust (A) against Caiman (B), policies none and fsync, v1 protocol | local | `python3 bench/run_paired.py` | `bench/results.txt`, `scratch/bench_raw.txt` | `bench/results.txt` |
| Naive (A), Caiman (B), tuned (C), saturation and open loop, v2 protocol | local | `python3 bench/run_v2.py` (`--smoke` first; a smoke run is not a result) | `bench/results_v2.txt`, `scratch/bench_v2/raw.jsonl` | none yet (the v2 re-run is lane 001) |
| Load-generator ceiling | local | `python3 bench/ceiling.py` | `scratch/ceiling` | none |
| Naive (A), Caiman (B), tuned (C), builds B0, B1, B3, H1 to H5 | host W | build images here with `bash bench/docker/build_wslc3.sh --tag b3`, copy the tarballs to W, then on W `python bench/wslc/run_wslc3.py --smoke` and `python bench/wslc/run_wslc3.py --image-tag b3 --out-dir <dir>` | `<dir>/records_series.jsonl`, summary | `bench/wslc/b0_summary_series_w.txt`, `b1_...`, `b3_...`; `bench/wslc/COMPARISON_B0_B3.md` |
| Compare builds | local | `python3 bench/wslc/compare_builds.py` (reads the raw records copied from W into `scratch/wslc3/`, which are not committed; the committed table is its output) | stdout | `bench/wslc/COMPARISON_B0_B3.md` |
| Primitive cost table (cycles, instructions per operation) | local | `python3 bench/primitives/run_all.py` then `python3 bench/primitives/report.py` | `bench/primitives/results.json`, `results.txt` | `bench/primitives/results.txt` |
| Compile scaling: front end | local | `python3 prototype/tools/bench_front.py` | `prototype/tools/m1_results.txt` | `docs/measurements/MEASUREMENTS.md` (M1) |
| Compile budget through gcc (100k lines) | local | `python3 prototype/tools/bench_c.py` | `prototype/tools/c_results.txt` | `docs/measurements/MEASUREMENTS.md` (Stage C) |
| Leak check, not a benchmark | local | `bash bench/local_leak_check.sh` | stdout | none |

Host W rules (from the lane rules): containers and networks are prefixed `cbench-`; the runner touches no host setting. Long runs are started detached on W.

## What each series measures
- **Paired run (v1, local `run_paired.py`):** requests per second, broker CPU time per request, p99 latency, peak resident memory, for A against B at 1 and 8 connections, 20,000 requests after 1,000 warm-up, 7 interleaved pairs.
- **Host-W series (H1 to H5):** H1 produce 64 connections of 100 records; H2 the same with 256 connections; H3 64 connections of 1,000 records; H4 Fetch, 64 connections, 1 MiB; H5 produce with `fsync` (informational, disk-bound). Each round runs A, B, C in a rotated order.
- **v2 local run:** closed-loop saturation plus open-loop runs at 25, 50, 75 and 90 percent of the slower broker's rate, latency measured from the intended send time.
- **Primitives:** the cost of the building blocks (CRC, memcpy, malloc, syscalls) so that a request's cost can be predicted from counted events (DECISIONS 87.2).

## Validity rules (what makes a run count)
- v1 (host W): a run is valid only if the load generator used less than 0.70 of its CPU allotment (`loadgen_cpu_fraction < 0.70`); invalid and failed runs are listed apart and excluded from the statistics.
- v2 (DECISIONS 72.2): each broker at 0.80 of a core or more, load generator under 0.70, server-bound throughput under 70 percent of the null-server ceiling; at least 9 rounds; paired per-round ratios with a bootstrap 95 percent interval; an effect is called only if the interval excludes 1.0. A run that breaks a rule is flagged, not hidden.
- Only paired within-run ratios compare builds. Absolute numbers drift between runs because the hosts are working machines.
- A relative standard deviation above 10 percent means smaller effects cannot be separated.
- Provenance on every result (DECISIONS 73.1): compiler commit, broker hash, gcc flags and version, host. The host-W summaries start with the content of `/provenance` from each image.
- Thresholds set before a series (DECISIONS 25.2, 37.1, 63.2) are never changed after results exist.

## Reading the prediction register
`bench/primitives/predictions.json` lists every prediction made before a measurement, with `p` (the stated probability that the claim holds), `claimed`, `measured`, and `outcome` (`hit`: the claimed range or event occurred; `miss`: it did not; `pending`; `untestable`). `python3 bench/primitives/score_predictions.py` prints the summary; the committed output is `bench/primitives/score_output.txt`. As of that output: 132 items, 13 hits, 18 misses, 94 pending, 7 untestable; Brier score 0.314 over the 13 items with a stated probability, against 0.250 for a forecaster who always says 0.5, so the stated credences were overconfident. Items made from assumed constants hit 1 of 5 (Brier 0.418); items made as judgement hit 5 of 8 (Brier 0.249). The sample is small and the items share causes, so read it as a record, not as an estimate. Decisions rest on measurements, not on predictions.
