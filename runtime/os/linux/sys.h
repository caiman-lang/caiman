// area: os/linux/sys: process, signals, clock, sampling timer, error kinds
// Part of the embedded C runtime (runtime/os/linux/index.h lists the order). Lines starting with // are not embedded.
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <sys/mman.h>
#include <ucontext.h>
#include <signal.h>
#include <time.h>
#include <unistd.h>
#include <sys/time.h>
#include <sys/resource.h>
#include <sys/types.h>
#include <sys/stat.h>
#include <dirent.h>
#include <sys/socket.h>
#include <sys/epoll.h>
#include <sys/signalfd.h>
#include <sys/sendfile.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <arpa/inet.h>
#define RT_OS_NAME "linux"
typedef void (*rt_os_sig_fn)(int);
/* What a failed rt_os call reports (rt_os_err, read right after the call). */
enum { RT_OS_E_OTHER = 0, RT_OS_E_INTR = 1, RT_OS_E_AGAIN = 2, RT_OS_E_NOTSUP = 3, RT_OS_E_INPROGRESS = 4 };
// core: id=runtime.sys.rt_os_err cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int rt_os_err(void) {
    if (errno == EINTR) return RT_OS_E_INTR;
    if (errno == EAGAIN || errno == EWOULDBLOCK) return RT_OS_E_AGAIN;
    if (errno == EINVAL || errno == ENOSYS || errno == EOPNOTSUPP) return RT_OS_E_NOTSUP;
    if (errno == EINPROGRESS) return RT_OS_E_INPROGRESS;
    return RT_OS_E_OTHER;
}
/* Why a failed host call failed (lane 192, B-091): the IoError cause for an errno value (not 0), in the order of its
   variants: 1 NotFound, 2 Denied, 3 Closed, 4 TimedOut, 0 Failed (any other). The C backend reads errno right after the call. */
// core: id=runtime.sys.rt_os_cause_of cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int rt_os_cause_of(int e) {
    if (e == ENOENT || e == ENOTDIR) return 1;
    if (e == EACCES || e == EPERM || e == EROFS || e == EBADF) return 2;
    if (e == EPIPE || e == ECONNRESET || e == ENOTCONN) return 3;
    if (e == ETIMEDOUT) return 4;
    return 0;
}
/* A socket wait that ended by its net_deadline fails with the cause TimedOut (lane 369, B-1132): the runtime stores this
   in errno as the last thing before the failing call returns, and the C backend maps it with rt_os_cause_of. */
#define RT_OS_SET_TIMEDOUT() (errno = ETIMEDOUT)
#define RT_OS_SET_CANCELED() (errno = ECANCELED)
// core: id=runtime.sys.rt_os_is_canceled_err cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int rt_os_is_canceled_err(int e) {
    return e == ECANCELED;
}
/* A call on a host handle that is not the current one of its descriptor number (closed, or the number was given to another
   file) fails with the cause Failed, before any system call (lane 487, DECISIONS 117.487): the runtime stores EIO, which
   rt_os_cause_of maps to Failed, and the C backend reads it as for any failed call. EBADF is not used: it means Denied. */
#define RT_OS_SET_STALE() (errno = EIO)
#define RT_OS_SET_BADF() (errno = EBADF)
// core: id=runtime.sys.rt_os_sanitize_stdin cost=syscall alloc=no syscalls=3 hot=none tune=none
static inline int rt_os_sanitize_stdin(void) {
    int fd;
    if (fcntl(0, F_GETFD) >= 0 || errno != EBADF) return 1;
    fd = open("/dev/null", O_RDONLY);
    if (fd > 0) {
        dup2(fd, 0);
        close(fd);
    }
    return 0;
}
/* Runs fn(arg) on a new stack of `bytes` bytes (its pages are committed as they are touched; the lowest page is a guard) and
   returns 0 when fn has returned, or -1 when no such stack could be made (nothing ran: the caller runs fn itself).
   Normal builds switch stacks on the same thread (makecontext), so the C library keeps its single-thread fast paths for read,
   write, send and poll (a second thread costs about 17 instructions on each: +1.4% on broker Fetch, lane 063). A build under
   AddressSanitizer runs fn on a thread instead, because ASan reports false positives on a swapped stack and prints a warning. */
static void (*rt_os_stack_fn)(void*);
static void* rt_os_stack_arg;
#ifdef RT_PROFILER
static volatile uintptr_t rt_os_stack_lo = 0; /* bottom of active execution stack (0 = unknown) */
static volatile uintptr_t rt_os_stack_hi = 0; /* top of active execution stack (0 = unknown: no walk) */
// core: id=runtime.sys.rt_os_stack_probe_force cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_os_stack_probe_force(void) {
    pthread_attr_t a;
    void* addr = NULL;
    size_t size = 0;
    if (pthread_getattr_np(pthread_self(), &a) != 0) return;
    if (pthread_attr_getstack(&a, &addr, &size) == 0 && addr != NULL) {
        rt_os_stack_lo = (uintptr_t)addr;
        rt_os_stack_hi = (uintptr_t)addr + size;
    }
    pthread_attr_destroy(&a);
}
// core: id=runtime.sys.rt_os_stack_probe cost=O1 alloc=no syscalls=0 hot=none tune=profile build only: cached; the first call reads the stack bounds with pthread_getattr_np
static inline void rt_os_stack_probe(void) {
    if (rt_os_stack_hi != 0) return;
    rt_os_stack_probe_force();
}
#endif
#ifdef __SANITIZE_ADDRESS__
/* Why the caller blocks SIGTERM, SIGUSR1, SIGPROF and SIGALRM (lane 461, RT2-02): Thread 0 sleeps in pthread_join and
   must not take process-directed profiler/dump/termination signals while the worker runs rt_main. */
static sigset_t rt_os_unmask;
// core: id=runtime.sys.rt_os_stack_tramp cost=syscall alloc=no syscalls=1 hot=none tune=AddressSanitizer build only: once per process
static inline void* rt_os_stack_tramp(void* unused) {
    (void)unused;
#ifdef RT_PROFILER
    rt_os_stack_probe_force();
#endif
    pthread_sigmask(SIG_UNBLOCK, &rt_os_unmask, NULL);
    rt_os_stack_fn(rt_os_stack_arg);
    return NULL;
}
// core: id=runtime.sys.rt_os_run_on_stack cost=syscall alloc=no syscalls=2 hot=none tune=AddressSanitizer build only: once per process
static inline int rt_os_run_on_stack(size_t bytes, void (*fn)(void*), void* arg) {
    pthread_attr_t at;
    pthread_t th;
    sigset_t blk, old;
    int ok;
#ifdef RT_PROFILER
    uintptr_t old_lo = rt_os_stack_lo, old_hi = rt_os_stack_hi;
#endif
    if (pthread_attr_init(&at) != 0) return -1;
    if (pthread_attr_setstacksize(&at, bytes) != 0) {
        pthread_attr_destroy(&at);
        return -1;
    }
    rt_os_stack_fn = fn;
    rt_os_stack_arg = arg;
    sigemptyset(&blk);
    sigaddset(&blk, SIGTERM);
    sigaddset(&blk, SIGINT);
    sigaddset(&blk, SIGUSR1);
    sigaddset(&blk, SIGPROF);
    sigaddset(&blk, SIGALRM);
    pthread_sigmask(SIG_BLOCK, &blk, &old);
    sigemptyset(&rt_os_unmask);
    if (!sigismember(&old, SIGTERM)) sigaddset(&rt_os_unmask, SIGTERM);
    if (!sigismember(&old, SIGINT)) sigaddset(&rt_os_unmask, SIGINT);
    if (!sigismember(&old, SIGUSR1)) sigaddset(&rt_os_unmask, SIGUSR1);
    if (!sigismember(&old, SIGPROF)) sigaddset(&rt_os_unmask, SIGPROF);
    if (!sigismember(&old, SIGALRM)) sigaddset(&rt_os_unmask, SIGALRM);
    ok = pthread_create(&th, &at, rt_os_stack_tramp, NULL) == 0;
    pthread_attr_destroy(&at);
    if (ok) pthread_join(th, NULL);
#ifdef RT_PROFILER
    rt_os_stack_lo = old_lo;
    rt_os_stack_hi = old_hi;
#endif
    pthread_sigmask(SIG_SETMASK, &old, NULL); /* also on a failed create: the caller runs fn itself, with signals as they were */
    return ok ? 0 : -1;
}
#else
static ucontext_t rt_os_ctx_main, rt_os_ctx_big;
static inline void rt_os_stack_tramp(void) { rt_os_stack_fn(rt_os_stack_arg); }
static inline int rt_os_run_on_stack(size_t bytes, void (*fn)(void*), void* arg) {
    void* stk = mmap(NULL, bytes, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE | MAP_STACK, -1, 0);
#ifdef RT_PROFILER
    uintptr_t old_lo = rt_os_stack_lo, old_hi = rt_os_stack_hi;
#endif
    if (stk == MAP_FAILED) return -1;
    if (mprotect(stk, 4096, PROT_NONE) != 0 || getcontext(&rt_os_ctx_big) != 0) {
        munmap(stk, bytes);
        return -1;
    }
    rt_os_stack_fn = fn;
    rt_os_stack_arg = arg;
    rt_os_ctx_big.uc_stack.ss_sp = stk;
    rt_os_ctx_big.uc_stack.ss_size = bytes;
    rt_os_ctx_big.uc_link = &rt_os_ctx_main;
    makecontext(&rt_os_ctx_big, rt_os_stack_tramp, 0);
#ifdef RT_PROFILER
    rt_os_stack_lo = (uintptr_t)stk + 4096;
    rt_os_stack_hi = (uintptr_t)stk + bytes;
    __asm__ volatile("" ::: "memory");
#endif
    swapcontext(&rt_os_ctx_main, &rt_os_ctx_big);
#ifdef RT_PROFILER
    __asm__ volatile("" ::: "memory");
    rt_os_stack_lo = old_lo;
    rt_os_stack_hi = old_hi;
#endif
    munmap(stk, bytes);
    return 0;
}
#endif
// core: id=runtime.sys.rt_os_install_sig cost=syscall alloc=no syscalls=1 hot=none tune=none
static inline void rt_os_install_sig(int sig, rt_os_sig_fn h) {
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = h;
    sa.sa_flags = SA_RESTART;
    sigemptyset(&sa.sa_mask);
    sigaddset(&sa.sa_mask, SIGTERM);
    sigaddset(&sa.sa_mask, SIGUSR1);
    sigaction(sig, &sa, NULL);
}
static inline void rt_os_on_term(rt_os_sig_fn h) { rt_os_install_sig(SIGTERM, h); }
static inline void rt_os_on_usr1(rt_os_sig_fn h) { rt_os_install_sig(SIGUSR1, h); }
/* A write to a closed peer must be an error return, not a signal that ends the process. */
static inline void rt_os_ignore_broken_pipe(void) { signal(SIGPIPE, SIG_IGN); }
/* Ends the process now: async-signal-safe, no atexit work. */
static inline void rt_os_exit_now(int code) { _exit(code); }
/* Raises RLIMIT_NOFILE soft limit up to min(rlim_max, max_cap) and returns the effective descriptor cap clamped to [64, max_cap]. */
// core: id=runtime.sys.rt_os_fd_cap_init cost=O1 alloc=no syscalls=0 hot=none tune=getrlimit/setrlimit once at process startup
static inline int rt_os_fd_cap_init(int max_cap) {
    struct rlimit rl;
    rlim_t cap_u = (rlim_t)(max_cap > 64 ? max_cap : 64);
    rlim_t target, eff;
    if (getrlimit(RLIMIT_NOFILE, &rl) != 0) return cap_u < 1024 ? (int)cap_u : 1024;
    target = cap_u;
    if (rl.rlim_max != RLIM_INFINITY && rl.rlim_max < target) target = rl.rlim_max;
    if (rl.rlim_cur != RLIM_INFINITY && rl.rlim_cur < target) {
        struct rlimit nr = rl;
        nr.rlim_cur = target;
        if (setrlimit(RLIMIT_NOFILE, &nr) == 0) (void)getrlimit(RLIMIT_NOFILE, &rl);
    }
    eff = rl.rlim_cur;
    if (eff == RLIM_INFINITY || eff > cap_u) eff = cap_u;
    if (eff < 64) eff = 64;
    return (int)eff;
}
/* Non-polling SIGTERM/SIGINT descriptor (B-2412, B-2395): blocks SIGTERM and SIGINT on the scheduler thread and opens a non-blocking signalfd. */
// core: id=runtime.sys.rt_os_term_open cost=syscall alloc=no syscalls=2 hot=none tune=blocks SIGTERM+SIGINT and opens non-blocking signalfd
static inline int rt_os_term_open(void) {
    sigset_t mask;
    sigemptyset(&mask);
    sigaddset(&mask, SIGTERM);
    sigaddset(&mask, SIGINT);
    if (pthread_sigmask(SIG_BLOCK, &mask, NULL) != 0) return -1;
    return signalfd(-1, &mask, SFD_NONBLOCK | SFD_CLOEXEC);
}
// core: id=runtime.sys.rt_os_term_consume cost=syscall alloc=no syscalls=1 hot=none tune=reads one pending signalfd_siginfo record and returns 15 (SIGTERM), 2 (SIGINT), or 0
static inline int rt_os_term_consume(int fd) {
    struct signalfd_siginfo si;
    for (;;) {
        ssize_t r = read(fd, &si, sizeof si);
        if (r == (ssize_t)sizeof si) return (si.ssi_signo == SIGINT) ? 2 : 15;
        if (r < 0 && errno == EINTR) continue;
        return 0;
    }
}
// core: id=runtime.sys.rt_os_term_close cost=syscall alloc=no syscalls=1 hot=none tune=closes signalfd
static inline void rt_os_term_close(int fd) {
    if (fd >= 0) close(fd);
}
// core: id=runtime.sys.rt_os_disarm_exit_guard cost=syscall alloc=no syscalls=2 hot=none tune=none
static inline void rt_os_disarm_exit_guard(void) {
    struct itimerval guard;
    memset(&guard, 0, sizeof guard);
    signal(SIGALRM, SIG_IGN);
    setitimer(ITIMER_REAL, &guard, NULL);
}
/* Arms a one-shot guard that calls on_fire(SIGALRM) once after `ms` milliseconds (B-472, lane 328: the exit guard of the
   SIGTERM leak check under AddressSanitizer). The caller may itself be running inside a SIGALRM handler (the profiler's wall
   timer), and the profiler's repeating ITIMER_REAL tick may be running, so the order matters (B-1148, lane 393): first
   SIGALRM is ignored (POSIX discards a pending SIGALRM when its action becomes SIG_IGN, blocked or not, so a tick that waited
   behind the block cannot reach on_fire); then the one-shot timer replaces the repeating one (no tick of it can arrive
   after this); then on_fire is installed; last SIGALRM is unblocked, so the guard fires even when this call came out of the
   profiler's handler. Four system calls, no allocation and no lock, so a signal handler may call it. */
// core: id=runtime.sys.rt_os_arm_exit_guard cost=syscall alloc=no syscalls=4 hot=none tune=none
static inline void rt_os_arm_exit_guard(unsigned ms, rt_os_sig_fn on_fire) {
    struct itimerval guard;
    sigset_t alrm;
    memset(&guard, 0, sizeof guard);
    sigemptyset(&alrm);
    sigaddset(&alrm, SIGALRM);
    guard.it_value.tv_sec = (time_t)(ms / 1000u);
    guard.it_value.tv_usec = (suseconds_t)(ms % 1000u) * 1000;
    signal(SIGALRM, SIG_IGN);
    setitimer(ITIMER_REAL, &guard, NULL);
    signal(SIGALRM, on_fire);
    sigprocmask(SIG_UNBLOCK, &alrm, NULL);
}
/* User and system CPU time of the process so far, in nanoseconds (getrusage(RUSAGE_SELF), microsecond resolution; lane
   209). One system call with no lock and no allocation, so the SIGTERM path may call it; 0 and 0 if it fails. */
// core: id=runtime.sys.rt_os_cpu_ns cost=syscall alloc=no syscalls=1 hot=none tune=none
static inline void rt_os_cpu_ns(uint64_t* user_ns, uint64_t* sys_ns) {
    struct rusage ru;
    if (getrusage(RUSAGE_SELF, &ru) != 0) {
        *user_ns = 0;
        *sys_ns = 0;
        return;
    }
    *user_ns = (uint64_t)ru.ru_utime.tv_sec * 1000000000ULL + (uint64_t)ru.ru_utime.tv_usec * 1000ULL;
    *sys_ns = (uint64_t)ru.ru_stime.tv_sec * 1000000000ULL + (uint64_t)ru.ru_stime.tv_usec * 1000ULL;
}
/* Monotonic nanoseconds. */
// core: id=runtime.sys.rt_os_clock_ns cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline uint64_t rt_os_clock_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
}
// core: id=runtime.sys.rt_os_timespec_to_ms cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int rt_os_timespec_to_ms(int64_t sec, int64_t nsec, int64_t* out) {
    int64_t ms;
    if (__builtin_mul_overflow(sec, (int64_t)1000, &ms) ||
        __builtin_add_overflow(ms, nsec / 1000000, out)) {
        errno = EOVERFLOW;
        return 1;
    }
    return 0;
}
/* Wall-clock nanoseconds since the Unix epoch (lane 078: `wall_clock_ms`). */
// core: id=runtime.sys.rt_os_wall_ns cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline uint64_t rt_os_wall_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
}
// core: id=runtime.sys.rt_os_wall_ms cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int64_t rt_os_wall_ms(void) {
    struct timespec ts;
    int64_t out = 0;
    clock_gettime(CLOCK_REALTIME, &ts);
    if (rt_os_timespec_to_ms((int64_t)ts.tv_sec, (int64_t)ts.tv_nsec, &out) != 0)
        return ts.tv_sec < 0 ? INT64_MIN : INT64_MAX;
    return out;
}
/* Starts a CPU-time sampling timer that calls h about hz times a second (the profiler of lane 024). 0 started, 1 not
   available on this platform. */
// core: id=runtime.sys.rt_os_sample_start cost=syscall alloc=no syscalls=2 hot=none tune=signal, then setitimer; none when hz is 0 or above 10000
static inline int rt_os_sample_start(uint32_t hz, rt_os_sig_fn h) {
    struct itimerval it;
    if (hz == 0 || hz > 10000) return 1;
    it.it_interval.tv_sec = 0;
    it.it_interval.tv_usec = (suseconds_t)(1000000u / hz);
    if (it.it_interval.tv_usec == 0) it.it_interval.tv_usec = 1;
    it.it_value = it.it_interval;
    signal(SIGPROF, h);
    return setitimer(ITIMER_PROF, &it, NULL) == 0 ? 0 : 1;
}
// core: id=runtime.sys.rt_os_sample_stop cost=syscall alloc=no syscalls=2 hot=none tune=setitimer, then signal (SIG_IGN)
static inline void rt_os_sample_stop(void) {
    struct itimerval it;
    memset(&it, 0, sizeof it);
    setitimer(ITIMER_PROF, &it, NULL);
    signal(SIGPROF, SIG_IGN);
}
#ifdef RT_PROFILER
/* The profiler's timers and context reads (lane 024). A sampler handler gets the interrupted context (void*, a ucontext_t
   here); rt_os_ctx_pc and rt_os_ctx_walk read it. The CPU timer (SIGPROF) counts CPU time, the wall timer (SIGALRM) real
   time. Both handlers use SA_RESTART, so an interrupted read or write restarts; epoll and poll return EINTR and the
   runtime retries. */
#include <pthread.h>
#include <ucontext.h>
typedef void (*rt_os_ctx_fn)(void* ctx);
static rt_os_ctx_fn rt_os_prof_h = NULL;
static rt_os_ctx_fn rt_os_wall_h = NULL;
static void rt_os_thunk_prof(int sig, siginfo_t* si, void* uc) { (void)sig; (void)si; if (rt_os_prof_h != NULL) rt_os_prof_h(uc); }
static void rt_os_thunk_wall(int sig, siginfo_t* si, void* uc) { (void)sig; (void)si; if (rt_os_wall_h != NULL) rt_os_wall_h(uc); }
// core: id=runtime.sys.rt_os_arm cost=syscall alloc=no syscalls=2 hot=none tune=sigaction, then setitimer; the stack probe is cached after its first call
static inline int rt_os_arm(int sig, int which, uint32_t hz, rt_os_ctx_fn h, void (*fn)(int, siginfo_t*, void*)) {
    struct itimerval it;
    struct sigaction sa;
    if (hz == 0 || hz > 10000) return 1;
    rt_os_stack_probe();
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = fn;
    sa.sa_flags = SA_SIGINFO | SA_RESTART;
    sigemptyset(&sa.sa_mask);
    if (sigaction(sig, &sa, NULL) != 0) return 1;
    it.it_interval.tv_sec = 0;
    it.it_interval.tv_usec = (suseconds_t)(1000000u / hz);
    if (it.it_interval.tv_usec == 0) it.it_interval.tv_usec = 1;
    it.it_value = it.it_interval;
    if (which == ITIMER_PROF) rt_os_prof_h = h; else rt_os_wall_h = h;
    return setitimer(which, &it, NULL) == 0 ? 0 : 1;
}
// core: id=runtime.sys.rt_os_disarm cost=syscall alloc=no syscalls=2 hot=none tune=setitimer, then sigaction (SIG_IGN)
static inline void rt_os_disarm(int sig, int which) {
    struct itimerval it;
    struct sigaction sa;
    memset(&it, 0, sizeof it);
    setitimer(which, &it, NULL);
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = SIG_IGN;
    sigaction(sig, &sa, NULL);
    if (which == ITIMER_PROF) rt_os_prof_h = NULL; else rt_os_wall_h = NULL;
}
static inline int rt_os_prof_start(uint32_t hz, rt_os_ctx_fn h) { return rt_os_arm(SIGPROF, ITIMER_PROF, hz, h, rt_os_thunk_prof); }
static inline void rt_os_prof_stop(void) { rt_os_disarm(SIGPROF, ITIMER_PROF); }
static inline int rt_os_wall_start(uint32_t hz, rt_os_ctx_fn h) { return rt_os_arm(SIGALRM, ITIMER_REAL, hz, h, rt_os_thunk_wall); }
static inline void rt_os_wall_stop(void) { rt_os_disarm(SIGALRM, ITIMER_REAL); }
/* The program counter of an interrupted context (x86-64 and aarch64; 0 elsewhere). */
// core: id=runtime.sys.rt_os_ctx_pc cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline uint64_t rt_os_ctx_pc(void* ctx) {
    ucontext_t* uc = (ucontext_t*)ctx;
    if (uc == NULL) return 0;
#if defined(__x86_64__)
    return (uint64_t)uc->uc_mcontext.gregs[REG_RIP];
#elif defined(__aarch64__)
    return (uint64_t)uc->uc_mcontext.pc;
#else
    return 0;
#endif
}
/* Walks the frame-pointer chain of an interrupted context into out[0..max): out[0] is the pc, then the return addresses,
   leaf first. Every frame pointer is checked against [sp, top of the stack) before it is read, so a frame pointer that a
   function without one left behind cannot fault. Returns the count (0 when unknown). */
// core: id=runtime.sys.rt_os_ctx_walk cost=On alloc=no syscalls=0 hot=none tune=profile build only: frame-pointer walk of an interrupted context, at most max entries; each fp is checked against [sp, stack top) before it is read
static inline int rt_os_ctx_walk(void* ctx, uint64_t* out, int max) {
    ucontext_t* uc = (ucontext_t*)ctx;
    uintptr_t pc, fp, sp, lo, hi;
    int n = 0;
    if (uc == NULL || max < 1) return 0;
#if defined(__x86_64__)
    pc = (uintptr_t)uc->uc_mcontext.gregs[REG_RIP];
    fp = (uintptr_t)uc->uc_mcontext.gregs[REG_RBP];
    sp = (uintptr_t)uc->uc_mcontext.gregs[REG_RSP];
#elif defined(__aarch64__)
    pc = (uintptr_t)uc->uc_mcontext.pc;
    fp = (uintptr_t)uc->uc_mcontext.regs[29];
    sp = (uintptr_t)uc->uc_mcontext.sp;
#else
    return 0;
#endif
    out[n++] = (uint64_t)pc;
    lo = rt_os_stack_lo;
    hi = rt_os_stack_hi;
    if (hi == 0 || sp < lo || sp >= hi) return n;
    while (n < max && fp >= sp && fp >= lo && fp <= hi && hi - fp >= 2 * sizeof(uintptr_t) && (fp & (sizeof(uintptr_t) - 1)) == 0) {
        uintptr_t next, ret;
        memcpy(&next, (const void*)fp, sizeof next);
        memcpy(&ret, (const void*)(fp + sizeof(uintptr_t)), sizeof ret);
        if (ret == 0) break;
        out[n++] = (uint64_t)ret;
        if (next <= fp) break;
        fp = next;
    }
    return n;
}
/* The native stack of the caller of the sampler (heap samples, lane 024): the registers are captured with getcontext and
   walked as a context. Two entries are dropped: this function's own pc and the pc in the sampler that called it (the
   sampler is noinline), so out[0] is the allocation's caller. At most max entries (max <= 32). */
// core: id=runtime.sys.rt_os_here_walk cost=On alloc=no syscalls=1 hot=none tune=profile build only: getcontext (glibc saves the signal mask with one rt_sigprocmask) then rt_os_ctx_walk; noinline, drops its own pc and the sampler's
static __attribute__((noinline)) int rt_os_here_walk(uint64_t* out, int max) {
    ucontext_t uc;
    uint64_t tmp[34];
    int n;
    if (max < 1 || max > 32) return 0;
    rt_os_stack_probe();
    if (getcontext(&uc) != 0) return 0;
    n = rt_os_ctx_walk(&uc, tmp, max + 2);
    if (n <= 2) return 0;
    memcpy(out, tmp + 2, (size_t)(n - 2) * sizeof(uint64_t));
    return n - 2;
}
#endif
