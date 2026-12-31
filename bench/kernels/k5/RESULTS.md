# K5 dispatch: results (lane 035 S4)

Status: current
Area: measurement
Covers: bench/kernels/k5

Measured on this laptop (host alejandro-linux-x86_64-node, Intel i7-10750H class, load 18 to 19 for the whole run) on 2026-10-13.
Source: `python3 bench/kernels/run_kernels.py --only k5 --scale full`; raw report in scratch/bench_kernels/k5_report_full.txt.
Predictions and their scores: `bench/primitives/predictions.json` (items K-DISPATCH-*, D76.3).

## Provenance

- Predictions registered first: commit e5f9e489 (bench: register K-DISPATCH predictions). Kernels and runner: commit 57d2b60.
- Compiler commit (git rev-parse HEAD at run time): 57d2b60 (the results commit follows it).
- Caiman: `caiman-proto --emit-c`, then `gcc -O2` with the default flags from tools/default_cflags.txt ("-O2"). Label: "C via gcc -O2". Checks are on (checked integer arithmetic, bounds and forced-unwind checks as generated).
- Rust twin: rustc 1.95.0, `-C opt-level=3 -C target-cpu=x86-64 --edition 2021`.
- Go twin: go1.27.2 (`go build`, default flags).
- gcc 16.2.1; rustc 1.95.0; go1.27.2.
- Method: N = 10^7 calls per run; 5 rounds, interleaved; instructions by `perf stat -e instructions:u` (one run per round); start-up subtracted per round by running the same program with N = 0. Wall and CPU from the launcher used by K1 to K4 (median of 5).
- Two orders: sorted (blocks: selector i / 3333334) and shuffled (selector ((i*2654435761+7) mod 2000003) mod 3).

## Result: per call

| variant | instr/call shuffled | instr/call sorted | wall ns/call shuffled | wall ns/call sorted |
|---|---:|---:|---:|---:|
| Caiman enum match | 97.7 | 73.7 | 22.2 | 23.5 |
| Caiman static generic | 62.7 | 33.0 | 19.4 | 8.4 |
| Caiman sealed dyn (devirtualized) | 111.0 | 87.0 | 43.4 | 30.3 |
| Rust enum match | 41.0 | 32.0 | 10.7 | 9.8 |
| Rust Box<dyn> in Vec | 44.3 | 34.3 | 10.2 | 9.9 |
| Go interface slice | 58.4 | 34.4 | 13.4 | 21.1 |
| Go map[int]func | 104.4 | 85.4 | 22.9 | 39.0 |

Rust twin handicap: the Rust twins build at opt-level=3, which fully unrolls constant 0..8 loops; the Caiman C build does not (DECISIONS 103.22 (1)); the twins are unchanged.

Instruction counts are medians; their min..max spread is under 0.1 percent for every variant, so they are the primary figure. Wall RSD across rounds was 12 to 35 percent on this loaded host, so wall figures are secondary and only order-of-magnitude.

Checksums: all seven variants of each order print the same line: shuffled `chk 1 00000083333334006958`, sorted `chk 1 00000116666648333334`.

## Reading

- In instructions, every Caiman variant is above the Rust twins. In wall time the Caiman static generic on sorted input (8.4 ns) is below the Rust enum match (9.8 ns); that is inside this host's noise and is not a claim. No claim of being faster than Rust is made or supported.
- Sealed dyn is not the match: it costs 13 instructions per call more than the match in both orders, and about 2x the time on shuffled input. The lowering is not free and not identical.
- The sorted and shuffled gap in instructions is mostly the selector arithmetic (two constant divisions for the shuffled order, one for the sorted), not dispatch. Inferred from the kernel source; not separately measured.
- The Rust Box<dyn> twin shows no measurable difference between shuffled and sorted wall time. An indirect call with about 78 percent target changes should cost some mispredicts. Not explained here; treat as a gap.

## Predictions scored (bench/primitives/predictions.json)

Twelve K-DISPATCH items scored, all misses; two pending (surprise (b) and the Registry item). Misses:

- Instructions: Caiman match, generic, sealed dyn; Rust match and Box<dyn>; Go interface and map. Predicted 20 to 30 (Go map 90) and measured 0.95x (Go map, sorted) to 4.4x that. The cost model was too thin for the Caiman lowering (checks, copies, memsets; read from the generated C, not profiled per function) and for the Rust and Go overhead of the twins.
- Time: 1 to 3 ns predicted for match; 22 to 23 ns measured. Sealed dyn is not within noise of match. Rust Box<dyn> does not show the predicted 3 to 8 ns shuffled penalty.
- Surprise (a), dyn not slower than match on shuffled input: does not hold (dyn 2x).
- Surprise (c), Caiman dyn at most 1.15x the Rust dyn twin: does not hold (4.3x wall, 2.5x instructions).
- Surprise (b) and the Registry form: pending. The registry is a later story; nothing was measured for it.

D76.3 (the Registry dispatch claim): stays pending. This run does not cover the Registry.

## Gaps and limits

- The Registry form (const and run-time, dense and hashed) is not built; K-DISPATCH-REGISTRY and surprise (b) are unmeasured.
- The vtable dyn is not built; the Caiman dyn measured here is the devirtualized enum lowering only.
- Shuffled selector deviates from the stated one. The stated selector (i*40503+7) mod 3 is the constant 1 for every i, because 40503 is divisible by 3 (checked: all 10^7 values are 1). The kernels use ((i*2654435761+7) mod 2000003) mod 3 instead: balanced (about a third each) and not a fixed pattern. The predictions were registered with the stated formula; the checks and measurements use the replacement.
- No empty-loop baseline: the start-up subtraction (N = 0 run) removes process cost, not the loop cost; the loop is inside every total, the same way in each variant.
- Host noise: load 18 to 19 during the run. Instruction counts are stable; wall times are not reliable at better than about 30 percent.
- The Go twin uses default `go build` and no GOGC or GOMAXPROCS tuning; the Rust twin is not tuned beyond opt-level 3.
- Only C via gcc -O2 is labelled as Caiman output; no native backend.

## Registry variant (lane 035 S6): run of 2026-10-13

Added after the S4 results above, which are unchanged. Run: `python3 bench/kernels/run_kernels.py --only k5 --scale full` at commit 4e2ded6 (kernel and twins), predictions registered first in commit 002b646 and scored in 9360a7f. Same protocol as the S4 table (N = 10^7, 5 rounds, perf instructions:u, start-up subtracted); the raw report is scratch/bench_kernels/k5_report_full.txt, which overwrote the S4 raw report in scratch (git-ignored).

The registry variant is `kernel_registry.cm`: `registry OPS: Registry[Int, fn(Int, Int): Int] { 0 => op_a, 1 => op_b, 2 => op_c };` and `OPS.call(k, i, acc)` matched once per call. Lowered by mono.rs to a match of direct calls (no function pointer in the emitted C). The Rust twin is a dense table of three fn pointers; the Go twin is a dense `[3]func`.

| variant | instr/call shuffled | instr/call sorted | wall ns/call shuffled | wall ns/call sorted |
|---|---:|---:|---:|---:|
| Caiman registry (new) | 109.0 | 85.0 | 13.91 | 13.66 |
| Rust registry (new) | 37.3 | 27.3 | 3.31 | 3.36 |
| Go registry (new) | 46.3 | 26.3 | 4.81 | 9.97 |

Rust twin handicap: the Rust twins build at opt-level=3, which fully unrolls constant 0..8 loops; the Caiman C build does not (DECISIONS 103.22 (1)); the twins are unchanged.

The same run re-measured the S4 variants; the instruction counts agree with the S4 table within 2 instructions per call (match 97.7 and 73.7, generic 62.7 and 33.0, sealed dyn 111.0 and 87.0, Rust enum 41.0 and 32.0; the Go rows differ by 1 to 2 instructions, for example Go map 103.3 and 83.3 here against 104.4 and 85.4 in S4). Wall times do not: this run was at load 3.4, and the S4 table was at load 18 to 19, so the wall figures of the two runs are not comparable (for example Caiman match 10.4 ns here against 22.2 ns in S4). Only the within-run ratios are used below. Wall RSD across rounds was 1.2 to 4.8 percent for the registry rows (and 13 to 15 percent for the Go interface and registry rows).

Checksums: all ten variants of each order print the same line (shuffled `chk 1 00000083333334006958`, sorted `chk 1 00000116666648333334`), as in S4.

Scores (bench/primitives/predictions.json, K-DISPATCH-REG-*):

- Caiman registry instructions: hit. 109.0 shuffled is 1.12x the Caiman enum match (band 0.8x to 1.5x); 85.0 sorted is 1.15x (band as well).
- Rust registry instructions: miss. 37.3 shuffled is 0.91x the Rust enum match; predicted 1.0x to 1.8x.
- Go registry instructions: hit. 46.3 shuffled, inside the predicted 41 to 76 and below the Go map (103.3).
- Surprise (b), registry more than 1.25x match in instructions: did not occur (1.12x). Claim holds. In wall time the registry was 1.34x the Caiman match (13.9 against 10.4 ns) well outside the RSD, so the wall-time form of surprise (b) did occur in this run. It is not scored (the prediction was stated for instructions) and is reported here instead.
- Registry wall time within 15 percent of match: miss (1.34x within the run).

What this says, and what it does not: the registry costs about 12 percent more instructions than the enum match on Caiman, and about 34 percent more wall time in this run; the sealed dyn costs 14 percent more instructions than the match. The registry is therefore not free, but it is not the inlining loss that surprise (b) warned about in instruction count. Why the wall time differs from the instruction count is not profiled (unverified). The registry is a const dense table, so the Caiman dispatch is a match of direct calls; the hashed and run-time registry forms are not built. D76.3 (the Registry dispatch claim on the broker) stays pending: this kernel does not measure the broker.

Gaps: the Rust and Go registry twins are a dense fn-pointer table and a dense func array, not Caiman's Option result; the Caiman variant returns Option[Int] and the twins do not, so the twins are a lower bound on the work of the Caiman form. Host noise (load 3.4 this run, 18 to 19 for S4) makes the wall figures of the two runs incomparable.
