// area: rt_os: the only way the runtime reaches the operating system and the CPU (DECISIONS 103.11)
// Selector 2 of 2 (the other is rt_os_features.h). build.rs embeds the files that os/<platform>/index.h lists.
//
// THE INTERFACE (the same names on every platform; docs/design/PLATFORM.md has the table and the checklist for a new platform)
//   errors      rt_os_err()                      kind of the failure just seen: RT_OS_E_{OTHER,INTR,AGAIN,NOTSUP,INPROGRESS}
//               rt_os_cause_of(errno)            why a host call failed: 1 not found, 2 denied, 3 closed, 0 other (the IoError causes, lane 192)
//   process     rt_os_on_term, rt_os_on_usr1, rt_os_ignore_broken_pipe, rt_os_exit_now, rt_os_run_on_stack (the program's stack budget),
//               rt_os_arm_exit_guard (a one-shot SIGALRM after ms milliseconds, B-472; the portable layer rounds up to whole seconds)
//   clock       rt_os_clock_ns                   monotonic nanoseconds
//   wall clock  rt_os_wall_ns                    nanoseconds since the Unix epoch (lane 078)
//   sampling    rt_os_sample_start/stop, rt_os_wall_start/stop   CPU-time and wall-clock timers for the profiler (lane 024):
//               0 started, 1 unavailable (a defined answer); the handler gets the interrupted context; rt_os_ctx_pc and
//               rt_os_ctx_walk (frame-pointer walk, bounded) read it
//   files       rt_os_open (4 modes), rt_os_close, rt_os_write, rt_os_pread, rt_os_sync, rt_os_file_size, rt_os_truncate,
//               rt_os_rename, rt_os_fd_nonblock, rt_os_fd_read_only
//   dirs, names rt_os_clear_err (errno := 0), rt_os_mkdir (one level; an existing directory is 0), rt_os_dir_sync,
//               rt_os_unlink (a missing file is 0), rt_os_mtime_ms, rt_os_dir_open (NULL on failure), rt_os_dir_next
//               (1 name, 0 end, -1 failure), rt_os_dir_close (keeps errno), rt_os_dir_lock (fd or -1: exclusive
//               non-blocking lock on a directory, released by closing the fd or by the process dying; lane 075)
//   sockets     rt_os_tcp_listen/accept/socket/connect/connect_error, rt_os_sock_read, rt_os_sock_send
//   zero copy   rt_os_sendfile                   bytes or -1; RT_OS_E_NOTSUP means "read and send instead" (never fatal)
//   reactor     rt_os_rx_open/set/forget/wait/fd persistent readiness set; open returns -1 where there is none
//               rt_os_poll_{set,ready,wait}      one-shot wait over a set; every platform has this one
//   cpu         rt_os_cpu_has_crc32c, rt_os_crc32c_u64/u8, RT_OS_CRC32C_HW/TARGET (defined only with a hardware CRC)
//   counters    rt_os_counters_open/start/stop/close  user-space instructions, cycles, branch and cache misses of a region (lane 049)
//   blocking    (optional, os/<platform>/blocking.h)  rt_os_mutex_{init,destroy,lock,unlock}, rt_os_cond_{init,destroy,wait,signal,broadcast},
//               rt_os_thread_spawn_detached (all signals masked), rt_os_pipe_{nb,signal,drain} for the F3 blocking pool (B-974)
// Rules: one attempt per call; a failure returns -1 (or 1 for the status-style calls) and rt_os_err() names the kind;
// calls never abort the process (the caller decides); descriptors are ints; sizes are int64_t or size_t; the
// callers keep the statistics (RT_SYS) and the policy (retry on INTR, suspend on AGAIN). Nothing outside runtime/os/
// includes a system header or names a platform call: tools/check_platform.py is part of the gate.
#if defined(RT_OS_PORTABLE)
#include "os/portable/index.h"
#elif defined(RT_OS_MACOS)
#include "os/macos/index.h"
#else
#include "os/linux/index.h"
#endif
