# ALLOC_REPORT_SPEC: allocation sites and the allocation report

Status: current
Area: spec
Covers: tools/alloc_report.py, prototype/src/allocs.rs, prototype/src/cgen.rs, runtime

**Status:** lane 019 built the static side; lane 020 built the dynamic side (section 7). **Date:** 2026-10-12. **Source:** DECISIONS 103.6. **Supersedes:** none.

Two JSON documents share one key, the **site id**.

| Document | Produced by | Schema tag | When |
|---|---|---|---|
| Static site list | `caiman-proto --emit-allocs --json prog.cm` | `caiman-alloc-sites/1` | compile time, no run |
| Dynamic report | the generated program built with `--alloc-profile`, `CAIMAN_ALLOC_REPORT=<path>` (default `alloc_report.json`) | `caiman-alloc-report/1` | at exit, on SIGTERM and on SIGUSR1 |

`tools/alloc_report.py` reads both. The text form (`--emit-allocs` without `--json`) is for people and is not a stable format.

## 1. Site ids

`id` is 16 lower-case hex digits: FNV-1a 64 of the string `package.function:kind:ordinal` (DECISIONS 103.9; it replaced `file:line:ordinal:kind`, which changed for every site below an inserted line).

- `package` is the top directory of the file the function is defined in (`std`, `broker`, `main` for the root). Include expansion is mapped back, so a function in `std/data.cm` keeps its ids in every program that includes it.
- `function` is the function name.
- `ordinal` counts sites of the same kind in the same function, in source order, from 0. Two `bytes_new` on one line get ordinals 0 and 1 (the `ordinal` field of the site record carries this number).
- `kind` is the spelling in section 2.

An id changes only when a site of the same kind is added or removed above it in the same function, or when the function is renamed or changes package. It does not change for edits elsewhere in the file, for a move of the function inside its package, for a different checkout path, or between runs. `file` and `line` stay in the record as location data, not as identity. Lane 020 passes the low 32 bits into generated C as `CAIMAN_SITE_<kind>_<n>` constants; the full 64-bit id is the key in reports (32 bits collide at about 65,000 sites, so the compiler must check and refuse a collision).

## 2. Kinds

| kind | effects | what it is | runtime counter today (`rt_st_site`) |
|---|---|---|---|
| `bytes_new` | alloc, zero | `bytes_new(n)`: zeroed buffer, len = cap = n | `RT_SITE_BYTES` |
| `bytes_with_cap` | alloc | `bytes_with_cap(n)`: unzeroed, len 0 | `RT_SITE_BYTESCAP` |
| `bytes_from_str` | alloc, zero, copy | zeroed buffer plus a copy of the text | `RT_SITE_BYTES` |
| `bytes_grow` | grow, copy | `bytes_push_be`, `bytes_push_copy`: allocates only when the buffer is full | `RT_SITE_GROW` |
| `bytes_copy` | copy | `bytes_copy(dst, ...)` | none (feeds `bytes_copied`) |
| `host_read` | copy | `tcp_read`, `file_read_at`: kernel copy into a buffer | none (feeds `bytes_copied`) |
| `host_write` | copy | `tcp_write`, `file_append`: copy out of a buffer | none (feeds `bytes_copied`) |
| `arena` | alloc | `arena a { }`: the arena object | block |
| `arena_bytes` | alloc, zero, charge | `bytes_new_in(a, n)`: freed with the arena | `RT_SITE_BYTES` |
| `arena_value` | charge | `T.new_in(a, ...)`: a charge against the budget, no heap block | none |
| `frame` | alloc, zero | a call of a state-machine function, a spawn, a race arm, or the root | `RT_SITE_FRAME` |
| `task` | alloc | the task record of a spawn or race arm | block |
| `box` | alloc | `Cell.set` | block |
| `chan` | alloc | `channel(...)`: channel object and buffer | block |
| `int_str` | alloc | `int_str(n)` | block |
| `str_cat` | alloc, copy | `Str + Str` concatenation (`rt_str_cat`) | none |
| `own` | convert | `own(x)`; no runtime copy today (the value moves), so the site is listed for the future and costs 0 | none |
| `convert` | convert | `?` with an `impl Convert` on the error path | none |
| `decode` | convert | `decode[T](raw)` | none |

Effects: `alloc` a heap block or frame; `zero` the block is cleared by the allocator; `copy` bytes are moved; `charge` an arena budget charge; `grow` allocates only when full; `convert` a conversion (cost depends on the function it calls).

## 3. Static document (`caiman-alloc-sites/1`)

```json
{"schema": "caiman-alloc-sites/1", "program": "broker.cm",
 "counts": {"frame": 19, "bytes_new": 11},
 "sites": [ {"id": "...", "kind": "frame", "effects": ["alloc","zero"], "counter": "frame",
             "file": "broker/broker.cm", "line": 863, "ordinal": 0, "function": "serve", "package": "broker",
             "loop_depth": 1, "called_in_loop": true, "riverflow": true, "hot": true,
             "size": null, "callee": "handle", "levers": ["pooled_frame"], "note": "..." } ],
 "functions": [ {"name": "serve", "file": "...", "line": 819, "package": "broker", "frame": true, "calls": ["handle"]} ] }
```

- `hot` = `loop_depth > 0 or called_in_loop or riverflow`. `loop_depth` counts enclosing `while` loops in the function; `called_in_loop` means some call site inside a loop reaches the function (transitively); `riverflow` means the function is a spawn target or reachable by calls from one, so it runs once per spawned riverflow (per connection in the broker).
- `size` is the byte count when the source gives a literal (a string literal gives its length); else `null`.
- `package` is, until lane 018, the top directory of the file (`std`, `broker`) or `main`. Lane 018 replaces it with the real package.
- `levers` are candidates from syntactic patterns, not proofs:

| lever | pattern | what to try |
|---|---|---|
| `with_cap` | `bytes_new(n)` bound to a name written sequentially from 0 without holes (`bytes_push_*`, `bytes_clear`, or straight-line offset writes `bytes_set`/`bytes_put_*`/`bytes_copy` with `off <= filled_len`), never returned; suppressed when non-sequential or dynamic-offset writes could leave an `R-BYT-1` hole | `bytes_with_cap(n)` plus pushes or contiguous writes: no zeroing (check that every byte is written before it is read) |
| `slice` | `bytes_new` filled by exactly one `bytes_copy` and then only read | `slice(src, off, n)`: no allocation, no copy |
| `hoist_reuse` | allocation in a loop whose size is a literal or loop-invariant | allocate before the loop, `bytes_clear` per iteration |
| `pooled_frame` | frame of a call (not spawn, race or root) | pooled, unzeroed frames, or a direct call (PROFILE_B4 finding 1) |
| `var_param` | allocation returned from a function that is hot, result type `Bytes` | pass a `var Bytes` from the caller |

`Str + Str` has a C path (`rt_str_cat`) and is listed statically as `str_cat` (`has_runtime_event = false`; no per-site runtime counter yet).

Known blind spots (the tool must not claim otherwise): a spawn site is the call site, not the callee's own allocations; the number of executions of a site is not known statically.

The report never reads the type arguments of `Result`; a tool that starts to must take the error type first (`Result[E, T]`, docs/spec/SYNTAX.md S22).

## 4. Dynamic document (`caiman-alloc-report/1`)

```json
{"schema": "caiman-alloc-report/1",
 "provenance": {"compiler_commit": "...", "program": "broker.cm", "program_sha256": "...", "flags": "cc -O2",
                "host": "...", "build": "name or hash", "workload": "produce100", "requests": 20000, "date": "2026-10-12"},
 "size_classes": [16, 64, 256, 1024, 4096, 16384, 65536, 1048576],
 "totals": {"allocs": 0, "frees": 0, "live": 0, "bytes_new": 0, "peak_live_bytes": 0, "bytes_copied": 0, "bytes_zeroed": 0},
 "sites": { "<id>": {"count": 0, "bytes": 0, "zeroed_bytes": 0, "copied_bytes": 0,
                     "frees": 0, "live": 0, "live_bytes": 0, "peak_live": 0, "peak_live_bytes": 0,
                     "size_hist": [0,0,0,0,0,0,0,0,0], "short_lived": 0, "arena": "<arena site id or null>" } },
 "arenas": { "<arena site id>": {"count": 0, "budget": 0, "peak_used": 0, "bytes": 0} } }
```

`totals` is exactly what `CAIMAN_STATS` prints today, so a report is checked against the line already trusted (the sum of `sites[*].count` must equal `totals.allocs`, within the blocks the runtime allocates outside any site; those go under the id `0000000000000000`, "runtime", never dropped).

Per site, with `kind` and position coming from the static document (the report may also embed `kind`, `file`, `line`, `function`, `package`, which then win, so a report stays readable without the compiler):

| field | meaning |
|---|---|
| `count` | allocations made at the site (a `bytes_grow` site counts only the pushes that grew) |
| `bytes` | sum of requested sizes |
| `zeroed_bytes` | bytes the allocator cleared for blocks of this site |
| `copied_bytes` | bytes copied into blocks of this site by `bytes_copy`, `push_copy`, host reads (a `bytes_copy` or host site has its own `copied_bytes`, counted at the site) |
| `frees`, `live`, `live_bytes` | frees; blocks live at exit; their bytes. `count - frees = live` |
| `peak_live`, `peak_live_bytes` | high-water marks of the site alone (they need not add up to the global peak) |
| `size_hist` | `len(size_classes) + 1` counts; bucket `i` holds sizes `<= size_classes[i]`, the last holds larger |
| `short_lived` | blocks freed in the same scheduler dispatch that allocated them (cheap: compare the dispatch counter) |
| `arena` | the id of the `arena` site whose block ends it, or `null` |

Validation (lane 394, B-943): `tools/alloc_report.py` checks a dynamic report when it loads it. `provenance.requests`, when present, is an integer (not a boolean) of 1 or more; the numeric site fields that are present (`count`, `bytes`, `zeroed_bytes`, `copied_bytes`, `frees`, `live`, `live_bytes`, `peak_live`, `peak_live_bytes`, `short_lived`) are integers of 0 or more. A violation is one `error:` line naming the file, the field and the site id, exit 2. `static --profile` prints `warning: FILE matches 0 of N static sites (a profile measured under another source path?)` on stderr when no site id of the profile is in the static list, and goes on (exit 0).

Aggregates per package come from the static `package` of each site, per arena from `arenas`. The report has no per-request numbers: the tool divides by `provenance.requests`.

**What lane 020 must implement:** the `CAIMAN_SITE` constants, a per-site table indexed by constant (counters above) behind one flag (zero cost with the flag off: compiled out, not a branch), the dispatch counter for `short_lived`, the arena links, writing the file at exit and on SIGTERM, a `totals` that equals `CAIMAN_STATS`, and the id `0` bucket. The attribution of `bytes_copied` to the destination site needs the destination block header (already `rt_blk`) to carry the site index (one `uint32_t`).

## 5. Suspicious patterns

`tools/alloc_report.py suspicious` applies these rules. Each has a positive and a negative test in `tools/test_alloc_report.py`. Thresholds are constants at the top of the tool and are stated in its output.

| rule | needs | fires when |
|---|---|---|
| `alloc-per-request` | dynamic, requests | an alloc site in a hot path makes `>= 1` allocation per request, all in one size class (reusable), and frees all of them |
| `frame-per-call` | dynamic or static | a program makes `>= 2` frames per request, or a frame site is in a loop |
| `zero-then-overwrite` | dynamic | `zeroed_bytes >= 0.9 * bytes` and `copied_bytes >= 0.9 * bytes` (proxy for "zeroed bytes never read": the buffer was fully overwritten at once) |
| `copy-then-drop` | dynamic | `copied_bytes >= 0.9 * bytes` and `short_lived >= 0.9 * frees` (a copied buffer dropped in the same dispatch) |
| `grow-realloc` | dynamic | a `bytes_grow` site grows `>= 1` time per request (the buffer was sized too small) |
| `no-free` | dynamic | `live >= 0.9 * count` and `count >= 100` (never freed: leak or unbounded growth) |
| `hoistable` | static | lever `hoist_reuse` |
| `with-cap-candidate` | static | lever `with_cap` or `slice` on a hot site |

Rules never fail a build by themselves; `diff --fail-over PCT` is the gate hook (growth of a site's bytes or count above PCT percent).

## 6. Core map check

Lane 015's provisional format is `// core: id=<layer.name> cost=... alloc=<no|yes|bounded> ...` in the comment lines before a function. `alloc_report.py core-map FILES... --static SITES.json [--report REPORT.json]` checks each piece against the call graph of the static document:

- `alloc=no` fails if the function or any callee (transitively) has a site with effect `alloc`, `zero` or `grow`. Frames count; `--ignore-frames` leaves them out.
- `alloc=bounded` fails if such a site is inside a loop of that function or of a callee, or is reachable through a recursion cycle.
- `alloc=yes` with no site found is a note ("stale claim"), not a failure.
- With `--report`, a piece with `alloc=no` fails if any site of its functions has `count > 0` at run time (the static check can be wrong about indirection; the run cannot).

## 7. Run-time implementation (lane 020)

Build: `caiman-proto --emit-c --alloc-profile prog.cm -o prog.c` (or `CAIMAN_ALLOC=1`), then `cc -O2`. Off, the emitted C is byte-identical to a build without the profiler (`tools/emit_identity.py`). Run: `CAIMAN_ALLOC_REPORT=path` (file, written through a `.tmp` and renamed), `CAIMAN_ALLOC_SAMPLE=N` (growth sample every N scheduler dispatches, default 1000), `CAIMAN_ALLOC_SAMPLE_ALLOCS=N` (every N allocations, for a program with one riverflow; default off), `CAIMAN_ALLOC_WORKLOAD` and `CAIMAN_ALLOC_REQUESTS` (copied into `provenance`). A profile build turns the stats counters on; the stats line prints only when `CAIMAN_STATS=1` was set, and `totals` equals it.

What the report holds beyond section 4:
- `sites` entries carry `kind`, `file`, `line`, `function`, `package` themselves. Id `0000000000000000` is the runtime outside any zone; ids `0000000000000001` to `0000000000000005` are the runtime zones `rt_queue`, `rt_sched`, `rt_chan`, `rt_text`, `rt_file` (kind `runtime`, `function` the zone). The result block of a spawned riverflow is charged to its `task` site.
- `leaks`: `[{"site", "live", "live_bytes"}]`, the live blocks when the report was written, grouped by site; at exit these are the leaks plus what the runtime keeps until exit by design (arena objects, Cell boxes, `int_str` texts, channels, task records).
- `growth`: `{"every_dispatches", "every_allocs", "at", "at_allocs", "sites": {id: [live bytes per sample]}}`. At most 32 samples; when full, every second sample is dropped and the interval doubles. Only sites with a non-zero sample are listed.
- `riverflows`: `{"count", "peak_live_bytes_max", "top": [{"riverflow", "peak_live_bytes"}]}` (the 8 largest high-water marks; live bytes allocated while that riverflow ran, freed from whatever riverflow frees them; the first 8,192 riverflows have their own counter).
- `arenas[id]`: `count` arenas made at the site, `budget` the sum of budgets, `peak_used` the largest use at the end of an arena, `bytes` the bytes charged. A buffer made in an arena has `arena` set to the arena's site.

Differences from section 4's plan: the per-site table is a dense array indexed by the slot the compiler passes (not a hash), the report is keyed by the full 64-bit id (there are no 32-bit constants, so no collision check is needed), and `copied_bytes` is counted at the site whose call made the copy (a `bytes_copy`, a push, a host read or write, the copy of `bytes_from_str`), not at the destination block. Sites with no run-time event (`arena_value`, `own`, `convert`, `decode`) stay in the static list only. Not built: a host call that writes the report on demand (SIGUSR1 does it), and `package` is still the directory (lane 018).

Tools: `alloc_report.py leaks REPORT`, `growth REPORT` (exit 1 when a site only rises over at least 4 samples with at least 3 rises and no fall), `loopcheck SMALL LARGE` (two runs of one program at two loop counts, same path; exit 1 when any site has more live blocks at the larger count; this is the gate rule, run on the leak corpus by `cargo test --test alloc_runtime`, gate line `alloc_profile_growth`), and `core-map ... --report` now prints a `run:` evidence line per piece and notes an `alloc=yes` piece that allocated nothing in the run. Overhead with the profile on: lanes/done/020-HANDOFF.md.
