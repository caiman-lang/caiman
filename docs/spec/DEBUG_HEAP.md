# DEBUG_HEAP: the debug-heap build profile and the heap dump

Status: current
Area: spec
Covers: runtime/rt_dheap.h, runtime/rt_prof.h, runtime/rt_alloc.h, runtime/rt_arena.h, runtime/rt_main.h, prototype/build.rs, prototype/src/cgen.rs, prototype/src/main.rs, tools/unchecked_guard.py

**Status:** built by lane 395 (B-487). **Date:** 2026-11-01. **Source:** DECISIONS 103.8 (the third profile) and 117.395 (the choices below). **Supersedes:** none.

The third build profile of DECISIONS 103.8, for chasing one specific bug: a record for every block and frame, a dump of the records, and an immediate report of a free of an address that is not live. It is never benched. A release build is identical to a build without the feature (section 6).

## 1. Build and run

```
caiman-proto --emit-c --debug-heap prog.cm -o prog.c      # then: cc -O0 -g prog.c -lm   (the sanitizers work)
CAIMAN_HEAP_DUMP=path ./prog                              # default heap_dump.jsonl in the working directory
```

`--debug-heap` has no environment variable. It implies the allocation profile's site numbering (`--alloc-profile`, so the allocation report is also written), emits `#define RT_ALLOC_PROFILE 1`, `#define RT_NSITES n`, then `#define RT_DEBUG_HEAP 1`, `#define CAIMAN_DEBUG_HEAP_BUILD 1` and the string constant `rt_debug_heap_mark` that holds `CAIMAN_DEBUG_HEAP_BUILD`. It is refused with `--profile` (`error: --debug-heap and --profile cannot be combined`, exit 2): two layouts of the block header are not worth one test matrix.

At start (in `rt_init_process`, after the SIGUSR1 handler is in place) the binary prints one line on stderr: `warning: debug-heap build (per-block records; not for benchmarks)`. Nothing else is added to stdout or stderr.

## 2. The record and the side table

A record is 56 bytes: `addr` (the payload address), `size` (the requested payload size), `kind` (block or frame), `site` (the slot of the allocation profile's site table, printed as the 16-hex site id; the runtime's own allocations are site `0000000000000000`, its zones are small ids as in the allocation report), `task` (the number of the riverflow that allocated it), `arena` (the payload address of the arena object a Bytes buffer was made in, else 0), `seq` (allocation counter, from 1) and `fseq` (free counter, from 1, 0 while live).

Live records sit in an open-addressing table keyed by the payload address (linear probing, power-of-two size, 4,096 slots at first, doubled when half full, removal by backward shift). The table is libc memory (`calloc`), not a program block, so it is in none of the program's counts (`rt_st_allocs`, `live`, the allocation report). A freed record moves to a ring of the last 1,024 frees. Cost: 56 bytes per live block plus the table's slack (at most 2 times that), two table operations per block lifetime; measured in docs/measurements/DEBUG_HEAP_L395.md.

The records are made by `rt_dh_on_alloc` (called from `rt_prof_alloc` for blocks and `rt_frame_alloc` for frames, both of rt_prof.h), `rt_dh_on_arena` (from `rt_prof_arena_bytes`) and `rt_dh_on_free` (first thing in `rt_free_block`, `rt_frame_free` and the loop of `rt_arena_free`).

## 3. A free of an address that is not live

`rt_dh_on_free` on an address that is not in the live table prints one line on stderr and ends the run with exit status 1 through the fatal path (`rt_fail_s`, with `rt_fail_fatal` set so that a riverflow other than main also ends the program):

```
debug-heap: free of an address that is not live: 0x<addr>, last seen as seq <n> site <16 hex>     (the ring still holds it: a double free)
debug-heap: free of an address that is not live: 0x<addr>, unknown address                         (a foreign pointer)
```

The check runs before the block's header is read or the block unlinked, so a pointer that never was a block is not dereferenced. The dump is written on the way out. If the exit path meets the same bad free again (a frame that is still on a riverflow's stack is freed by `rt_free_frames`), the second report is not printed and the process ends at once with status 1 (`rt_os_exit_now`), so the run cannot recurse.

## 4. The dump (`caiman-heap-dump/1`)

JSON lines. Written to `CAIMAN_HEAP_DUMP` (default `heap_dump.jsonl`) through a `.tmp` file and a rename, with `write(2)` from a static 4 KiB buffer (no allocation), by `rt_exit` (before the final frees, next to the allocation report; since lane 528 after `rt_chan_tables_release`, so the dump of a program whose channels are all freed lists none of the three channel tables), by the SIGTERM handler and by SIGUSR1. Line 1:

```
{"schema":"caiman-heap-dump/1","provenance":{"program":"prog.cm","build":"debug-heap","profile":"debug-heap"[,"workload":"..."][,"requests":n]},"reason":"exit|sigterm|sigusr1","live":n,"freed":n,"allocs":n,"frees":n,"ring":1024}
```

`program`, `workload` and `requests` are filled as in the allocation report (`CAIMAN_ALLOC_WORKLOAD`, `CAIMAN_ALLOC_REQUESTS`); the compiler commit, the flags and the host are added by the tool that stores the dump (DECISIONS 73.1), as for `alloc_report.json`. Then one object per live record in table order, then the ring, oldest first:

```
{"addr":"0x...","size":n,"kind":"block|frame","site":"<16 hex>","task":n,"arena":"0x...","seq":n,"state":"live"}
{"addr":"0x...","size":n,"kind":"block|frame","site":"<16 hex>","task":n,"arena":"0x...","seq":n,"state":"freed","fseq":n}
```

`arena` is `"0x0"` for a record that is in no arena. SIGUSR1 also writes the allocation report. **Torn rows:** the SIGUSR1 and SIGTERM writers read the table without a lock; a signal that lands in the middle of an update of the table can print a torn row or miss a record. It is a debug tool, not a gate. A dump is also written when the run ends through a failure that reaches `rt_exit`.

## 5. Not built

The automatic Caiman-level use-after-free report that DECISIONS 103.8 mentions: a safe Caiman program cannot hold a freed block; the free check and the ring are the part that finds a runtime bug. The profile name is not in the 34-field `CAIMAN_STATS` line (docs/spec/STATS_JSON.md is unchanged); the dump's first line carries it.

## 6. The rule: a release build is identical

`prototype/build.rs` drops from the default runtime text every `#ifdef RT_DEBUG_HEAP` branch with its directive lines (the macro is in `PROFILE_MACROS`; no `#if defined(...)` form may name it). The checks of lane 395 (docs/measurements/DEBUG_HEAP_L395.md): the emitted C of a release build is byte-identical to the base compiler's over the corpus (`tools/emit_identity.py`); for the broker and kernels K1 and K3 the objects are `cmp`-equal; instructions:u are equal; no emitted C holds `RT_DEBUG_HEAP`, `rt_dh_` or `CAIMAN_DEBUG_HEAP_BUILD`, and the release binaries hold no `rt_dh_` symbol and no such string. `tools/unchecked_guard.py` refuses a C text or binary that carries `CAIMAN_DEBUG_HEAP_BUILD`, always (no environment variable allows it), so `bench/callgrind_run.py` cannot take one as a baseline or a result.
