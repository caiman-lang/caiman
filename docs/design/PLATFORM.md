# docs/design/PLATFORM.md: the platform layer (`rt_os`) and what a new platform must provide

Status: current
Area: runtime platform layer
Covers: runtime/rt_os.h, runtime/os, tools/check_platform.py


**Status:** lane 025 (DECISIONS 103.11). **Date:** 2026-10-12. **Scope:** the interface, the Linux implementation, a portable implementation that runs on Linux, the macOS implementation (added 2026-11-28, section 2), the gate rule, and this checklist. No BSD or Windows code exists; this file says what that port needs, nothing more.

## 1. Rule

The C runtime (`runtime/rt_*.h`, the text embedded in every emitted program) reaches the operating system and the CPU only through `rt_os` (`runtime/rt_os.h`, implementations in `runtime/os/<platform>/`). Platform headers, calls, constants and types are banned everywhere else; `tools/check_platform.py` enforces it in the gate (`platform_boundary`), and `tools/test_check_platform.sh` proves the rule fails on a seeded violation (`platform_rule_seeded`). The scan covers `runtime/*.h` and every string literal of `prototype/src/cgen.rs` (the emitted C). Comments are ignored. `runtime/tests/` is outside the scan on purpose: those tests drive the OS directly to check the runtime. Exceptions are listed in `tools/platform_exceptions.txt` with a removal note; there are none today.

ISO C is allowed everywhere (`malloc`, `fprintf(stderr, ...)`, `getenv`, `setjmp`, `exit`, `setvbuf`, `memcpy`). The emitted C also assumes a GCC-compatible compiler (`__attribute__`, `__int128`, `__builtin_*`); that is a toolchain assumption, not an OS one, and is not part of `rt_os`.

## 2. Selection

- **Platform: at emit time.** `build.rs` builds three texts from the same area headers: `linux`, `portable` and `macos` (`runtime.c`, `runtime_portable.c`, `runtime_macos.c`, and the three profile-build variants). `caiman-proto --emit-c` embeds one (`rt_os()` in `cgen.rs`, the only place): env `RT_OS=linux|portable|macos`, default = the platform the compiler was built for (Linux, macOS, else portable). Unit tests compile `runtime/rt.h` directly: Linux, `-DRT_OS_PORTABLE` or `-DRT_OS_MACOS`. For Stage F3 (`blocking: true` `@foreign`, `B-974`), `build.rs` also compiles optional `runtime_blocking.c` (`os/linux/blocking.h` + `rt_blocking.h`), `runtime_portable_blocking.c` (`os/portable/blocking.h` + `rt_blocking.h`), and `runtime_macos_blocking.c` (`os/macos/blocking.h` + `rt_blocking.h`), embedded by `cgen.rs`/`cgen_mir.rs` only when a program declares at least one blocking `@foreign` function.
- **macos (2026-11-28, DECISIONS 118.67).** `runtime/os/macos/` owns `features.h` (POSIX.1-2008 plus `_DARWIN_C_SOURCE`, and clang told to accept the runtime's gcc-only warning-group names), `sys.h` (`RT_OS_NAME "macos"`) and `io.h` (`st_mtimespec`). Its `index.h` takes `reactor.h`, `cpu.h` and `counters.h` from `../portable/` until macos has its own: a kqueue reactor and the ARMv8 CRC-32C are the next pieces (checklist items 4 and 5 below). `portable` stays strict POSIX; on macOS it compiles since lane 812 (its `__APPLE__` blocks; prototype/tests/portable_host_build.rs) and is the test oracle there, not the delivery back end, so a Mac runs the `macos` set.
- **CPU features: at run time**, with a portable fallback in each case: the CRC-32C picks the hardware path when `rt_os_cpu_has_crc32c()` is true, else the table (`CAIMAN_CRC=table` forces the table).
- **Reactor strategy: at run time.** `CAIMAN_EPOLL=1` asks for the persistent reactor (name kept for compatibility); a platform without one answers `rt_os_rx_open() == -1` and the runtime stays on the one-shot wait.
- `std` host functions are ports: a call that cannot be done returns a defined error (`Err(IoError)`) or falls back (zero-copy send reads and sends instead). Nothing fails to compile because of the platform.

## 3. Inventory: every OS or CPU call that was in the runtime, and where it lives now

| What | Was (runtime file) | Now: `rt_os_*` | Linux (`os/linux/`) | Portable (`os/portable/`, POSIX.1-2008 only) |
|---|---|---|---|---|
| Feature macros | rt_types.h | features.h | `_GNU_SOURCE` | `_POSIX_C_SOURCE=200809L` |
| System headers | rt_types.h | sys.h | unistd, fcntl, poll, signal, sys/{types,stat,socket,epoll,sendfile,time}, netinet, arpa | same minus epoll, sendfile |
| errno classification (EINTR, EAGAIN/EWOULDBLOCK, EINVAL/ENOSYS/EOPNOTSUPP, EINPROGRESS) | rt_net, rt_file, rt_reactor, rt_prof | `rt_os_err()` -> `RT_OS_E_*` | errno table | same |
| SIGTERM handler | rt_main | `rt_os_on_term` | `signal` | `signal` |
| SIGUSR1 handler (profile report) | rt_prof | `rt_os_on_usr1` | `signal` | `signal` |
| SIGPIPE ignore | rt_main | `rt_os_ignore_broken_pipe` | `signal(SIG_IGN)` | same |
| `_exit` in the signal handler | rt_main | `rt_os_exit_now` | `_exit` | `_exit` |
| LSan exit guard (B-472, lane 328; B-1147, B-1148, lane 393): a one-shot SIGALRM that ends a leak check that has not started or is stuck | rt_main | `rt_os_arm_exit_guard` | four calls in this order: `signal(SIGALRM, SIG_IGN)` (discards a pending tick), `setitimer(ITIMER_REAL)` (replaces the profiler's repeating timer), `signal(SIGALRM, on_fire)`, `sigprocmask(SIG_UNBLOCK)` | `sigprocmask` + `signal` + `alarm` (whole seconds, rounded up; no repeating timer, so the order does not matter) |
| Program stack of the configured budget (lane 063) | rt_main | `rt_os_run_on_stack(bytes, fn, arg)` | `mmap` + guard page, `makecontext`/`swapcontext` on the same thread; under AddressSanitizer a `pthread_create` thread joined by the caller, with SIGTERM blocked on the caller before the create (`pthread_sigmask`), unblocked by the new thread and restored by the caller after the join (lane 461), so the signal reaches the scheduler thread | `pthread_create` with a stack size, joined (POSIX.1-2008 has no single-thread switch); under AddressSanitizer the same SIGTERM mask as the Linux layer (lane 461); -1 means "run on the current stack" (4 MiB budget); a Windows port uses a fiber or a linker-set stack |
| Monotonic clock (new, for lane 024) | none | `rt_os_clock_ns` | `clock_gettime` | `clock_gettime` |
| Sampling timer (new, for lane 024) | none | `rt_os_sample_start/stop` | `setitimer(ITIMER_PROF)` + SIGPROF | returns 1 "unavailable" |
| open (append / create+truncate / read / report) | rt_file, rt_prof | `rt_os_open(path, mode)` | `open` with `O_CLOEXEC` | `open` then `fcntl(FD_CLOEXEC)` |
| close | rt_file | `rt_os_close` | `close` | `close` |
| non-blocking + close-on-exec | rt_file | `rt_os_fd_nonblock` | `fcntl` x3 | same |
| read-only descriptor test | rt_file | `rt_os_fd_read_only` | `fcntl(F_GETFL)` | same |
| file append, file read at offset | rt_file, rt_prof | `rt_os_write`, `rt_os_pread` | `write` (O_APPEND), `pread` | same |
| data sync | rt_file | `rt_os_sync` | `fdatasync` | `fsync`; macOS (`os/macos/`) uses `F_BARRIERFSYNC`, an ordering barrier, see 118.68 |
| size, truncate, rename | rt_file, rt_prof | `rt_os_file_size`, `rt_os_truncate`, `rt_os_rename` | `fstat`, `ftruncate`, `rename` | same |
| stderr stats line | rt_stats | `rt_os_write(2, ...)` | `write` | `write` |
| listen / accept / connect | rt_net | `rt_os_tcp_listen/accept/socket/connect/connect_error` | `socket`..`listen`; `accept4(NONBLOCK\|CLOEXEC)` + `TCP_NODELAY`; `connect`; `getsockopt(SO_ERROR)` | `accept` + `fcntl` x3 instead of `accept4`; rest the same |
| socket read, socket send | rt_net | `rt_os_sock_read`, `rt_os_sock_send` | `read`, `send(MSG_NOSIGNAL)` | `read`, `write` (needs SIGPIPE ignored) |
| zero-copy file to socket | rt_net | `rt_os_sendfile` | `sendfile`; `RT_SF_FORCE_FALLBACK` for tests | always `RT_OS_E_NOTSUP`, no call; `rt_tcp_sendfile` does `pread` + send |
| persistent readiness set | rt_reactor, rt_file | `rt_os_rx_open/set/forget/wait/fd` (+ type `rt_os_rxev`) | `epoll_create1/ctl/wait` | `rx_open` = -1 (none) |
| one-shot wait over a set | rt_reactor | `rt_os_poll_set/ready/wait` (+ type `rt_os_pollitem`) | `poll` | `poll` |
| CPU feature test | rt_crc | `rt_os_cpu_has_crc32c` | `__builtin_cpu_supports("sse4.2")` (os/cpu_x86.h) | none |
| CRC-32C instruction | rt_crc, rt_types | `rt_os_crc32c_u64/u8`, `RT_OS_CRC32C_HW/TARGET` | `_mm_crc32_u64/u8` (os/cpu_x86.h, x86-64 + GCC/Clang) | not defined: table only |
| Blocking pool mutex and condvar (optional, Stage F3 `B-974`) | rt_blocking | `rt_os_mutex_{init,destroy,lock,unlock}`, `rt_os_cond_{init,destroy,wait,signal,broadcast}` (`blocking.h`) | `pthread_mutex_*` / `pthread_cond_*` (`os/linux/blocking.h`) | same (`os/portable/blocking.h` and `os/macos/blocking.h`) |
| Blocking pool signal-masked detached worker thread (optional, Stage F3 `B-974`) | rt_blocking | `rt_os_thread_spawn_detached(fn, arg)` (`blocking.h`) | `pthread_create` (`PTHREAD_CREATE_DETACHED`) with `sigfillset` + `pthread_sigmask` around create (`os/linux/blocking.h`) | same (`os/portable/blocking.h` and `os/macos/blocking.h`) |
| Blocking pool completion wake-up pipe (optional, Stage F3 `B-974`) | rt_blocking | `rt_os_pipe_{nb,signal,drain}` (`blocking.h`) | `pipe2(fds, O_NONBLOCK \| O_CLOEXEC)`; `write`/`read` retrying `EINTR` (`os/linux/blocking.h`) | `pipe` + `fcntl(F_SETFD, FD_CLOEXEC)` + `fcntl(F_SETFL, O_NONBLOCK)`; `write`/`read` retrying `EINTR` (`os/portable/blocking.h` and `os/macos/blocking.h`) |

Not in the runtime and not moved: `prototype/src/main.rs` runs `cc` (the C compiler) on the emitted file; tests and `bench/` call gcc, Python and `valgrind`. They are tooling, not the runtime.

## 4. Checklist for a new platform (do not build now)

A platform `P` is a directory `runtime/os/P/` with `features.h`, `index.h` (the file list, in order) and the files below, plus a case in `build.rs` and in `cgen.rs` (`portable_os`, `runtime`, `runtime_prof`). Each item is a contract; the Linux file is the reference.

1. **features.h**: feature macros that must come before any system header.
2. **sys.h**: `RT_OS_NAME`, `rt_os_sig_fn`, the `RT_OS_E_*` enum and `rt_os_err()` (map the platform's error code of the call just made; Windows: `WSAGetLastError` for sockets, `GetLastError` for files), `rt_os_on_term`, `rt_os_on_usr1`, `rt_os_ignore_broken_pipe` (a no-op where a send cannot raise a signal), `rt_os_exit_now` (async-signal-safe or its closest equivalent), `rt_os_arm_exit_guard` (a one-shot timer that calls a handler after ms milliseconds, or a no-op where there is no timer: the guard only bounds a leak check that deadlocks at exit under AddressSanitizer), `rt_os_clock_ns` (monotonic), `rt_os_sample_start/stop` (a CPU-time timer, or return 1).
3. **io.h**: `RT_OS_OPEN_*` modes and `rt_os_open` (append = every write goes to the end, atomically); `rt_os_close`, `rt_os_fd_nonblock`, `rt_os_fd_read_only`, `rt_os_write`, `rt_os_pread`, `rt_os_sync` (data to stable storage; on macOS an ordering barrier, `F_BARRIERFSYNC`, with `CAIMAN_SYNC=full` for a full flush per sync, and `rt_os_dir_sync` is `F_FULLFSYNC`; the guarantee after a power cut is in DECISIONS 118.68), `rt_os_file_size`, `rt_os_truncate`, `rt_os_rename` (replace in one step); `rt_os_tcp_listen` (127.0.0.1, reuse-address, backlog 128, non-blocking), `rt_os_tcp_accept` (non-blocking, no Nagle delay; -1 with `RT_OS_E_AGAIN` when none waits), `rt_os_tcp_socket`, `rt_os_tcp_connect` (0 / 1 in progress / 2 failed), `rt_os_tcp_connect_error`, `rt_os_sock_read`, `rt_os_sock_send` (a closed peer returns -1, never kills the process), `rt_os_sendfile` (bytes sent, or -1 with `RT_OS_E_NOTSUP`) and `RT_OS_SENDFILE_ZC` (1 only when the call is one real system call).
4. **reactor.h**: `rt_os_rx_open` (a handle >= 0, or -1 for "none"; then `set`, `forget`, `wait` may be stubs), `rt_os_rx_set/forget/wait/fd` and the event type `rt_os_rxev` (level-triggered, one direction per registration, `wait` has no timeout; `rt_os_rx_fd` names the descriptor of an event), `rt_os_pollitem`, `rt_os_poll_set/ready/wait` (every platform must have the one-shot wait). Candidates: kqueue (macOS, BSD), IOCP (Windows; its completion model needs a readiness shim or a different `rx_wait` contract, see section 5).
5. **cpu**: `RT_OS_CRC32C_HW`, `RT_OS_CRC32C_TARGET`, `rt_os_cpu_has_crc32c`, `rt_os_crc32c_u64/u8` for the architecture (ARMv8 `__crc32cd` / `__crc32cb`); leave them undefined to get the table.
6. **Wire-up**: add `P` to the platform list in `prototype/build.rs` and to the selection in `cgen.rs`; run `runtime/tests/run.sh` with the platform flag, `tools/check_platform.py` (the new directory is exempt, nothing else may change), the differential corpus, and the broker K and D with `RT_OS=P`.
7. **Toolchain** (outside `rt_os`): a C compiler with GCC-style extensions, `-lm`; the compiler invocation in `main.rs` is `cc`.
8. **blocking.h** (optional, Stage F3 blocking pool, `B-974`, not listed in `index.h`): `rt_os_mutex_t`, `rt_os_cond_t`, `rt_os_mutex_{init,destroy,lock,unlock}`, `rt_os_cond_{init,destroy,wait,signal,broadcast}`, `rt_os_thread_spawn_detached` (masks all signals around thread spawn so scheduler signals stay on the scheduler thread), and `rt_os_pipe_{nb,signal,drain}` (non-blocking close-on-exec wake-up pipe); wired in `prototype/build.rs` as `runtime_<P>_blocking.c`.

## 5. Linux or POSIX assumptions that still leak through the interface (findings)

1. **Descriptors are small ints used as array indices** (`rt_fd_task[RT_MAXFD]`, `rt_ep_mode`, `rt_short_fd`, `RT_MAXFD` = 16384). POSIX hands out low numbers; a Windows `SOCKET` is a handle. A Windows port needs an opaque handle plus a map, not a change of `rt_os` alone.
2. **Readiness model.** `rt_os_rx_*` and `rt_os_poll_*` are readiness-based and level-triggered. IOCP is completion-based; the port either adds a readiness shim over `WSAPoll` (the one-shot wait works unchanged) or changes the reactor contract.
3. **Errors are classified after the call** by `rt_os_err()`, an errno-shaped contract (the failing call, then the query, no other `rt_os` call in between).
4. **`rt_os_pollitem` is the platform's own struct**, but the runtime allocates it with `malloc(sizeof)` and passes arrays; the item type must be a plain array element.
5. **Signals.** The SIGTERM handler runs the stats line and exits through `rt_os_exit_now` (in an AddressSanitizer build it only records the request and arms the exit guard; the leak check runs at a safe point of the scheduler, lane 393, B-1147); a platform without signals needs another stop path (a console control handler on Windows).
6. **Env var names.** `CAIMAN_EPOLL` names Linux's mechanism; it means "persistent reactor". Renaming it is a user-visible change and was not done.
7. **127.0.0.1 IPv4 only** and `TCP_NODELAY` on every accepted socket are in `rt_os_tcp_*`; they are policy of the runtime, written into the platform files (IPv6 or other addresses need a signature change).
8. **Portable `rt_os_sock_send` is `write`**: a closed peer raises SIGPIPE unless `rt_os_ignore_broken_pipe` ran. `rt_init_process` always runs it, and `test_sendfile.c` checks the error return with the signal ignored on that platform.
9. **Portable is POSIX, not "everything"**: it needs `poll`, `fcntl`, `pread`, `fsync`, `accept`. It is the proof that the interface has a second shape (no epoll, no sendfile, no accept4, no hardware CRC, no sampling timer), not a Windows implementation. **On macOS** (lane 812, B-2109) the portable layer is the one a Mac-built compiler embeds until item V1's `runtime/os/macos/` is the default there, and it builds with two blocks that test `__APPLE__`: `features.h` adds `_DARWIN_C_SOURCE` (strict `_POSIX_C_SOURCE` hides `flock`, `LOCK_EX`, `LOCK_NB` and `INADDR_LOOPBACK` there) and `rt_os_mtime_ms` reads `st_mtimespec` (macOS's name for `st_mtim`). On Linux it stays strict POSIX.1-2008: neither block is seen. `prototype/tests/portable_host_build.rs` pins it (k3 with `RT_OS=portable`, built with `cc` and run).
10. **File name and path limits are the kernel's.** A name over 255 bytes (NAME_MAX) in a folder that exists, or a path over 4,095 bytes (PATH_MAX less the NUL), gives ENAMETOOLONG (below a folder nobody made the walk has already stopped with ENOENT, so a long name there is NotFound), which `rt_os_cause_of` leaves as cause 0, `Err(Failed)`. The interpreter models Linux with two constants (`HOST_NAME_MAX`, `HOST_PATH_MAX` in interp.rs; lane 370, DECISIONS 117.370, B-1119); another system or the portable layer has other limits, and a program near them can differ. The portable layer has the same mkdir-per-level shape, so the partial effect of `dir_create` is the same.
