# STATS_JSON: the runtime counters, the stats line and the caiman-stats/1 record (lane 209)

Status: current
Area: runtime measurement
Covers: runtime/rt_stats.h, runtime/rt_main.h, runtime/rt_alloc.h, runtime/rt_file.h, runtime/rt_net.h, runtime/rt_reactor.h, runtime/os/linux/io.h, runtime/os/linux/sys.h, runtime/os/portable/io.h, runtime/os/portable/sys.h, prototype/src/main.rs

Decision: DECISIONS 117.209 (lane 209; PLAN_PERF_V1 R38 and R39; backlog B-322). Cost: docs/measurements/STATS_COUNTERS_L209.md.

## 1. What is counted, and when it is written

- **Counted in every C build.** Every counter of `runtime/rt_stats.h` moves in every C build, with or without `CAIMAN_STATS`: plain 64-bit increments, no atomics (one scheduler thread). The interpreter has no counters.
- **`CAIMAN_STATS=1`** prints the stats line on stderr at exit and on SIGTERM: `stats: ` and then 34 `name=value` pairs, in the order of section 2 (the same keys and order as before lane 209; tests and the kernel bench parse them by name; lane 134's `task_cap`, `chan_cap` and `dead_cap` follow, then lane 285's `steps`, `frames_alloc`, `frames_pooled` and `frames_inline`). An unchecked build (lane 062) starts the line with `stats: unchecked=<kinds> `.
- **`CAIMAN_STATS_JSON=PATH`** writes the record to PATH at exit and on SIGTERM. Exit means every end that goes through `rt_exit`: a normal end, `exit(code)`, a run-time error and a deadlock. A process killed by SIGKILL, or stopped by an out-of-memory error, writes nothing. `caiman-proto --run-c --stats-json PATH file.cm [args]` only sets the variable for that run; an already built binary takes the variable directly.
- **One read of the counters.** The line and the record are written from the same values (`rt_stats_report`), so in one run they agree key for key. Neither writer is counted in the system-call kinds.
- **The file** is created or emptied (mode 0644), written with `write` until done and closed. It is not renamed into place: a reader reads it after the process ends. A path of 4,096 bytes or more gives a warning at start and no record; a path that cannot be opened gives no record and no message (the process is ending).
- **Signal safety.** The SIGTERM path formats the line and the record on the stack and calls `write`, `open`, `getrusage` and `close` only: no allocation and no lock. `getrusage` is not on the POSIX list of async-signal-safe functions; on Linux it is one system call with no lock.

## 2. The record, schema `caiman-stats/1`

One JSON object on one line, then a newline. Values are unsigned decimal integers (up to 2^64 - 1) except `schema` and `unchecked`. The writer keeps this key order; a reader must not depend on it.

| Key | Meaning |
|---|---|
| `schema` | `"caiman-stats/1"` |
| `unchecked` | only in an unchecked build: the removed checks, `"ovf"`, `"bnd"` or `"ovf,bnd"` (such a record is never a baseline) |
| `shard` | the shard of this record; `0` while the runtime has one scheduler (one record per shard once shards exist) |
| `allocs`, `frees`, `live` | blocks and frames allocated, freed, and still live (allocs minus frees). At exit, when no channel record is left, the three channel tables are freed before the stats line, so they are not counted live (lane 528); a program that still holds a channel keeps them |
| `bytes_new` | `Bytes` buffers allocated |
| `peak_live_bytes` | the highest live byte total reached |
| `bytes_copied` | bytes moved by `bytes_copy`, `Bytes` from a string, `Str` concatenation and host reads and writes (DECISIONS 52.3) |
| `bytes_zeroed` | bytes every block and frame asks to be cleared |
| `bytes_copied_user` | the part of `bytes_copied` the runtime copies itself (the rest is the kernel's copy in a read or write) |
| `dispatches` | scheduler switches to a riverflow |
| `scan_fallbacks` | scans of every riverflow when one finishes and joins wait |
| `frames_spawn`, `frames_call` | frames pushed by a spawn and by a call |
| `alloc_block`, `alloc_bytes`, `alloc_bytescap`, `alloc_grow`, `alloc_frame` | allocations by site |
| `sys_read`, `sys_write`, `sys_pread`, `sys_fsync`, `sys_poll`, `sys_accept`, `sys_open`, `sys_close`, `sys_other` | system calls by kind (section 3) |
| `chans_freed` | local channels freed with their creator |
| `task_cap`, `chan_cap`, `dead_cap` | the capacities of the riverflow table, the channel table and the tombstone table (lane 134: they stay flat when slots are reused; prototype/tests/leak_ids.rs reads them) |
| `steps` | steps `rt_run_task` runs through `rt_step_dispatch` (lane 285: a direct call of a callee's step function is not one) |
| `frames_alloc`, `frames_pooled`, `frames_inline` | frames allocated (the same number as `alloc_frame`), frames of those taken from the size-class free list, frames inlined into the caller's frame (0: not built, B5 of docs/archive/SQUEEZE_RUNTIME.md) |
| `user_ns`, `sys_ns` | user and system CPU time of the process when the record is written, from `getrusage(RUSAGE_SELF)` (microsecond resolution). The kernel splits the two at its scheduler tick on the laptop of lane 209, so a short run can show all its time in one of them; there is no split per request. |

**Readers ignore unknown keys.** New keys are additive and go at the end of the line and before `user_ns` in the record. Lane 285 added `steps`, `frames_alloc`, `frames_pooled` and `frames_inline`. Removing or renaming a key needs `caiman-stats/2`.

## 3. System-call kinds and the strace map

Each kind counts the system calls the runtime makes for the program's host operations, one per call, a failed call included (a read that returns EAGAIN, an `accept` with no connection waiting, an interrupted wait). Names are as `strace` prints them on Linux x86-64 with glibc; the portable layer's names are in brackets.

| Kind | System calls | Where they are counted |
|---|---|---|
| `sys_read` | `read` | `tcp_read` (socket reads) |
| `sys_write` | `write`, `sendto`, `sendfile` | `file_append`; the data write of `file_replace`; `tcp_send` and the read-and-send path of `tcp_sendfile` (`send` is `sendto`); the zero-copy `tcp_sendfile` |
| `sys_pread` | `pread64` | `file_read_at`; the read-and-send path of `tcp_sendfile` |
| `sys_fsync` | `fdatasync` [`fsync`] | `file_sync`; `dir_sync` (one); `file_replace` (its `fdatasync` of the temporary file; the directory `fsync` of `file_rename` and `file_replace` is also counted here) |
| `sys_poll` | `poll`, `ppoll`, `epoll_wait`, `epoll_pwait` | the scheduler's wait for descriptors (epoll with `CAIMAN_EPOLL=1`) |
| `sys_accept` | `accept4` [`accept`] | `tcp_accept` |
| `sys_open` | `openat`, `open` | `file_open`, `file_open_append`, `file_create`, `file_open_read`, `dir_lock`; `dir_sync` and `dir_list` (one each, the directory open); `file_replace` (the temporary file) and the directory open of `file_rename` and `file_replace` |
| `sys_close` | `close` | the program's close of a file or a socket (a lock's File included); the closes inside `file_replace` and the directory syncs of `file_rename` and `file_replace`; the close of `dir_sync` (one; `dir_list` counts none) |
| `sys_other` | `epoll_ctl`, `epoll_create1`, `fcntl`, `setsockopt`, `getsockopt`, `getpeername`, `getsockname`, `socket`, `bind`, `listen`, `connect`, `newfstatat`, `fstat`, `ftruncate`, `flock`, `rename` | the reactor's registrations and its first use; the read-only check of `file_append` (an empty append) and `file_truncate`; `file_size`; `file_truncate`; the `rename` of `file_rename` and `file_replace`; the `flock` of `dir_lock` (a constant below); the setup calls of `tcp_listen`, `tcp_accept` and `tcp_connect` (below); `tcp_peer_ip4` and `tcp_listener_port` (one call each, counted whether or not it succeeds); `dir_create` (one per level of the path), `file_unlink` and `file_mtime` (one each); `dir_list` (one per directory read, so the number of entries plus 3: `.`, `..` and the read that ends the list) |

Setup calls an operation makes besides the one its caller counts are added from constants of the platform layer (`runtime/os/<platform>/io.h`):

| Constant | linux | portable | Calls |
|---|---|---|---|
| `RT_OS_OPEN_EXTRA` | 0 | 1 | the portable open sets close-on-exec with `fcntl` |
| `RT_OS_DIR_LOCK_EXTRA` | 1 | 2 | `flock` after a successful `dir_lock` open [`fcntl` for close-on-exec, then `flock`] (lane 075) |
| `RT_OS_ACCEPT_EXTRA` | 1 | 4 | `setsockopt(TCP_NODELAY)` [three `fcntl` and `setsockopt`] after a connection is accepted |
| `RT_OS_LISTEN_CALLS` | 7 | 7 | `socket`, `setsockopt`, `bind`, `listen` and three `fcntl` for a listener |
| `RT_OS_SOCKET_CALLS` | 4 | 4 | `socket` and three `fcntl` for a client socket (`tcp_connect` adds one for `connect`, and one for `getsockopt` on the retry) |

**Not counted** (strace shows them): the loader and the C library at start (`execve`, `openat`, `read`, `pread64`, `close`, `newfstatat`, `mmap`, `mprotect`, `brk`, `arch_prctl`, ...); the C library's memory calls (`brk`, `mmap`, `munmap`); process setup (`rt_sigaction` for SIGTERM and SIGPIPE, the large stack's `mmap` and `munmap`); `clock_gettime` (the vDSO makes no system call); the output of `print`, trace lines and the stats line (`write` on descriptors 1 and 2 through the C library); the record's own `openat`, `write`, `close` and `getrusage`; `exit_group`; the setup calls of a listener or a connection that failed; and the report writers of the profile builds.

**How lane 209 check C1 compares** (the method is fixed here before the first comparison run): the program's built binary runs under `strace -f -c` with `CAIMAN_TRACE=off`, `CAIMAN_STATS=1` and `CAIMAN_STATS_JSON` set; for each kind, the strace `calls` of its names are summed, the same sum for `prototype/tests/stats_json/empty.cm` (built by the same compiler, run with the same environment) is subtracted, and the difference is set against the record's value of the same run. They agree when they differ by at most 5 percent of the strace difference or 2 calls, whichever is larger. A program's own stdout lines (`raw_line`, or `print` with trace on) are `write` calls the kind does not count, and the C library examines stdout once (`fstat`) before its first line; the comparison table lists them. A counter moves after its call returns, so a call that SIGTERM interrupts is in strace's count and not in the record (one call at most).

## 4. Not in this record

Per-request user and system time (PLAN_PERF_V1 item (4)), per-shard records (after shards exist), the strace agreement per request under load (item (3)), and R38's rule that no tuning step is accepted whose predicted counter did not move (the next step named in DECISIONS 117.209).

## 5. Reading a counter from a program (lane 373, B-1053)

`runtime_stat(i: Int): Int with Clock` returns the current value of counter number `i` of the record: the value the record would carry for that key if it were written at this moment. `i` is the position in the table below, which is the order of `rt_stats_names` in `runtime/rt_stats.h` and of the line and the record (section 2); `runtime_stat` returns `-1` when `i` is below 0 or above 33. A value above 9223372036854775807 is clamped to it. The rule is R-STAT-1 in `docs/spec/STD_BUILTINS.md`; the decision is DECISIONS 117.373.

- **Same numbers as the record.** Both come from one piece of code (`RT_STATS_FILL` in `runtime/rt_stats.h`), so a counter read in the program just before it ends equals the same key of the record that the run writes at exit, and the exit adds nothing to a system-call kind (checked on the C engine, for one program, in `prototype/tests/runtime_stat_373.rs`).
- **Cost.** A plain load of each of the 34 values and no system call, no allocation and no counter moved: about one hundred instructions, a reading of the code and not a measurement. Programs that do not call it compile to the same instructions as before.
- **Not deterministic, by design.** The interpreter and `--run-mir` keep no counters, so every index from 0 to 33 reads `0` there and any other index `-1`. On the C engine the values differ between engines and between runs; counters are not part of the determinism contract (a program that prints one is a C-only program, as `prototype/tests/host/runtime_stat.cm`).
- **In `caiman test`.** The runner reports the counters of the test, not of the process, and `runtime_stat` reads the same values: indices 0 to 4 (`allocs`, `frees`, `live`, `bytes_new`, `peak_live_bytes`) are differences from the start of the unit. A unit that asserts on a counter passes on the C engine and shows as an engine diff on `--engine both`, because the interpreter reads 0.
- **Effect.** `Clock`, not Idempotent: a function without `Clock` that calls it is E0301 and an `idempotent fn` that calls it is E0408.
- **Not readable.** `user_ns` and `sys_ns` (a `getrusage` system call), `schema`, `shard` and `unchecked` (not counters), the per-request and per-shard records of section 4.

| Index | Key | Meaning |
|---|---|---|
| 0 | `allocs` | blocks and frames allocated |
| 1 | `frees` | blocks and frames freed |
| 2 | `live` | allocs minus frees |
| 3 | `bytes_new` | `Bytes` buffers allocated |
| 4 | `peak_live_bytes` | the highest live byte total reached |
| 5 | `bytes_copied` | bytes moved by copies and host reads and writes |
| 6 | `bytes_zeroed` | bytes every block and frame asks to be cleared |
| 7 | `bytes_copied_user` | the part of `bytes_copied` the runtime copies itself |
| 8 | `dispatches` | scheduler switches to a riverflow |
| 9 | `scan_fallbacks` | scans of every riverflow when one finishes |
| 10 | `frames_spawn` | frames pushed by a spawn |
| 11 | `frames_call` | frames pushed by a call |
| 12 | `alloc_block` | allocations by site: block |
| 13 | `alloc_bytes` | allocations by site: `Bytes` |
| 14 | `alloc_bytescap` | allocations by site: `Bytes` with a capacity |
| 15 | `alloc_grow` | allocations by site: growth |
| 16 | `alloc_frame` | allocations by site: frame |
| 17 | `sys_read` | `read` calls |
| 18 | `sys_write` | `write` calls |
| 19 | `sys_pread` | `pread` calls |
| 20 | `sys_fsync` | `fsync` calls |
| 21 | `sys_poll` | `poll` and `epoll_wait` calls |
| 22 | `sys_accept` | `accept` calls |
| 23 | `sys_open` | `open` calls |
| 24 | `sys_close` | `close` calls |
| 25 | `sys_other` | the other counted calls (section 3) |
| 26 | `chans_freed` | local channels freed with their creator |
| 27 | `task_cap` | capacity of the riverflow table |
| 28 | `chan_cap` | capacity of the channel table |
| 29 | `dead_cap` | capacity of the tombstone table |
| 30 | `steps` | steps run through `rt_step_dispatch` |
| 31 | `frames_alloc` | frames allocated |
| 32 | `frames_pooled` | frames taken from the size-class free list |
| 33 | `frames_inline` | frames inlined into the caller (always 0: not built) |
