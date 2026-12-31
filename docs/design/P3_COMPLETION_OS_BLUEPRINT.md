# Item P3 blueprint: completion-shaped OS layer (`runtime/os/os.h`)

Status: draft
Area: runtime platform
Covers: runtime/rt_os.h, runtime/rt_os_features.h, runtime/rt_reactor.h, runtime/rt_net.h, runtime/rt_file.h, runtime/rt_sched.h, runtime/rt_crc.h, runtime/os/cpu_x86.h, runtime/os/macos/index.h, runtime/os/macos/io.h, runtime/os/macos/sys.h, runtime/os/linux/index.h, runtime/os/linux/io.h, runtime/os/linux/reactor.h, runtime/os/linux/sys.h, runtime/os/portable/index.h, runtime/os/portable/io.h, runtime/os/portable/reactor.h, runtime/os/portable/sys.h, tools/check_platform.py

**Date:** 2026-12-22. **Supersedes:** none. **Base:** `cf6a43b5e`.

## 1. Context, glossary, and architectural decision

### 1.1 Authority and scope

This blueprint specifies `Item P3` (`docs/plans/PRIORITIES.md:72`, P1 rank 5; `docs/plans/VERIFICATION_PLAN.md:487`), which reshapes Caiman's runtime platform boundary from a POSIX readiness seam into a single completion-shaped C11 interface (`runtime/os/os.h`) backed by a deterministic cross-platform conformance and mutation suite (`runtime/os/conform/`).

It synthesizes and obeys the following binding decisions and plans at commit `cf6a43b5e`:

- `DECISIONS.md` `103.11` (line 1179): the C runtime reaches the operating system and CPU exclusively through `runtime/os/`; platform selection is compile-time, CPU feature selection (`CRC-32C`) is run-time with a table fallback, and `tools/check_platform.py` enforces zero platform tokens outside `runtime/os/`.
- `DECISIONS.md` `117.487` (line 2120), `118.21` (line 2357), and `117.491` (line 2124): host handles carry a 31-bit close generation so operations on closed handles fail before any system call with `IoError::Failed` (`0` system calls counted, `0` allocations) even after the kernel reuses a descriptor number, without refusing descriptors `>= RT_MAXFD` (`16384`).
- `DECISIONS.md` `118.64` rulings 2 and 3 (lines 2441–2444) and `118.65` rulings 3 and 4 (lines 2480–2483):
  - **Tier 1 (merge-blocking, native evidence only):** `aarch64-macos` (kqueue), `aarch64-linux-gnu` (Linux arm64 VM; `epoll` default, `io_uring` opt-in), and `x86_64-linux-gnu` (native runner once `Item P4` lands; marked `x86_64-linux no-evidence` until then).
  - **Tier 2 (cross-built and linked on the Mac via `zig cc`):** `x86_64-windows-gnu`, promoted to Tier 1 in `Item P6` once its `IOCP` back end passes `runtime/os/conform/` on a native Windows runner (`docs/plans/PRIORITIES.md:84`, `docs/plans/VERIFICATION_PLAN.md:237-250`).
  - **The parity rule (`docs/plans/PRIORITIES.md:155-169`):** (1) every OS-touching change lands for every merged Tier 1 back end (`macos`, `linux`, `portable`) in the same train; (2) or is explicitly refused with a stated error and a test, never a silent stub; (3) `x86_64-windows-gnu` keeps cross-linking once `Item P1` (`lanes/done/801-HANDOFF.md`) is closed; (4) `tools/check_platform.py` stays at zero violations and `tools/platform_exceptions.txt` adds no line without a `DECISIONS.md` id; (5) after `Item P3`, every new call in `os.h` ships with at least 1 conformance script and 1 mutant that fails it; (6) Tier 1 evidence is native only.
- `DECISIONS.md` `118.67` (line 2508): `Item V1` (lane 800) merged `runtime/os/macos/` using `portable`'s `poll` reactor and deferred `kqueue` to `Item P3` (`B-2126`, `B-2136`).
- `DECISIONS.md` `118.68` (line 2510): on `macos`, `rt_os_sync` is `fcntl(fd, F_BARRIERFSYNC)` by default (with `CAIMAN_SYNC=full` or any value other than unset, empty, or `"barrier"` selecting `F_FULLFSYNC`), `rt_os_dir_sync` is `F_FULLFSYNC`, fallback (`F_BARRIERFSYNC -> F_FULLFSYNC -> fsync`) occurs only on `ENOTSUP`, `EINVAL`, or `ENOTTY`, and `EIO` fails immediately without retry (`docs/design/FAILURE_MODEL.md` row 11a).

### 1.2 Short glossary

- **Readiness vs. completion I/O:** Under *readiness* (`epoll`, `kqueue`, `poll`), the caller asks the kernel "tell me when a read or write on this socket would not block" and retries the transfer syscall in user space after waking. Under *completion* (Linux `io_uring`, Windows `IOCP`), the caller hands a buffer to the kernel up front ("transfer up to `N` bytes into this buffer and notify me when the transfer finishes"); the kernel writes directly into that buffer while the riverflow is suspended.
- **SQE / CQE (Submission Queue Entry / Completion Queue Entry):** An SQE (represented in Caiman by an intrusive `rt_os_op` record) describes one requested I/O or timer action submitted to `runtime/os/os.h`. A CQE (`rt_os_cqe`) is the result record returned by `rt_os_ring_wait` once the operation completes, fails, or finishes cancelling.
- **`OVERLAPPED`:** A 32-byte per-operation control block required by 64-bit Windows for every asynchronous `IOCP` transfer. The Windows kernel reads and writes the `OVERLAPPED` memory address until its completion packet is dequeued via `GetQueuedCompletionStatusEx`.
- **Cancellation drain:** The interval between requesting cancellation of an in-flight kernel transfer (`CancelIoEx` on Windows, `IORING_OP_ASYNC_CANCEL` on `io_uring`) and reaping the kernel's final CQE for that transfer. Neither the `rt_os_op` record nor the riverflow's `Bytes` buffer may be freed or reused before the drain finishes.
- **Generation handle:** A non-negative 64-bit integer packing a 31-bit close counter (`gen`) in bits `62..32` and a dense table index (`slot`) in bits `31..0` (`(gen << 32) | slot`). Closing a handle increments its slot's `gen`, so any stale copy fails in `O(1)` before reaching the OS, even after the slot or OS descriptor is reused.

### 1.3 Options considered, recommendation, and reversal trigger

| Option | Mechanism | Trade-offs |
|---|---|---|
| **A. Keep the readiness seam and bridge `IOCP` / `io_uring` into readiness** | Retain `rt_os_rx_*` / `rt_os_poll_*` (`runtime/rt_reactor.h:181-246`); emulate readiness on Windows via zero-byte `WSARecv` probes, `WSAPoll`, or undocumented `IOCTL_AFD_POLL` (`mio` style) plus intermediate bounce buffers. | Zero refactor in `rt_net.h` today, but `WSAPoll` had historic connect-failure bugs, `IOCTL_AFD_POLL` couples to an undocumented Winsock driver ABI, zero-byte probes double kernel round-trips, and bounce buffers double `rt_st_bytes_copied` (`runtime/rt_stats.h:18`) while preventing zero-copy `io_uring`/`IOCP` DMA (`docs/plans/VERIFICATION_PLAN.md:208-219`). |
| **B. Emulate completion via a worker thread pool over blocking calls** | Dispatch socket and file operations to background OS threads (`libuv` file-pool style extended to all I/O). | Simple per-call blocking code, but activates glibc/libSystem multithreaded locks (+17 instructions per syscall, +1.4% on broker Fetch, measured in lane 063; `runtime/os/linux/sys.h:58-61`), introduces thread-scheduling nondeterminism into `CAIMAN_SEED` runs (`runtime/rt_sched.h:4-13`), and pays per-thread stack memory (`524 KiB` default thread stack on macOS; `lanes/done/802-HANDOFF.md:30`). |
| **C. Completion-shaped `runtime/os/os.h` with intrusive per-riverflow `rt_os_op`, slot-generation handles, and cancellation-drain pinning (Recommended)** | Expose a single completion contract (`submit_*` + `ring_wait` + `op_cancel`). Readiness back ends (`kqueue`, `epoll`, `poll`) execute a non-blocking fast path or park `rt_os_op` in per-slot user-space queues; completion back ends (`io_uring`, `IOCP`) submit directly using `rt_os_op`'s embedded `OVERLAPPED`/SQE state and hold cancelled riverflows in `ST_WIO_CANCEL` until the final CQE drains. | Reshapes `rt_reactor.h`, `rt_net.h`, `rt_file.h`, and the three existing small adapters (`~1,600` LOC under `runtime/os/`) once now, giving zero per-op heap allocation, zero extra buffer copies, full 64-bit Windows `HANDLE`/`SOCKET` opacity, `O(1)` scaling past `16,384` handles, and elimination of DMA use-after-free on cancel or timeout. |

**Recommendation:** Adopt **Option C**. Reshape the seam now while only `linux`, `macos`, and `portable` exist (`docs/plans/PRIORITIES.md:72`).

**Reversal trigger:** Pause and reopen `Item P3` in `DECISIONS.md` if:
1. Steady-state broker Produce or Fetch user-space instructions (`rt_os_counters`, `C via gcc -O2` in the `aarch64-linux-gnu` VM or on `x86_64-linux-gnu`, `CAIMAN_EPOLL=1` vs `linux-epoll` completion engine) regress by more than `+0.5%` after hot-path inlining;
2. Per-riverflow baseline allocation grows by more than `sizeof(rt_os_op)` (`192` bytes inline inside `struct rt_task`), or steady-state I/O performs any per-operation heap allocation (`allocs/op > 0`); or
3. Any of the `1,000` generated conformance scripts exhibits a normalized trace discrepancy across `macos`, `linux` (`epoll` or `io_uring`), and `portable` that cannot be resolved inside `runtime/os/`.

---

## 2. Audit of the current readiness seam

### 2.1 Inventory of OS-facing state and functions (`cf6a43b5e`)

| File and lines | Current symbols / state | Role and platform coupling |
|---|---|---|
| `runtime/rt_os_features.h:4-10`, `runtime/rt_os.h:30-36`, `prototype/build.rs:21-36` | `RT_OS_PORTABLE`, `RT_OS_MACOS`, `#include "os/<platform>/index.h"` | Compile-time splice into `runtime.c`, `runtime_portable.c`, `runtime_macos.c` (and `_prof` variants). No `os.h` prototype header checks cross-platform signature drift unless all variants are compiled. |
| `runtime/rt_reactor.h:11-23` | `RT_MAXFD` (`16384`), `rt_ep_fd`, `rt_nwfd`, `rt_ndl`, `rt_npollonly`, `rt_fd_task[RT_MAXFD]`, `rt_ep_mode[RT_MAXFD]` | Indexes fixed `16384`-element arrays directly by raw POSIX `int fd`. Holds at most one waiting riverflow and one direction (`1` read or `2` write) per `fd`. |
| `runtime/rt_reactor.h:33-111` | `rt_fd_gen[RT_MAXFD]`, `rt_big_gen` (`rt_big_ent`, `rt_big_gen_of`, `rt_big_gen_slot`), `rt_h_make`, `rt_h_fd` | Encodes `((int64_t)gen << 32) | raw_fd` (`rt_reactor.h:99-100`). Rejects `lo > 0x7fffffffu` (`rt_reactor.h:108`), assuming OS descriptors are 31-bit non-negative integers. |
| `runtime/rt_reactor.h:114-159` | `rt_ep_on`, `rt_dl_wait_ms`, `rt_dl_expire` | `CAIMAN_EPOLL=1` opt-in; scans all `rt_ntasks` linearly (`O(N)`) twice per wait with active deadlines to compute `ms` timeout and mark `t->timed_out = 1`. |
| `runtime/rt_reactor.h:173-247` | `rt_poll_fds(int nowait)` | Readiness loop: either `rt_os_rx_wait[_ms]` (`128`-event stack array, `rt_os_rx_forget` on `rt_fd_task[fd] == 0`) or `malloc`/`free` of `rt_os_pollitem[n]` + `who[n]` scanning all `rt_ntasks` whenever `rt_ep_on() == 0` or `rt_npollonly > 0`. |
| `runtime/rt_file.h:42-73` | `rt_suspend_fd(int64_t fd, int write)` | Parks riverflow in `ST_WFD`, stores raw `fd` in `t->wait_arg`, calls `rt_os_rx_set` on direction change, and increments global `rt_npollonly` if `fd >= RT_MAXFD` or `rt_os_rx_set` returns non-zero (`EPERM`). |
| `runtime/rt_net.h:10-27, 117-170` | `rt_net_deadline`, `rt_net_timed_out`, `rt_tcp_connect_at`, `rt_tcp_connect`, `rt_tcp_connect_to` | Two-step readiness connect: stores raw unregistered `fd + 1` in `t->pend_plus1`, suspends for write readiness, checks `rt_os_tcp_connect_error`, then calls `rt_os_rx_set(..., 0, 1)` to flip `EPOLLOUT` back to `EPOLLIN` (`rt_net.h:133-137`). |
| `runtime/rt_net.h:31-112, 178-336` | `rt_tcp_listen[_at]`, `rt_tcp_accept`, `rt_tcp_peer_ip4`, `rt_tcp_listener_port`, `rt_short_fd[RT_MAXFD]`, `rt_tcp_read`, `rt_tcp_write`, `rt_tcp_sendfile`, `rt_stdin_read` | Caller-driven `for (;;)` retry loops over `rt_os_tcp_accept`, `rt_os_sock_read`, `rt_os_sock_send`, and `rt_os_sendfile` (with non-reentrant `static unsigned char fb[65536]` fallback at `rt_net.h:280` and `rt_os_fd_ready(0)` poll before `stdin` read at `rt_net.h:319`). |
| `runtime/rt_file.h:78-604` | `rt_file_open`, `rt_file_create`, `rt_file_open_read`, `rt_fd_read_only`, `rt_file_append`, `rt_file_read_at`, `rt_file_sync`, `rt_file_size`, `rt_file_truncate`, `rt_dir_create`, `rt_dir_sync`, `rt_dir_lock`, `rt_file_rename`, `rt_file_replace`, `rt_file_unlink`, `rt_file_mtime`, `rt_dir_list`, `rt_fd_close`, `rt_host_close`, `rt_host_exit` | Synchronous file/directory wrappers around `rt_os_*`. Note `rt_dir_lock` (`rt_file.h:339-341`), `rt_file_rename` (`rt_file.h:367-370`), and `rt_file_replace` (`rt_file.h:383-435`) directly read and restore C `errno` outside `runtime/os/`! |
| `runtime/os/{linux,macos,portable}/sys.h` | `rt_os_err`, `rt_os_cause_of`, `RT_OS_SET_TIMEDOUT`, `RT_OS_SET_STALE`, `rt_os_run_on_stack`, `rt_os_on_term`, `rt_os_on_usr1`, `rt_os_ignore_broken_pipe`, `rt_os_exit_now`, `rt_os_arm_exit_guard`, `rt_os_cpu_ns`, `rt_os_clock_ns`, `rt_os_wall_ns`, `rt_os_sample_start/stop`, `rt_os_prof_*`, `rt_os_wall_*`, `rt_os_ctx_*`, `rt_os_here_walk` | `linux/sys.h:1-317` uses `makecontext` (or `pthread_create` under ASan), `setitimer`, and `ucontext_t` frame walking; `macos/sys.h:1-166` uses `pthread_create`, `clock_gettime_nsec_np(CLOCK_UPTIME_RAW)`, `alarm`, and LSan suppressions; `portable/sys.h:1-163` uses strict POSIX.1-2008. |
| `runtime/os/{linux,macos,portable}/io.h` | `rt_os_open`, `rt_os_close`, `rt_os_fd_nonblock`, `rt_os_fd_read_only`, `rt_os_write`, `rt_os_pread`, `rt_os_sync`, `rt_os_file_size`, `rt_os_truncate`, `rt_os_rename`, `rt_os_clear_err`, `rt_os_mkdir[_parent]`, `rt_os_dir_sync`, `rt_os_dir_lock`, `rt_os_unlink`, `rt_os_dir_open/next/close`, `rt_os_mtime_ms`, `rt_os_sock_read/send`, `rt_os_fd_ready`, `rt_os_ip4_*`, `rt_os_tcp_*`, `rt_os_sock_peer_ip4`, `rt_os_sock_port`, `rt_os_sendfile` | `linux/io.h:1-303` uses `accept4`, `MSG_NOSIGNAL`, `fdatasync`, Linux `sendfile`; `macos/io.h:1-285` uses `F_BARRIERFSYNC`/`F_FULLFSYNC` (`118.68`), `st_mtimespec`, and `ENOSYS` for `sendfile`; `portable/io.h:1-261` uses `fsync`, `write`, `ENOSYS` for `sendfile`, plus lane-812 `#ifdef __APPLE__` for `st_mtimespec` (`portable/io.h:119-124`). |
| `runtime/os/{linux,portable}/reactor.h`, `macos/index.h:5` | `rt_os_rx_open/set/forget/wait/wait_ms/fd`, `rt_os_poll_set/ready/wait/wait_ms` | `linux/reactor.h:1-37` wraps level-triggered `epoll_ctl`/`epoll_wait` + `poll`; `portable/reactor.h:1-31` returns `-1` for `rx_open` and wraps `poll`; `macos/index.h:5` includes `../portable/reactor.h` (no `kqueue` yet). |
| `runtime/os/cpu_x86.h:1-17`, `runtime/rt_crc.h:40-165`, `linux/counters.h:1-88`, `portable/counters.h:1-9` | `RT_OS_CRC32C_HW`, `rt_os_cpu_has_crc32c`, `rt_os_crc32c_u64/u8`, `rt_os_counters_open/start/stop/close` | `cpu_x86.h` provides SSE4.2 `_mm_crc32_u64/u8`; `linux/counters.h` wraps `SYS_perf_event_open` + `callgrind.h`; `macos` and `portable` use table CRC and `RT_OS_CTR_SRC_NONE`. |
| `runtime/rt_main.h:192-377`, `rt_stats.h:139-182`, `rt_prof.h:235-494`, `rt_dheap.h:129-298`, `rt_sample.h:115-1360`, `rt_bench.h:14-30`, `rt_bench_rate.h:25-60`, `rt_chan.h:21-26` | Direct calls to `rt_os_write(2, ...)`, `rt_os_open(..., RT_OS_OPEN_WRITE_TRUNC)`, `rt_os_close`, `rt_os_rename`, `rt_os_clock_ns`, `rt_os_wall_ns`, `rt_os_cpu_ns`, `rt_os_counters_*` | Signal-handler report writers (`SIGTERM`, `SIGUSR1`) and runtime clocks/benchmarks bypass `rt_file.h` and hold raw `int fd` (`rt_pw_fd`, `rt_dh_wfd`, `rt_sm_fd`). |
| `prototype/src/cgen.rs:8068-8074, 10599, 11045-11123`, `prototype/src/cgen_mir.rs:56, 2082, 2264` | `errno = 0; st = <call>; ec = errno;`, `rt_os_cause_of((int)ec)`, `RT_OS_TAILFN`, `RtOs` | `cgen.rs` emits direct C `errno` reads/writes at every host call site and emits `RT_OS_TAILFN` only when `rt_os() == RtOs::Macos`. `cgen_mir.rs` shares `cgen::emit_with` and currently refuses all host I/O builtins in stage 1. |

### 2.2 Five concrete failures of the readiness seam on `io_uring` and `IOCP`

1. **Synchronous frame and `Bytes` deallocation on riverflow cancellation (kernel DMA use-after-free):**
   - In `prototype/src/cgen.rs:8065-8071`, a suspending `tcp_read` or `tcp_write` emits:
     ```c
     R1: ;
     errno = 0; t4 = rt_tcp_read((f->conn).f_fd, &f->buf, off, n, &t2); t5 = errno;
     if (t4 == 2) { f->h.state = 1; return RT_SUSP; }
     ```
   - When `rt_tcp_read` (`runtime/rt_net.h:181-213`) sees `RT_OS_E_AGAIN` (or `rt_short_fd[fd] == 1`), it calls `rt_suspend_fd(fd, 0)` (`runtime/rt_file.h:42-73`) and returns `2` (`RT_SUSP`). Under readiness, no kernel call holds `f->buf.p + off` while suspended.
   - When another riverflow cancels the waiter (`rt_cancel` at `runtime/rt_sched.h:596-604` or race-loser cancellation at `runtime/rt_sched.h:724`), `rt_wake_cancelled` (`runtime/rt_queue.h:518-536`) immediately enqueues the waiter (`rt_enqueue(h)` at line 530).
   - On dispatch, `rt_run_task` (`runtime/rt_main.h:35-42`) sees `rt_forced(me) == 1`, skips resuming `R1:`, and calls `rt_begin_unwind()` (`runtime/rt_sched.h:350-388`), which executes at line 385:
     ```c
     for (i = 0; i < t->nframes; i++) { rt_frame_drop(t->frames[i]); rt_frame_free(t->frames[i]); }
     ```
   - `rt_frame_drop` immediately calls `free()` on `f->buf.p` (or releases its arena), and `rt_frame_free` calls `free()` on `f`. Under `io_uring` (`IORING_OP_RECV`/`SEND`) or Windows `IOCP` (`WSARecv`/`WSASend`/`ReadFile`/`WriteFile`), the kernel holds the raw address `f->buf.p + off` (and any `OVERLAPPED` stored in `f`) until the cancellation CQE is posted and reaped. Freeing `f->buf.p` synchronously in `rt_begin_unwind()` causes incoming NIC or disk DMA to overwrite freed heap blocks.

2. **User-space clock timeout expiry without draining in-flight kernel transfers (use-after-free after `TimedOut`):**
   - `rt_dl_expire` (`runtime/rt_reactor.h:148-159`) marks `t->timed_out = 1` and enqueues `t` purely by comparing `t->wait_deadline_ns <= rt_os_clock_ns()` in user space.
   - When `t` resumes `R1:`, `rt_net_timed_out()` (`runtime/rt_net.h:17-27`) returns `1` immediately without interacting with the reactor, and the Caiman caller receives `Err(TimedOut)` and mutates or drops `f->buf`. If a completion transfer was submitted to `io_uring` or `IOCP`, the kernel still owns `f->buf.p + off` and can write arriving bytes into it after `Err(TimedOut)` returned.

3. **Raw 31-bit `int fd` array indexing and global `O(N)` `poll(2)` degradation above `RT_MAXFD`:**
   - `rt_h_make` and `rt_h_fd` (`runtime/rt_reactor.h:97-111`) embed the raw OS descriptor in bits `31..0` and reject `lo > 0x7fffffffu`. Windows `SOCKET` and `HANDLE` are 64-bit pointer-sized kernel handles (`UINT_PTR` / `void*`, e.g., `INVALID_SOCKET == ~0ULL`) that neither fit 31 bits nor cluster below `16384` (`docs/design/PLATFORM.md:57-59`).
   - Even on Linux and macOS, a single open descriptor `fd >= 16384` increments global `rt_npollonly` (`runtime/rt_file.h:69`), forcing `rt_poll_fds` (`runtime/rt_reactor.h:181`) to abandon `epoll` for **all** connections in the process and allocate two `malloc` arrays over all `rt_ntasks` on every I/O wait (`runtime/rt_reactor.h:216-246`).

4. **Single-waiter / single-direction slot limitation and lost wakeup on concurrent close (`487a V2`):**
   - `rt_fd_task[fd]` holds one riverflow ID and `rt_ep_mode[fd]` holds `1` (`EPOLLIN`) or `2` (`EPOLLOUT`), never both (`runtime/rt_reactor.h:22-23`, `runtime/rt_file.h:59-67`), forbidding concurrent full-duplex `tcp_read` and `tcp_write` on the same connection.
   - Worse, `rt_fd_close` (`runtime/rt_file.h:575-584`) clears `rt_ep_mode[fd] = 0` and closes `fd` without checking or waking `rt_fd_task[fd]`, so a riverflow parked on a handle closed by another riverflow hangs forever (`DECISIONS.md:2357`, `487a V2`).

5. **Direct C `errno` leakage outside `runtime/os/`:**
   - `prototype/src/cgen.rs:8068-8074` (`errno = 0; st = ...; ec = errno;`), `runtime/rt_file.h:339-341`, `runtime/rt_file.h:367-370`, and `runtime/rt_file.h:398-435` read and assign POSIX `errno` directly. Neither Windows (`WSAGetLastError()`, `GetLastError()`, `OVERLAPPED.Internal`) nor Linux `io_uring` (`cqe->res = -err`) reports asynchronous completions through `errno`.

---

## 3. Target directory layout and compile-time selection

### 3.1 Target file tree under `runtime/os/`

Following `docs/plans/VERIFICATION_PLAN.md:223-233`, `runtime/` includes only `runtime/os/compat.h` and `runtime/os/os.h`; all OS headers, types, and syscalls live exclusively inside `runtime/os/`:

```text
runtime/
  rt.h                        # area include manifest read by prototype/build.rs and direct C tests
  rt_os_features.h            # direct-C compile-time selector -> os/<platform>/features.h + os/compat.h
  rt_os.h                     # transitional forwarding header -> os/os.h + os/slot_table.h + os/<platform>/index.h
  os/
    os.h                      # THE single C11 completion-shaped OS contract (zero OS headers included)
    compat.h                  # compiler-only macros: RT_OS_TAILFN, musttail, pragma guards (gcc / clang / zig cc)
    slot_table.h              # OS-independent (gen << 32) | slot handle table & inflight refcount logic
    posix/                    # shared POSIX helpers included ONLY by linux/ and macos/ (never portable/ or windows/)
      clock.h                 # clock_gettime(CLOCK_REALTIME), getrusage(RUSAGE_SELF)
      fs.h                    # POSIX open/pread/pwrite/stat/flock/mkdir/unlink/readdir helpers & errno -> rt_os_err
      net.h                   # IPv4 sockaddr_in, listen, getsockname, getpeername, TCP_NODELAY
      sig.h                   # pthread_sigmask stack trampoline, SIGTERM/SIGUSR1, async-signal-safe diag writes
    macos/                    # Tier 1: aarch64-macos
      features.h              # _POSIX_C_SOURCE=200809L, _DARWIN_C_SOURCE=1
      index.h                 # sys.h, io.h, kqueue.h, ../cpu/arm64.h, counters.h
      sys.h                   # CLOCK_UPTIME_RAW, pthread stack switch, alarm exit guard, LSan/ASan hooks
      io.h                    # F_BARRIERFSYNC / F_FULLFSYNC (118.68), SO_NOSIGPIPE, Darwin sendfile wrapper
      kqueue.h                # kqueue + kevent64(EVFILT_READ/WRITE/USER) + per-slot op queues + deadline min-heap
      counters.h              # RT_OS_CTR_SRC_NONE
    linux/                    # Tier 1: aarch64-linux-gnu & x86_64-linux-gnu
      features.h              # _GNU_SOURCE=1
      index.h                 # sys.h, io.h, epoll.h, uring.h, ../cpu/x86.h, counters.h
      sys.h                   # makecontext (pthread under ASan), setitimer exit guard, ucontext profiler walk
      io.h                    # accept4, MSG_NOSIGNAL, fdatasync, Linux sendfile
      epoll.h                 # default engine: epoll_create1 + epoll_pwait2/epoll_wait + eventfd + op queues
      uring.h                 # opt-in engine (CAIMAN_IO=uring): raw <linux/io_uring.h> syscall ABI, epoll fallback
      counters.h              # SYS_perf_event_open group + callgrind client-request fallback
    portable/                 # Tier 1 parity oracle: strict POSIX.1-2008 (+ 2 lane-812 __APPLE__ guards)
      features.h              # _POSIX_C_SOURCE=200809L (+ _DARWIN_C_SOURCE on __APPLE__)
      index.h                 # sys.h, io.h, poll.h, ../cpu/generic.h, counters.h
      sys.h                   # POSIX clock_gettime, pthread stack switch, alarm exit guard
      io.h                    # POSIX open + FD_CLOEXEC, fsync, pread/write sendfile fallback
      poll.h                  # poll(2) over active waiting slots + self-pipe wake + deadline min-heap
      counters.h              # RT_OS_CTR_SRC_NONE
    windows/                  # Tier 2 cross-link -> Tier 1 promotion (Item P6): x86_64-windows-gnu
      features.h              # WIN32_LEAN_AND_MEAN, NOMINMAX, _WIN32_WINNT=0x0A00
      index.h                 # sys.h, io.h, iocp.h, ../cpu/x86.h, counters.h
      sys.h                   # QPC monotonic clock, GetSystemTimePreciseAsFileTime, Win32 Fiber stack, CtrlHandler
      io.h                    # UTF-8<->UTF-16, CreateFileW(FILE_FLAG_OVERLAPPED), MoveFileExW, LockFileEx, FlushFileBuffers
      iocp.h                  # CreateIoCompletionPort, AcceptEx, ConnectEx, WSARecv/WSASend, TransmitFile, CancelIoEx, GQCSEx
      counters.h              # RT_OS_CTR_SRC_NONE
    cpu/
      x86.h                   # SSE4.2 _mm_crc32_u64 / _mm_crc32_u8 + __builtin_cpu_supports("sse4.2")
      arm64.h                 # table fallback in P3 (RT_OS_CRC32C_HW undefined per PRIORITIES P3 reopen rule)
      generic.h               # table fallback
    conform/                  # Cross-backend conformance & mutation suite
      conform.h               # normalized trace recorder, batch-set sorter, resource/leak assertions
      gen_scripts.h           # splitmix64 deterministic event-script generator (1,000 seeds)
      scripts_hand.c          # CF-01 .. CF-24 deterministic scripts covering every os.h op & edge case
      scripts_gen.c           # 1,000-seed differential runner
      crc_conform.c           # lengths 0..64 x alignments 0..15 + split + 1,000 random + RFC 3720 vectors
      mutants/                # M-01 .. M-18 1-line C mutations and automated kill harness
      run_conform.sh          # runs conform + mutant checks across active back ends under ASan/UBSan and -O2
```

### 3.2 Compile-time and run-time selection rules

1. **Embedded runtime generation (`prototype/build.rs:21-115`):**
   - `files_for(dir, platform)` expands `rt_os_features.h` to `[os/<platform>/features.h, os/compat.h]` and `rt_os.h` to `[os/os.h, os/slot_table.h, ...includes(os/<platform>/index.h)]` (resolving relative paths such as `../posix/fs.h` and `../cpu/x86.h`).
   - `build.rs` emits four pairs of embedded texts into `$OUT_DIR`: `runtime[,_prof].c` (`linux`), `runtime_macos[,_prof].c` (`macos`), `runtime_portable[,_prof].c` (`portable`), and `runtime_windows[,_prof].c` (`windows`).
   - Every global variable in `runtime/os/**` obeys the single-line `static <Type> <name> [= <init>];` rule required by `split_runtime` (`prototype/src/cgen.rs:2104-2128`), and all `#if/#ifdef/#ifndef/#endif` directives remain balanced per file as asserted by `build.rs:90`.

2. **Target selection in the compiler (`prototype/src/cgen.rs:11060-11123`):**
   - `RtOs` gains `Windows` alongside `Linux`, `Macos`, and `Portable`.
   - Resolution precedence: explicit `RT_OS=linux|macos|portable|windows` override first (preserving `RT_OS=portable` differential oracle runs under G6 and `RT_OS=linux` `emit_c_identity` hash checks), then explicit `--target <triple>` (`*-linux-*` -> `Linux`, `*-macos*` / `*-darwin*` -> `Macos`, `*-windows-*` -> `Windows`), then `cfg!(target_os)` of the compiler host, else `Portable`.
   - `RT_OS_TAILFN` (`__attribute__((disable_tail_calls))` on Clang, empty on GCC) moves to `runtime/os/compat.h` so `zig cc` (Clang 22 on all four targets; `lanes/done/801-HANDOFF.md:17`) gets tail-call protection on `x86_64-linux-gnu`, `aarch64-linux-gnu`, and `x86_64-windows-gnu` as well as `aarch64-macos` (`DECISIONS.md:2508`).

3. **Linux engine selection (`epoll` default vs `io_uring` opt-in):**
   - Both `epoll.h` and `uring.h` compile into the single `linux` runtime text using `<linux/io_uring.h>` kernel structs and `syscall(__NR_io_uring_*)` with zero external `liburing` link dependency.
   - At `rt_os_ring_init`: unset `CAIMAN_IO` or `CAIMAN_IO=epoll` (and legacy `CAIMAN_EPOLL=1`) selects `epoll` (`DECISIONS.md:2442`, `epoll` default). `CAIMAN_IO=uring` probes `io_uring_setup` requiring Linux `>= 5.11` features (`IORING_FEAT_NODROP | IORING_FEAT_FAST_POLL | IORING_FEAT_EXT_ARG`); on `ENOSYS`, `EPERM` (container seccomp filter), `EACCES`, or `ENOMEM`, it transparently initializes the `epoll` engine instead. `CAIMAN_IO=uring_strict` disables the fallback and fails `rt_os_ring_init` with `RT_OS_ERR_NOTSUP` so CI/VM `io_uring` test legs never pass silently via fallback.

### 3.3 `tools/check_platform.py` boundary enforcement

To guarantee zero `#ifdef __APPLE__`, `__linux__`, or `_WIN32` (and zero POSIX/Win32 leakage) outside `runtime/os/`, `tools/check_platform.py` (`lines 13-105`) is tightened in four places:

1. **Recursive directory walk:** Replace shallow `os.listdir(rt)` (`tools/check_platform.py:94`) with `os.walk(rt)`, scanning every `.h` and `.c` file under `runtime/` except `runtime/os/**` and `runtime/tests/**`.
2. **Complete codegen literal scan:** Scan string literals in **both** `prototype/src/cgen.rs` and `prototype/src/cgen_mir.rs` (`tools/check_platform.py:99`).
3. **Expanded banned token sets:**
   - `MACROS`: add `_DARWIN_C_SOURCE`, `_WIN64`, `WIN32_LEAN_AND_MEAN`, `_WIN32_WINNT`, `__MACH__`, `__MINGW32__`, `__MINGW64__`, `__ARM_FEATURE_CRC32` alongside existing `_GNU_SOURCE`, `_POSIX_C_SOURCE`, `_WIN32`, `__linux__`, `__APPLE__`, `__x86_64__`, `__aarch64__`, `__SSE4_2__`.
   - `INCLUDES`: add `<sys/event.h>`, `<sys/eventfd.h>`, `<linux/[\w/.]+>`, `<ws2tcpip.h>`, `<mswsock.h>`, `<io.h>`, `<direct.h>`, `<synchapi.h>`, `<fibersapi.h>`.
   - `CALLS`: add `kevent64`, `clock_gettime_nsec_np`, `epoll_pwait`, `epoll_pwait2`, `eventfd`, `sendfile64`, `io_uring_setup`, `io_uring_enter`, `io_uring_register`, `flock`, `opendir`, `readdir`, `closedir`, `getpeername`, `inet_pton`, `htonl`, `htons`, `ntohl`, `ntohs`, `CreateIoCompletionPort`, `GetQueuedCompletionStatus`, `GetQueuedCompletionStatusEx`, `PostQueuedCompletionStatus`, `CancelIoEx`, `CancelIo`, `WSASocketA`, `WSASocketW`, `WSARecv`, `WSASend`, `WSAIoctl`, `WSAGetLastError`, `WSACleanup`, `AcceptEx`, `ConnectEx`, `TransmitFile`, `ReadFile`, `WriteFile`, `FlushFileBuffers`, `MoveFileExW`, `ReplaceFileW`, `LockFileEx`, `UnlockFileEx`, `DeleteFileW`, `CreateDirectoryW`, `FindFirstFileW`, `FindNextFileW`, `FindClose`, `GetFileAttributesExW`, `SetFilePointerEx`, `SetEndOfFile`, `CloseHandle`, `QueryPerformanceCounter`, `QueryPerformanceFrequency`, `GetSystemTimePreciseAsFileTime`, `SetConsoleCtrlHandler`, `ConvertThreadToFiber`, `CreateFiberEx`, `SwitchToFiber`.
   - `CONSTS` and `TYPE_RE`: add `errno` (banning direct `errno` reads/writes in `runtime/*.h` and `cgen*.rs`), `DIR`, `EVFILT_\w+`, `EV_\w+`, `NOTE_\w+`, `F_FULLFSYNC`, `F_BARRIERFSYNC`, `CLOCK_UPTIME_RAW`, `IORING_\w+`, `IOSQE_\w+`, `EFD_\w+`, `HANDLE`, `SOCKET`, `OVERLAPPED`, `WSAOVERLAPPED`, `LPWSAOVERLAPPED`, `WSABUF`, `DWORD`, `ULONG_PTR`, `LARGE_INTEGER`, `INVALID_HANDLE_VALUE`, `INVALID_SOCKET`, `FILE_FLAG_OVERLAPPED`, `WSA_IO_PENDING`, `ERROR_IO_PENDING`, `struct kevent\w*`, `struct io_uring\w*`.
4. **Zero exceptions:** `tools/platform_exceptions.txt` remains at `0` lines (`Parity Rule #4`).

---

## 4. Complete C11 specification of `runtime/os/os.h`

### 4.1 Buffer ownership and cancellation lifecycle state machine

Every asynchronous operation tracked by an `rt_os_op` obeys a strict five-state lifecycle:

```mermaid
stateDiagram-v2
    [*] --> IDLE
    IDLE --> SUBMITTED : rt_os_submit_* / rt_os_timer_submit returns RT_OS_OK
    SUBMITTED --> COMPLETED : kernel/driver finishes transfer or timer expires (slot.inflight--)
    SUBMITTED --> CANCELLING : rt_os_op_cancel / deadline expiry / concurrent rt_os_close
    CANCELLING --> COMPLETED : kernel posts final cancel or transfer CQE (slot.inflight--)
    COMPLETED --> REAPED : rt_os_ring_wait copies rt_os_cqe to caller
    REAPED --> IDLE : waking riverflow consumes result and resets op
```

**Formal memory-safety invariants:**

1. **Buffer pinning invariant (`SUBMITTED` and `CANCELLING`):** From the instant `rt_os_submit_*` returns `RT_OS_OK` until `rt_os_ring_wait` transitions `op->state` to `RT_OS_OP_ST_REAPED`, the OS layer holds exclusive write access (`RECV`, `PREAD`, `STDIN_READ`, `ACCEPT` scratch) or read access (`SEND`, `PWRITE`) to `[buf, buf + len)` and exclusive ownership of `op->backend_scratch` (including the embedded Windows `OVERLAPPED`).
2. **Deferred unwind on cancel or timeout (`ST_WIO_CANCEL`):** Each `rt_task` embeds one `192`-byte, `16`-byte-aligned `rt_os_op io_op;` inline (`0` heap allocations per op, fixed virtual address). When `rt_cancel` (`runtime/rt_sched.h:596`) or a deadline cancels a riverflow in `ST_WIO`, the scheduler calls `rt_os_op_cancel(&rt_io_ring, &t->io_op)`.
   - If `t->io_op.state` transitions immediately to `COMPLETED` (always true on `macos-kqueue`, `linux-epoll`, and `portable-poll`, where the unstarted op sits in a user-space queue with no kernel DMA), `t` reaps the CQE immediately and enters `rt_begin_unwind()` in the same turn.
   - If `t->io_op.state` is `CANCELLING` (`linux-uring` awaiting two CQEs, or `windows-iocp` awaiting `GetQueuedCompletionStatusEx` after `CancelIoEx`), `t` transitions to `ST_WIO_CANCEL` and **does not** execute `rt_begin_unwind()`, `rt_frame_drop()`, `rt_frame_free()`, or `rt_reclaim_all()` until `rt_os_ring_wait` reaps the final CQE for `&t->io_op`. A riverflow's `Bytes` buffer or frame is **never** freed while kernel DMA is in flight.
3. **Concurrent close drain (`slot.inflight`):** `rt_os_slot` maintains `uint16_t inflight`. `rt_os_close(ring, h)` validates and bumps `slot->gen` immediately (so any subsequent use of `h` fails with `RT_OS_ERR_STALE` and `0` syscalls), cancels all `SUBMITTED` ops on `slot`, and if `slot->inflight > 0`, marks `RT_OS_HFLAG_CLOSING` and defers recycling the slot (and closing the underlying `HANDLE`/`SOCKET` on `IOCP`/`io_uring` until cancellation is submitted) until the last op decrements `inflight` to `0`.
4. **Shutdown drain (`rt_os_ring_destroy`):** At process exit (`rt_exit`), `rt_os_ring_destroy` runs **before** `rt_free_frames()` and `rt_free_all()`, cancelling and draining any abandoned in-flight operations so AddressSanitizer and LeakSanitizer see zero live kernel references and zero leaked blocks.

### 4.2 Complete C11 header declaration (`runtime/os/os.h`)

```c
#ifndef CAIMAN_RUNTIME_OS_H
#define CAIMAN_RUNTIME_OS_H

/* Pure C11 types only: zero OS headers (#include <sys/...>, <windows.h>, <errno.h>) may appear here. */
#include <stddef.h>
#include <stdint.h>
#include <stdbool.h>

/* ---- 1. Core handles, deadlines, and canonical error codes ---- */

/* 64-bit generation-tagged handle: ((int64_t)(gen & 0x7fffffffu) << 32) | (int64_t)slot.
   Bit 63 is always 0 for valid handles, matching Caiman Int resource representation. */
typedef int64_t rt_os_handle;
#define RT_OS_INVALID_HANDLE ((rt_os_handle)-1)

static inline uint32_t rt_os_handle_slot(rt_os_handle h) { return (uint32_t)(uint64_t)h; }
static inline uint32_t rt_os_handle_gen(rt_os_handle h)  { return (uint32_t)((uint64_t)h >> 32); }
static inline rt_os_handle rt_os_handle_pack(uint32_t gen, uint32_t slot) {
    return (rt_os_handle)(((uint64_t)(gen & 0x7fffffffu) << 32) | (uint64_t)slot);
}

/* Absolute monotonic deadline in nanoseconds from rt_os_monotonic_ns(); 0 means no deadline. */
typedef uint64_t rt_os_deadline_ns;
#define RT_OS_DEADLINE_NONE ((rt_os_deadline_ns)0)

/* Canonical platform-independent error enum (replaces direct errno / WSAGetLastError / GetLastError). */
typedef enum rt_os_err {
    RT_OS_OK               = 0,
    /* Transient / internal control codes */
    RT_OS_ERR_AGAIN        = 1,   /* EAGAIN / EWOULDBLOCK / WSAEWOULDBLOCK / ERROR_IO_PENDING */
    RT_OS_ERR_INTR         = 2,   /* EINTR / WSAEINTR */
    RT_OS_ERR_INPROGRESS   = 3,   /* EINPROGRESS / WSAEINPROGRESS */
    RT_OS_ERR_CANCELED     = 4,   /* ECANCELED / ERROR_OPERATION_ABORTED / WSA_OPERATION_ABORTED */
    RT_OS_ERR_NOTSUP       = 5,   /* ENOSYS / EOPNOTSUPP / ENOTSUP */
    /* Caiman IoError cause-mapped codes */
    RT_OS_ERR_NOT_FOUND    = 10,  /* ENOENT / ENOTDIR / ERROR_FILE_NOT_FOUND / ERROR_PATH_NOT_FOUND -> cause 1 */
    RT_OS_ERR_DENIED       = 11,  /* EACCES / EPERM / EROFS / EBADF / ERROR_ACCESS_DENIED -> cause 2 */
    RT_OS_ERR_CLOSED       = 12,  /* EPIPE / ECONNRESET / ENOTCONN / ERROR_BROKEN_PIPE / ERROR_NETNAME_DELETED -> cause 3 */
    RT_OS_ERR_TIMED_OUT    = 13,  /* ETIMEDOUT / WSAETIMEDOUT / WAIT_TIMEOUT -> cause 4 */
    /* Distinct Failed sub-codes (all map to IoError cause 0 = Failed; kept distinct for conform & diagnostics) */
    RT_OS_ERR_STALE        = 20,  /* closed or generation-mismatched rt_os_handle (DECISIONS 117.487) */
    RT_OS_ERR_EXIST        = 21,  /* EEXIST / ERROR_FILE_EXISTS / ERROR_ALREADY_EXISTS */
    RT_OS_ERR_ISDIR        = 22,  /* EISDIR */
    RT_OS_ERR_BUSY         = 23,  /* flock EWOULDBLOCK / ERROR_LOCK_VIOLATION / ERROR_SHARING_VIOLATION */
    RT_OS_ERR_ADDRINUSE    = 24,  /* EADDRINUSE / WSAEADDRINUSE */
    RT_OS_ERR_CONNREFUSED  = 25,  /* ECONNREFUSED / WSAECONNREFUSED */
    RT_OS_ERR_NAMETOOLONG  = 26,  /* ENAMETOOLONG / ERROR_FILENAME_EXCED_RANGE */
    RT_OS_ERR_INVALID      = 27,  /* embedded NUL, invalid UTF-8, port out of range, cross-parent rename, neg offset */
    RT_OS_ERR_NOMEM        = 28,  /* ENOMEM / EMFILE / ENFILE / WSAEMFILE */
    RT_OS_ERR_IO           = 29   /* EIO / any unmapped OS error */
} rt_os_err;

/* Maps canonical rt_os_err to Caiman IoError variant tag: 1 NotFound, 2 Denied, 3 Closed, 4 TimedOut, 0 Failed. */
static inline int rt_os_err_cause(rt_os_err e) {
    switch (e) {
    case RT_OS_ERR_NOT_FOUND: return 1;
    case RT_OS_ERR_DENIED:    return 2;
    case RT_OS_ERR_CLOSED:    return 3;
    case RT_OS_ERR_TIMED_OUT: return 4;
    default:                  return 0;
    }
}

/* ---- 2. Operation kinds, lifecycle states, intrusive rt_os_op, and rt_os_cqe ---- */

typedef enum rt_os_op_kind {
    RT_OS_OP_NONE       = 0,
    RT_OS_OP_ACCEPT     = 1,
    RT_OS_OP_CONNECT    = 2,
    RT_OS_OP_RECV       = 3,
    RT_OS_OP_SEND       = 4,
    RT_OS_OP_SENDFILE   = 5,
    RT_OS_OP_PREAD      = 6,
    RT_OS_OP_PWRITE     = 7,
    RT_OS_OP_FSYNC      = 8,
    RT_OS_OP_TIMER      = 9,
    RT_OS_OP_STDIN_READ = 10
} rt_os_op_kind;

typedef enum rt_os_op_state {
    RT_OS_OP_ST_IDLE       = 0,
    RT_OS_OP_ST_SUBMITTED  = 1,
    RT_OS_OP_ST_CANCELLING = 2,
    RT_OS_OP_ST_COMPLETED  = 3,
    RT_OS_OP_ST_REAPED     = 4
} rt_os_op_state;

enum {
    RT_OS_CQE_F_NONE        = 0u,
    RT_OS_CQE_F_EOF         = 1u << 0, /* clean 0-byte EOF observed on stream/pipe */
    RT_OS_CQE_F_ZC_FALLBACK = 1u << 1  /* sendfile completed via user-space pread+send fallback */
};

typedef struct rt_os_cqe {
    uint64_t  user_data;  /* caller token from rt_os_op.user_data */
    int64_t   result;     /* >= 0 on success (byte count, new rt_os_handle, or 0); -1 on failure */
    rt_os_err err_code;   /* RT_OS_OK when result >= 0; canonical error otherwise */
    uint32_t  flags;      /* RT_OS_CQE_F_* bitmask */
} rt_os_cqe;

/* Intrusive 192-byte, 16-byte-aligned operation record embedded inline in rt_task (zero heap alloc per op).
   backend_scratch[64] is placed at offset 0 with 16-byte alignment:
   - On Windows x64, bytes 0..31 embed OVERLAPPED (32B, 8B-aligned) and bytes 32..63 embed WSABUF (16B) + flags/sock;
     (rt_os_op*)lpOverlapped recovers the enclosing rt_os_op with zero pointer arithmetic.
   - On readiness back ends (kqueue, epoll, poll), bytes 0..31 hold intrusive queue links (prev, next), deadline
     min-heap index (int32_t heap_idx), and cancel reason (rt_os_err cancel_reason).
   - On Linux io_uring, bit 0 of (uintptr_t)op is guaranteed 0 (16B alignment), allowing IORING_OP_ASYNC_CANCEL to tag
     its cancel SQE user_data as ((uintptr_t)op | 1ULL) while bytes 0..31 track pending_cqes (1 or 2) and kernel_ts. */
typedef struct rt_os_op {
    _Alignas(16) unsigned char backend_scratch[64]; /* offset   0..63  (64B: OVERLAPPED[0..31] + WSABUF[32..47] + scratch) */
    uint64_t          user_data;                    /* offset  64..71  (8B) */
    rt_os_handle      handle;                       /* offset  72..79  (8B) */
    rt_os_handle      aux_handle;                   /* offset  80..87  (8B: SENDFILE file handle, or ACCEPT/CONNECT pre-slot) */
    uint8_t           kind;                         /* offset  88      (1B: rt_os_op_kind) */
    uint8_t           state;                        /* offset  89      (1B: rt_os_op_state) */
    uint16_t          op_flags;                     /* offset  90..91  (2B) */
    int32_t           sys_extra;                    /* offset  92..95  (4B: extra syscalls for rt_st_sys accounting) */
    rt_os_deadline_ns deadline_ns;                  /* offset  96..103 (8B) */
    int64_t           result;                       /* offset 104..111 (8B) */
    uint32_t          err_code;                     /* offset 112..115 (4B: fixed-width rt_os_err, immune to -fshort-enums) */
    int32_t           raw_os_err;                   /* offset 116..119 (4B: raw errno / Win32 / -cqe->res for diagnostics) */
    uint32_t          cqe_flags;                    /* offset 120..123 (4B: RT_OS_CQE_F_* bitmask) */
    uint32_t          _pad0;                        /* offset 124..127 (4B: explicit pad aligning union u to offset 128) */
    union {                                         /* offset 128..191 (64B, 16-byte aligned, zero implicit struct padding) */
        struct { uint8_t* buf; size_t len; int64_t offset; }       io;
        struct { const uint8_t* buf; size_t len; int64_t offset; } wio;
        struct { int64_t offset; size_t len; size_t transferred; } sendfile;
        struct { uint32_t addr_be; uint16_t port; uint8_t sa[26]; } connect;
        struct { unsigned char addr_buf[64]; }                     accept; /* 2 * (sizeof(sockaddr_in) + 16) = 64B for AcceptEx */
    } u;
} rt_os_op;

_Static_assert(sizeof(rt_os_op) == 192, "rt_os_op must stay fixed at 192 bytes");
_Static_assert(_Alignof(rt_os_op) >= 16, "rt_os_op must stay 16-byte aligned for OVERLAPPED and uring tag bit");

/* Concrete struct rt_os_ring is defined by each backend header so one static instance lives in bss without malloc. */
typedef struct rt_os_ring rt_os_ring;

/* ---- 3. Ring lifecycle, wait, wake, and cancellation ---- */

static inline rt_os_err   rt_os_ring_init(rt_os_ring* ring, uint32_t capacity_hint);
static inline void        rt_os_ring_destroy(rt_os_ring* ring);
static inline const char* rt_os_backend_name(const rt_os_ring* ring);

/* Waits for >= 1 CQE or timeout_ns expiry (< 0 infinite, == 0 non-blocking poll, > 0 relative ns).
   Returns count of CQEs written to cqes_out[0..r) (>= 0), or -1 with *err_out set (e.g. RT_OS_ERR_INTR). */
static inline int       rt_os_ring_wait(rt_os_ring* ring, rt_os_cqe* cqes_out, uint32_t max_cqes,
                                        int64_t timeout_ns, rt_os_err* err_out);
static inline rt_os_err rt_os_ring_wake(rt_os_ring* ring);
static inline rt_os_err rt_os_op_cancel(rt_os_ring* ring, rt_os_op* op);

/* Validates handle generation in O(1) without a syscall (1 valid, 0 stale/invalid). */
static inline int       rt_os_handle_valid(rt_os_handle h);
static inline rt_os_err rt_os_close(rt_os_ring* ring, rt_os_handle h);

/* ---- 4. TCP, socket, stdin, and pipe operations ---- */

enum { RT_OS_SHUT_RD = 0, RT_OS_SHUT_WR = 1, RT_OS_SHUT_RDWR = 2 };

static inline rt_os_err rt_os_ip4_parse(const char* dotted_quad, uint32_t* addr_be_out);
static inline uint32_t  rt_os_ip4_loopback(void);

static inline rt_os_err rt_os_tcp_listen(rt_os_ring* ring, uint32_t addr_be, uint16_t port,
                                         uint32_t backlog, rt_os_handle* listener_out);
static inline rt_os_err rt_os_submit_accept(rt_os_ring* ring, rt_os_op* op, rt_os_handle listener,
                                            rt_os_deadline_ns deadline_ns, uint64_t user_data);
static inline rt_os_err rt_os_submit_connect(rt_os_ring* ring, rt_os_op* op, uint32_t addr_be, uint16_t port,
                                             rt_os_deadline_ns deadline_ns, uint64_t user_data);
static inline rt_os_err rt_os_submit_recv(rt_os_ring* ring, rt_os_op* op, rt_os_handle stream,
                                          uint8_t* buf, size_t len, rt_os_deadline_ns deadline_ns, uint64_t user_data);
static inline rt_os_err rt_os_submit_send(rt_os_ring* ring, rt_os_op* op, rt_os_handle stream,
                                          const uint8_t* buf, size_t len, rt_os_deadline_ns deadline_ns, uint64_t user_data);
static inline rt_os_err rt_os_submit_sendfile(rt_os_ring* ring, rt_os_op* op, rt_os_handle sock, rt_os_handle file,
                                              int64_t offset, size_t len, rt_os_deadline_ns deadline_ns, uint64_t user_data);
static inline rt_os_err rt_os_tcp_shutdown(rt_os_ring* ring, rt_os_handle stream, int how);
static inline rt_os_err rt_os_tcp_peer_ip4(rt_os_handle stream, int64_t* ip4_out);
static inline rt_os_err rt_os_tcp_local_port(rt_os_handle sock, int64_t* port_out);
static inline rt_os_err rt_os_submit_stdin_read(rt_os_ring* ring, rt_os_op* op, uint8_t* buf, size_t len,
                                                rt_os_deadline_ns deadline_ns, uint64_t user_data);
static inline rt_os_err rt_os_pipe_pair(rt_os_ring* ring, rt_os_handle* read_out, rt_os_handle* write_out);

/* ---- 5. File and directory operations ---- */

enum {
    RT_OS_OPEN_APPEND      = 0,
    RT_OS_OPEN_CREATE      = 1,
    RT_OS_OPEN_READ        = 2,
    RT_OS_OPEN_WRITE_TRUNC = 3
};

#define RT_OS_OFFSET_APPEND ((int64_t)-1)

static inline rt_os_err rt_os_file_open(rt_os_ring* ring, const char* path, int mode, rt_os_handle* file_out);
static inline rt_os_err rt_os_submit_pread(rt_os_ring* ring, rt_os_op* op, rt_os_handle file,
                                           uint8_t* buf, size_t len, int64_t offset, uint64_t user_data);
static inline rt_os_err rt_os_submit_pwrite(rt_os_ring* ring, rt_os_op* op, rt_os_handle file,
                                            const uint8_t* buf, size_t len, int64_t offset, uint64_t user_data);
static inline rt_os_err rt_os_submit_fsync(rt_os_ring* ring, rt_os_op* op, rt_os_handle file, uint64_t user_data);

static inline rt_os_err rt_os_file_size(rt_os_handle file, int64_t* size_out);
static inline rt_os_err rt_os_file_truncate(rt_os_handle file, int64_t size);
static inline rt_os_err rt_os_dir_sync(const char* path);
static inline rt_os_err rt_os_file_unlink(const char* path);
static inline rt_os_err rt_os_file_rename(const char* from_path, const char* to_path);
static inline rt_os_err rt_os_file_replace(const char* path, const uint8_t* buf, size_t len);
static inline rt_os_err rt_os_dir_create(const char* path);
static inline rt_os_err rt_os_dir_lock(rt_os_ring* ring, const char* path, rt_os_handle* lock_out);
static inline rt_os_err rt_os_dir_list(const char* path, void* ctx,
                                       int (*emit_entry)(void* ctx, const char* name, size_t len));
static inline rt_os_err rt_os_file_mtime_ms(const char* path, int64_t* mtime_ms_out);

/* Async-signal-safe diagnostic output for stats, alloc_report, debug_heap, and profiler snapshots (no slot table lock). */
static inline int64_t   rt_os_stderr_write(const void* buf, size_t len);
static inline rt_os_err rt_os_diag_atomic_write(const char* final_path, const char* tmp_path,
                                                int (*write_fn)(intptr_t raw_h, void* ctx), void* ctx);
static inline int64_t   rt_os_diag_chunk(intptr_t raw_h, const void* buf, size_t len);

/* ---- 6. Timers and clocks ---- */

static inline uint64_t  rt_os_monotonic_ns(void);
static inline int64_t   rt_os_wall_ms(void);
static inline uint64_t  rt_os_wall_ns(void);
static inline void      rt_os_cpu_ns(uint64_t* user_ns_out, uint64_t* sys_ns_out);
static inline rt_os_err rt_os_timer_submit(rt_os_ring* ring, rt_os_op* op,
                                           rt_os_deadline_ns deadline_ns, uint64_t user_data);
static inline rt_os_err rt_os_timer_cancel(rt_os_ring* ring, rt_os_op* op);

/* ---- 7. CPU features, CRC-32C, hardware counters, process stack, and signals ---- */

enum {
    RT_OS_CTR_INSTR = 0, RT_OS_CTR_CYCLES = 1, RT_OS_CTR_BRANCH_MISS = 2,
    RT_OS_CTR_CACHE_MISS = 3, RT_OS_CTR_CACHE_REF = 4, RT_OS_CTR_N = 5
};
enum { RT_OS_CTRS_BASIC = 0, RT_OS_CTRS_FULL = 1, RT_OS_CTRS_NOHW = 2 };
enum { RT_OS_CTR_SRC_HW = 0, RT_OS_CTR_SRC_NONE = 1, RT_OS_CTR_SRC_CALLGRIND = 2 };

static inline int      rt_os_counters_open(int set);
static inline void     rt_os_counters_start(void);
static inline void     rt_os_counters_stop(uint64_t out[RT_OS_CTR_N]);
static inline void     rt_os_counters_close(void);

typedef void (*rt_os_sig_fn)(int);
static inline int            rt_os_run_on_stack(size_t stack_bytes, void (*fn)(void*), void* arg);
static inline void           rt_os_on_term(rt_os_sig_fn handler);
static inline void           rt_os_on_usr1(rt_os_sig_fn handler);
static inline void           rt_os_ignore_broken_pipe(void);
static inline _Noreturn void rt_os_exit_now(int code);
static inline void           rt_os_arm_exit_guard(unsigned ms, rt_os_sig_fn on_fire);
static inline int            rt_os_sample_start(uint32_t hz, rt_os_sig_fn h);
static inline void           rt_os_sample_stop(void);

#ifdef RT_PROFILER
typedef void (*rt_os_ctx_fn)(void* ctx);
static inline int      rt_os_prof_start(uint32_t hz, rt_os_ctx_fn h);
static inline void     rt_os_prof_stop(void);
static inline int      rt_os_wall_start(uint32_t hz, rt_os_ctx_fn h);
static inline void     rt_os_wall_stop(void);
static inline uint64_t rt_os_ctx_pc(void* ctx);
static inline int      rt_os_ctx_walk(void* ctx, uint64_t* out, int max);
static inline int      rt_os_here_walk(uint64_t* out, int max);
#endif

#endif /* CAIMAN_RUNTIME_OS_H */
```

---

## 5. Exhaustive backend mapping matrix and mechanics

### 5.1 Operation mapping matrix across all five back ends

| `os.h` operation | macOS `kqueue` (Tier 1) | Linux `epoll` (Tier 1 default) | Linux `io_uring` (Tier 1 opt-in) | Portable `poll` (Tier 1 oracle) | Windows `IOCP` (Tier 2 -> Tier 1) |
|---|---|---|---|---|---|
| `ring_init` / `ring_destroy` | `kqueue()` + `FD_CLOEXEC` + `EVFILT_USER` ident `0` (`EV_ADD \| EV_CLEAR`) | `epoll_create1(EPOLL_CLOEXEC)` + `eventfd(0, EFD_NONBLOCK \| EFD_CLOEXEC)` | `syscall(__NR_io_uring_setup)` (`>= 5.11` features) + `mmap` SQ/CQ + `eventfd`; fallback to `epoll` on `ENOSYS`/`EPERM` | Dynamic `struct pollfd*` array + non-blocking `pipe(2)` wake pair | `WSAStartup(2.2)` + `CreateIoCompletionPort` + `WSAIoctl` (`AcceptEx`, `ConnectEx`, `TransmitFile`) |
| `ring_wait` | `kevent64` (batched changelist + `timespec` ns timeout) + deadline min-heap sweep | `epoll_pwait2` (ns `timespec`; cached fallback to `epoll_wait` ms ceil) + deadline min-heap | `syscall(__NR_io_uring_enter)` with `IORING_ENTER_GETEVENTS \| IORING_ENTER_EXT_ARG` (`__kernel_timespec`) | `poll(pfds, nfds, ms_ceil)` + deadline min-heap sweep | `GetQueuedCompletionStatusEx(iocp, entries, max, &n, ms_ceil, FALSE)` + deadline min-heap |
| `ring_wake` | `kevent64` `EVFILT_USER` `NOTE_TRIGGER` | `write(wake_efd, &one64, 8)` | `write(wake_efd, &one64, 8)` (watched by multishot/re-armed `IORING_OP_POLL_ADD`) | `write(wake_pipe[1], "w", 1)` | `PostQueuedCompletionStatus(iocp, 0, KEY_WAKE, NULL)` |
| `op_cancel` | O(1) unlink from slot op queue + min-heap -> immediate CQE (`RT_OS_ERR_CANCELED`) | O(1) unlink from slot op queue + min-heap -> immediate CQE (`RT_OS_ERR_CANCELED`) | Submit `IORING_OP_ASYNC_CANCEL` (`user_data = op \| 1`), `pending_cqes = 2`, drain both CQEs | O(1) unlink from slot op queue + min-heap -> immediate CQE (`RT_OS_ERR_CANCELED`) | `CancelIoEx(h, (LPOVERLAPPED)op)` -> stay `CANCELLING` until `GQCSEx` reaps packet |
| `tcp_listen` | `socket` + `SO_REUSEADDR` + `SO_NOSIGPIPE` + `bind` + `listen` + `O_NONBLOCK \| FD_CLOEXEC` | `socket(SOCK_NONBLOCK \| SOCK_CLOEXEC)` + `SO_REUSEADDR` + `bind` + `listen` | Same as `linux-epoll` | `socket` + `SO_REUSEADDR` + `bind` + `listen` + `fcntl(O_NONBLOCK, FD_CLOEXEC)` | `WSASocketW(WSA_FLAG_OVERLAPPED \| WSA_FLAG_NO_HANDLE_INHERIT)` + `SO_EXCLUSIVEADDRUSE` + `bind` + `listen` + `CreateIoCompletionPort` |
| `submit_accept` | Fast `accept()` or `EVFILT_READ` queue; sets `O_NONBLOCK`, `FD_CLOEXEC`, `TCP_NODELAY`, `SO_NOSIGPIPE` | Fast `accept4(SOCK_NONBLOCK \| SOCK_CLOEXEC)` or `EPOLLIN` queue + `TCP_NODELAY` | `IORING_OP_ACCEPT` (`SOCK_NONBLOCK \| SOCK_CLOEXEC`) + `TCP_NODELAY` on CQE | Fast `accept()` or `POLLIN` queue + `fcntl` + `TCP_NODELAY` | Pre-open `WSASocketW` + `AcceptEx(..., dwReceiveDataLength=0, ...)` + `SO_UPDATE_ACCEPT_CONTEXT` + `TCP_NODELAY` |
| `submit_connect` | Non-blocking `socket` + `SO_NOSIGPIPE` + `connect()`; on `EINPROGRESS` park `EVFILT_WRITE`, check `SO_ERROR` | `socket(SOCK_NONBLOCK \| SOCK_CLOEXEC)` + `connect()`; on `EINPROGRESS` park `EPOLLOUT`, check `SO_ERROR` | `socket(SOCK_NONBLOCK \| SOCK_CLOEXEC)` + `IORING_OP_CONNECT` (`&op->u.connect.sa`) | Non-blocking `socket` + `connect()`; park `POLLOUT`, check `SO_ERROR` | `WSASocketW` + mandatory `bind(INADDR_ANY:0)` + `IOCP` bind + `ConnectEx` + `SO_UPDATE_CONNECT_CONTEXT` |
| `submit_recv` | Fast `read()` when `r_ready_edge`; on `EAGAIN` clear edge & park `EVFILT_READ`; handle `EV_EOF` residual bytes | Fast `read()` when `r_ready_edge`; on `EAGAIN` clear edge & park `EPOLLIN \| EPOLLRDHUP \| EPOLLET` | `IORING_OP_RECV` (`msg_flags = 0`); `res == 0` sets `RT_OS_CQE_F_EOF` | Fast `read()` or park `POLLIN` | `WSARecv(sock, &wsabuf, 1, NULL, &flags, lpOverlapped, NULL)` |
| `submit_send` | Fast `write()` when `w_ready_edge` (`SO_NOSIGPIPE`); on `EAGAIN` clear edge & park `EVFILT_WRITE` | Fast `send(..., MSG_NOSIGNAL)` when `w_ready_edge`; on `EAGAIN` clear edge & park `EPOLLOUT \| EPOLLET` | `IORING_OP_SEND` (`MSG_NOSIGNAL`) | Fast `write()` (`SIGPIPE` ignored) or park `POLLOUT` | `WSASend(sock, &wsabuf, 1, NULL, 0, lpOverlapped, NULL)` |
| `submit_sendfile` | Darwin `sendfile(ffd, sfd, off, &inout_len, NULL, 0)` honoring partial `inout_len > 0` on `EAGAIN`; `pread`+`write` fallback | Linux `sendfile(sfd, ffd, &off, len)`; `pread`+`send(MSG_NOSIGNAL)` fallback | `IORING_OP_SPLICE` pair via per-ring pipe (`64 KiB` window); `READ`+`SEND` fallback | Chunked `pread` + `write` fallback (`RT_OS_CQE_F_ZC_FALLBACK`) | `TransmitFile(sock, file_h, chunk, 0, lpOverlapped, NULL, 0)` with `OVERLAPPED` offset; `ReadFile`+`WSASend` fallback |
| `tcp_shutdown` / `close` | `shutdown(fd, how)` / `close(fd)` (auto-removed from `kqueue`, slot drained first) | `shutdown(fd, how)` / `epoll_ctl(EPOLL_CTL_DEL)` + `close(fd)` | `IORING_OP_SHUTDOWN` or `shutdown()` / cancel in-flight + `close(fd)` after drain | `shutdown(fd, how)` / remove `pollfd` + `close(fd)` | `shutdown(sock, SD_*)` / `CancelIoEx` drain + `closesocket` or `CloseHandle` |
| `file_open` | `open(..., O_CLOEXEC, 0644)` | `open(..., O_CLOEXEC, 0644)` | `open(..., O_CLOEXEC, 0644)` | `open(...)` + `fcntl(FD_CLOEXEC)` | UTF-16 `CreateFileW(..., FILE_SHARE_READ\|WRITE\|DELETE, ..., FILE_FLAG_OVERLAPPED)` + `IOCP` associate |
| `submit_pread` / `pwrite` | Synchronous `pread` / `write` (`O_APPEND`) or `pwrite` -> immediate CQE | Synchronous `pread` / `write` (`O_APPEND`) or `pwrite` -> immediate CQE | `IORING_OP_READ` (`off`) / `IORING_OP_WRITE` (`off` or `-1` for `O_APPEND`) | Synchronous `pread` / `write` (`O_APPEND`) or `pwrite` -> immediate CQE | `ReadFile` / `WriteFile` with `OVERLAPPED.{Offset,OffsetHigh}` (`0xFFFFFFFF:0xFFFFFFFF` for `FILE_APPEND_DATA`) |
| `submit_fsync` / `dir_sync` | `F_BARRIERFSYNC` (`CAIMAN_SYNC=full` -> `F_FULLFSYNC`); `dir_sync` = `F_FULLFSYNC` (`118.68`) | `fdatasync(fd)` -> immediate CQE; `dir_sync` = `open(O_DIRECTORY)` + `fsync` + `close` | `IORING_OP_FSYNC` (`IORING_FSYNC_DATASYNC`); `dir_sync` = `open(O_DIRECTORY)` + `fsync` + `close` | `fsync(fd)` -> immediate CQE; `dir_sync` = `open(O_DIRECTORY)` + `fsync` + `close` | `FlushFileBuffers(file_h)`; `dir_sync` = `GetFileAttributesExW` check (NTFS/ReFS journaled metadata) |
| `unlink` / `rename` / `replace` | `unlink` (`ENOENT`->`OK`); `rename` + `dir_sync`; `.tmp` + `sync` + `rename` + `dir_sync` | Same as `macos` (with `fdatasync` + `fsync(dfd)`) | Same as `linux-epoll` | Same as `linux-epoll` (with `fsync`) | `DeleteFileW` (`ERROR_FILE_NOT_FOUND`->`OK`); `MoveFileExW(MOVEFILE_REPLACE_EXISTING \| MOVEFILE_WRITE_THROUGH)` |
| `dir_create` / `dir_lock` / `dir_list` / `mtime` | `mkdir` per level (`EEXIST` on file parent -> `NOT_FOUND`); `flock(LOCK_EX\|LOCK_NB)`; `opendir`/`readdir`; `st_mtimespec` | Same as `macos`, `st_mtim` | Same as `linux-epoll` | Same as `linux-epoll` (`#ifdef __APPLE__` `st_mtimespec`) | `CreateDirectoryW` per level; `CreateFileW(FILE_FLAG_BACKUP_SEMANTICS)` + `LockFileEx(LOCKFILE_EXCLUSIVE_LOCK\|LOCKFILE_FAIL_IMMEDIATELY)`; `FindFirstFileW`/`FindNextFileW`; `GetFileAttributesExW` |
| `monotonic_ns` / `wall_ms` / `timer_*` | `clock_gettime_nsec_np(CLOCK_UPTIME_RAW)` / `CLOCK_REALTIME` / `EVFILT_TIMER` (`NOTE_NSECONDS \| EV_ONESHOT`) + deadline min-heap in `kevent64` | `clock_gettime(CLOCK_MONOTONIC)` / `CLOCK_REALTIME` / deadline min-heap in `epoll_pwait2` | `CLOCK_MONOTONIC` / `CLOCK_REALTIME` / `IORING_OP_TIMEOUT` + `IORING_OP_TIMEOUT_REMOVE` | `CLOCK_MONOTONIC` / `CLOCK_REALTIME` / deadline min-heap in `poll` | `QueryPerformanceCounter` (`__uint128_t` muldiv) / `GetSystemTimePreciseAsFileTime` / deadline min-heap in `GQCSEx` |
| `crc32c` / `counters` / `run_on_stack` | Table CRC (`cpu/arm64.h` off in P3) / `CTR_SRC_NONE` / `pthread_create` with explicit `stack_bytes` + signal mask | SSE4.2 (`cpu/x86.h` on x86_64) or table (arm64) / `perf_event_open` + `callgrind` / `makecontext` (`pthread` under ASan) | Same as `linux-epoll` | Table CRC / `CTR_SRC_NONE` / `pthread_create` with explicit `stack_bytes` | SSE4.2 (`cpu/x86.h`) / `CTR_SRC_NONE` / `ConvertThreadToFiber` + `CreateFiberEx(stack_bytes)` + `SwitchToFiber` |

### 5.2 Critical backend mechanics and edge-case invariants

#### 5.2.1 macOS `kqueue` (`runtime/os/macos/kqueue.h` and `io.h`)
- **Race-free edge latch (`r_ready_edge` / `w_ready_edge`):** Each socket/pipe slot registers `EVFILT_READ` and `EVFILT_WRITE` lazily on first wait using `EV_ADD | EV_CLEAR` (batched into the pending changelist flushed by the next `kevent64` call, so steady-state request/response loops pay `0` registration syscalls). Both `r_ready_edge` and `w_ready_edge` start at `1` on creation, are cleared to `0` **only** when a non-blocking syscall returns `EAGAIN` (or when `RT_OS_HFLAG_SHORT_READ` was set after `r < len` and no new `EVFILT_READ` has arrived), and are set back to `1` when `kevent64` delivers an event for that filter. This prevents consuming an `EV_CLEAR` edge while a queue is temporarily empty.
- **`EV_EOF` with unread bytes:** When a peer sends payload bytes and immediately closes (`FIN`), Darwin `kevent64` delivers `EVFILT_READ` with `flags & EV_EOF` and `data > 0` (unread byte count). `kqueue.h` latches `slot->eof_latched = 1` (forcing all future `submit_recv` calls on that slot to run `read()` immediately without waiting in `kevent64`) and **never** synthesizes `result = 0` from `EV_EOF` alone; `result = 0` (`RT_OS_CQE_F_EOF`) is emitted only when `read()` itself returns `0` (or `RT_OS_ERR_CLOSED` if `read()` returns `-1` with `ECONNRESET`).
- **Darwin `sendfile` argument order and partial `EAGAIN` count:** Darwin's `sendfile(int file_fd, int sock_fd, off_t offset, off_t *len, struct sf_hdtr *hdtr, int flags)` takes `file_fd` first and treats `*len == 0` as "send to EOF". `macos/io.h` short-circuits `len == 0` before the syscall and inspects `off_t inout_len = (off_t)len` after `rc = sendfile(...)`: if `rc == -1 && (errno == EAGAIN || errno == EINTR) && inout_len > 0`, it completes the op immediately with `result = (int64_t)inout_len, err_code = RT_OS_OK` so already-sent bytes are never retransmitted.
- **Timers and cross-thread wake (`EVFILT_TIMER` and `EVFILT_USER`):** Standalone `rt_os_timer_submit` registers `EVFILT_TIMER` (`EV_ADD | EV_ONESHOT`, `fflags = NOTE_NSECONDS`, `ident = (uintptr_t)op`; cancelled via `EV_DELETE` in the pending changelist and immediate CQE drain), while per-socket `deadline_ns` values sit in the ring's `O(log N)` min-heap driving `kevent64`'s `struct timespec` timeout (`0` extra syscalls on fast socket transfers). `rt_os_ring_wake` triggers a persistent `EVFILT_USER` (`ident = 0`, `EV_ADD | EV_CLEAR`, `fflags = NOTE_TRIGGER`).
- **Durability (`DECISIONS.md` `118.68`):** Preserves `rt_os_sync_chain` verbatim (`F_BARRIERFSYNC` default for `submit_fsync`, `F_FULLFSYNC` for `CAIMAN_SYNC=full` or unknown values and always for `dir_sync`; fallback chain only on `ENOTSUP`, `EINVAL`, `ENOTTY`; immediate failure on `EIO`).

#### 5.2.2 Linux `epoll` (`runtime/os/linux/epoll.h`)
- **Single registration for full-duplex I/O:** On first wait, a socket/pipe slot registers **once** with `epoll_ctl(epfd, EPOLL_CTL_ADD, fd, &ev)` where `ev.events = EPOLLIN | EPOLLOUT | EPOLLRDHUP | EPOLLET` and `ev.data.u64 = (uint64_t)rt_os_handle_pack(slot->gen, slot_idx)`. Using the packed `(gen, slot)` as `ev.data.u64` eliminates raw-`fd` lookup arrays (`rt_fd_task[RT_MAXFD]`), supports concurrent `submit_recv` and `submit_send` queues on the same socket, and eliminates `EPOLL_CTL_MOD` syscalls when alternating between reads and writes (including after `connect` completes).
- **Per-slot `EPERM` fallback (`B-1003`):** If `epoll_ctl` fails with `EPERM` (e.g., `stdin` redirected from a regular file or `/dev/null`), only that slot sets `RT_OS_HFLAG_POLL_ONLY` (completed immediately for regular files), leaving all other sockets on `O(1)` `epoll`.
- **Timeout precision:** Uses `syscall(__NR_epoll_pwait2, ...)` with nanosecond `struct timespec` on Linux `>= 5.11`, caching a one-time fallback to `epoll_wait` (`(timeout_ns + 999999) / 1000000` ms) on `ENOSYS`.

#### 5.2.3 Linux `io_uring` (`runtime/os/linux/uring.h`)
- **Memory ordering on `aarch64-linux-gnu`:** SQ tail writes and CQ head writes use `atomic_store_explicit(..., memory_order_release)` and SQ head / CQ tail reads use `atomic_load_explicit(..., memory_order_acquire)` (`<stdatomic.h>`), preventing weak-memory reordering bugs on Apple Silicon's Linux arm64 VM that x86 TSO would mask (`docs/plans/VERIFICATION_PLAN.md:88`).
- **Two-CQE cancellation drain:** Because `rt_os_op` is `_Alignas(16)`, bit `0` of `(uintptr_t)op` is always `0`. Normal SQEs carry `sqe->user_data = (uint64_t)(uintptr_t)op` (`pending_cqes = 1`). `rt_os_op_cancel` submits `IORING_OP_ASYNC_CANCEL` with `sqe->addr = (uint64_t)(uintptr_t)op` and `sqe->user_data = (uint64_t)(uintptr_t)op | 1ULL`, incrementing `pending_cqes` to `2`. Reaping bit-0 `== 0` records the operation's true outcome (`res >= 0` partial/complete transfer vs `-ECANCELED`); reaping bit-0 `== 1` acknowledges the cancel SQE itself. Only when `--pending_cqes == 0` does `op` enter `RT_OS_OP_ST_COMPLETED` and release the riverflow from `ST_WIO_CANCEL`.

#### 5.2.4 Portable (`runtime/os/portable/poll.h`)
- Maintains a compact `struct pollfd*` array containing **only** slots with `inflight > 0` (plus `wake_pipe[0]` at index `0`), updated in `O(1)` via swap-with-last using `slot->poll_idx` rather than scanning all `rt_ntasks` and calling `malloc`/`free` on every wait (`runtime/rt_reactor.h:216-246`). `poll(2)` (POSIX.1-2008) is used rather than `select(2)` because `select` corrupts `fd_set` bitmasks past `FD_SETSIZE` (`1024`), whereas `poll` handles `> 16,384` descriptors cleanly (`CF-11`); a `select(2)` compile-time fallback is needed only on embedded POSIX subsets lacking `<poll.h>` (explicitly refusing descriptors `>= FD_SETSIZE` with `RT_OS_ERR_NOMEM` under `Parity Rule #2`). Serves as the ground-truth Unix oracle (`RT_OS=portable`) on both macOS and Linux (`docs/plans/VERIFICATION_PLAN.md:274`).

#### 5.2.5 Windows `IOCP` (`runtime/os/windows/`)
- **Stage 1 (Tier 2 cross-link, `Item P3d`):** Compiles cleanly under `zig cc -target x86_64-windows-gnu -O2 -ffp-contract=off <file> -lws2_32 -lmswsock -o <out>.exe`. Unimplemented Tier 2 calls return explicit `RT_OS_ERR_NOTSUP` / `1` / `RT_OS_CTR_SRC_NONE` refusals (`Parity Rules #2 and #3`).
- **Stage 2 (Tier 1 promotion, `Item P6`):**
  - **Listener security:** Uses `SO_EXCLUSIVEADDRUSE` instead of `SO_REUSEADDR` (on Windows, `SO_REUSEADDR` permits active port hijacking rather than POSIX `TIME_WAIT` reuse).
  - **Consistent single-path IOCP completion:** Leaves `FILE_SKIP_COMPLETION_PORT_ON_SUCCESS` **disabled**, so every call that returns `TRUE`/`0` or `ERROR_IO_PENDING`/`WSA_IO_PENDING` posts **exactly one** packet to `GetQueuedCompletionStatusEx`; only immediate synchronous errors (`rc == FALSE && err != ERROR_IO_PENDING`) complete inline without posting.
  - **`AcceptEx` & `ConnectEx` contexts:** `AcceptEx` pre-allocates the accepted `SOCKET` slot in `op->aux_handle` and passes `dwReceiveDataLength = 0` into `op->u.accept.addr_buf[64]` so accept completes on handshake without blocking on peer data; on completion it applies `SO_UPDATE_ACCEPT_CONTEXT` and `TCP_NODELAY`, and on cancellation/failure after `GetQueuedCompletionStatusEx` drain it closes `op->aux_handle`. `ConnectEx` allocates the client `SOCKET` in `op->aux_handle`, binds an ephemeral local address (`INADDR_ANY:0`) first (mandatory on Winsock), and applies `SO_UPDATE_CONNECT_CONTEXT` on completion.
  - **POSIX-compatible file replacement & sharing:** All `CreateFileW` calls pass `FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE` and `FILE_FLAG_OVERLAPPED`, allowing `MoveFileExW(wtmp, wpath, MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)` and `DeleteFileW` to succeed cleanly while readers hold open handles on Windows 10+ NTFS.

---

## 6. Conformance suite (`runtime/os/conform/`) and mutant kill table

### 6.1 Deterministic trace format and 1,000-seed differential generator

Every conformance script emits a canonical text trace where:
- Handles are assigned deterministic creation indices (`H0, H1, ...`) and ephemeral ports are printed symbolically (`PORT(H0)`), eliminating OS descriptor-number and port variance.
- Synchronous calls emit one line:
  `STEP <seq> <OP> h=<Hi> res=<norm_res> err=<RT_OS_ERR_NAME>`
- Each `rt_os_ring_wait` call emits a batch header `WAIT <seq> count=<k>` followed by its `k` CQEs **sorted lexicographically by `(user_data, op_kind)`** (`docs/plans/VERIFICATION_PLAN.md:331`), normalizing intra-batch readiness/completion ordering across `kqueue`, `epoll`, `io_uring`, `poll`, and `IOCP`:
  `  CQE ud=<u64> op=<OP_KIND> res=<norm_res> err=<RT_OS_ERR_NAME> flags=<HEX>`
- At script teardown, `conform.h` asserts `slot_open_count == 0`, `rt_st_live == 0` (`CAIMAN_STATS` live-block leak check), and clean exit under ASan + UBSan (+ LSan on Linux and Homebrew-LLVM macOS).

**1,000-seed generator (`runtime/os/conform/gen_scripts.h` + `scripts_gen.c`):**
- Uses `splitmix64(seed)` for `seed` in `0 .. 999`. Each seed constructs a bounded topology (`2..6` pipe pairs via `rt_os_pipe_pair` and `1..4` loopback socket pairs via `tcp_listen` + `submit_connect` + `submit_accept`) and executes `25..80` transitions sampled from: partial `send`/`recv` (`1..32768` B), backpressure fill-to-park + drain, direction reversal, `tcp_shutdown(SHUT_WR)` with unread data, `timer_submit`, `timer_cancel`, `op_cancel` on parked `recv`/`send`/`accept`/`timer`, `close` while idle or parked, and stale-handle calls after slot reuse.
- **Pass bar (`docs/plans/VERIFICATION_PLAN.md:487`):** `0` trace differences across all `1,000` seeds between `portable-poll`, `macos-kqueue`, `linux-epoll`, `linux-uring` (`CAIMAN_IO=uring_strict`), and (in `Item P6`) `windows-iocp` against the recorded `portable-poll` seed traces.

### 6.2 Deterministic hand-written conformance scripts (`CF-01` .. `CF-24`)

| Script ID | Operation family & scenario | Exact invariants verified |
|---|---|---|
| `CF-01` | Ring lifecycle & `ring_wake` | `ring_init`, cross-thread & self `ring_wake` wakes blocking `ring_wait` once (draining `eventfd`/`EVFILT_USER`/pipe/`PQCS`), `ring_destroy`, `0` live blocks, `0` leaked handles. |
| `CF-02` | TCP `listen`, `connect`, `accept`, `local_port`, `peer_ip4` | `listen(port=0)` binds non-zero port; `connect` + `accept` yields non-blocking handle with `TCP_NODELAY`; `peer_ip4 == 2130706433` (`127.0.0.1`); invalid dotted-quad rejected with `RT_OS_ERR_INVALID` and `0` sockets opened. |
| `CF-03` | TCP `connect` failure & deadline timeout | Connect to unused loopback port fails with `RT_OS_ERR_CONNREFUSED` (cause `Failed`); blackholed/unaccepted connect with `deadline_ns` fails with `RT_OS_ERR_TIMED_OUT` (cause `TimedOut`) and leaks `0` slots. |
| `CF-04` | Partial `recv` and partial `send` | Multi-chunk writes (`1`, `7`, `4096`, `65535` B) read across smaller buffers preserve exact byte stream and `SHORT_READ` re-park wakeup. |
| `CF-05` | **Peer FIN (`EOF`) with unread residual bytes** | Peer sends `64` B then calls `tcp_shutdown(SHUT_WR)` and `close` *before* reader submits `recv(24)` x 3 -> CQEs return `24`, `24`, `16`, then `0` with `RT_OS_CQE_F_EOF` on the 4th `recv` (never truncating unread bytes on `EV_EOF` / `EPOLLRDHUP`). |
| `CF-06` | Peer RST & broken pipe suppression | Peer aborts connection (or closes unread data) -> subsequent `recv` and `send` fail with `RT_OS_ERR_CLOSED` (cause `Closed`) and raise zero `SIGPIPE` signals. |
| `CF-07` | **Backpressure (`EAGAIN` saturation) & write recovery** | Sender loops `submit_send(64 KiB)` until send buffer saturates and op parks (`SUBMITTED`); peer drains all bytes; parked `send` completes, and a follow-up `submit_send` also completes without lost write readiness. |
| `CF-08` | Full-duplex concurrent `recv` + `send` | One slot holds both an active parked `submit_recv` and an active parked `submit_send` simultaneously; each completes independently without clobbering the other direction's registration. |
| `CF-09` | **Close while registered & OS descriptor reuse** | Register socket A and socket B; make A readable, close A without reading, open socket C (reusing A's OS fd on Unix), wait on B -> zero spurious wakeups on closed A, zero `EBADF` spin, C operates cleanly. |
| `CF-10` | Concurrent `rt_os_close` while op is `SUBMITTED` | Riverflow 1 parks `submit_recv` on `H0`; Riverflow 2 calls `rt_os_close(ring, H0)` -> `H0` immediately becomes `RT_OS_ERR_STALE`, parked `recv` drains cleanly with `RT_OS_ERR_CANCELED`/`RT_OS_ERR_CLOSED`, slot frees when `inflight == 0` (`487a V2` fix). |
| `CF-11` | **Stale generation handle & `> 16,384` slot scaling** | Close `H0`, open `H1` (reusing slot/fd); every op on `H0` (`recv`, `send`, `accept`, `pread`, `pwrite`, `fsync`, `file_size`, `truncate`, `peer_ip4`, `local_port`, `sendfile`, second `close`) returns `RT_OS_ERR_STALE` with `0` syscalls. Opens `17,000` handles (where `RLIMIT_NOFILE >= 20000`, else `T_SKIP` 77) verifying `O(1)` reactor path without `poll` fallback. |
| `CF-12` | **Cancel-in-flight before readiness (ASan buffer UAF pin)** | Allocate heap buffer `B`, submit `recv` into `B` on quiet socket, call `rt_os_op_cancel`, reap `RT_OS_ERR_CANCELED` CQE, `free(B)` immediately, then peer writes `128` B -> zero ASan fault, and a fresh `recv` into `B2` reads all `128` B intact. |
| `CF-13` | **Cancel-in-flight racing with readiness/completion** | Peer writes `64` B concurrently with `rt_os_op_cancel` across `200` iterations -> every iteration delivers **exactly one** user CQE (either `result == 64` with valid bytes in `B`, or `RT_OS_ERR_CANCELED` with all `64` B still queued for next `recv`), zero double-CQEs, zero UAF after `REAPED`. |
| `CF-14` | Timer expiry vs `timer_cancel` race | `timer_submit(now + 2ms)` completes with `RT_OS_OK` at `>= now + 2ms`; `timer_submit(now + 10s)` cancelled via `timer_cancel` completes immediately with `RT_OS_ERR_CANCELED`; expired-and-cancelled race emits exactly 1 CQE. |
| `CF-15` | `EINTR` signal interruption during `ring_wait` | Deliver `SIGUSR1` / timer signal while `ring_wait` is blocked -> either restarts cleanly or returns `RT_OS_ERR_INTR` without dropping queued CQEs or corrupting timeout arithmetic. |
| `CF-16` | **`sendfile` zero-copy, non-zero offset, saturation & fallback** | `submit_sendfile` with `offset = 137, len = 200000` under socket backpressure (forcing multiple partial `EAGAIN` resumes) transfers exact SHA/CRC-verified bytes under both native zero-copy and `-DRT_SF_FORCE_FALLBACK`. |
| `CF-17` | File open modes, `pread`, `pwrite`, `size`, `truncate` | Verifies `OPEN_APPEND`, `OPEN_CREATE`, `OPEN_READ` (0-byte and N-byte `pwrite` & `truncate` rejected with `RT_OS_ERR_DENIED`), `OPEN_WRITE_TRUNC`, positional `pread`/`pwrite`, atomic append (`RT_OS_OFFSET_APPEND`), embedded-NUL path rejection (`RT_OS_ERR_INVALID`). |
| `CF-18` | `fsync`, `dir_sync`, `file_rename`, `file_replace` | Atomic `<path>.tmp` creation, sync, replacement, and directory sync; cross-parent `file_rename` rejected with `RT_OS_ERR_INVALID`; on macOS pins `CAIMAN_SYNC` (`barrier` vs `full` vs typo -> `full`, fallback on `ENOTSUP`/`EINVAL`/`ENOTTY`, immediate fail on `EIO` per `118.68`). |
| `CF-19` | `dir_create`, `file_unlink`, `dir_list`, `file_mtime_ms` | Multi-level `dir_create` (idempotent on existing dir, `RT_OS_ERR_NOT_FOUND` when a regular file sits at a parent component, `RT_OS_ERR_EXIST` when a file sits at target); `unlink` missing file -> `RT_OS_OK`, dir -> error; `dir_list` omits `.` and `..`; `mtime_ms` matches host epoch. |
| `CF-20` | `dir_lock` exclusive non-blocking lock | First `dir_lock` succeeds; second `dir_lock` on same directory fails with `RT_OS_ERR_BUSY` (cause `Failed`); missing directory fails with `RT_OS_ERR_NOT_FOUND`; `rt_os_close` releases lock for immediate re-acquisition. |
| `CF-21` | Clocks (`monotonic_ns`, `wall_ms`, `cpu_ns`) | `100,000` consecutive `monotonic_ns` reads are non-decreasing (`b >= a > 0`); `wall_ms` matches `time(NULL) * 1000` within `+-2000` ms; `cpu_ns` increases across CPU burn loop. |
| `CF-22` | **CRC-32C exhaustive length x alignment + vectors (`crc_conform.c`)** | Every length `0 .. 64` x every start alignment `0 .. 15` (`1,040` pairs x 4 seeds x 3 patterns = `12,480` assertions), RFC 3720 §B.4 + `"123456789"` vectors, `256`/`768`/`4096`/`12288` multi-chain split boundaries, and `1,000` random buffers (`0..200,000` B), asserting hardware == table (`CAIMAN_CRC=table`) == bitwise reference. |
| `CF-23` | Hardware counters & sampling timer contract | `counters_open(BASIC / FULL / NOHW)` returns valid source (`HW`, `CALLGRIND`, or `NONE`); `100,000`-iteration loop records `>= 100,000` user instructions when `HW` and `0` when `NOHW`; `sample_start(0, ...)` returns `1`. |
| `CF-24` | `run_on_stack` & ASan `SIGTERM` exit guard | `rt_os_run_on_stack(16 * 1024 * 1024, ...)` executes deep stack frame (> `524 KiB` macOS default pthread stack; `lanes/done/802-HANDOFF.md:30`); `arm_exit_guard` fires one-shot handler within bound. |

### 6.3 Mandatory mutant kill table (`M-01` .. `M-18`)

Every row specifies a concrete 1-line C mutation applied by `runtime/os/conform/mutants/`. Rows `M-01` to `M-03` are the three mandatory `docs/plans/VERIFICATION_PLAN.md:487` mutants; rows `M-04` to `M-18` cover every `os.h` operation family (`Parity Rule #5`). The suite passes only if every active mutant fails (`exit != 0`) with its expected kill script.

| Mutant ID | Family | Target file & function | Exact 1-line C mutation | Failure symptom | Conformance script(s) that kill it |
|---|---|---|---|---|---|
| **`M-01`** *(Mandatory)* | Stream EOF | `runtime/os/macos/kqueue.h:rt_os_kq_step_read` (and `linux/epoll.h:rt_os_ep_step_read`) | Replace `if (ev_eof && r_avail == 0)` / post-`read()` EOF check with `if (ev_flags & EV_EOF) { rt_os_complete(op, 0, RT_OS_OK, RT_OS_CQE_F_EOF); return; }` (or drop `r == 0` CQE) | Early `0`-byte EOF drops unread residual payload bytes (or dropped `r == 0` hangs reader forever at EOF) | `CF-05`, `scripts_gen` |
| **`M-02`** *(Mandatory)* | Write readiness | `runtime/os/macos/kqueue.h:rt_os_kq_on_event` (and `linux/epoll.h:rt_os_ep_on_event`) | Replace `slot->w_ready_edge = 1;` on `EVFILT_WRITE` / `EPOLLOUT` with `slot->w_ready_edge = 0;` (or drop `rt_os_drain_write_queue`) | Parked `submit_send` / `submit_sendfile` never wakes after socket send-buffer saturation drains | `CF-07`, `CF-16`, `scripts_gen` |
| **`M-03`** *(Mandatory)* | Deregister on close | `runtime/os/linux/epoll.h:rt_os_ep_close_fd` (and `portable/poll.h`, `macos/kqueue.h`) | Comment out `epoll_ctl(ring->epfd, EPOLL_CTL_DEL, fd, NULL);` / `rt_os_poll_remove(ring, slot);` (or skip clearing `slot` registration before `dup`/reuse) | Stale readiness events fire on closed/reused descriptor or `poll` spins on `POLLNVAL` | `CF-09`, `CF-10`, `scripts_gen` |
| `M-04` | Handle generation | `runtime/os/slot_table.h:rt_os_slot_free` | Replace `s->gen = (s->gen + 1u) & 0x7fffffffu;` with `s->gen = s->gen;` | Closed handle passes `rt_os_handle_valid` and corrupts reused slot's file/socket | `CF-11`, `scripts_gen` |
| `M-05` | Cancel drain / DMA safety | `runtime/os/linux/uring.h:rt_os_uring_cancel` (and `windows/iocp.h:rt_os_iocp_cancel`) | Replace `op->pending_cqes = 2;` with `op->state = RT_OS_OP_ST_COMPLETED;` inside `rt_os_op_cancel` before reaping kernel CQE | Buffer freed while kernel CQE/DMA still pending; triggers ASan use-after-free or duplicate CQE | `CF-12`, `CF-13` |
| `M-06` | TCP accept | `runtime/os/posix/net.h:rt_os_posix_accept_setup` | Remove `fcntl(cfd, F_SETFL, fl \| O_NONBLOCK);` (or omit `SOCK_NONBLOCK` in `accept4`) | Accepted socket is blocking; `submit_recv` on quiet peer blocks entire single-threaded ring | `CF-02`, `CF-12` |
| `M-07` | TCP connect | `runtime/os/posix/net.h:rt_os_posix_connect_finish` | Replace `getsockopt(fd, SOL_SOCKET, SO_ERROR, &err, &len)` check with `err = 0;` | Refused async `connect` (`ECONNREFUSED`) completes with `RT_OS_OK` | `CF-03` |
| `M-08` | `sendfile` partial count | `runtime/os/macos/io.h:rt_os_macos_sendfile` (and chunked fallback in `posix/net.h`) | On `rc == -1 && errno == EAGAIN`, ignore `inout_len > 0` and return `RT_OS_ERR_AGAIN` with `transferred = 0` | Bytes sent before `EAGAIN` are retransmitted on wakeup, corrupting stream length & payload | `CF-16` |
| `M-09` | Error mapping (`Closed`) | `runtime/os/posix/fs.h:rt_os_errno_map` | Map `case EPIPE: case ECONNRESET:` to `RT_OS_ERR_IO` instead of `RT_OS_ERR_CLOSED` | Write/read on reset peer reports `IoError::Failed` (`0`) instead of `IoError::Closed` (`3`) | `CF-06` |
| `M-10` | File append & read-only | `runtime/os/posix/fs.h:rt_os_posix_open` | Omit `O_APPEND` from `RT_OS_OPEN_APPEND` (or drop `RT_OS_HFLAG_READ_ONLY` check on `len == 0` `pwrite`) | Second `pwrite(..., RT_OS_OFFSET_APPEND)` overwrites byte `0`, or 0-byte write on read-only file succeeds | `CF-17` |
| `M-11` | `fsync` (`118.68`) | `runtime/os/macos/io.h:rt_os_sync_unsupported` | Replace `return e == ENOTSUP \|\| e == EINVAL \|\| e == ENOTTY;` with `return 1;` | Disk `EIO` on `F_BARRIERFSYNC` silently falls back to `fsync` instead of failing at once | `CF-18` |
| `M-12` | `file_replace` / `rename` | `runtime/os/posix/fs.h:rt_os_file_replace` | Omit `rt_os_submit_fsync` / sync of `.tmp` (or drop same-parent check in `rt_os_file_rename`) | Cross-parent `file_rename` accepted instead of `RT_OS_ERR_INVALID` (or spy sync counter misses `.tmp` sync) | `CF-18` |
| `M-13` | Directories & `dir_lock` | `runtime/os/posix/fs.h:rt_os_dir_create` | Remove `if (e == EEXIST) return RT_OS_ERR_NOT_FOUND;` on intermediate parent components | `dir_create("file_as_parent/sub")` returns `RT_OS_ERR_EXIST` (`Failed`) instead of `RT_OS_ERR_NOT_FOUND` (`NotFound`) | `CF-19` |
| `M-14` | Timer min-heap & cancel | `runtime/os/slot_table.h:rt_os_timer_heap_remove` | Leave `op->heap_idx = -1` without removing `op` from `ring->timer_heap` on `rt_os_timer_cancel` | Cancelled timer still fires at deadline, emitting a second spurious `RT_OS_OK` CQE | `CF-14`, `scripts_gen` |
| `M-15` | Cross-thread `ring_wake` | `runtime/os/linux/epoll.h:rt_os_ep_drain_wake` (and `portable/poll.h`) | Omit `read(ring->wake_fd, ...)` when `wake_fd` reports `EPOLLIN` / `POLLIN` | Level-triggered `wake_fd` stays readable; subsequent `ring_wait` spins immediately with `0` CQEs | `CF-01` |
| `M-16` | CRC-32C alignment & tail | `runtime/rt_crc.h:rt_crc32c_update` | Change tail start `i = n - (n & 7);` to `i = n - (n & 6);` | Off-by-one byte corruption on every odd length `1, 3, 5, ..., 63` | `CF-22` |
| `M-17` | Hardware counters | `runtime/os/linux/counters.h:rt_os_counters_open` | Change `set == RT_OS_CTRS_NOHW ? -1 : ...` to `rt_os_ctr_one(...)` | `RT_OS_CTRS_NOHW` opens PMU counters instead of forcing `RT_OS_CTR_SRC_NONE` fallback | `CF-23` |
| `M-18` | Platform boundary check | `runtime/rt_net.h` (seeded by `tools/test_check_platform.sh`) | Insert `errno = 0;` or `#include <poll.h>` outside `runtime/os/` | `python3 tools/check_platform.py` exits `1` with platform-boundary violation | `check_platform.py` |

---

## 7. Execution decomposition

Work lands in four reviewable lanes in the reserved `800..849` block (`docs/plans/VERIFICATION_PLAN.md:45-47`), each obeying the `<= 5` blocking-criteria limit (`AGENTS.md`) and `Parity Rules 1–6` (`docs/plans/PRIORITIES.md:155-169`).

### Stage `P3a` (Lane 805): `os.h`, `slot_table.h`, `compat.h`, `check_platform.py`, and `portable` + `conform/` core
- **Scope:** Add `runtime/os/{os.h,compat.h,slot_table.h}`, `runtime/os/cpu/{x86.h,arm64.h,generic.h}`, `runtime/os/portable/poll.h`, `runtime/os/conform/{conform.h,gen_scripts.h,scripts_hand.c,scripts_gen.c,crc_conform.c,run_conform.sh}`, and expand `tools/check_platform.py` (`os.walk` + `cgen_mir.rs` + Windows/`io_uring`/`kqueue`/`errno` tokens, keeping existing callers compiling until `P3c` removes `errno` in `cgen.rs`).
- **Blocking criteria (4):**
  1. `runtime/os/conform/run_conform.sh` passes `CF-01`..`CF-24`, `crc_conform` (`lengths 0..64 x alignments 0..15` + vectors), and `1,000` generated scripts on `portable-poll` under ASan+UBSan and `-O2` on both macOS and the Linux arm64 VM (`0` live blocks, `0` leaked handles).
  2. `_Static_assert(sizeof(rt_os_op) == 192 && _Alignof(rt_os_op) >= 16)` passes on `aarch64-macos` and `aarch64-linux-gnu`.
  3. Expanded `tools/test_check_platform.sh` kills seeded `kqueue`, `io_uring`, and Win32/IOCP violations in `runtime/*.h`, `cgen.rs`, and `cgen_mir.rs`.
  4. Existing Tier 1 gates (`macos_check.sh` and Linux arm64 VM `pre_push.sh`) pass with zero regressions.

### Stage `P3b` (Lane 806): `macos-kqueue` and `linux` (`epoll` + `io_uring`) back ends + 1,000-seed & 18-mutant gate
- **Scope:** Add `runtime/os/posix/{clock.h,fs.h,net.h,sig.h}`, `runtime/os/macos/kqueue.h` (keeping `DECISIONS.md` `118.68` sync chain in `macos/io.h`), `runtime/os/linux/{epoll.h,uring.h}`, and `runtime/os/conform/mutants/` (`M-01`..`M-18`).
- **Blocking criteria (5):**
  1. `CF-01`..`CF-24` and `crc_conform` pass natively on `macos-kqueue` (Mac) and on `linux-epoll` + `linux-uring` (`CAIMAN_IO=uring_strict` where kernel permits, plus container seccomp fallback test) in the Linux arm64 VM under ASan+UBSan+LSan and `-O2`.
  2. `1,000` generated scripts (`seeds 0..999`) produce **`0` normalized trace differences** across `portable-poll`, `macos-kqueue`, `linux-epoll`, and `linux-uring`.
  3. All `18` mutants (`M-01`..`M-18`, including mandatory `M-01` dropped EOF, `M-02` lost write readiness, `M-03` missed deregister) fail `run_conform.sh` (`18/18` killed).
  4. `runtime/tests/test_sync_macos.c` passes unchanged on `macos`.
  5. `tools/check_platform.py` exits `0` with `0` lines in `tools/platform_exceptions.txt`.

### Stage `P3c` (Lane 807): Runtime scheduler/I/O cutover (`rt_reactor.h`, `rt_net.h`, `rt_file.h`, `cgen.rs`) & zero-regression gate
- **Scope:** Cut `runtime/rt_task.h`, `rt_sched.h`, `rt_queue.h`, `rt_reactor.h`, `rt_net.h`, `rt_file.h`, `rt_main.h`, `rt_stats.h`, `rt_prof.h`, `rt_dheap.h`, `rt_sample.h`, `prototype/build.rs`, and `prototype/src/cgen.rs` over to `runtime/os/os.h` (retiring `rt_fd_task[RT_MAXFD]`, `rt_big_gen`, `t->pend_plus1`, and emitted `errno` reads/writes; adding `ST_WIO` / `ST_WIO_CANCEL` inline `t->io_op` cancellation drain; enabling `errno` ban in `check_platform.py`).
- **Blocking criteria (5):**
  1. Register instruction-count predictions in `bench/primitives/predictions.json` before measuring (`DECISIONS.md` `87.2`); broker Produce and Fetch user-space instructions (`rt_os_counters`, `C via gcc -O2` in the `aarch64-linux-gnu` VM, provenance recorded per `DECISIONS.md` `73.1` and `118.65` ruling 4) regress by **`<= +0.5%`** (`0` per-op heap allocations).
  2. `python3 tools/check_platform.py` (with `errno` banned in `runtime/*.h`, `cgen.rs`, and `cgen_mir.rs`) reports `0` violations and `0` exceptions.
  3. New Caiman & runtime pins pass on `macos`, `linux`, and `portable`: cancel-in-flight under ASan (`CF-12`/`CF-13` through riverflow `cancel` and `race`), concurrent close wakeup (`487a V2`), and stale-handle / `> 16,384`-handle `O(1)` operation.
  4. `emit_c_identity` (updated in its approved TSV row per `G3` of `docs/plans/VERIFICATION_PLAN.md:260-264`) is byte-identical across Mac and Linux arm64 VM for each `RT_OS` target.
  5. Full Tier 1 merge gate passes: `macos_check.sh` ends `MACOS: PASS` and Linux arm64 VM `pre_push.sh` ends `PRE-PUSH: PASS` (executed sequentially under `tools/host_lease.py`).

### Stage `P3d` (Lane 808, unblocking `Item P6` Stage 1): `runtime/os/windows/` Tier 2 cross-link and explicit refusals
- **Scope:** Add `runtime/os/windows/{features.h,index.h,sys.h,io.h,iocp.h,counters.h}` Tier 2 cross-link implementation, `runtime_windows[,_prof].c` in `prototype/build.rs`, and `RT_OS=windows` / `--target x86_64-windows-gnu` selection in `prototype/src/cgen.rs`.
- **Blocking criteria (4):**
  1. Unchanged emitted `musttail` probe program and emitted hello program compile and link cleanly on the Mac via `zig cc -target x86_64-windows-gnu -O2 -ffp-contract=off <file> -lws2_32 -lmswsock -o <out>.exe` (closing `lanes/done/801-HANDOFF.md` FINDING 1 for all 4 targets: `aarch64-macos`, `aarch64-linux-gnu`, `x86_64-linux-gnu`, `x86_64-windows-gnu`).
  2. Every `os.h` entry point either implements its Win32/IOCP contract or returns its explicit refusal error (`RT_OS_ERR_NOTSUP` / `1` / `RT_OS_CTR_SRC_NONE`) with zero silent no-ops and zero missing symbols (`Parity Rules #2 and #3`).
  3. `tools/check_platform.py` reports `0` violations.
  4. Tier 1 merge gate (`MACOS: PASS` and `PRE-PUSH: PASS`) passes with zero diff to `runtime.c`, `runtime_macos.c`, and `runtime_portable.c`.
