# Runtime design: shards (multi-thread execution)

Status: current
Area: design
Covers: runtime, prototype/src/cgen.rs, broker/broker.cm, kafka-subset/src/main.rs, docs/design/VALUE_LAYOUT.md

**Status:** design proposal, 2026-10-11, for architect review. **Authority:** DECISIONS.md wins any conflict. Implements D22, R-RVR-2, R-SND-1/2, VALUE_LAYOUT L2 and L10, and the multi-shard part of checkpoint C2 (36.2). No speed promises: every cost below is a hypothesis unless it cites a file. Unchecked facts are marked (unverified).

## 0. What the repo shows

- The C runtime (at the time of writing `prototype/src/cgen.rs`, `RUNTIME`, about 1,250 lines; now `runtime/rt_*.h`, section 12) is one thread with global state: `rt_tasks`, `rt_cur`, `rt_chans` (channels are `int` ids), `rt_step`, and the `rt_blocks` list. `rt_dispatch` scans all riverflows per step; `rt_poll_fds` rebuilds a `poll(2)` array with two `malloc`s on every wake; frames are `calloc`ed per call. Trace text is formatted before `rt_logbuf` checks `rt_trace_mode`, so `CAIMAN_TRACE=off` still pays for it.
- The broker: a riverflow per connection, one `owner` riverflow holding the file, a `Channel[Req]` (capacity 64); each `Req` carries a reply `Channel[Reply]`. CRC and structure checks run inside the owner (`do_append`, `records_ok`, `batch_at`).
- The Rust reference uses a thread per connection, **but `Broker::append` holds one `Mutex<State>` while it runs `check_batch` (CRC) and `write_all`** (`kafka-subset/src/main.rs`). Validation and write are serial there too. Its parallelism is socket I/O, framing, response building and kernel work. So "matching the reference" means making those parts parallel, not the log.
- The 0.233 at 8 connections is not yet attributed (35.3 lists other suspects). Shards address one cause and do not replace the C1 fixes.
- The working tree has uncommitted `cgen.rs` edits adding early freeing of `Bytes` (a name-based "moved" analysis). S-C builds on them (status unverified).

## 1. Threads and shards

A program starts N shards. Shard 0 is the process main thread and runs riverflow 0. Shards 1..N-1 are `pthread`s with 256 KiB stacks (they run only the scheduler and C helpers; user code is state machines, R-RVR-1). Each shard owns a riverflow table, a run set, local channel state, a reactor (section 4), an inbox (3), an allocator (5) and a trace buffer (8). A riverflow never changes shard after start (R-RVR-2).

**Emitted code unchanged.** Runtime globals become fields of `rt_shard`, reached by `static __thread rt_shard* rt_sh;` with macros (`#define rt_cur (rt_sh->cur)`). Initial-exec TLS is one fs-relative load. Rejected: a shard pointer parameter on every emitted function, and one global lock.

**Count.** `CAIMAN_SHARDS=n` overrides; the manifest may set a default. Proposed default: 1 until S-D passes, then `min(sched_getaffinity CPUs, 8)`. A program that never places anything runs on shard 0; extra shards are parked in `epoll_wait`.

**Pinning.** `CAIMAN_PIN=1` sets `pthread_setaffinity_np`, shard i to the i-th allowed CPU. Default off: the benchmark host is shared (load average 17 to 31 on 12 cores, 35.1), and a pinned shard that shares a core cannot be moved by the kernel.

**Language-managed.** Users see `spawn`, `Place`, `Channel`, `Send`. There is no thread type, mutex, or thread-local in this layer. The only OS threads are shards and the bounded pool for `blocking` regions (R-RVR-3). Work stealing for stateless compute (D22) is out of scope.

## 2. Placement

```
s.spawn f(x)                        // same shard as the caller (default, as today)
s.spawn_on(Place::Shard(i), f(x))   // i modulo shard count
s.spawn_on(Place::Key(k), f(x))     // stable hash of k, modulo shard count
s.spawn_on(Place::Any, f(x))        // least loaded
```

- `Place` is an ordinary enum; `spawn_on` is a library function over one runtime primitive (remote spawn). No new checker rule.
- **Key:** a fixed 64-bit mixer, not randomized per process, so a key always maps to the same shard and runs reproduce. Hot keys are not rebalanced (D22 trade-off).
- **Any:** power of two choices. Each shard publishes its live riverflow count in a relaxed atomic on its own cache line; pick two shards with a per-shard xorshift, take the lower. No lock, no scan. Counting riverflows, not CPU, suits long-lived connections; bursts (unverified).
- **Remote spawn:** the spawner fills the first frame, pushes SPAWN (frame, scope handle, function id) to the target inbox, and returns a handle `(shard:u16, id:u32)` at once.
- **Checker.** R-SND-1 already counts every spawn and send as a crossing, so captures, arguments and the result of every riverflow must be `Send`. Nothing new; it is conservative for same-shard spawns (open question 2). `T@a` values cannot be captured (R-REG-2), `Cell` is not `Send`. A linear `Conn` moves by capture and must be `Send` as a unique value; the new shard registers the descriptor with its own reactor.
- **Rejected:** migrating a running riverflow (its fds live on its shard); compiler-inferred placement (surprising).

## 3. Cross-shard channels

A channel starts **local**: today's ring buffer, no atomics. Flag `XSHARD` is set when one of its ends crosses a shard, at the two points that set the shared bit (R-SND-2): a send and a spawn capture. The compiler generates per-type "publish" glue there (it also sets shared bits, section 5); the glue marks each `Sender`/`Receiver` it finds. For the broker's `Req`, the reply channel turns `XSHARD` when the request is sent; for flat types the glue is empty. At N=1 no end ever crosses, so the fast path is the only path.

**Queue: bounded MPSC ring per channel (Vyukov).** Slots hold `esz` bytes plus a sequence word. Producer: read `tail`, require `slot.seq == tail`, CAS `tail+1`, write payload, store `seq = tail+1` (release). Consumer (the unique `Receiver`): load `seq` (acquire), expect `head+1`, read, store `seq = head + cap` (release), advance `head` (plain; single owner). Capacity is exactly the declared one (R-CHN-1); order is claim order (R-CHN-2).

- *Per-pair SPSC:* no CAS, but capacity semantics break (the bound would depend on how many shards send), N^2 rings, N rings to poll. Rejected for data.
- *MPMC:* R-CHN-3 gives one receiver; nothing to gain.
- *Mutex and condvar:* blocks the thread, not the riverflow (contradicts D22).

**Inbox (control messages).** One intrusive MPSC node queue per shard (producers `atomic_exchange` the tail, wait-free). Messages: SPAWN, CANCEL, DONE(handle, result), WAKE_CHAN, HALT. The count is bounded by protocol (one per live handle or waiting riverflow), so no capacity is needed.

**Backpressure suspends only the sender.** On a full XSHARD channel the sender sets its shard bit in `send_wait`, issues a seq_cst fence, **rechecks room**, then suspends (`ST_WSEND`). After each pop the receiver fences and reads `send_wait`; if set it clears the bits and posts WAKE_CHAN to those shards, which retry parked senders in park order. Set-then-recheck against pop-then-check is the Dekker shape that prevents a lost wake-up. An empty channel mirrors it with `rx_wait`. Idle cost: one load per operation. The 64-bit mask limits it to 64 shards.

**Waking an idle shard.** Before sleeping a shard sets `sleeping`, fences, rechecks inbox and ready set, then blocks in `epoll_wait` (an eventfd is in the same epoll set). A poster pushes, fences, and writes the eventfd only if it sees `sleeping`; a busy target costs no syscall. Rejected: futex (cannot also wait on fds), pipe (eventfd is cheaper). Optional `CAIMAN_SPIN_US` (default 0) spins before sleeping.

**Fairness.** Per pass: at most 64 inbox messages and 16 receives per XSHARD channel, then local round-robin; the inbox is also checked every 64 dispatches. Neither side starves the other.

## 4. Reactor per shard

**epoll, edge-triggered, registered once.** A socket is registered (`EPOLLIN|EPOLLOUT|EPOLLET`) when accept, connect or a move creates it on the shard. A shard-local table holds `{readable, writable, waiter}`. A call that gets `EAGAIN` clears the flag and parks; `epoll_wait` sets flags and wakes the parked riverflow, which retries until `EAGAIN` (the existing retry-the-call design of `rt_suspend_fd` and `read_exact` already does this). Zero `epoll_ctl` per request, against today's O(waiters) rebuild. Regular files are not pollable: `file_append` and `file_sync` stay blocking calls on the shard, so the log owner gets a shard of its own (section 9), and a `blocking`-pool `fsync` is later. `CAIMAN_REACTOR=poll` keeps today's path for non-Linux (epoll is Linux-only, D26 platform note).

**io_uring later:** completion instead of readiness, `MSG_RING` instead of eventfd. It changes buffer ownership during an operation, so not now; the reactor interface stays three calls (`register`, `park`, `poll_events`).

**Accept distribution.**

| | `SO_REUSEPORT` per shard | One acceptor, hand off |
|---|---|---|
| Cross-shard traffic | none | one SPAWN per connection |
| Balance | kernel 4-tuple hash, random: with 8 connections on 4 shards an uneven split is likely | exact (`Place::Any`) |
| Accept rate | scales with shards | one core's accept rate |
| Language surface | listen option, one accept riverflow per shard | none |

**Pick for the broker: hand off** (`spawn_on(Place::Any, session(c, ...))`). Its load is few long-lived connections (8 in the benchmark) where one hash collision idles a core, and the accept rate is irrelevant. `SO_REUSEPORT` is right for short-connection services and can be added in `net` later.

## 5. Memory

**Per-shard allocator** (replaces `rt_alloc`, `calloc` and `rt_blocks`). Shard-owned 1 MiB chunks, 1 MiB-aligned, from `mmap`; a chunk header names the owner shard, so the owner of any pointer is a mask away. 64 KiB pages hold one size class (16 B to 32 KiB, geometric) with a local free list and bump pointer; larger blocks use `mmap`. Frames come from per-shard free lists. Rejected: glibc (cross-thread frees take arena locks; S-A ships on it), a vendored mimalloc or jemalloc (emitted C should need only `cc`; assumed policy, unverified). Kept only if not slower than glibc at the measured shard counts (36.3).

**Early freeing.** The bootstrap frees everything at exit (`rt_release_all`), which is G5's 934 MB; the gate is in progress. Multi-shard adds one rule: a `unique` value sent over a channel is moved, the sender does not free it, the receiver frees it at the end of its scope. The moved-names analysis already treats a sent argument as a move. So every produced `Bytes` in the broker is freed by the owner shard, not the shard that allocated it: the remote free is hot.

**Cross-shard free: per-page remote list, not a return queue.** L10 says "enqueue on a per-shard return queue". Refinement for the architect: a non-owner `free(p)` masks to the page and pushes the block on its atomic `xfree` list (one CAS); the owner folds `xfree` into its local list when that runs dry. No message, no wake-up, memory goes back to its own page. Trade-off: a page with remote frees stays pinned while its owner is idle (bounded by the owner's footprint). Reversal trigger: the L10 test shows `xfree` growing without bound.

**Atomic counts only where shared** (L2). Setting the shared bit must be **transitive**: dropping a shared root decrements its children on whichever shard drops it, so a child still held on the sender's shard with a plain count would race. The publish glue walks the value graph, stops at objects already marked, and sets bits before publication (the queue's release store makes them visible). Each object is walked once in its life; no cycles exist (R-OWN-8). Release: `fetch_sub(release)`, acquire fence at zero, then drop glue. L2's blocking test names one value; add a nested case. The bootstrap has no counted values (no count code found in the runtime; compiler lowering unverified) and the broker only moves `Bytes`, so atomic counts are off the broker's critical path.

### 5.1 The C stack budget and the OOM shadow (lane 393, B-478, DECISIONS 117.393)
A compiled program runs on one stack of a fixed budget (`rt_os_run_on_stack`), and a recursive plain function compares its frame address with the limit on entry and stops with `recursion too deep in `f`` (exit 1) before the stack is gone. The budget in MiB is, in order: the `CAIMAN_STACK_MB` environment variable if it is 1 or more, else `stack_mb` in the `caiman.toml` of the package that owns the entry file (the compiler writes it as `#define RT_STACK_MB_DEFAULT N` ahead of the runtime), else 128. The interpreter reads only the environment variable, and its depth rule counts levels, not bytes (DECISIONS 116.289), so a program with `stack_mb` can return in the interpreter and stop in C (B-543).

**The OOM shadow.** The stack is one mapped region of the budget's size (on Linux outside AddressSanitizer an anonymous `mmap` with `MAP_NORESERVE` and a guard page at the low end; a `pthread` stack of that size on the portable layer and under AddressSanitizer). Its pages become resident as the recursion touches them, so resident memory grows with the depth. In a container whose memory limit is below the touched part of the stack, the kernel ends the process with SIGKILL and no message before the budget check can report: the check compares addresses, it does not read the limit. Nothing is detected at run time (a cgroup read would be a new platform call for a case the manifest number already covers). The operator sets `stack_mb` (or the environment variable) at or below the container limit less the heap the program needs.

## 6. Cancellation, scope end, join, unwinding

- **Cancel:** a remote `cancel(h)` posts CANCEL; the target sets `cancelled`, and the existing `rt_forced` path unwinds at its next dispatch. Cancellation is a signal (R-CAN), so one hop is fine. `on_unwind` runs on the riverflow's own shard, where its fds live, with today's budget and shielding.
- **Join and scope end:** a scope lives on its creator's shard. A child's completion posts DONE(handle, result) there (result moved, `Send`). `join`, `race`, `all` and scope end park on handles (R-EFF-7). Scope end by cancellation sends CANCEL to every live child, then waits for every DONE, so nothing outlives the scope.
- **Root exit:** when riverflow 0 finishes, shard 0 sets `halting`, posts HALT, joins the threads, runs `rt_exit`; the rest are "abandoned at exit" as today.
- **Fatal errors** (OOM, count overflow, `exit`): flush that shard's trace, `_exit`; no cross-shard unwinding.

## 7. Determinism

- **`CAIMAN_SHARDS=1` equals today's behaviour byte for byte:** one thread, same round-robin by id, same step numbers and trace text, `Place` always shard 0. S-A acceptance: the differential corpus (stdout and trace) is identical between the pre-change binary and the new runtime. If dispatch becomes a ready bitmap ("next set bit after the cursor"), the order matches only if every event that makes a riverflow runnable sets its bit before the next dispatch; the same test covers it, and keeping the scan is the fallback.
- The seeded simulator and differential tests stay single-shard. At N>1 only schedule-independent results are compared (final values, sorted output), never traces.
- **Exploring logic:** simulate N shards in one thread in the interpreter, delivery points chosen by the seed. It finds program ordering bugs, not memory-order bugs in the C queues.
- **Replaying a real run.** Each shard is deterministic given the inputs it consumes. Inter-shard nondeterminism passes only through (a) the order of dequeues from each XSHARD channel (sender shard and slot sequence, 8 bytes each), (b) inbox message order, (c) results of nonblocking I/O syscalls (length, errno, data for socket reads). Replay makes each consumer wait for the recorded next item and feeds I/O from the record. Sound while no shared mutable state exists outside those points, which R-SND-7, the `Sync` rule and 34.2 imply. A design argument, not a test (unverified). Off by default.

## 8. Tracing

Per-shard binary records in a ring (kind, ids, per-shard step, Lamport stamp; about 32 bytes), no formatting, no sharing. A cross-shard message carries the sender's Lamport value; the receiver takes `max(own, msg)+1`, so a send precedes its receive in the merge. The merge sorts by (Lamport, shard) and prints `step N:` lines; N=1 output is exactly today's format; N>1 adds a shard prefix. Text is produced when a buffer fills (under a short process mutex) and at exit. `CAIMAN_TRACE=off` creates no record (this also removes today's formatting cost); the step counter still advances.

## 9. The broker as shard-per-core

**Measurement order.** C2 first measures the **unchanged algorithm**: only `accept_loop` changes (`Place::Any` for sessions, the owner on `Place::Shard(1)`). This respects 35.2 (no algorithm change in a fix round). The restructure below is a separate, labelled row at the same checkpoint.

**Restructure (S-D).**
- Shard 0: `main` and acceptor. Connection riverflows on the other shards (`Place::Any`): socket read, framing, Produce parsing, **CRC-32C and structure validation** (moved out of `do_append`), response building, socket write.
- Shard 1: the log owner alone. It receives validated `Req { data }`, patches the 8-byte base offset (the CRC starts at attributes, so it stays valid; the reference does the same) and appends. One partition has one owner; more partitions get one owner each via `Place::Key(partition)`.
- `Fetch` stays on the owner (later: fetch riverflows `pread` sealed segments, unverified).
- It goes beyond the reference, whose CRC runs under its mutex, so it is not the G2 reading unless the architect says so (question 9).

**What I expect to limit scaling (to confirm by measurement).**
1. **The single log owner:** copy into `out`, offset patch, `write`, and `fsync` under that policy. Throughput cannot exceed the inverse of that serial time at any N. The reference has the same limit through its mutex.
2. **Cross-shard hop cost:** two hops per request (to the owner, reply back), each a queue operation and possibly an eventfd write plus a thread wake-up when the target sleeps (microseconds of scheduler latency, hypothesis). With one request in flight per connection the owner may idle between requests.
3. **Copies and memory bandwidth:** a 10 KB body is copied into `Bytes`, into `out`, into the file. Patching the offset in the received buffer saves one copy.
4. **Host load:** more shards than idle cores will not help and inflates RSD; report load per N.
5. Kernel TCP work (the load generator used at most 0.25 core in 35.1).

I expect scaling to flatten where the owner's serial path saturates. That is not a promise about where.

## 10. Testing

- **ThreadSanitizer:** `gcc -fsanitize=thread` on generated C for every multi-shard test and on the queue harness. The runtime uses C11 `<stdatomic.h>` with explicit orders (no `volatile`, no inline asm) so TSAN can model them. x86 hides weak-order bugs at run time; TSAN is the main detector there. An ARM run would add coverage (no ARM host known, unverified).
- **Queue litmus (standalone C):** MPSC ring with P = 1, 2, 8 and cap = 1, 2, 64: no loss or duplicate, per-producer FIFO, payload words checked on receipt (detects a missing release), full/empty edges; a lost-wake-up test (random sleep/post interleavings, 10^6 rounds, watchdog); a remote-free storm (live bytes return to baseline).
- **Stress:** the same under `taskset` with fewer cores than threads.
- **Differential:** corpus at N=1 byte-equal; the schedule-independent subset at N=2,4,8 equal in results; compile-budget programs do not regress (36.3).
- **Language level:** compile-fail for a non-`Send` capture in `spawn_on` (E0401).

## 11. Stages, acceptance, size, risks

Sizes are estimated lines of runtime C against today's ~1,250, unverified until built. They go in the separately compiled runtime part (`rt.h` split build exists), so the G4 user-code budget does not grow.

| Stage | Content | Size | Blocking acceptance |
|---|---|---|---|
| **S-A** | `rt_shard` and TLS macros; N threads; inbox; `spawn_on`, join, cancel, DONE, halt; XSHARD ring, Dekker wake; glibc malloc | +1,300 | (1) corpus byte-identical at N=1; (2) 8 producers to 1 consumer, 10^6 items, FIFO per producer, none lost; (3) full channel parks only the sender (a colocated counter riverflow keeps running); (4) remote cancel and scope end leave nothing alive; (5) TSAN and litmus pass |
| **S-B** | epoll reactor, edge fd table, eventfd, `sleeping` flag, accept handoff, optional `SO_REUSEPORT` | +600 | (1) echo server, 1,000 connections spread within one of even at N=4; (2) broker K and D pass at N=1 and N=4 (G1); (3) idle shard ~0 CPU and no lost wake-up in the randomized test; (4) no regression of the 1-connection G2 beyond RSD (quick check, not a claim); (5) TSAN clean |
| **S-C** | allocator, frame lists, remote-free lists; publish glue, transitive shared bit, atomic counts (needs the early-free gate; counts at C3) | +900 | (1) L10 test: live bytes return to baseline after a cross-shard storm; (2) L2 test plus nested case, TSAN clean; (3) G5 per 37.1; (4) allocator not slower than glibc at N=1; (5) ASAN: no access to a freed page |
| **S-D** | `accept_loop` placement, then the restructure; checkpoint C2 | broker.cm ~+150 | (1) K and D at N=1 and N=4, D 100 of 100; (2) paired run per 31.2, unchanged algorithm reported first; (3) scaling table N=1,2,4,8 with load averages; (4) restructure as a separate labelled row; (5) G5 within 37.1 |

Total about 2,800 lines of runtime C (about 2.2 times today's). The broker needs the allocator and remote free but not atomic counts, so S-D can start after the first half of S-C.

**Main risks.**
1. The globals-to-shard refactor touches most of the runtime; a missed global is a race TSAN finds only if exercised.
2. N=1 order equivalence if dispatch stops being a scan.
3. Lost wake-ups; weak-memory bugs invisible on x86.
4. Inline `file_append` and `file_sync` stall a whole shard (dedicated owner shard now, blocking pool later).
5. Noise on the shared host can hide or fake a scaling result; thresholds do not change and the number of looks is stated (36.2).

## 12. Layout of the runtime sources (lane 009, 2026-10-12)

The C runtime is no longer a string constant in `cgen.rs`. It is `runtime/rt_*.h`, one header per area, listed in order in `runtime/rt.h`; `prototype/build.rs` concatenates them (dropping whole-line `//` comments) into `$OUT_DIR/runtime.c`, which `cgen.rs` includes as `RUNTIME`. `cargo build` stays one command and reruns the script when anything under `runtime/` changes. The emitted program is the same C: the token multiset of the emitted file equals the old one on all 188 programs (corpus, examples, broker); only the order of a few definitions changed (stats before the allocator, arena after the other Bytes functions, the reactor and `rt_poll_fds` after the ready queue). `emit-c-split` is unchanged: `split_runtime()` still turns each non-inline `static` global line into an `extern` plus a definition in `main.c`.

**Split build and channel flags (lane 388, B-511).** `RT_CHLOC_<n>_` (the channel-locality flag of creation site `n`, `chan_local`) is decided over the whole program, so `rt.h` of a split build holds no such line: each `m<k>.c` and `main.c` defines, right after its `#include "rt.h"`, only the macros its own text uses (the identifier scan of `unit_decls`), in increasing `n`. An edit that flips a flag then rebuilds only the units that use it. The one-file output defines all of them before the types, as before. The site index `n` is still program-wide: a new creation site renumbers the later ones.

**Hardening and FP flags of `--run-c` (lane 388, B-708; lane 501, B-1012).** Without `CAIMAN_CFLAGS`, the cc line of `--run-c` is the default flags (`-O2`, tools/default_cflags.txt) followed by `tools/fp_cflags.txt` (`-ffp-contract=off`, unless an `-ffp-contract=` option is already present) and then tools/hardening_cflags.txt (`-fPIE -pie -fstack-protector-strong -U_FORTIFY_SOURCE -D_FORTIFY_SOURCE=2 -Wl,-z,relro,-z,now`; `tools/macos/hardening_cflags.txt` on macOS), after a probe build of a one-line program with those flags and `-Werror` succeeds in the run's scratch folder; a cc that rejects them gets the plain flags (still including `tools/fp_cflags.txt`) and says nothing (`CAIMAN_TRACE=on` prints a note). With `CAIMAN_CFLAGS`, `tools/fp_cflags.txt` (`-ffp-contract=off`) is still appended after `CAIMAN_CFLAGS` unless `-ffp-contract=` is already present, and hardening flags are omitted (a sanitizer run is not hardened); `CAIMAN_HARDEN=0` turns the hardening flags off. `--emit-c`, `caiman test`, `caiman bench`, the bench scripts and the static broker images do not use hardening flags. Instruction cost on K1 to K4c at scale small: at most 1.021 times the plain count (lanes/done/388-HANDOFF.md).

| header | area | functions | C unit test |
|---|---|---|---|
| `rt_types` | includes, typedefs, enums | 0 | |
| `rt_pool` | block list, size-class free list | 4 | `test_pool.c` |
| `rt_stats` | CAIMAN_STATS counters, the stats line | 7 | `test_stats.c` |
| `rt_prof` | allocation profile by site (profile build only, empty in the default text) | 24 | `test_prof.c` |
| `rt_alloc` | `rt_alloc`, frames, free-all, exit | 6 | `test_pool.c` |
| `rt_text` | message buffers, Str helpers, decode | 11 | `test_stats.c` |
| `rt_task` | task and channel types, scheduler state | 0 | |
| `rt_trace` | trace lines, failure messages | 8 | `test_stats.c` |
| `rt_bytes` | Bytes: new, with_cap, grow, slices, big-endian access | 30 | `test_bytes.c` |
| `rt_arena` | byte budgets, arena buffers | 4 | `test_arena.c` |
| `rt_crc` | CRC-32C, SSE4.2 and table | 9 | `test_crc.c` |
| `rt_queue` | task table, runnable test, ready queue, wait lists | 12 | `test_queue.c` |
| `rt_reactor` | descriptor table, epoll reactor, poll(2) wait; `rt_dispatch` waits on it only when the ready queue is empty, so `rt_yield` also asks it without waiting (timeout 0) on every 64th yield while a riverflow waits on a descriptor (lane 396, B-1173) | 2 | `test_reactor.c` |
| `rt_sched` | dispatch, suspend, unwind, spawn, cancel, join, race | 22 | `test_queue.c` (part) |
| `rt_chan` | channels, logical clock | 6 | `test_queue.c` |
| `rt_sim` | pending and durable lists, simulated disk | 3 | |
| `rt_file` | arguments, conversions, files, close, exit | 17 | `test_file.c` |
| `rt_net` | tcp listen, accept, connect, read, write, sendfile | 6 | `test_sendfile.c`, `test_reactor.c` |
| `rt_main` | run one step, finish, process setup, `rt_main` | 5 | `test_stats.c` (SIGTERM) |

Every function carries `// core: id=runtime.<file>.<fn> cost=... alloc=... syscalls=... hot=... tune=...` (format: DECISIONS 103.2, docs/spec/CORE_MAP_SPEC.md; `tools/core_map.py` reads it). `tools/rt_core_annotate.py` writes the lines from the bodies (a static estimate; hand-set values for the common case are in the script) and `--check` verifies that every function has a line and that no estimate moved since a person last reviewed it (`runtime/core_estimates.json`, lane 394; `--accept-estimates` records the review). `tests=` is no longer written: `tools/core_map.py` derives it from the test reach (CORE_MAP_SPEC.md, lane 040). `runtime/tests/coverage.sh` writes `scratch/runtime_cov/map.json`, a function-by-test line-coverage map (C unit tests and the differential corpus) for people to read; nothing reads it automatically. Add a function by editing the header, then run the annotator.

The unit tests (`runtime/tests/test_*.c`, `run.sh`, called by `tools/gate.sh` as `runtime_c_tests`) compile `rt.h` alone with a stub for the four symbols a generated program provides (`rt_step_dispatch`, `rt_frame_drop`, `rt_uwtab`, `rt_uw_new`), under ASan+UBSan and plain `-O2` (the pool is off under ASan). Variants: the reactor test with `CAIMAN_EPOLL=1` and `0`; the sendfile test with `-DRT_SF_FORCE_FALLBACK`. They cover the pool, Bytes (growth, unzeroed, slices), the ready queue and wait lists, the epoll reactor with 2,200 connections and a descriptor at or above `RT_MAXFD`, descriptor reuse, `tcp_sendfile` against a slow reader and a closed peer (SIGPIPE ignored, `MSG_NOSIGNAL`), CRC-32C on both paths, arena budgets, files, stats and trace. Not unit tested: spawn, cancel, race, unwind and join (reached by the corpus).

### 12.1 The allocation profile build (lane 020)

`runtime/rt_prof.h` and the small hooks around it are inside `#ifdef RT_ALLOC_PROFILE` blocks. `prototype/build.rs` writes two texts: `runtime.c` with those blocks removed (the `#else` and `#ifndef RT_ALLOC_PROFILE` branches kept), byte-identical to the runtime before the profiler existed, and `runtime_prof.c` with the directives kept, which `caiman-proto --emit-c --alloc-profile` (or `CAIMAN_ALLOC=1` in the compiler's environment) emits after `#define RT_ALLOC_PROFILE`, `RT_NSITES` and `RT_PROF_PROGRAM`. Rule for editing: a profile block must not nest preprocessor conditionals (build.rs reads `#ifdef RT_ALLOC_PROFILE`, `#ifndef RT_ALLOC_PROFILE`, `#else`, `#endif` line by line). Off, nothing of it exists: `tools/emit_identity.py` compares the emitted C of every `.cm` of the repository against a base compiler (388 identical), and the broker binary built from it is bit-identical.

How a site reaches the runtime: `cgen.rs` takes the slot of the next site of that kind at that line from `allocs::analyze` (the same walk as `--emit-allocs`, so ids are the static ids) and emits `RT_AT(k);` before the allocating call and `RT_AT(0);` after it. The hooks read `rt_site_cur`. The tables are static arrays indexed by slot (no hash, no allocation); slot 0 is the runtime, slots above `RT_NSITES` are zones (`rt_queue`, `rt_sched`, `rt_chan`, `rt_text`, `rt_file`) entered with `RT_ZONE(z)` by the runtime functions that allocate for themselves when no site is active. A block header of a profile build carries site, dispatch and riverflow (`rt_blk`, and a 32-byte frame header), which gives the free path its site, `short_lived` and the per-riverflow high-water mark. The report is written with `write(2)` from a static buffer, so exit, SIGTERM and SIGUSR1 all use the same writer. The emitter fails the compile if the two walks disagree (a site never emitted, or an emitted call with no site).

### 12.1a The debug-heap build (lane 395)

`runtime/rt_dheap.h` is the third profile of DECISIONS 103.8, inside `#ifdef RT_DEBUG_HEAP` blocks that `prototype/build.rs` drops from the default text like the other two profile macros: `caiman-proto --emit-c --debug-heap` defines it after `RT_ALLOC_PROFILE`, and the runtime keeps a 56-byte record per block and frame in a libc-allocated open-addressing table (not a program block), a ring of the last 1,024 frees, a report of a free of an address that is not live, and a JSON-lines heap dump at exit, on SIGTERM and on SIGUSR1 (docs/spec/DEBUG_HEAP.md). The release text is proven byte-identical to a build without it (docs/measurements/DEBUG_HEAP_L395.md).

### 12.2 Riverflow and channel ids (lane 134)

Decision: DECISIONS 117.134 (R1 to R6 of lane 134). How it is built:

- **Slots and numbers.** `rt_tasks` is a slot table with a FIFO free list (`rt_tfree`, head `rt_tfh`, tail `rt_tft`); `rt_ntasks` is the slot high-water mark, no longer the count of riverflows. Every riverflow has a number (`rt_task.num`: main 0, then one per spawn, `rt_nspawned`), which is what traces, `<riverflow N>` and runtime-error text print, so they equal the interpreter's index.
- **Handles.** A handle is `int64_t`: slot in the high half, the riverflow's number in the low half. `rt_th(h)` returns the record only when the slot still holds that number; otherwise (freed slot, later occupant, slot 0, or the 0 a moved-from place holds) it returns `rt_dead_task`, which reads as done, not cancelled, nothing owned. Race lists, wait lists, the ready queue and `rt_fd_task` keep slots: none of them can name a freed record, because a riverflow is freed only after it finished and a finished riverflow is on no list.
- **When a slot is freed.** With its record (`rt_reclaim_all`): a detached riverflow at its finish, a joined one at the join, race losers at the end of the race, a cancelled racer's branches at its finish, and a handle binding at its scope end. The code generator registers a `let` of a handle as owned entry `rf:<place>` (released as `rt_detach(place); place = 0;` at block end, return, break, continue, try exit and in the frame drop of a cancel), and every move of a handle leaves 0 in its place (the drop flag), so only the last owner detaches. A function that builds an `Ok`, `Err` or `Some` whose payload may hold a handle anywhere in its body (`Fx::handle_shared`) detaches nothing but its spawn statements: `r?` copies the handle out of a Result it does not consume, and a copy's scope end must not free a record another copy still joins, even when the copy reaches an earlier-written binding through a channel in a loop. The flag is known only once the whole function is emitted, so each guarded detach is emitted as `if (!RT_HS_<function>_) { ... }` and the macro is defined to 0 or 1 at the head of the function's own text (one split-build chunk; corpus `rf134_shared_copy_*`). Such riverflows stay until their join or exit, as before the lane.
- **Waiters.** Each task has one waiter field (`jw` slot, `jwn` number) set by a join, race or cancel-wait (`rt_jw_add`, called by those callers just before `rt_suspend_on`: inside `rt_suspend_on` it made gcc stop inlining `rt_chan_recv` into the step functions, +5.2 percent instructions on K3); a finish wakes that waiter if it can run. A second live waiter (rare: it needs two holders of one handle, for example copies taken out of a Result) switches finishes to a scan ordered by number, counted in `scan_fallbacks`.
- **Channels.** `rt_chans` is a slot table with its own FIFO free list; `rt_chan.num` is the creation number printed by traces and `<channel N>`. `rt_chan_new`'s `local` flag is 0, 1 or 2 (`RT_CHLOC_<n>_`, from `chan_local` in cgen.rs): only a sealed channel (2) frees its slot for reuse when its creator finishes, and its tombstone makes a send before reuse a loud internal error; under AddressSanitizer (`RT_NO_CHAN_REUSE`, set for gcc's `__SANITIZE_ADDRESS__` and clang's `__has_feature(address_sanitizer)`) sealed slots are never reused. Local channels whose sender may outlive the creator (1) keep a tombstone and their slot; non-local channels (0) and every channel `main` makes are kept until exit (lane 215, DECISIONS 116.214, adds counts for those).
- **Wake order.** Descriptor wake-ups (the poll path) and deadline expiries queue riverflows in slot order, which equals number order until a slot is reused; the interpreter has no host I/O, so no comparison sees it.
- **Stats.** The `CAIMAN_STATS` line ends with `task_cap=`, `chan_cap=` and `dead_cap=` (the capacities of the task, channel and tombstone tables); `prototype/tests/leak_ids.rs` checks that they stay flat.

### 12.3 SIGTERM under AddressSanitizer (lanes 393, 461)

In an AddressSanitizer build (`__SANITIZE_ADDRESS__`), `rt_on_sigterm` (`runtime/rt_main.h`) does not exit inside the signal handler because `__lsan_do_leak_check` takes the allocator lock and is not async-signal-safe. Instead, the handler writes any requested stats, sets `rt_term_pending = 1`, arms `rt_lsan_guard_ms` (3 s), and returns; `RT_TERM_POINT()` (`rt_term_safe_point`, checked at the top of the scheduler loop and after an interrupted reactor wait in `runtime/rt_reactor.h`) runs the leak check and exits. As a result, under an AddressSanitizer build only, a program can keep running for up to 3 s after `SIGTERM` until reaching a safe point (or `rt_on_guard` after 3 s if no safe point is reached), so output and side effects can follow `SIGTERM` under ASan; plain builds are unchanged and exit immediately in the handler (`rt_os_exit_now(0)`).

## 13. Squeeze plan 2026-10-11 (folded from SQUEEZE_RUNTIME, archived 2026-11-07, lane 151)

Written before any B3 result (DECISIONS 82.4, 83.1); DECISIONS.md wins. Labels: measured, derived, estimate, unverified. The runtime lives in `runtime/` (lane 009); what the plan called "measured in cgen.rs" was measured in the embedded runtime text before lane 009. Verdicts: PLAN_PERF_V1 1.3.

**Where cycles go.** Produce at B2 (measured, PROFILE_B2): 17,427 instructions, 38,093 cycles, 677 cache misses, 6.96 syscalls, 35 calloc and 35 free, 2.7 minor faults; twin 3,237, 8,106, 25, 3.13. Instructions B2/twin: allocation 5,517/0; parse, hop, call 3,426/1,020; builders 1,693/0; CRC 3,447/1,916; scheduler 1,170/0; connection frames 887/130; copies and zeroing 450 (6,200 cycles)/0; other 841/170. The twin's cost is mostly kernel (user about 2 to 3 us of 20, estimate).

**Allocation.** About 157 instructions per alloc/free pair (derived); calloc zeroes 30.1 KB per Produce and 549 KB per Fetch (measured). Pool targets (estimate, unverified): 12 to 20 per alloc, 10 to 15 per free; pooled frame under 40 against about 300.

**I/O.** 2.77 reads per Produce, 0.76 EAGAIN (measured); target 1.0 to 1.05. Syscall targets: B3 4.1 to 4.5, B4/B5 3.1 to 3.3, twin 3.13. Level-triggered epoll, as built in `runtime/rt_reactor.h`, supersedes the edge-triggered text of section 4 and question 6. Fetch syscalls: B2 55.4, twin 54.3 (measured); dense index 16 bytes per batch; `sendfile` ranges stop at the high watermark. io_uring: gain 0.5 to 1.0 syscall, 1 to 3 us of 20 (estimate); build only if a null-server variant saves 8 percent and runs on W (79.3).

**Scheduler.** B2: 1,170 instructions per Produce (about 290 per dispatch, derived), 1,543 per Fetch. Targets (estimate): 15 to 25 per dispatch, 30 per channel operation, under 100 per owner round trip. Binary trace records and the Lamport merge of section 8 stay cut (42.3).

**Multi-shard (amends sections 3, 5, 9).** Not for Produce yet: 42.1 rejects shards below about 90 us per request; 60.5 records 44; on W Caiman spends 45.6 us at 22.0k req/s on one core, the twin 20.0 us at 49.1k. Build only if (i) one shard saturates below 0.70 of the null-server ceiling (72.2), (ii) CPU per request is within 1.5x of the twin, (iii) ping-pong passes P7 (42.1a). The owner's serial part is an 8-byte patch, an index append and one 11 KB `pwrite` (3 to 6 us, estimate, unverified on W). A batch cannot cross by borrow (R-OWN-3): copy 11 KB (about 1 us) or reserve a log position, the latter at B5 or later. A thread-per-core Rust twin comes before any scaling claim (63.4).

**Memory.** Per shard: live_bytes, live_blocks, budget.used; five instructions in `rt_alloc`. A 64 MiB frame needs an explicit budget or the connection closes (57.2). Peak RSS MB, twin/Caiman B0 (measured)/B4 target: H1 5.2/3.1/3.5; H2 15.2/10.9/9; H3 13.9/21.5/12; H4 86.7/45.1/12 (sendfile) or 40 (pread).

**Broker path.** Owner round trip about 100 instructions at B4 (estimate). Group commit (5 ms or 1 MiB): 8 to 20 times per-request fsync (B0: 620 and 720 req/s).

**Counters still missing (grep 2026-11-07).** reads_eagain, sends_partial, epoll_events_per_wait, handoffs, ready_len_max, chan_send, chan_recv, chan_park_*, bytes_copied_kernel, minflt, peak_rss, owner_queue_max, owner_busy_cycles, fetch_*, timer_fires, group_commits, replies_held_max, safepoint_slow, yield_reqs.

**Risks and ceiling.** B4 above 8,000 instructions puts the cost in [COMP]; the 8 us system gap is inferred from /proc ticks (unverified). Ceiling (estimate; H1, H2 overtaken): CPU 0.95 to 1.2x the twin, throughput per core 0.83 to 1.05.

**Register (P), pending unless stated.** R1 B3 10,500 to 13,000 instructions, 4.1 to 4.5 syscalls, 150 to 300 misses (0.6): scored in PROFILE_B3 s8, instructions miss (14,341), rest hit. R2 B3 H1 24 to 32 us (0.5): hit, 27.1. R3 B4 5,500 to 7,500 (0.5): miss, PROFILE_B4. R4 B5 4,200 to 5,800 (0.5). R5 Fetch B3 4 to 6 syscalls, 300 to 420 us (0.5): one hit, one miss; B4 sendfile 150 to 230 us (0.55). R6 io_uring 3 to 9 percent (0.65). R7 hop 0.3 to 1.0 us, wake 8 to 30 (0.6). R8 4 shards 2.8 to 3.6x (0.5), 2.0 to 3.0x (0.4). R9 batch-fsync 0.9 to 1.1 (0.6). R10 RSS (0.6). R11 K3 hop 60 to 120 (0.6). R12 safepoints under 5 percent (0.7): scored in R12_SAFEPOINT_COST_L256.md, K1 pass, K3 12.76 fail.

Full text: `docs/archive/SQUEEZE_RUNTIME.md`.

## Open questions for the architect

1. **Default shard count.** Recommend 1 until S-D passes, then `min(cpus, 8)`. Trade-off: no existing test changes now; parallelism arrives later. Reverse if N=1-only testing hides multi-shard bugs (then run a CI matrix earlier).
2. **Every spawn a `Send` crossing (R-SND-1 as written)?** Recommend yes; add `spawn_local` only when library code needs non-`Send` captures. Trade-off: conservative, simple checker. Reverse when a real program needs `spawn_local`.
3. **Data channels as bounded MPSC rings.** Recommend over pair SPSC and MPMC. Trade-off: a CAS per send. Reverse if producer contention (8+ shards on one channel) dominates a profile.
4. **Accept by handoff, `SO_REUSEPORT` opt-in.** Recommend. Trade-off: a hop per connection, one acceptor core. Reverse if short-connection rate saturates the acceptor.
5. **Own per-shard allocator with per-page remote-free lists, amending L10's return queue.** Recommend. Trade-off: about 450 lines and pinned pages versus glibc locks. Reverse if glibc matches it in S-C acceptance (4).
6. **epoll edge-triggered, persistent registration; io_uring later.** Recommend. Trade-off: retry-to-`EAGAIN` discipline, Linux-only. Reverse to level-triggered if lost-edge bugs appear.
7. **Spin before sleeping.** Recommend default 0 (shared host), measured `CAIMAN_SPIN_US`. Trade-off: wake latency versus a burnt core. Reverse if hop latency is the main gap in S-D.
8. **Pinning default off.** Recommend. Trade-off: the kernel may migrate shards. Reverse on a dedicated host if pinning gains repeatably.
9. **Is the CRC-in-connection restructure a G2 reading or a separate row?** Recommend a separate row (it exceeds the reference). Trade-off: the headline stays like-for-like and may stay lower. Reverse if parity is declared to mean "best design per platform".
10. **Multi-shard simulation and replay after S-D?** Recommend yes, as its own decision. Trade-off: a simulator extension and a replay mode with no benefit until a multi-shard bug resists reproduction. Reverse (build earlier) at the first such bug.
