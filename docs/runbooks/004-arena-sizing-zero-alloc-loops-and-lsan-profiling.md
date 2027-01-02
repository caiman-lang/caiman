# Arena sizing, zero-alloc loops and LSan profiling

Status: current
Area: operations
Covers: runtime/rt_arena.h, runtime/rt_alloc.h, runtime/rt_stats.h, prototype/src/allocs.rs, tools/alloc_report.py, docs/spec/ALLOC_REPORT_SPEC.md, docs/spec/STATS_JSON.md

Size a lexical arena, prove that a hot loop allocates nothing new, and run a leak check on a release build. The static allocation report (`caiman-proto --emit-allocs`) lists every allocation site before the program runs; the runtime counters (`CAIMAN_STATS=1`, `CAIMAN_STATS_JSON=PATH`) count what a run actually did; a sanitizer build answers whether anything leaked.

## When to use

- A request path must not allocate per request, or its peak memory must stay flat as the load grows.
- An arena budget was exceeded at run time and the budget must be sized from the real charges.
- A leak is suspected after a long run, a drain or a rotation.

## Preconditions

- The program is built for C: `caiman build --release`, or `caiman-proto --run-c`. The interpreter has no counters.
- The default compiler flags are `-O2` (`tools/default_cflags.txt`) plus the hardening flags of `tools/hardening_cflags.txt`; setting `CAIMAN_CFLAGS` replaces the default flags.

## Steps

### 1. Read the static allocation sites

<!-- caiman-check: run $PROTO $PROG -->
```caiman
fn checksum(n: Int): Int {
    var total = 0;
    var i = 0;
    while i < n {
        arena scratch budget 64 {
            var buf = bytes_new_in(scratch, 16);
            bytes_put_be(buf, 0, 8, i);
            total = total + widen(bytes_get(buf, 7));
        }
        i = i + 1;
    }
    total
}

pub fn main() {
    let fused = (0..1000).map(x => x * 2).filter(x => x % 3 == 0).sum();
    print("fused", fused);
    print("arena checksum", checksum(1000));
}
```

```bash
prototype/target/release/caiman-proto --emit-allocs src/main.cm
prototype/target/release/caiman-proto --emit-allocs --json src/main.cm
```

The text form lists one line per site with its kind, package, whether it is in a loop, its size when it has one, and the levers the compiler can apply. The first column is the path you passed. The JSON form is `caiman-alloc-sites/1` and is what `tools/alloc_report.py` reads.

For the program above the report holds three sites: the `arena` object, the `arena_bytes` buffer of size 16, and the `frame` of `main`. Both arena sites are marked as inside a loop, and the buffer carries `levers=hoist_reuse`. There is no `bytes_new`, `bytes_with_cap` or `bytes_grow` site in the loop.

### 2. Prove a fused pipeline allocates nothing

<!-- caiman-check: run $PROTO $PROG -->
```caiman
pub fn main() {
    let fused = (0..1000).map(x => x * 2).filter(x => x % 3 == 0).sum();
    print("fused", fused);
}
```

`--emit-allocs` on this program lists one site, the `frame` of `main`: a pipeline over a range fuses into a single loop with no intermediate container. To show it at run time, compare the counters with a program that only prints the same value:

```bash
CAIMAN_STATS=1 prototype/target/release/caiman-proto --run-c --from-mir src/main.cm
CAIMAN_STATS=1 prototype/target/release/caiman-proto --run-c --from-mir scratch/baseline.cm
```

Measured on this revision with the default flags (`-O2` plus hardening, GCC 16.2.1): both runs print `allocs=7 frees=1 live=6 peak_live_bytes=1065` and `alloc_grow=0`. The pipeline adds no allocation at all.

### 3. Size the arena budget from the charges

An arena block charges every value it holds. A budget that is one byte too small stops the program:

```text
error: runtime error in `main`: arena budget exceeded (budget 79 bytes, used 48, attempted 32 bytes)
help: raise the budget to at least 80 bytes, or allocate less
```

Size the budget from the charges the report shows (`arena_bytes` carries `size=`), add the fixed charge of the values created with `T.new_in(a, ...)`, and leave headroom for the largest request the path can make. An arena is freed when its block ends, so a loop that opens and closes one arena per iteration keeps peak live memory flat while the allocation count grows.

Measured on this revision, with the loop of step 1 run 1,000 times and then 100,000 times:

```text
N=1000     allocs=2007    frees=2001    live=6 bytes_new=1000    peak_live_bytes=5224
N=100000   allocs=200007  frees=200001  live=6 bytes_new=100000  peak_live_bytes=5224
```

The allocation count grows with the iteration count, because each arena block is a block; `peak_live_bytes` and `live` do not grow, because each block is freed at its end. Read that pair together: a growing count with a flat peak is a bounded loop, and a growing peak is a leak or an unbounded cache.

### 4. Record the counters of a real run

```bash
CAIMAN_STATS=1 ./build/api
CAIMAN_STATS_JSON=scratch/stats.json ./build/api
prototype/target/release/caiman-proto --run-c --stats-json scratch/stats.json src/main.cm
```

`CAIMAN_STATS=1` prints one `stats:` line on stderr at exit and on SIGTERM. `CAIMAN_STATS_JSON=PATH` writes the same values as one `caiman-stats/1` object at the same two points; a process killed with SIGKILL writes nothing. The keys are documented in `docs/spec/STATS_JSON.md`: `allocs`, `frees`, `live`, `bytes_new`, `peak_live_bytes`, `bytes_copied`, the per-site counters `alloc_block`, `alloc_bytes`, `alloc_bytescap`, `alloc_grow`, `alloc_frame`, the system-call counters, and the table capacities.

### 5. Run a leak check

```bash
export CARGO_BUILD_JOBS=3 RUST_TEST_THREADS=3
CAIMAN_CFLAGS="-O1 -g -fsanitize=address,undefined -fno-omit-frame-pointer" \
  caiman build --release -o build/api-asan src/main.cm
ASAN_OPTIONS=detect_leaks=1 ./build/api-asan
```

`CAIMAN_CFLAGS` replaces the default flags, so keep `-O1 -g` and the sanitizer flags together. A clean run prints no `AddressSanitizer`, `LeakSanitizer` or `UndefinedBehaviorSanitizer` line and exits 0. `detect_leaks is not supported on this platform` means the compiler has no leak detector: it is a setup problem, not a host limit.

For an allocation profile of a built program, `--alloc-profile` plus `CAIMAN_ALLOC_REPORT=<path>` writes a `caiman-alloc-report/1` document keyed by the same site ids; `tools/alloc_report.py` reads both documents.

## Verify

- `--emit-allocs` lists no site inside the hot loop other than the arena sites you intended.
- The counters of the fused pipeline equal the counters of a program that only prints the same value.
- `peak_live_bytes` and `live` are the same at 1,000 and at 100,000 iterations.
- The sanitizer run exits 0 with no sanitizer line, and the stats line of the same run shows `live=` at its baseline.

## Rollback

- The counters and the sanitizer build change nothing in the program: drop `CAIMAN_STATS`, `CAIMAN_STATS_JSON` and `CAIMAN_CFLAGS` to return to the default build.
- A raised arena budget is a source change: revert it and the program stops again at the old budget, which is the safe direction.

## Not on this version

- The interpreter has no counters: `CAIMAN_STATS` and `CAIMAN_STATS_JSON` only apply to a C build.
- The text form of `--emit-allocs` is for people and is not a stable format; use `--json` for a tool.
- No per-request allocation assertion exists in the language: the evidence is the static report and the counters.
- The profiler described in `docs/spec/PROFILING.md` is a draft specification; native tools (`perf`, `valgrind`) work on a `-O2 -g` build today.

## See also

- [Allocation sites and the allocation report](../spec/ALLOC_REPORT_SPEC.md)
- [Runtime counters and the stats record](../spec/STATS_JSON.md)
- [Profiling](../spec/PROFILING.md)
