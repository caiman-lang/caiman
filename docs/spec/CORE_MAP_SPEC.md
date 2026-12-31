# CORE_MAP_SPEC: metadata for core pieces (DECISIONS 103.2, 103.3)

Status: current
Area: spec
Covers: tools/core_map.py, bench/core_baselines.json, std, runtime

**Status:** provisional syntax. **Date:** 2026-10-12. **Supersedes:** none. Lane 015.

A *core piece* is one public function of `std/*.cm` (layer `std`) or one function of the C runtime (layer `runtime`).
`tools/core_map.py` scans the sources and writes `CORE_MAP.json` and a generated `docs/generated/CORE_MAP.md`. Never edit those two by hand.

## Entry syntax (comment form)

One comment line directly above the function it describes (blank lines and other comment lines between are allowed):

```
// core: id=std.data.vi_push cost=O1 alloc=no syscalls=0 hot=none tune=none
```

`tests=` is no longer written (lane 040): it is derived from the test reach, see "Derived tests" below.

The same line works in runtime C (`// core: ...` above the function). Lane 009 writes the runtime entries; the tool accepts
the old runtime files (no entries, listed as missing) and the new ones. A future attribute `#[core(k=v k=v)]` above the function is
accepted with the same keys, so the language attribute can replace the comment without touching the tool.

| key | values | meaning |
|---|---|---|
| `id` | `<layer>.<file>.<name>` (std: `std.data.vi_push`; runtime: `runtime.<file>.<name>`) | unique; the last part must equal the function name |
| `cost` | `O1`, `Olog`, `On`, `syscall`, `alloc` | dominant cost class of one call (`Olog`: logarithmic in the container, e.g. binary search; `On`: linear in an argument or the container) |
| `alloc` | `no`, `yes`, `bounded` | allocates on every call / never / only when a buffer grows (doubling to a cap) |
| `syscalls` | integer | syscalls per call in the common case (a loop over partial writes is noted in `tune`) |
| `hot` | `none` or bench ids separated by `,` | benchmarks that reach the piece |
| `tests` | removed | derived (lane 040); a `tests=` field in an entry is a blocking problem |
| `tune` | free text to the end of the line (must be last) | known lever and its status, or `none` |

Owner area is derived from the file (`std/data.cm` is `data`); it is not written per entry.

## Baselines

`bench/core_baselines.json` maps an id to a baseline, or to `none` with a reason code. **`python3 tools/core_map.py baselines --from bench/results/<commit>.json --write` is the only writer** (lane 049, DECISIONS 103.50): the results come from `caiman bench` (`caiman-proto bench`, release build only), the first row of the `bench f { rows }` block that names the piece is its baseline row, and every written number carries a `seal` that `--check` recomputes, so a hand-edited number fails the gate.

```
{"std.data.vi_len": {"instr": 6, "per": "big(1000)", "date": "2026-10-19", "commit": "abc1234", "host": "laptop i7-10750H", "gcc": "cc (GCC) 16.2.1", "metric_source": "counters", "n": 67108864, "bench": "bench/core/data_bench.cm:14", "seal": "0123456789ab"},
 "std.data.vi_push": {"none": "no-bench"}}
```

`instr` is user-space instructions per call (`instructions:u`), the slope of an N run and a 2N run, with the setup of `unique`/`var` cells subtracted. `metric_source` is `counters` (perf_event_open through `rt_os_counters`) or `callgrind` (same binary under valgrind, same loop); a `wall`-only run never updates a baseline. A record whose `mode` is not `closed` (an open-loop `--rate` run or a `--workers` run, lane 050) never updates a baseline either. A reason code goes through the same writer: `core_map.py baselines --reason ID=CODE --write` (lane 050) refuses a code that is not one of the five, an id that is not a piece, a `covered-by:` target that is not a piece, and any entry that holds a number.

Reason codes for `none` (exactly one of): `no-bench` (debt; counted on the board), `covered-by:<id>` (an O(1) piece inside the named composite; `--check` verifies the id exists), `syscall-bound` (the piece's cost is the kernel's), `profile-only` (only a profile build contains it), `not-benchable: <sentence>` (process setup, signal handlers). A missing id is blocking in the gate.

Ratchet (set before any result existed): a row regresses when `instr` rises by more than max(3 percent, 50 instructions) against the committed baseline taken with the same gcc major version and the same `metric_source`; otherwise it is *rebase-needed* and skipped. A regression fails the affected-only gate (`core_map.py baselines --from <results>` exits 1 and writes nothing); accepting it takes a DECISIONS line naming the row (103.32). An improvement past the threshold rewrites the baseline, so committed numbers only fall. **Wall-clock numbers are never thresholds; instruction counts ratchet.** `cycles`, `wall_ns` and `rss_kb` never gate.

## Public means

A top-level `fn` in `std/*.cm` whose name does not start with `_`. Methods inside `impl` blocks and `_name` helpers are private.

## Test kinds

`tools/matrix_gen.py` (also `tools/core_map.py matrix`) writes `docs/generated/MATRIX.md`. Rows come from the universe, not from test names: language rule ids from `docs/spec/CORE_CALCULUS.md` (plus rule ids only the error-code table names), error codes from `docs/spec/ERROR_CODES.md`, and the core pieces. Per row and test kind (rules have six kinds, core pieces five; a code has one cell, "asserted"):

| kind | a cell is filled when |
|---|---|
| unit | a passing test of the row: a runner unit named for the rule or tagged `// rule: R-X-n`, a Rust test function named `<family>_<n>_...` (`prototype/src/*_tests.rs`), a code assertion, or (core pieces) a passing test whose reach contains the function |
| compile_fail | rules only: a passing `compile_fail` file (or Rust `_fail_` test, or code assertion) for a code the error-code table maps to the rule |
| diff | both engines agree on a passing runner unit that reaches the piece or is named for the rule; or a corpus program matched by file name; or (core pieces) a Rust test that compares the C build with a model table and names the function on a `// diff-model:` line (prototype/tests/host_c.rs, lane 145: the socket functions, which the interpreter cannot run) |
| asan | the program runs in C under `-fsanitize=undefined,address` (corpus programs and the C runtime tests) |
| leak | the same run with `detect_leaks=1` |
| mutation | a seeded mutation of the piece or rule was killed (`prototype/tests/std_mutations.json` from `tools/std_mutate.py`; `prototype/tests/rule_mutations.json` written by `mutation_tests.rs`) |

## Derived tests

`tests=` of a piece is the sorted set of test ids whose reach contains the function. Reach: legacy std tests and corpus programs by the identifiers they call, closed over the call graph of `std/*.cm` and the runtime C files (a builtin `X` also reaches `rt_X`); runner units by the `reached` field of their result record (passing units only, closed over the same graph); `runtime/tests/test_*.c` by the identifiers they call (id `rt_<name>`); Rust test files by mention (id `rust:<file>`). The call graph is text-level: it over-approximates (a name in code that never runs counts) and misses runtime functions that only generated C calls (the 45 hand claims it cannot confirm are in `docs/measurements/LANE_040_TESTS_DIFF.md`).

`asan` and `leak` are implied by `diff` in the current harnesses, so they fill together; the matrix shows them apart so a harness
that drops one is visible.

## Runtime estimate snapshot (lane 394, B-127)

The `// core:` lines of the runtime are generated once and then kept (`tools/rt_core_annotate.py` default mode, DECISIONS 114.149), so a later body edit can leave `syscalls=` or `cost=` stale. `runtime/core_estimates.json` records, for every runtime function the annotator sees, `{"cost", "alloc", "syscalls"}` as the annotator computes them (hand-set entries included) when a person last reviewed that function's line. `rt_core_annotate.py --check` (default mode; `core_map.py --check` and so the gate's `core_map` step run it) recomputes the estimates and fails with one line per function whose estimate differs from the snapshot, or that has no entry: `stale? runtime.<file>.<fn>: estimate was <old>, now <new>; review the // core: line, then run rt_core_annotate.py --accept-estimates`. `--accept-estimates` rewrites the snapshot from the current estimates and nothing else; default mode adds the function when it writes a new line. A body edit that moves no estimate (a comment, a rename, a constant) does not fire it. Limit: the snapshot records what the tool can see; a hand-set field (`HAND` in the script, or a line edited by hand) can still be wrong.

## Gate rule (tools/gate.sh)

`python3 tools/core_map.py --check` writes nothing (lanes 908, 929): it reads the source and `CORE_MAP.json` in memory and fails when a parse error exists, a public std function has no entry, an entry still carries a hand `tests=` field, an id has no baseline entry, or a `file:line` entry in `CORE_MAP.json` moved or no longer matches the source (the moved-line check, B-1414). `python3 tools/core_map.py --check-generated` regenerates `CORE_MAP.json` and `docs/generated/CORE_MAP.md` into a temporary directory and exits 1 if either differs from the checked-in file, without touching the working tree. The matrix gate is separate: `python3 tools/matrix_gen.py --check` (new rule, code or public function without a unit test; empty-cell ratchet against `tools/matrix_baseline.json`). Runtime pieces without entries are reported as missing and are not blocking until lane 009 has added them (`--strict-runtime` makes them blocking).
