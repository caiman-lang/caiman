# BENCH_DESIGN: benchmarks, parallel benchmarks, profiling, counters and per-test resources as one toolchain

Status: draft
Area: language tooling
Covers: bench/, tools/graph.py, docs/spec/CORE_MAP_SPEC.md, docs/design/TESTING_DESIGN_2.md

Author: Fable design pass, 2026-10-12, commissioned by DECISIONS 103.45. Read first: docs/design/TESTING_DESIGN_2.md, DECISIONS 103.10, 103.6, 103.8, 72.2, 73.1, 81.4, 87.2, 93, 99, 103.22, docs/design/SIMPLICITY_DOCTRINE.md, docs/spec/CORE_MAP_SPEC.md, docs/spec/ALLOC_REPORT_SPEC.md, docs/design/GRAPH_DESIGN.md, docs/design/PLATFORM.md, docs/design/RUNTIME_DESIGN.md, lanes/queue/024-profiler.md. All syntax is provisional. Prior-art statements are from memory unless marked *(web, 2026-10-12)*. Probe numbers were measured today on the loaded laptop (load average 37, i7-10750H, `perf_event_paranoid=2`) with the current `caiman-proto` C backend and `gcc -O2`; indicative, not results.

## 0. Verdict in seven lines

1. One construct, `bench f { rows }`, with exactly the `examples` row grammar and an optional `=> want`. One reserved word (27 of 35), no contextual word, no new production, no attributes. Child sentence: *`bench vi_sum { big(1000); }` times `vi_sum(big(1000))`; `caiman bench` prints instructions per call and says if it got slower.*
2. Instructions per call (`instructions:u`, read in-process through a new `rt_os_counters` operation, `perf_event_open` on Linux) is the number that gates. Cycles, wall time with bootstrap intervals, allocations per call and peak RSS are reported, never gated. Probe: five runs of a 122.7 M-instruction program at load 37 spread 18 instructions (1.5e-7) while cycles spread 7 percent and wall time 3x. DECISIONS 81.4 and 99.4 already say this; the tool makes it the default.
3. Process per row, loop emitted by the compiler with sink barriers, two runs (N and 2N) whose slope is the per-call cost and whose non-linearity flags a broken bench.
4. Baselines are derived: `bench/core_baselines.json` is written by `tools/core_map.py baselines` from results, never by hand; a 3 percent or 50 instruction regression (set now, before results exist) fails the affected-only gate under the 103.35 ratchet pattern. Each remaining `none` carries a reason code.
5. Parallel and concurrent are two axes: the function's parameters carry contention (how many senders), the harness carries replication (`--workers 1,2,4,8`: processes today, shards after RUNTIME_DESIGN stage S-D, riverflows under the simulator). `--rate` gives open-loop latency from intended start times; the same row with `--seeds 1..8` is a race test.
6. `caiman bench f --profile` and `--counters` are lane 024's profile build and this design's counter operation on the same unit binary. Numbers from any profile but release never touch a baseline (103.8).
7. Every test unit already runs in its own process, so every `caiman test` run reports per-unit resources (allocs, bytes, live at exit, peak, copies, time, instructions) from the counters release already has, with `quiet | normal | wide | full` output and the same record consumed by the matrix, the core map and the graph (section 7).

## 1. Prior art, judged on DevEx and on measurement quality

Memory unless marked. The two criteria pull apart: pleasant tools measure badly and precise tools are unpleasant.

**Go `testing.B`.** Best DevEx: a function in the test file, `b.ReportAllocs()`, `b.RunParallel`, `-cpu 1,2,4`, `benchstat` for paired comparison. `b.N` made the author write the loop; Go 1.24's `b.Loop()` is recognised by the compiler, which blocks dead-code elimination inside it (by refusing inlining into the body, with a follow-up planned) *(web: Go blog "testing-b-loop")*. Measurement is weak: wall time only, no counters, `benchstat` needs 10 or more runs on a laptop. Taken: the loop is the compiler's business; allocs per op sits next to time; parallel is a flag.

**Rust criterion, divan, iai, gungraun.** criterion: wall time, bootstrap intervals, `black_box`, honest about noise but cannot remove it. divan: `#[divan::bench(args = [...], threads = [...])]` and throughput counters such as `BytesCount` *(web)*. iai-callgrind and its successor gungraun run once under Valgrind and report instructions and simulated cache events, stable enough for CI *(web: gungraun 0.19 docs)*: right idea for a loaded host, wrong cost (100x; probe: 4.4 s for a 30 ms program). Taken: hardware counters first, Valgrind as the fallback with a known delta (0.007 percent on the probe).

**JMH.** Forks, warm-up, `Blackhole`, `@Param`, `@State` scopes, pluggable profilers. Excellent for a JIT, annotation-heavy, and the warm-up rules exist because the JIT rewrites the code under test. Taken: forks and explicit setup scope.

**Google Benchmark.** `Range × ThreadRange`, `state.counters`, `DoNotOptimize`, repetitions with mean and median. Taken: the grid is a product of two lists.

**BenchmarkDotNet.** Process per bench, a pilot stage that picks N, then warm-up and actual stages; Mann-Whitney in diffs. The most careful plan, minutes per bench. Taken: pilot, then a fixed recorded N.

**hyperfine, Zig.** Whole-command wall time with warm-up; timers only. Nothing to take.

**Linux perf.** `perf stat -e instructions:u,cycles:u` is this repo's attribution tool (81.4, 87.2, `bench/profile_run.py`); `perf record` with frame pointers; `perf c2c` and `perf mem` for contention need kernel access that paranoid 2 denies here. In-process `perf_event_open` already exists in `bench/primitives/prim.c` (lines 39 to 45). Taken: counters in-process around exactly the loop, user-space only.

**pprof, Instruments, tracy.** pprof's inclusive and self views, flame, diff and byte-sampled heap profiles are lane 024's model with our own format (103.10). Timeline tracers are for interactive tuning, never a gate.

**Pitfalls.** Coordinated omission: a closed-loop generator never issues the requests that would have queued behind a slow one, so p99 lies; the cure is open-loop generation measured from the intended send time *(web: wrk2 README, scylladb)*, which 72.2 already does. Warm-up is for JITs, caches and page faults; two pilot iterations suffice in a static language. Dead-code elimination needs an opaque sink. Noise on shared hosts is bimodal, so medians with bootstrap intervals beat means and instruction counts beat both. Regression significance needs a pre-set threshold and an interval that excludes it; 93.1's rule that a change inside the interval is no change stands.

## 2. Recommended design

### 2.1 Syntax: one construct

```
Bench    = "bench" , Ident , "{" , { BenchRow } , "}" ;
BenchRow = ( Cell | "(" , Cell , { "," , Cell } , ")" ) , [ "=>" , Expected ] , ";" ;
```

`Cell` and `Expected` are those of docs/design/TESTING_DESIGN_2.md section 5. The parser learns one keyword and reuses the `Example` row; the checker learns nothing: cells against `f`'s parameter types, `want` against its return type, as R-TST-3. `bench` exists only under `caiman bench` and is erased by every other build.

```
bench vi_sum    { big(1000); big(100000); }
bench put_after { (Three, "k1", 10) => Ok(10); (Full, "extra", 1) => Err(Full); }
bench ch_fanin  { (1, 10000); (4, 10000); (8, 10000); }
```

A row is a unit named `file:line`. A row with `=> want` is checked once before timing and fails like an example; this is how one row is both a test and a bench. Sizes are rows: no `@Param`, no sweep syntax. Helpers for inputs live in `<name>_bench.cm`; the `each` cell is rejected (a drawn input is not a benchmark). Budget: one reserved word, 27 of 35; contextual untouched (12 of 10, already over); calculus unchanged. Removal: delete the keyword and the rows.

Rejected: `bench "name" { ... }` plain-code blocks (the first-pass form the doctrine deferred): they need timer, sink and loop conventions every author gets wrong. A stateful or concurrent bench is a wrapper function (`fn ch_fanin(senders: Int, n: Int) with Suspend`) and a row, which also runs unchanged under the simulator.

### 2.2 What one row does

The compiler emits one C binary per file where `argv` selects the row (as lane 039 does for tests). The runner forks one process per row, `-j` at a time, in a fresh temporary directory:

1. **Setup.** Cells are evaluated once. If any parameter is `unique` or `var`, the row is *rebuild*: cells are re-evaluated each iteration. The checker knows ownership, so no annotation.
2. **Check.** With `=> want`, one call is compared; a mismatch is a failed unit, no timing.
3. **Pilot.** Iterate to about 50 ms of CPU, pick N (power of two, at least 10), record it.
4. **Measure.** `rt_os_counters_start()`; N iterations; `rt_os_counters_stop()`. The loop is emitted by `cgen`, never by the author; inputs pass through an opaque barrier (`__asm__ volatile("" :: "g"(p) : "memory")`) and the result is stored into it, so gcc may inline `f` (release will, and the bench must measure that) but cannot hoist or fold across iterations. `DoNotOptimize` and `black_box`, owned by the emitter.
5. **Rebuild rows** run setup-only (A) and setup-plus-call (B) and report B minus A; A over half of B flags *setup-dominated*, never a baseline.
6. **Linearity.** Two launches, N and 2N; the slope is the per-call cost; `cost(2N)` off `2 × cost(N)` by over 1 percent flags *non-linear* (state growing across iterations, the classic broken bench) and does not gate.

Per-call metrics: `instr` (primary, the only gating number), `cycles`, `wall_ns` (median of rounds with a percentile bootstrap, 10,000 resamples, seed 72 as `stats_v2.py`), `rss_kb` (VmHWM), plus the resource totals of section 7 from `CAIMAN_STATS`. Site-level `allocs` per call come from a second run of the same unit built with the `dev` profile (103.8), in a column labelled `dev`. Warm-up is the pilot; no separate setting. Rounds exist for `wall_ns` only; `--rounds 1` (the gate) prints no interval.

### 2.3 Counters through rt_os, with fallbacks

docs/design/PLATFORM.md lists `sample_start/stop` and nothing about counters, so this is one new operation in `runtime/os/`: `rt_os_counters_open(set)`, `_start`, `_stop(out[])`, `_close`, with `set` `basic` (instructions, cycles) or `full` (plus branch-misses, cache-misses, cache-references). Linux: `perf_event_open`, `exclude_kernel=1`, one group read atomically; the code moves from `prim.c`. Portable: returns 1. `tools/check_platform.py` keeps everything else away from the PMU.

| Situation | `metric_source` | Cost | Effect |
|---|---|---|---|
| `perf_event_open` works (this laptop, user-only) | `counters` | none | full result, may update baselines |
| EACCES or ENOENT (container without CAP_PERFMON, paranoid 3, WSL1, stock WSL2 kernel; from memory) | `callgrind` Ir on the same release binary, `--toggle-collect` around the loop | about 100x; 0.007 percent delta on the probe | `instr` only, may update baselines, labelled |
| valgrind missing too | `wall` | none | intervals printed, nothing gates |

Kernel instructions are never counted (81.4); a row whose piece has `syscalls` non-zero reports `sys_ns` from `getrusage` and is *syscall-bound*, a reason code for no baseline.

### 2.4 Baselines, derived, and the ratchet

Today `bench/core_baselines.json` has 418 entries, every one `{"none": reason}` (394 "no callgrind kernel", 24 "profile build only"); CORE_MAP.json has 418 pieces, 242 std and 176 runtime, all `baseline: none`; the file was batch-written by hand and no script writes it. That is the hollow gate of 103.22 (5), which counted 328 at the time.

Rule: `tools/core_map.py baselines --from bench/results/<commit>.json` is the only writer. For every `bench f` whose `f` carries a `// core: id=` line, the **first row** is the baseline row and the entry is the schema docs/spec/CORE_MAP_SPEC.md already specifies: `{"instr", "per": "<row text>", "date", "commit", "host", "gcc", "metric_source"}`. `hot=` is derived as `bench:<file:line>`. Remaining `none` entries carry one of five reason codes checked by `--check`: `no-bench` (debt, counted on the board), `covered-by:<id>` (an O(1) piece inside a named composite; the gate verifies it exists), `syscall-bound`, `profile-only` (the 24 `rt_prof` pieces), `not-benchable` (process setup, signal handlers; needs a sentence).

Ratchet, set now: a row regresses when `instr` rises by more than max(3 percent, 50 instructions) against the committed baseline **with the same gcc major version and `metric_source`**; otherwise it is *rebase-needed* and skipped. A regression fails the affected-only gate; accepting it takes a DECISIONS line naming the row (as 103.32). An improvement past the threshold rewrites the baseline, so committed numbers only fall and the diff is reviewable. `cycles`, `wall_ns`, `rss_kb` never gate; `allocs` may join after one quarter of data (section 6).

Conflict for the owner: docs/spec/CORE_MAP_SPEC.md line 45 says "Numbers are never thresholds", written for callgrind-on-a-laptop numbers. Proposed amendment: "wall-clock numbers are never thresholds; instruction counts ratchet".

Results file: `bench/results/<commit>.json`, schema `caiman-bench/1`, one record per row with the 73.1 provenance block (compiler commit, source sha, flags, gcc version, host, load average, date, build profile, `metric_source`), N, the metrics, the flags, and the worker grid of section 3. The gate rejects a file whose build profile is not `release`.

### 2.5 Into the graph

`tools/graph.py` has no `profile` edge kind; callgrind data enters as `reaches`, `measured_call`, `measured_in`, and the `baseline` edge exists only when a piece has `instr`, so today there are none. Additions: a `bench` node kind (per row, id `file:line`, attributes `per`, `instr`, `commit`), `baseline` edges from pieces to those nodes, and `q diff --from A --to B --kind bench [--threshold PCT]` with the existing new, gone, up, down, same classification (floor 1 instruction, default 10 percent). `q tune` gains a column: bench exists and is current.

## 3. Parallel and concurrent benchmarks

The runtime is one shard; `CAIMAN_SHARDS=n` defaults to 1 until stage S-D (docs/design/RUNTIME_DESIGN.md lines 19 to 27, 141 to 144) and 93.2 requires a thread-per-core twin before any multi-core claim. The bench must be useful now and unchanged when shards arrive:

**Contention lives in the function.** `bench ch_fanin { (1, 10000); (4, 10000); (8, 10000); }` where `ch_fanin(senders, n)` spawns `senders` riverflows into one channel and one consumer. The rows are the contention curve; no syntax; on one shard it measures scheduler and channel cost, on N shards the real thing.

**Replication lives in the harness.** `--workers 1,2,4,8` runs every row at each count, each worker with freshly evaluated inputs, and reports aggregate calls per second, `instr` per call per worker, and *efficiency* = throughput(N) / (N × throughput(1)):

| `--mode` | What runs | Available | Measures |
|---|---|---|---|
| `procs` (default) | N copies of the row process started together, pinned with `--pin` | now | memory-system scaling only; no runtime contention |
| `shards` | one process, `CAIMAN_SHARDS=N`, N riverflows calling the row | after S-D | the real curve; S-D's own acceptance table (N = 1, 2, 4, 8) |
| `riverflows` | one shard, N riverflows interleaved | now, and under the simulator | scheduler fairness and per-riverflow cost; never a speed-up claim |

The report is rows × workers plus one efficiency line per row. The harness refuses to call a scaling number valid unless the load average before the run is under 2 × N (72.2-style `valid=false, reason`), and a worker counts only if it reached 0.80 of a core by `schedstat`. Fairness metrics in `shards` and `riverflows` modes come from the scheduler counters the profiler keeps anyway (103.10 queue wait): per-worker calls with Jain's index `(Σx)² / (n Σx²)`, queue wait p50 and p99 (logical ticks under the simulator), `send` blocked count; an index under 0.9 is a warning.

**Open-loop latency.** `caiman bench ch_fanin --rate 50000 --workers 4` schedules calls at a fixed rate from a timer riverflow, one riverflow per call, measured from the intended start; 72.2's method moved from loadgen2 into the runner. p50, p99, p999 from a log-bucket histogram (1.5 percent bucket error, in `prof.py`, no dependency), dropped-sample count when the timer falls behind (reported, never backfilled), and `--rate 25%,50%,75%,90%` of a closed-loop pilot. Under `--engine interp --seed N` time is simulated, so the same row yields deterministic logical latencies and is a schedule-exploration stress test: `--seeds 1..8` is on for any row whose function has `Spawn` or `Suspend`, as for tests, and a divergence of `=> want` across seeds or engines is a failed unit. That is the owner's sentence made concrete: concurrent work is tested inside ordinary and parallel benches because one row is a race test under the simulator and a measurement under C.

Server-level open loop over TCP stays in `bench/run_v2.py` in v1; folding it into `caiman bench` on a handler is v2.

## 4. Profiling and counters on the same unit

`caiman bench f --profile[=cpu|heap|both]` builds the unit with the `profile` build (release codegen plus frame pointers, symbols and sampler; 103.10, lane 024 steps 1 to 4), samples the measured loop, writes `bench/profiles/<commit>/<file:line>.caiprof` in lane 024's format with the row's provenance, and `tools/prof.py top|tree|flame|html` reads it. Stacks show Caiman names only because the profile build symbolizes the C (the probe's hot function was `f13`; since lane 051 the C names are readable, `docs/C_NAMES.md`, and the `#line` directives point at the `.cm` file). Heap profiles sample by bytes; the useful bench number is inuse after the loop minus after setup, *retained per call*. Profile runs carry `build=profile` and never update baselines.

`--counters` switches to the `full` set and prints branch-misses, cache-misses and IPC per call; when the group exceeds the four programmable counters the runner splits it into two runs rather than multiplexing (estimates). Allowed in release, attribution only (94.7).

`--against <commit>` builds both commits in `git worktree` checkouts; with `--profile` it prints `prof.py diff` and a two-sided flame in the HTML viewer (lane 024 step 7, C5); without, the `q diff --kind bench` table. One command answers "did my change make `vi_sum` slower".

`perf record -g -e cycles:u ./unit <row>` and `callgrind` work directly on the profile build's binary; `caiman bench f --emit-unit` writes it and prints the argv. `perf c2c` and `perf mem` are documented as "where paranoid is 1 or less".

| Profile | Use | Baselines |
|---|---|---|
| `release` | `instr`, `cycles`, `wall_ns`, `rss_kb`, totals, `--counters` | yes |
| `dev` | per-site `allocs`, size histogram, growth, leak gate | no |
| `debug-heap` (lane 395) | never benched; finding the leak a bench exposed: `--debug-heap` adds a record per block and frame and a heap dump (docs/spec/DEBUG_HEAP.md); prints one warning line at start; `tools/unchecked_guard.py` refuses its C text and binary (`CAIMAN_DEBUG_HEAP_BUILD`) | no, never |
| `profile` | `--profile`, `perf record`, flame, diff | no |
| `unchecked` (lane 062) | `--no-checks`, `--no-overflow-checks`, `--no-bounds-checks`: the ceiling of check elimination, instruction counts only (docs/measurements/CEILING_L062.md); warns at compile time, `CAIMAN_STATS` starts `unchecked=`; `tools/unchecked_guard.py` refuses it | no, never |

Only release updates baselines because 103.8 makes it the one build proven identical to a build without any feature; every other profile has published overhead that would be ratcheted by mistake.

## 5. Backfill: 418 pieces, mechanically

- **A bench row of its own** (about 110 to 130 of 242 std pieces): `cost` is `On` or `Olog`, or `alloc` is `yes` or `bounded`: containers in `data.cm`, `json.cm`, `frame.cm` varints and framing, `io.cm` on simulated files, `sync.cm`. The backfill writes the row beside `examples`, scaling the largest example input: `bench vi_sum { big(1000); }`.
- **`covered-by`** (about 100 `O1` std pieces): getters and constructors inside a composite's loop.
- **Counter probe for runtime pieces** (176, 175 currently `missing`): no `bench` can name `rt_pool_alloc`, so their baseline is **self instructions per call** from one callgrind run of the composite that reaches them, which `bench/callgrind_run.py` already extracts and `graph.py` stores as `reaches` with `self_instr`. `core_map.py baselines` takes `bench/profiles/<commit>/*.callgrind.json` as a second input and writes `{"instr": self_instr_per_call, "per": "self in bench <file:line>", "metric_source": "callgrind"}`. Unreached runtime pieces are `no-bench` debt; the 24 `rt_prof` pieces stay `profile-only`.
- **Broker protocol functions**: rows on captured request bytes from `bench/b5b`, checksums from `b5b_checksum.sh`; server numbers stay with run_v2.

| Cadence | What | Source | Estimated cost |
|---|---|---|---|
| Affected-only gate | rows whose reach set (lane 040's records) intersects the diff; release; N and 2N; `--rounds 1`; `instr` only | counters | 20 to 60 rows × 2 × about 0.15 s, under 30 s; inside the 90 s of docs/design/TESTING_DESIGN_2.md |
| Nightly | all rows; 5 rounds for `wall_ns`; the `dev` run; `--workers 1,2,4` in `procs` for rows whose function has `Spawn` | counters | about 450 rows × 8 runs × 0.15 s, under 10 minutes; one results file committed |
| Weekly | callgrind source for composites to refresh runtime baselines; `--profile` for the top 20 rows | callgrind | about 60 × 10 s plus 5 minutes |
| Local | `caiman bench f`, `--against`, `--profile` | counters | seconds |

Instruction counts are primary because the laptop runs at load above 30 by day and host W is offline (99.4); when W returns, `cycles` and `wall_ns` run there nightly. The backfill rides lane 048's per-file batches: the builder writes `examples` and the first `bench` row together; the validator checks the row's size is realistic and the row is not `setup-dominated` or `non-linear`. A non-linear flag is usually a quadratic growth the examples never reached: the bugs found are the value.

## 6. v1 subset, cost, ordering, cuts, falsifying experiments

**v1 (lane 049, "bench core", about 1.5 lanes, after 039, alongside 024).** Keyword and rows; process per row with `argv` selection shared with the test runner; emitted loop with barriers, pilot N, rebuild subtraction, N and 2N; `rt_os_counters` on Linux with the callgrind and wall fallbacks; results file with provenance; `core_map.py baselines` and the five reason codes; the ratchet in the affected-only gate; `--workers` in `procs` mode with the validity rule; `q diff --kind bench`; `--against`; PROFILING.md section. Blocking criteria (five): (1) `caiman bench` on `std/data.cm` prints `instr` for 20 rows with spread under 0.1 percent across 5 runs at load above 20; (2) a file without `bench` compiles byte-identical to today; (3) an introduced 5 percent regression in `vi_sum` fails the gate and an unrelated commit does not; (4) `core_baselines.json` regenerated with at least 100 real entries, `--check` green with reason codes; (5) the `procs` grid for K3's wrapper prints efficiency at 1, 2, 4 with validity flags.

**Profiling glue (in lane 024, about 0.25 lane).** `--profile`, `--counters`, `--emit-unit`, `--against` for profiles. Lane 024's C1 to C5 stand.

**v2 (lane 050, "parallel and open loop", about 1 lane, after 024 and 048's first batches; `shards` mode waits for S-D).** `riverflows` and `shards` modes; fairness and queue-wait metrics; `--rate` with the histogram; `--seeds 1..8` by default on concurrent rows; the run_v2 fold only once broker protocol benches exist.

**Ordering** (103.45): 039, 040, then 048 and 049 together with 024; 050 after 024. Lane 035 is independent (benches of generic functions are rows on monomorphized instances). Lane 043 drops `bench` from its scope.

**Cuts.** No `@Param` or sweep syntax. No plain-code `bench "name" {}`. No per-bench configuration attributes (`--rounds`, `--workers`, `--rate` are run properties). No `cycles` or `wall` ratchet. No multiplexed counters. No dashboard beyond lane 024's viewer. No benchstat-style history tool (committed results plus `q diff`). No kernel counters. No `shards` mode before S-D, and no speed-up claim from `procs` ever.

**Experiments that could show the design is wrong**, bars set now:

1. *Instruction stability.* 30 rows × 20 runs at load; any row over 0.1 percent spread without a `non-linear` flag (address-dependent hashing or allocator paths) means the 3 percent threshold needs per-row tolerances, a different design.
2. *Instructions predict cycles.* B3's model hit instructions within 8.8 percent and missed cycles by 82 percent (bench/primitives/MODEL.md). Over the first 20 commits with nightly data on W, Spearman correlation of `instr` and `cycles` deltas per row under 0.7 on memory-heavy rows (json, frame) means cycles must gate on W for those rows.
3. *Subtraction honesty.* 10 rebuild rows, B minus A against a hand-written loop over a prebuilt input pool; over 2 percent disagreement replaces subtraction with input pools.
4. *`procs` versus `shards`.* When S-D lands, K3's wrapper at 1, 2, 4 in both modes; over 30 percent difference in efficiency keeps `procs` labelled "memory-system only" permanently.
5. *Ratchet false alarms.* Over 30 unrelated commits, more than one false regression means the gcc guard is insufficient and the ratchet compares only on an identical emitted-C hash.
6. *Budget.* Nightly over 20 minutes cuts the `dev` run to weekly; gate over 60 s cuts rows to pieces with `hot` set.
7. *Child test.* As in lane 046: a Haiku agent given the child sentence and three example lines writes a correct `bench` row for 8 of 10 std functions first try with no flags; fewer sends the syntax back to the owner.
8. *Resource record cost* (section 7): the per-unit record must add under 2 ms per unit in release; more means `--resources` becomes opt-in rather than default.

## 7. Per-test resource detail (owner addition, 2026-10-12)

The observation that makes this cheap: every `examples` row and `test` unit already runs in its own process (docs/design/TESTING_DESIGN_2.md section 5.4), and `runtime/rt_stats.h` already keeps the totals in release behind `CAIMAN_STATS=1` at one branch per site: `allocs`, `bytes_new`, `live`, `live_bytes`, `peak_bytes`, `bytes_copied`, `bytes_zeroed`. The runner sets the variable, reads the stats line from the unit's stderr at exit, adds `getrusage` and VmHWM, and the counters of section 2.3 when available. No instrumentation beyond what exists; the site view, size histogram and growth samples need the `dev` build (103.8, docs/spec/ALLOC_REPORT_SPEC.md), which the runner uses when asked.

### 7.1 The per-unit record (lane 039 emits, 040, 048, 049 and the graph consume)

One JSON line per unit, the fields docs/design/TESTING_DESIGN_2.md already names (`unit`, `file`, `line`, `name`, `verdict`, `engine`, `seed`, `reached`) plus one object `res` whose fields, by depth level, are the catalogue of section 8, and `flags[]` (`leak`, `growth`, `alloc-heavy`, `over-limit:<rule>`, `non-linear`, `setup-dominated`). Names are those of docs/spec/ALLOC_REPORT_SPEC.md wherever the quantity is the same, so one vocabulary serves tests, benches and the allocation report. Units: nanoseconds, bytes, counts; `null` when not captured at the chosen depth or unavailable; schema tag `caiman-test/1`; a bench row's record is the same object plus `n`, `per_call` and the worker grid.

`count` is net of the runner's own overhead, measured once per binary by running an empty unit (the probe's empty program costs 522,337 instructions and a fixed number of runtime blocks); the empty-unit record is written as unit `_baseline` so the subtraction is auditable.

### 7.2 Output levels

Flags: `-q` / `--quiet`, default `normal`, `--wide`, `--full`; `--resources=json` is implied by `--json` and always carries the whole record whatever the text level. `quiet`: verdicts and failures only. `normal`: one line per unit with the five numbers a reader scans for. `wide`: the table with live, peak, copies and the top site. `full`: `wide` plus the size histogram, all sites, growth samples and profile paths per unit, one block each.

`normal`, six units, two highlighted:

```
ok   std/data.cm:412 vi_sum           0.9 ms   61.1k instr    3 allocs   8.2 KB   peak 8.2 KB
ok   std/data.cm:418 vi_push          0.3 ms    4.1k instr    2 allocs   1.1 KB   peak 1.1 KB
ok   std/json.cm:88  json_parse      12.4 ms  980.2k instr  412 allocs 391.0 KB   peak 48.3 KB  ALLOC-HEAVY
ok   std/io.cm:201   br_read_line     1.7 ms   22.0k instr    4 allocs  16.4 KB   peak 16.4 KB  LEAK live 2 (16.4 KB)
FAIL std/frame.cm:54 varint_decode    0.2 ms    1.9k instr    0 allocs      0 B   peak     0 B
ok   std/sync.cm:140 ch_fanin         4.8 ms  140.7k instr   19 allocs  12.0 KB   peak  3.1 KB
```

`wide`, the same six:

```
unit                         verdict  wall_ms  instr     count  bytes     live@exit   peak_live  copied   zeroed   top site                      flags
std/data.cm:412 vi_sum       ok         0.9     61.1k        3    8.2 KB   0 (0 B)      8.2 KB    8.0 KB   8.2 KB  std.data.vi_new:bytes:1 (1)   -
std/data.cm:418 vi_push      ok         0.3      4.1k        2    1.1 KB   0 (0 B)      1.1 KB      64 B   1.1 KB  std.data.vi_new:bytes:1 (1)   -
std/json.cm:88  json_parse   ok        12.4    980.2k      412  391.0 KB   0 (0 B)     48.3 KB  210.4 KB  391 KB  std.json.jv_str:bytes:3 (388) alloc-heavy
std/io.cm:201   br_read_line ok         1.7     22.0k        4   16.4 KB   2 (16.4 KB)  16.4 KB   4.1 KB  16.4 KB  std.io.br_new:bytes:1 (1)     leak
std/frame.cm:54 varint_decode FAIL      0.2      1.9k        0      0 B    0 (0 B)         0 B       0 B     0 B  -                             -
std/sync.cm:140 ch_fanin     ok         4.8    140.7k       19   12.0 KB   0 (0 B)      3.1 KB    1.2 KB  12.0 KB  rt_chan (id 3) (16)           -
```

`alloc-heavy` is `count` above the 95th percentile of the run (printed, never a failure); `leak` is `live` non-zero at exit. Both are flags on the unit, so `--json` consumers and the board can count them.

### 7.3 Thresholds as assertions

Two forms, both zero keywords. Inside a `test` body, three builtins read the process counters: `check alloc_count() <= 3;`, `check alloc_bytes() < 4096;`, `check alloc_live() == 0;` (names provisional, docs/spec/STD_BUILTINS.md). They are plain `check` statements, so a failure prints the value as any check does, and `alloc_count()` between two reads brackets exactly the code the author means. For `examples` and `bench` rows, which have no body, a comment directive on the row or the block, following the `// core:` and `// allow:` precedents (103.42): `// res: allocs<=3 live==0 peak<=16K instr<=70k`. The runner applies it to the record at exit; a violated rule is a failed unit with `over-limit:allocs` in `flags` and the measured value in the failure line. `live==0` is the written form of "no leak".

Ratchet, same pattern as section 2.4 and 103.35: `tests/resource_baseline.json`, derived by `caiman test --promote-resources` from a green run, holds `count`, `peak_live_bytes` and `instr` per unit; a unit above its committed `count` or `peak_live_bytes` by more than max(5 percent, 2 allocations) fails the affected-only gate; a unit below rewrites the entry, so numbers only fall. `instr` per test joins the ratchet only after experiment 1 passes. Directives beat baselines when both apply. Set now, before results exist.

### 7.4 Leak and growth per unit

Release: `live` non-zero at exit flags `leak` on every unit; it is a failure under `--strict-leaks`, which the gate sets for `std/`, `runtime/` and `broker/`, and which a package may set in its manifest. Dev: the growth view (lane 020; at most 32 samples of `live_bytes` over the unit's life) is fitted with a line; a positive slope over the last 16 samples above 1 KB per sample with no corresponding frees flags `growth`, which catches a test loop that accumulates (the same shape as a `non-linear` bench). A `leak` unit's `sites[]` in the dev run names the site that still holds blocks, so the normal workflow is: see `LEAK live 2` in `normal`, rerun that unit with `--wide --dev`, read the site, fix.

### 7.5 Into the core map and the graph

An `examples f` row is attributed to `f` statically (docs/design/TESTING_DESIGN_2.md R-TST-3), so its record is a measured fact about `f`: `alloc=no` must see `count` equal to the `_baseline` unit's; `alloc=bounded` must see a `count` that does not grow with the row's input size across the block's rows; `alloc=yes` is free. `tools/core_map.py --check` compares each piece's `alloc` field against the union of its rows' records and against the static report of `--emit-allocs` (103.6 says both), and a mismatch is a gate failure with the rows named. The derived `tests=` field (lane 040) carries no numbers; the graph does: `tested_by` edges gain `count`, `peak_live_bytes`, `instr` and the record's provenance; `allocates_at` measured edges from unit to site come from the dev run; `q piece ID` prints them, and `q diff --kind unit` compares two runs' records with the same thresholds as `--kind site`.

### 7.6 Cost and what is in lane 039's v1

Release cost per unit: parsing one stderr line, two `/proc` reads and `getrusage`, well under 1 ms against a process fork that already costs more; experiment 8 sets the bar at 2 ms. Dev cost: writing the allocation report at exit, a few milliseconds per unit, which is why the dev run is a separate pass (`--dev`) in the nightly and on demand, never in the affected-only gate. Profile cost is lane 024's published overhead, on demand only.

Lane 039 v1 emits the record with the release fields (`wall_ns`, `cpu_ns`, the seven stats totals, `rss_kb`, `flags` with `leak` and `alloc-heavy`, `_baseline`), the four output levels, the three `check` builtins and the `// res:` directive with `allocs<=`, `bytes<=`, `peak<=`, `live==0`; `instr` and `cycles` are `null` until lane 049 lands `rt_os_counters`, which then fills them with no record change. Later: the `--dev` pass with `sites[]`, `size_hist`, `growth[]` and the `growth` flag in lane 048's first batch (it needs the backfilled rows to be worth reading); the resource ratchet and `q diff --kind unit` with lane 049 (same code as the bench ratchet); `profile` fields and `perf` export with lane 024. Blocking criterion added to lane 039: a deliberately leaking test shows `LEAK live 1` in `normal` output and fails under `--strict-leaks`.

## 8. Metric catalogue by depth (owner addition, 2026-10-12)

Depth is chosen by the user, per run, per project or per unit; the record's field names never change, only how many are filled. Levels and presets: 0 `verdict`, 1 `basic`, 2 `resources`, 3 `counters`, 4 `deep`, 5 `trace`. Each level includes the ones below it.

Capture sources, named once: **stats** = the `CAIMAN_STATS` line at exit (release, one branch per site); **rusage** = `wait4` rusage read by the runner (release, free, any host); **proc** = `/proc/<pid>/status` and `schedstat` before exit (release, Linux); **pmu** = `rt_os_counters` via `perf_event_open` (release; needs the PMU: not in most containers without CAP_PERFMON, not on WSL1 or a stock WSL2 kernel, from memory; falls back to callgrind for `instr` only); **rt** = counters the runtime keeps anyway (syscalls through `rt_os`, scheduler and channel counters; release, one increment each); **alloc** = the allocation report at exit (dev build, `CAIMAN_ALLOC_REPORT`, milliseconds per unit); **prof** = the lane 024 sampler (profile build, published overhead). "Det." means deterministic across runs on one binary; "noisy" means host-dependent. "Assert" says whether a `// res:` rule or a ratchet may use it: counts yes; times only against an interval from at least 5 rounds; percentiles never in the gate.

| Lvl | Field (JSON) | Child sentence | Source | Build | Cost and noise | Assert |
|---|---|---|---|---|---|---|
| 0 | `verdict` | the unit passed, failed or was skipped | runner | release | free | yes |
| 0 | `wall_ns` | how long the unit took on the clock | runner | release | free; noisy (3x on the laptop) | interval only |
| 1 | `ops_per_s` | calls per second in a bench or open-loop run | runner | release | free; noisy | interval only |
| 1 | `lat_p50_ns`, `lat_p99_ns`, `lat_p999_ns` | time from intended start to completion under `--rate` | runner histogram | release | free; noisy; deterministic ticks under the simulator | no (report) |
| 1 | `user_ns`, `sys_ns` | CPU the unit spent in user code and in the kernel | rusage | release | free; 10 ms ticks on old kernels, ns from `schedstat` | interval only |
| 1 | `rss_kb` | the most memory the process held | proc VmHWM | release | free; near-deterministic | yes, with 5 percent slack |
| 2 | `count`, `bytes` | how many blocks the unit allocated and their total size | stats | release | one branch per site; det. | yes |
| 2 | `frees`, `live`, `live_bytes` | blocks freed, and blocks still held at exit (a leak when non-zero) | stats | release | det. | yes |
| 2 | `peak_live_bytes` | the most bytes held at once | stats | release | det. | yes |
| 2 | `copied_bytes`, `zeroed_bytes` | bytes the runtime copied, and bytes it asked calloc to clear | stats | release | det. (user-space share; kernel copies excluded) | yes |
| 2 | `frame_count`, `frame_bytes` | riverflow frames created and their bytes | stats (frames by origin) | release | det. | yes |
| 2 | `arena_hwm_bytes` | the highest an arena budget reached | stats | release | det. | yes |
| 2 | `syscalls` | how many times the unit entered the kernel | rt (one counter per `rt_os` operation) | release | one increment per call; det.; no strace | yes |
| 3 | `instr` | user-space instructions executed, the primary number | pmu (callgrind fallback) | release | free with PMU; det. (18 in 122.7 M on the probe) | yes |
| 3 | `cycles`, `ipc` | CPU cycles spent, and instructions per cycle | pmu | release | free; noisy (7 percent at load 37) | interval only |
| 3 | `branch_misses`, `cache_misses`, `cache_refs` | mispredicted branches and cache misses, the memory-bound signal | pmu `full` set, second run if the group does not fit | release | free; noisy | no (report) |
| 3 | `minflt`, `majflt` | pages touched for the first time, and pages read from disk | rusage | release | free; near-det. | yes, with slack |
| 3 | `ctx_vol`, `ctx_invol` | times the unit yielded the CPU, and times it was preempted | rusage | release | free; `ctx_invol` is the host's noise meter | `ctx_vol` yes |
| 4 | `sites[]` (`site`, `fn`, `kind`, `count`, `bytes`, `live`) | which lines allocated, by site id | alloc | dev | ms per unit; det.; any host | yes per site |
| 4 | `size_hist[8]` | allocations by size class | alloc | dev | with `sites[]`; det. | no (report) |
| 4 | `growth[]` | live bytes sampled over the unit's life | alloc | dev | at most 32 samples; det. | `growth` flag |
| 4 | `syscalls_by_site[]` | which functions entered the kernel and how often | rt under the dev build, keyed by the calling site id | dev | one map update per call; det. | yes per site |
| 4 | `chan_blocked`, `lock_wait_ns` | sends that had to wait, and time spent waiting | rt scheduler counters | release counts; ns in profile | det. counts; noisy ns | counts yes |
| 4 | `runq_p50_ns`, `runq_p99_ns` | how long riverflows waited to run | prof (queue wait) | profile | sampler overhead; noisy; ticks under the simulator | no |
| 4 | `cpu_profile`, `heap_profile` | where the CPU time and the bytes went, by function | prof, lane 024 format | profile | published overhead | no |
| 5 | `trace` | the timeline of what ran when | `rt_trace` lines to a file | profile | large files | no |
| 5 | `flame`, `diff` | the profile as a flame graph, and against another commit | `prof.py` on `cpu_profile` | profile | seconds offline | no |

Free in release: levels 0 to 3 entirely, plus the counts of level 4's contention fields; `instr` is free only where the PMU is reachable and is otherwise 100x slower through callgrind. Levels 4 and 5 need the `dev` or `profile` build, so the runner builds the unit a second time and merges the record under one `unit` key, with `build` recorded per field group; nothing from those builds reaches a baseline (103.8).

**Control.** Run: `--metrics=N` or `--metrics=basic|resources|counters|deep|trace`; `-q` is level 0 with failures only. Project: `caiman.toml` `[metrics] test = 2  bench = 3  gate = 2`. Unit: `// res: metrics=4 allocs<=3`, the same directive as section 7.3, on a `test`, an `examples` block or a single row; a unit's own level wins over the run's. Defaults: tests at 2 (free), benches at 3, the affected-only gate at 2 for tests and 3 for benches (instructions are what it ratchets), the nightly at 4, `--profile` implies 5 for the named unit. Text columns per level in `normal`: 0 verdict and wall; 1 adds `user+sys` and `rss`; 2 adds `count`, `bytes`, `peak_live`; 3 adds `instr`; 4 and 5 add the top site and the profile path. `--wide` prints every captured field of the chosen level; `--full` prints the per-unit blocks. JSON always carries the full record at the chosen depth, with `null` elsewhere, so lanes 039, 040, 048, the bench lane and `graph.py` parse one shape.

**Recommended v1 depth.** Lane 039 emits levels 0 to 2 complete (all from the runner, rusage, `/proc` and the stats line), plus `minflt`, `majflt`, `ctx_vol`, `ctx_invol` from rusage since they cost nothing, with `syscalls` requiring the one counter in `rt_os` (a ten-line change, in 039). The bench lane (049) fills `instr`, `cycles`, `ipc` and the `full` set through `rt_os_counters`, and `ops_per_s`, `n`, `per_call`; lane 048's first batch adds the `--dev` pass for `sites[]`, `size_hist`, `growth[]`, `syscalls_by_site`; lane 024 fills `cpu_profile`, `heap_profile`, `runq_*`, `trace`, `flame`, `diff`; lane 050 fills `lat_*` and the contention nanoseconds. No field is renamed when it is filled.

Decisions proposed for the owner: the `bench` keyword (27 of 35); derived baselines with five reason codes; the metric depth levels and defaults (tests 2, benches 3, nightly 4); the 3 percent or 50 instruction bench ratchet and the 5 percent or 2 allocation resource ratchet, both set before results exist; the amendment to docs/spec/CORE_MAP_SPEC.md line 45; per-unit resource records as a lane 039 deliverable; lanes 049 and 050 in the order above.

## 9. Implemented in lane 049 (2026-10-19): what is there, and where it differs from sections 2 to 8

Usage: `caiman-proto bench PATH[:line] [name-glob] [--rounds N] [--source auto|counters|callgrind|wall] [--set basic|full] [--pilot-ms N] [--json] [--out FILE] [--check-only] [--no-resources] [-j N]`. Rows live in `bench/core/*_bench.cm` (they include the std file they time); `--out bench/results/<commit>.json` writes the `caiman-bench/1` file that `python3 tools/core_map.py baselines --from FILE [--write]` reads. Numbers and checks: docs/measurements/BENCH_CORE_L049.md.

Built: the `bench` item (parser, `Want::Nothing`, reserved word 30 of 35, GRAMMAR.ebnf, decision 103.50); the lowering in `testlower.rs` (one unit per row; cells reused for `borrow` and scalar parameters, rebuilt inside the loop for `var`, `unique` and owned non-scalar ones); the builtin `__bench(tag, ...)` (0 start, 1 stop and report, 2 result sink, 3 argument barrier) which cgen turns into `rt_bench_start/stop` and `RT_BENCH_KEEP` (the `asm volatile` barrier); `rt_os_counters_open/start/stop/close` in `runtime/os/linux/counters.h` (`perf_event_open`, user space only, one group read; callgrind client requests when the process runs under valgrind) and a portable stub that answers "none"; the runner `benchrun.rs` (pilot, N and 2N, slope, linearity, setup subtraction, resources from a separate stats pair, provenance, bootstrap interval of `wall_ns` from 5 rounds); `core_map.py baselines` (sole writer, seal, five reason codes, ratchet); `graph.py` `bench` and `benchrun` nodes, `baseline` edges to bench rows, `q diff --kind bench`; two gate steps (`bench_core_python`, `bench_ratchet`).

Differences from the design:
1. The loop is a lowered Caiman `while` between `__bench(0)` and `__bench(1, N)`, not C text written by cgen; cgen owns the counters call and both barriers. The slope removes the start and stop cost, so the effect is the one the design wanted.
2. Each iteration has an argument barrier (`__bench(3, args)`: the address of each argument escapes, so gcc reloads it) and a result sink. The loop, the barrier loads and the sink store cost 4 to 5 instructions per call, included in every number; the `ident` row measures the overhead (docs/measurements/BENCH_CORE_L049.md).
3. The callgrind fallback runs the same binary under `valgrind --tool=callgrind --collect-atstart=no`; the PMU is not used when the process finds itself under valgrind (valgrind passes `perf_event_open` through and the count is valgrind's own). The pilot always runs natively, so N comes from native wall time.
4. `core_map.py baselines` takes the numbers from the first row of each block only; `hot=` is not rewritten (the graph carries the `baseline` edge to the bench node instead), and the second input (callgrind self cost of runtime pieces) is not built.
5. `bench/core_baselines.json` entries carry a `seal`; `--check` fails when a number was not written by the tool. The bootstrap uses an xorshift generator with seed 72, not the Python one of `stats_v2.py`.
6. Not built (lane 050 and 024 scope, or later): `--workers`, `--rate`, `--seeds`, `--profile`, `--against`, `--emit-unit` (the environment variable `CAIMAN_BENCH_KEEP=DIR` keeps the binary and its C), `// res:` rules, the `dev` allocation run, `q tune` column, affected-only row selection by reach (the gate runs all rows: 23 s). Lane 050 built `--seeds`, `--rate`, `--workers`, `--against` and `--emit-unit` (below); lane 399 built `--profile` (below).

### Lane 050 (2026-10-22): Suspend rows, `--seeds`, `--rate`, `--workers`, `--against`, `--emit-unit`

Usage adds `[--seeds A..B|off] [--rate R|P% [--rate-ms N]] [--workers LIST [--mode procs]] [--against REV] [--emit-unit DIR]`; `--profile` exited 2 and named lane 024 (built in lane 399, below). Decision: DECISIONS 117.50. Numbers: docs/measurements/BENCH_L050.md. Every addition is a run property of `caiman-proto bench`: no keyword, contextual word, grammar production or error code, and the `bench` form is unchanged (section 6, Cuts).

Built:
- Rows of functions `with Suspend` and `with Suspend, Spawn` bench like any row; item 5 of the lane 049 handoff was stale (no lowering change was needed). `bench/core/sync_bench.cm` has one block per std.sync piece (31 blocks); the first rows of 18 fill baselines through the writer, 13 are setup-dominated (a receive costs about what the send that fills its channel costs), and `runtime.rt_chan.rt_chan_push` is `covered-by:std.sync.ch_send_range`. `core_map.py baselines --reason ID=CODE --write` is the writer's path for reason codes.
- `--seeds A..B` (default `1..8`, `off`): a row whose function has the `Spawn` or `Suspend` effect (declared, or inferred for a private function) is also a race test. Its value unit (one call, the result reported as a typed `ret` record) runs under the interpreter once per seed (`SimConfig`) and once in C; an error, a failed `=> want` or a value that differs from C's fails the row with the seed and `caiman-proto bench FILE:LINE --seeds S..S`. Values are compared as printed, with one addition (lane 364, B-825): a `Bytes` value prints as `Bytes(len)`, so the value unit of a row whose declared return type is `Bytes` also reports a CRC-32C digest of the content (`crc32c`, both engines) and the comparison uses length and digest; a divergence reads `returned Bytes(4) digest=a95c3b30, C returned Bytes(4) digest=ba0cc8c4`. The digest is a comparison key inside one run: it is not a field of the JSON record. A `Bytes` held by a record, a `Vec` or an option is still compared by its printed form, and a 32-bit digest can miss one pair of contents in 2^32. The C reference run stays unseeded, on purpose: it is the value a natural schedule gives, and the interpreter seeds are the other schedules; seeding C per seed would make the two sides agree whenever the seeded C model is right and turn a schedule-dependent row into a pass (DECISIONS 117.364 D3). Seed runs give a verdict, never a number. Every other row runs no seed unit.
- `--rate R` (calls per second) or `--rate P%` (of the closed-loop pilot), `--rate-ms D` (schedule length, default 1000): the row runs open loop in C. Call i has the intended start t0 + i/R; latency is completion minus intended start; no call is skipped and none is backfilled (the runner checks that every scheduled call was counted); `lat_late` counts calls that started more than one period late. p50, p99 and p999 go to `per_call.lat_p50_ns`, `lat_p99_ns`, `lat_p999_ns`; the record has `"mode":"rate"` and a `rate` object, and the writer refuses it.
- `--workers LIST` in `procs` mode: per count N, N processes of the row's unit start at once (each evaluates its own inputs); the record's `workers` array gives per count the aggregate calls per second, `instr` per call per worker, efficiency = throughput(N) / (N x throughput(1)) and `valid` with a reason (false when the load average before the run is at least 2 x N, or when a worker reached less than 0.80 of a core by `/proc/<pid>/schedstat`). Efficiency is a report, never a speed-up claim and never a threshold; `"mode":"procs"` never reaches a baseline.
- `--against REV`: the same row selection at another commit, from a `git archive` export under the git-ignored `scratch/` that the runner creates and removes; the current `caiman-proto` is reused when the compiler's inputs are identical, else the export's compiler is built there; the diff table has `graph.py q diff --kind bench`'s columns and classifies by the ratchet max(3 percent, 50 instr). It never writes a baseline.
- `--emit-unit DIR` writes the unit binary and its C and prints the argv that runs a selected row (`<binary> <unit id> <N> <mode>`): the documented way to run the unit under `perf` or callgrind, and the hook lane 024 needs (`CAIMAN_BENCH_KEEP` still works).

Further differences from sections 2 to 8:
7. Value units build into a second binary (`seed`), never into the measured one: a unit that calls the row's function changes gcc's inlining of the measured loop (a Suspend row moved by 7 percent of its instructions when they shared a binary). The measured program of every row is the lane 049 one, byte for byte.
8. The open loop is the lowered unit with a spin wait on the monotonic clock, one call per iteration, not a timer riverflow with one riverflow per call (section 3); a sleep would add its own wake-up latency. The rate code is `runtime/rt_bench_rate.h`, outside `rt.h`: cgen adds it only to a `--rate` build, so the C of every other program is unchanged. The C side counts each latency into a log-bucket histogram (exact under 128 ns, then 64 buckets per power of two, so a bucket's midpoint is within 1/128 of any value in it) and the runner computes the nearest-rank percentiles, not `prof.py` (lane 024 is not merged).
9. The `lat_*` fields were reserved only in the catalogue of section 8, not in the record. They now close `per_call` under those names, null outside `--rate`, with `lat_late`, `ops_per_s` and `runq_p50_ns`, `runq_p99_ns` (null until lane 399, which fills them in a riverflows record); every record carries `mode` (`closed`, `rate` or `procs`), `rate` and `workers`, and `seed` (the seed of a failed seed run, else null) and `seed_units` (the seed units the row ran).
10. A worker runs 4 x the pilot's N calls; its core share is its CPU time from `/proc/<pid>/schedstat`, read after it exits and before it is reaped (`waitid` with `WNOWAIT`), over its process life. `--mode shards` (waits for RUNTIME_DESIGN stage S-D) exits 2; `--mode riverflows` exited 2 until lane 399. A worker's number is the whole loop over its calls: a rebuild row's setup is not subtracted there, `--source callgrind` does not apply, and a core share from schedstat cannot see two workers on the two hardware threads of one core. The aggregate calls per second add each worker's own rate (its calls over its own wall time); whether the workers' windows overlapped is not checked, which is one more reason efficiency is a report.
11. `--against` never uses a `git worktree` or a checkout (lanes/COMMON.md rule 2); "identical" compares the compiler's inputs (`prototype/src`, `build.rs`, the Cargo files, `runtime/`, `tools/default_cflags.txt`), so a change in `prototype/tests` alone does not force a build. Rows are matched by file, function and row index, because a change above a row moves its line; a `FILE:LINE` selector names rows of the working tree, so the commit runs the whole file and keeps the partners of the selected rows (two `bench` blocks of one function in one file cannot be paired: an error). The table is computed by the runner: `graph.py q diff` reads results files of a built graph.
12. Setup subtraction has a limit: when the call drains a channel of `Bytes` that the setup filled, the setup-only mode drops a full channel, which frees the payloads on a costlier path than the call's receives, and the net is negative (`ch_recv_bytes_total`, `ch_recv_bytes_into`). Such a row is flagged setup-dominated and never feeds a baseline.
13. Not built: the `shards` mode, simulated-time `--rate` under the interpreter (B-789), the run_v2 TCP fold. Lane 399 built `--profile DIR`, the profile diff under `--against` and `--mode riverflows` (below); `runq_p50_ns` and `runq_p99_ns` are filled by a riverflows record and null in every other.
14. A `var Bytes` argument is rebuilt on every call and the reported instructions are net of that rebuild (lane 380, measured on its base: a one-line function `se_stat(st, 0)` read through `var st` with the row argument `se_new(cfg)` cost 35 instructions and 1.0 allocations per call, the same function through `borrow` cost 34 and 0.0; the record carries the rebuild as `setup_instr`, 929 for `se_new` of a 2-key configuration, and the row is flagged `setup-dominated` when the rebuild costs more than the net call, as `se_sweep` and `se_advance` do in bench/core/stream_bench.cm), so a block names the rebuild with its own row (`se_new`) and a state that must be warm is passed as a `borrow` argument.

### Lane 399 (2026-11-01): `--profile DIR`, the profile diff under `--against`, `--mode riverflows`

Usage adds `[--profile DIR [--profile-ms N]] [--mode procs|riverflows]`. Decision: DECISIONS 117.399. Both are measurement tools: a profile run measures nothing and writes no record or baseline, a riverflows record has `"mode":"riverflows"` and the baseline writer (`core_map.py baselines`) skips it like a rate or procs record, and nothing here compares with another language. Every addition is a run property of `caiman-proto bench`: no keyword, contextual word, grammar production or error code.

- `--profile DIR` (B-786): the runner builds the profile variant of the runner program once per file (`cgen::emit_for_bench_profile`: the runner's counters and unit records around `emit_profile`, so a row still runs as `<bin> <unit id> <N> <mode>`; the C flags are the default ones plus `-g -fno-omit-frame-pointer`, as `bench/prof_run.py`). For each selected closed-loop row it takes N from a pilot of `--profile-ms` (default 1000) of wall time on that build, runs the row once with `CAIMAN_PROF=cpu` (`cpu,wall` for a row whose function has Spawn or Suspend), `CAIMAN_PROF_HZ=1000`, and resolves the raw file with `python3 -I tools/prof.py resolve` into `DIR/<file stem>-<k>.prof.json` (k is the row's index among the selected rows of the file). When python3 or the tool is missing, the raw file stays as `DIR/<stem>-<k>.raw.json` and a note on stderr says so. Output: one `profile: <path>  <file>:<line> <function>#<row>` line per row on stdout and nothing else; a note on stderr when a run has fewer than 300 cpu samples (on the lane's host, a 300 Hz kernel, the sampler counted about 300 a second: a one second run showed 359). It is refused (exit 2, the message names both flags) with `--rate`, `--workers`, `--emit-unit`, `--check-only` and `--mode`; it goes with `--against`.
- `--against REV --profile DIR` (B-786): the table is the table of the same run without `--profile`. Under it, for each row on both sides, `profile diff <row>: A=<commit file> (at <short>) B=<tree file> (working tree); ...` and the first six function lines of `prof.py diff A B` (at most 7 lines). The commit's profiles come from the commit's own compiler, run as `bench FILES --profile DIR/at-<short>`; a commit whose compiler refuses that (older than this lane) gives `profile diff <row>: unsupported at <short>` and the run goes on. The diff never changes the exit code or the classification (max(3 percent, 50 instr)).
- `--mode riverflows` (B-787): each selected row whose function has Spawn or Suspend runs once, one call (N = 1), on the profile build with the riverflow clock on (`CAIMAN_PROF=cpu`, `CAIMAN_PROF_HZ=1`, `CAIMAN_PROF_TIMING=1`); a row that spawns nothing is listed `skip <row>  no riverflows` and has no record. One call, not the pilot's N: a riverflow keeps its own record in the profile (8192 of them, the rest share the id -1 row), so N calls of a row that spawns six would be 6 x N records and the Jain index would mix calls. The record fills `per_call.runq_p50_ns` and `runq_p99_ns` (nearest rank on the log-bucket histogram `run.qw_hist` of the profile, the `hist_pct` of the rate runs) and has a `riverflows` object: `calls` (1), `n` (riverflows other than main with a dispatch), `dispatches`, `jain`, `qw_n` (queue waits counted, all riverflows), `valid` and `reason`. Jain: x_i = `run_ns_total` of riverflow i, J = (sum x)^2 / (n sum x^2), 1 when all run equally long; `valid` is false, numbers still printed, when n < 2, the dispatches < 100 or the profile folded riverflows into the id -1 row. The run time of a riverflow is wall time, so a loaded host lowers J of an equal workload; a skew in message counts alone shows less in J than the formula's ratio (one sender doing 20 times the messages ran about 8 times as long as its siblings in one run on the lane's host, J 0.40), a skew in work per message does (`bench_399.rs`: 1.00 and 0.26 for the sizes 20,1,1,1,1,1). The table line ends "fairness and queue wait of the profile build (clock on); not a speed measurement"; the record's `per_call.wall_ns` is 0 and its `metric_source` is `profile`.
- The runtime change is `run.qw_hist` in `runtime/rt_sample.h` (profile builds only, inside `RT_PROFILER`): `rt_sample_switch_in` adds each queue wait to a static histogram with the buckets of `rt_bench_bucket`, and `rt_sample_write` writes it as `"qw_hist":[[bucket,count],...]` in `run` (docs/spec/PROFILING.md section 4). The default runtime text is unchanged (C4: the default emitted C is byte-identical over 2191 programs).
- Still open: B-789 (a simulated-clock `--rate` under the interpreter). The interpreter's clocks advance one millisecond per logical tick and only with scheduling steps (DECISIONS 25.4), so an open-loop latency under them would measure ticks of a seeded schedule, not time; whether that is worth a record, and in which unit beside the C `lat_*` fields, needs an architect decision.

## 10. Profile-guided claims carry their flags-only control (lane 209, DECISIONS 103.22 (3))

Every profile-guided claim (a build with `-fprofile-use`, or any later profile-driven optimisation) reports, next to the trained build and from the same emitted C, the **flags-only control**: the default C flags (`tools/default_cflags.txt`) plus every optimisation flag the installed compiler turns on with the profile, except the flags that only read the profile (for gcc: `-fbranch-probabilities`, `-fprofile-values`, `-fvpt`, `-fprofile-reorder-functions`), with the flag list recorded and taken from the installed compiler (its manual and `gcc -Q --help=optimizers` with and without `-fprofile-use`). The control's `-Q --help=optimizers` state must equal the trained build's except those profile readers (a flag named on the command line can switch others on: with gcc 16, `-funroll-loops` also turns on `-fweb` and `-frename-registers`, so the control turns them off again). The claim is then stated as trained against control; a gain against the plain default flags alone is not a profile gain. The claim also names the static fact behind the difference, or says it was not found. Reference run and script: docs/measurements/PROFILE_PGO_CONTROL.md, `bench/pgo_control_209.py` (K3: trained -23.4 percent against the control; the run-time element size of channel copies is the static fact found).
