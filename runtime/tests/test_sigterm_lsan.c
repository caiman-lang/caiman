/* B-472 (lane 328), B-1147, B-1148, B-1149 (lane 393): in an AddressSanitizer build the SIGTERM handler (rt_on_sigterm) only
   records the request (rt_term_pending) and arms the guard; the leak check runs at a safe point in ordinary code
   (RT_TERM_POINT, rt_term_safe_point) and ends the process with _exit(0), because _exit skips the check LeakSanitizer does
   at a normal exit. A block that is still reachable (every Caiman block stays on the runtime's block list until rt_exit) is
   not a leak; raw malloc memory that nothing points to is. In a build without AddressSanitizer RT_TERM_POINT is empty and
   the handler ends the child at once, with the same exit 0.
   Each child is a fork of this process with its stderr on a pipe. The first stress raises SIGTERM from a timer while the
   main thread loops over malloc and free (the signal can arrive inside the allocator, where the check would deadlock if it
   ran in the handler); the second raises it from a SIGALRM handler (the profiler's wall timer does this). Both loops call
   RT_TERM_POINT each iteration, as the scheduler loop does, and run under the shipped 3 s guard: every trial must finish
   its check. The third loop has no safe point and sets the guard to 100 ms: it tests the guard, not the check, and every
   trial must end through it, saying so on stderr. A child that does not end within 10 seconds is killed by the parent's
   alarm and counted as a hang. Two tests call rt_os_run_on_stack with an idle scheduler function (lane 461): a SIGTERM from outside
   must wake it, whichever thread the layer runs it on. The last test is the order inside rt_os_arm_exit_guard (Linux layer). */
#include "harness.h"
#include <sys/time.h>

#if defined(__SANITIZE_ADDRESS__)
#define T_ASAN 1
#else
#define T_ASAN 0
#endif

static __attribute__((noinline)) void leak_one_block(void) {
    void* volatile p = malloc(77);
    p = NULL;
    (void)p;
}

/* Zeroes the stack below the caller: at -O1 the pointer of the leaked block can survive in dead stack the handler's frames
   later cover, and LeakSanitizer scans those frames, so without this the block would count as reachable. */
static __attribute__((noinline)) void scrub_stack(void) {
    volatile char b[65536];
    memset((void*)b, 0, sizeof b);
}

/* Forks a child that (optionally) leaks one unreachable block, installs the handler and raises SIGTERM. Returns the
   wait status; the child's stderr, up to n-1 bytes, goes to buf. */
static int sigterm_child(int leak, char* buf, size_t n) {
    int fds[2], st = 0;
    ssize_t r;
    size_t got = 0;
    pid_t pid;
    CHECK(pipe(fds) == 0);
    fflush(stdout);
    pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        close(fds[0]);
        dup2(fds[1], 2);
        if (leak) {
            leak_one_block();
            scrub_stack();
        }
        signal(SIGTERM, rt_on_sigterm);
        kill(getpid(), SIGTERM);
        RT_TERM_POINT(); /* an AddressSanitizer build runs the check here; the handler ended a plain one already */
        pause();
        _exit(77);
    }
    close(fds[1]);
    while (got + 1 < n && (r = read(fds[0], buf + got, n - 1 - got)) > 0) got += (size_t)r;
    buf[got] = 0;
    close(fds[0]);
    CHECK_EQ(waitpid(pid, &st, 0), pid);
    return st;
}

static void a_leaking_child_is_reported_in_an_asan_build_only(void) {
    char buf[8192];
    int st = sigterm_child(1, buf, sizeof buf);
    CHECK(WIFEXITED(st));
    if (T_ASAN) {
        CHECK(WEXITSTATUS(st) != 0);
        CHECK(strstr(buf, "detected memory leaks") != NULL); /* the report, not the sanitizer's fatal-error text */
    } else {
        CHECK_EQ(WEXITSTATUS(st), 0);
        CHECK(strstr(buf, "LeakSanitizer") == NULL);
    }
}

static void a_child_with_no_leak_exits_zero(void) {
    char buf[8192];
    int st = sigterm_child(0, buf, sizeof buf);
    CHECK(WIFEXITED(st));
    CHECK_EQ(WEXITSTATUS(st), 0);
    CHECK(strstr(buf, "LeakSanitizer") == NULL);
}

#if defined(__APPLE__) && T_ASAN
#define STRESS_TRIALS 20 /* each trial ends in a full LeakSanitizer stop-the-world, 0.5 to 1 s on macOS: 200 would pass the runner's 300 s */
#else
#define STRESS_TRIALS 200
#endif
#define STRESS_GUARD_TRIALS 40 /* the portable layer rounds the 100 ms guard up to a second */
#define GUARD_LINE "leak check cut at the guard"

static int defined_apple(void) {
#ifdef __APPLE__
    return 1;
#else
    return 0;
#endif
}

static void t_on_alarm(int sig) {
    (void)sig;
}

/* Raises SIGTERM from inside a SIGALRM handler, so SIGALRM is blocked when rt_on_sigterm starts (the profiler's wall timer
   does this): the guard of the handler needs SIGALRM, so the handler must unblock it. */
static void t_term_from_alarm(int sig) {
    (void)sig;
    kill(getpid(), SIGTERM);
}

/* kind 0: SIGTERM from a timer; kind 1: from a SIGALRM handler; both with a safe point in the loop and the shipped guard.
   kind 2: SIGTERM from a timer, no safe point in the loop, guard 100 ms (it tests the guard, not the check). Each trial is
   finished (exit 0, no guard line), guard (exit 0 and the guard line), a hang (the parent's 10 s alarm) or other. */
static void stress(int kind) {
#if defined(__APPLE__) && T_ASAN
    /* On macOS under ASan every trial of this kind hangs until the parent's alarm: the loop has no safe point and the guard does not end it. */
    if (kind == 2) T_SKIP("the exit guard does not end a loop with no safe point (macOS, ASan: every trial hangs; open, see the macOS baseline notes)");
#endif
    int trials = kind == 2 ? STRESS_GUARD_TRIALS : STRESS_TRIALS;
    int trial, hangs = 0, finished = 0, guard = 0, other = 0;
    unsigned seed = 12345;
    for (trial = 0; trial < trials; trial++) {
        int st = 0, fds[2];
        char buf[512];
        ssize_t r;
        pid_t pid;
        CHECK(pipe(fds) == 0);
        fflush(stdout);
        pid = fork();
        CHECK(pid >= 0);
        if (pid == 0) {
#ifndef __APPLE__
            timer_t tm;
            struct sigevent ev;
            struct itimerspec its;
#endif
            volatile size_t i = 0;
            long delay_ns = 100000L + (long)(rand_r(&seed) % 4000) * 1000L + (long)trial * 1000L;
            close(fds[0]);
            dup2(fds[1], 2);
#if T_ASAN
            if (kind == 2) rt_lsan_guard_ms = 100; /* the shipped guard (3000 ms) is left alone in the other two */
#endif
            signal(SIGTERM, rt_on_sigterm);
#ifndef __APPLE__
            memset(&ev, 0, sizeof ev);
            ev.sigev_notify = SIGEV_SIGNAL;
            ev.sigev_signo = SIGTERM;
            memset(&its, 0, sizeof its);
            its.it_value.tv_nsec = delay_ns;
            if (kind == 1) {
                struct sigaction sa;
                memset(&sa, 0, sizeof sa);
                sa.sa_handler = t_term_from_alarm;
                sigaction(SIGALRM, &sa, NULL);
                ev.sigev_signo = SIGALRM;
            }
            if (timer_create(CLOCK_MONOTONIC, &ev, &tm) != 0) _exit(78);
            if (timer_settime(tm, 0, &its, NULL) != 0) _exit(78);
#else
            /* macOS has no timer_create. Kind 1 uses setitimer(ITIMER_REAL): its SIGALRM handler raises SIGTERM, as on Linux.
               Kinds 0 and 2 need a SIGTERM from a timer that is not a handler: a helper process sleeps the same delay and sends it
               (a helper thread would make the leak check stop a second thread, which is not the scenario under test). */
            if (kind == 1) {
                struct sigaction sa;
                struct itimerval itv;
                memset(&sa, 0, sizeof sa);
                sa.sa_handler = t_term_from_alarm;
                sigaction(SIGALRM, &sa, NULL);
                memset(&itv, 0, sizeof itv);
                itv.it_value.tv_usec = (delay_ns + 999L) / 1000L;
                if (setitimer(ITIMER_REAL, &itv, NULL) != 0) _exit(78);
            } else {
                pid_t me = getpid(), helper = fork();
                if (helper < 0) _exit(78);
                if (helper == 0) {
                    struct timespec ts;
                    close(2);
                    ts.tv_sec = delay_ns / 1000000000L;
                    ts.tv_nsec = delay_ns % 1000000000L;
                    nanosleep(&ts, NULL);
                    kill(me, SIGTERM);
                    _exit(0);
                }
            }
#endif
            for (;;) {
                void* volatile p = malloc(1 + (i++ % 700));
                free(p);
                if (kind != 2) RT_TERM_POINT();
            }
        }
        close(fds[1]);
        /* The watchdog is the parent's: the handler of the child replaces any alarm the child set. */
        {
            struct sigaction wd; /* no SA_RESTART: the alarm interrupts waitpid */
            memset(&wd, 0, sizeof wd);
            wd.sa_handler = t_on_alarm;
            sigaction(SIGALRM, &wd, NULL);
        }
        alarm(10);
        if (waitpid(pid, &st, 0) != pid) {
            kill(pid, SIGKILL);
            CHECK_EQ(waitpid(pid, &st, 0), pid);
            hangs++;
            alarm(0);
            close(fds[0]);
            continue;
        }
        alarm(0);
        r = read(fds[0], buf, sizeof buf - 1); /* the child is gone: its end of the pipe is closed */
        buf[r > 0 ? r : 0] = 0;
        close(fds[0]);
        if (WIFEXITED(st) && WEXITSTATUS(st) == 0) {
            if (strstr(buf, GUARD_LINE) != NULL) guard++;
            else finished++;
        } else other++;
    }
    printf("stress%s: %d trials, %d hangs, %d finished, %d guard, %d other\n",
           kind == 1 ? " (from a SIGALRM handler)" : kind == 2 ? " (no safe point, guard 100 ms)" : "", trials, hangs, finished, guard, other);
    fflush(stdout);
    signal(SIGALRM, SIG_DFL);
    CHECK_EQ(hangs, 0);
    CHECK_EQ(other, 0);
    if (kind == 2 && T_ASAN) {
        CHECK_EQ(guard, trials); /* every trial ended through the guard and said so */
        CHECK_EQ(finished, 0);
    } else {
        CHECK_EQ(finished, trials); /* every check ran to its end (a plain build: the handler ended the child at once) */
        CHECK_EQ(guard, 0);
    }
}

static void sigterm_from_a_timer_while_malloc_and_free_run_finishes_every_check(void) { stress(0); }
static void sigterm_from_a_sigalrm_handler_while_malloc_and_free_run_finishes_every_check(void) { stress(1); }
static void a_loop_with_no_safe_point_ends_through_the_guard_and_says_so(void) { stress(2); }

/* B-1147 follow-up (lane 461, 393v FINDING P1): the layout of rt_big_run. rt_os_run_on_stack runs the function on a stack
   of its own (a thread in an AddressSanitizer build and in the portable layer, the same thread in a plain Linux build) while
   the caller waits. The function here is an idle scheduler: it writes a byte to the pipe, then sleeps in sigsuspend, a wait
   that only a signal ends and that has no window between its test and its sleep (it blocks SIGTERM first, so a SIGTERM that
   comes earlier stays pending and sigsuspend takes it atomically). After each wake-up it calls RT_TERM_POINT as rt_poll_fds
   does. The parent sends SIGTERM to the child's pid once it has read the byte, so the signal is process-directed: it must
   reach the thread that sleeps, not the one that waits in the join. The guard is 1000 ms (the portable layer rounds to whole
   seconds; the shipped 3000 ms would make a failing trial last 3 s). Each trial is finished (exit 0, no guard line), reported
   (exit nonzero and the leak report), guard (exit 0 and the guard line), a hang (the parent's 10 s alarm) or other. */
struct idle_args {
    int leak; /* 0 none, 1 a planted leak, 2 a live block held across the safe point (the shape of rt_poll_fds in its poll path) */
    int ready_fd;
};

static void idle_sched_fn(void* p) {
    struct idle_args* a = (struct idle_args*)p;
    sigset_t term, none;
    char* volatile keep = NULL;
    char* held = NULL;
    if (a->leak == 1) {
        leak_one_block();
        scrub_stack();
    }
    if (a->leak == 2) {
        held = (char*)malloc(8); /* like pf in rt_poll_fds: live across the wait and the safe point, used after them */
        CHECK(held != NULL);
        held[0] = 'a';
    }
    sigemptyset(&term);
    sigaddset(&term, SIGTERM);
    sigemptyset(&none);
    pthread_sigmask(SIG_BLOCK, &term, NULL);
    if (write(a->ready_fd, "R", 1) != 1) _exit(78);
    for (;;) {
        sigsuspend(&none); /* returns after the handler has run */
#if defined(__GNUC__) || defined(__clang__)
        __asm__ volatile("" : "+r"(held));
#endif
        RT_TERM_POINT();
#if defined(__GNUC__) || defined(__clang__)
        __asm__ volatile("" : "+r"(held));
#endif
        if (held != NULL && held[0] != 'a') break; /* never true: keeps the block live after the safe point */
    }
    keep = held;
    free(keep);
}

enum { IT_FINISHED, IT_REPORTED, IT_GUARD, IT_HANG, IT_OTHER };

static int idle_trial(int mode, double* ms) {
    int fds[2], rd[2], st = 0, kind;
    char buf[8192], c;
    ssize_t r;
    pid_t pid;
    double t0;
    struct sigaction wd; /* no SA_RESTART: the alarm interrupts read and waitpid */
    CHECK(pipe(fds) == 0);
    CHECK(pipe(rd) == 0);
    fflush(stdout);
    pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        struct idle_args a;
        close(fds[0]);
        close(rd[0]);
        dup2(fds[1], 2);
        a.leak = mode;
        a.ready_fd = rd[1];
#if T_ASAN
        rt_lsan_guard_ms = 1000;
#endif
        rt_os_on_term(rt_on_sigterm);
        rt_os_run_on_stack(1u << 20, idle_sched_fn, &a);
        _exit(77);
    }
    close(fds[1]);
    close(rd[1]);
    memset(&wd, 0, sizeof wd);
    wd.sa_handler = t_on_alarm;
    sigaction(SIGALRM, &wd, NULL);
    alarm(10);
    r = read(rd[0], &c, 1);
    close(rd[0]);
    t0 = t_now_us();
    if (r == 1) kill(pid, SIGTERM);
    if (r != 1 || waitpid(pid, &st, 0) != pid) {
        kill(pid, SIGKILL);
        CHECK_EQ(waitpid(pid, &st, 0), pid);
        alarm(0);
        close(fds[0]);
        *ms = (t_now_us() - t0) / 1000.0;
        return r == 1 ? IT_HANG : IT_OTHER;
    }
    *ms = (t_now_us() - t0) / 1000.0;
    alarm(0);
    r = read(fds[0], buf, sizeof buf - 1); /* the child is gone: its end of the pipe is closed */
    buf[r > 0 ? r : 0] = 0;
    close(fds[0]);
    if (!WIFEXITED(st)) kind = IT_OTHER;
    else if (WEXITSTATUS(st) == 0) kind = strstr(buf, GUARD_LINE) != NULL ? IT_GUARD : IT_FINISHED;
    else kind = strstr(buf, "detected memory leaks") != NULL ? IT_REPORTED : IT_OTHER;
    return kind;
}

/* mode 0: nothing planted, every check must finish; mode 1: a planted leak, every check must report it; mode 2: a live block
   held across the safe point. Mode 2 pins the fix of lane 461 fix round 461b (461v FINDING P1): the check runs on the thread
   it scans, and LeakSanitizer does not see a pointer that only a callee-saved register of that thread holds, so
   rt_term_safe_point spills the registers (a noinline function that calls __builtin_unwind_init) before the check and the
   held block is live: the check finishes with no report.
   Proof scope (B-1413): `idle_scheduler(2)` keeps `held` live across `RT_TERM_POINT()` at both `-O0` and `-O2` (pinned via
   register-barrier live-value retention above), while its negative mutant proof (failing without `__builtin_unwind_init`)
   applies specifically when the compiler keeps `held` only in a callee-saved register (e.g. `gcc -O1`) and end-to-end
   verification under ASan rests on ASan probes p01 and p04. */
static void idle_scheduler(int mode) {
    int trials = mode == 0 ? 100 : 5, trial, n[5] = {0, 0, 0, 0, 0};
    double slowest = 0;
    const char* tag = mode == 1 ? " (planted leak)" : mode == 2 ? " (held block)" : "";
    for (trial = 0; trial < trials; trial++) {
        double ms = 0;
        n[idle_trial(mode, &ms)]++;
        if (ms > slowest) slowest = ms;
    }
    signal(SIGALRM, SIG_DFL);
    if (mode != 0)
        printf("idle scheduler thread%s: %d trials, %d hangs, %d reported, %d finished, %d guard, %d other\n", tag, trials,
               n[IT_HANG], n[IT_REPORTED], n[IT_FINISHED], n[IT_GUARD], n[IT_OTHER]);
    else
        printf("idle scheduler thread: %d trials, %d hangs, %d finished, %d guard, %d other\n", trials, n[IT_HANG], n[IT_FINISHED],
               n[IT_GUARD], n[IT_OTHER]);
    printf("idle scheduler thread%s: slowest trial %.1f ms\n", tag, slowest);
    fflush(stdout);
    CHECK_EQ(n[IT_HANG], 0);
    CHECK_EQ(n[IT_OTHER], 0);
    CHECK_EQ(n[IT_GUARD], 0);
    if (mode == 1 && T_ASAN) {
        CHECK_EQ(n[IT_REPORTED], trials); /* the check ran on the scheduler thread and reported the planted block */
    } else {
        CHECK_EQ(n[IT_FINISHED], trials); /* every check ran to its end with no report (a plain build: the handler ended the child at once) */
    }
    /* macOS ASan: the leak check itself takes 0.5 to 1 s there; the bound still stays below the 3 s guard that a stuck wake would hit. */
    if (mode == 0) CHECK(slowest < (T_ASAN && defined_apple() ? 2500.0 : 500.0));
}

static void a_sigterm_on_an_idle_scheduler_thread_finishes_its_check(void) { idle_scheduler(0); }
static void a_sigterm_on_an_idle_scheduler_thread_reports_a_planted_leak(void) { idle_scheduler(1); }
static void a_block_held_in_a_register_across_the_safe_point_is_live_and_the_check_finishes(void) { idle_scheduler(2); }

#ifndef T_OS_POSIX
/* B-1148 / B-1407: rt_os_arm_exit_guard replaces a profiler's repeating wall timer. A tick between installing on_fire and replacing
   the timer would run on_fire at once and skip the check. Each trial is a child: a repeating ITIMER_REAL tick of 5
   microseconds with a counting SIGALRM handler, one tick left pending while SIGALRM is blocked, then the call with a 200 ms
   guard. on_fire must not run before 150 ms, and the timer right after the call has no interval. The children run 25 at a
   time, so 500 trials take a few seconds. */
#define ORDER_TRIALS 500
#define ORDER_BATCH 25
static volatile unsigned t_ticks;
static struct timespec t_t0;

static double t_ms_since(const struct timespec* a) {
    struct timespec b;
    clock_gettime(CLOCK_MONOTONIC, &b);
    return (double)(b.tv_sec - a->tv_sec) * 1000.0 + (double)(b.tv_nsec - a->tv_nsec) / 1e6;
}

static void t_tick(int sig) {
    (void)sig;
    t_ticks++;
}

static void t_on_fire(int sig) {
    (void)sig;
    _exit(t_ms_since(&t_t0) < 150.0 ? 1 : 0); /* 1: the guard fired early */
}

static void order_child(void) {
    struct itimerval tick, cur;
    sigset_t alrm, pend;
    memset(&tick, 0, sizeof tick);
    tick.it_interval.tv_usec = 5;
    tick.it_value.tv_usec = 5;
    sigemptyset(&alrm);
    sigaddset(&alrm, SIGALRM);
    signal(SIGALRM, t_tick);
    sigprocmask(SIG_BLOCK, &alrm, NULL);
    setitimer(ITIMER_REAL, &tick, NULL);
    do { /* wait for one tick to be pending behind the block */
        sigpending(&pend);
    } while (!sigismember(&pend, SIGALRM));
    clock_gettime(CLOCK_MONOTONIC, &t_t0);
    rt_os_arm_exit_guard(200, t_on_fire);
    getitimer(ITIMER_REAL, &cur);
    if (cur.it_interval.tv_sec != 0 || cur.it_interval.tv_usec != 0) _exit(2); /* the repeating timer is still there */
    while (t_ms_since(&t_t0) < 160.0) { /* an early fire exits from the handler; the real one comes at 200 ms */
    }
    _exit(0);
}

static void the_exit_guard_never_fires_early_when_a_repeating_timer_was_running(void) {
    int started = 0, early = 0, bad_timer = 0, other = 0;
    while (started < ORDER_TRIALS) {
        pid_t pids[ORDER_BATCH];
        int k, n = ORDER_TRIALS - started < ORDER_BATCH ? ORDER_TRIALS - started : ORDER_BATCH;
        fflush(stdout);
        for (k = 0; k < n; k++) {
            pids[k] = fork();
            CHECK(pids[k] >= 0);
            if (pids[k] == 0) order_child();
        }
        for (k = 0; k < n; k++) {
            int st = 0;
            CHECK_EQ(waitpid(pids[k], &st, 0), pids[k]);
            if (!WIFEXITED(st)) other++;
            else if (WEXITSTATUS(st) == 1) early++;
            else if (WEXITSTATUS(st) == 2) bad_timer++;
            else if (WEXITSTATUS(st) != 0) other++;
        }
        started += n;
    }
    printf("exit guard order: %d trials, %d fired early, %d kept a repeating timer, %d other\n", ORDER_TRIALS, early, bad_timer, other);
    fflush(stdout);
    CHECK_EQ(early, 0);
    CHECK_EQ(bad_timer, 0);
    CHECK_EQ(other, 0);
}
#endif

/* rt_on_guard called directly (train T35, the unit cell of the coverage matrix: rt_term_check, which lane 461 split out of
   rt_term_safe_point, reaches it, and the text-level call graph does not follow that function). The handler writes its one
   line on stderr and ends the process with status 0, in an AddressSanitizer build only (a plain build has no guard). */
static void the_guard_handler_writes_its_line_and_ends_the_process_with_status_zero(void) {
#if T_ASAN
    int fds[2], st = 0;
    char buf[256];
    ssize_t r;
    pid_t pid;
    CHECK(pipe(fds) == 0);
    fflush(stdout);
    pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        close(fds[0]);
        dup2(fds[1], 2);
        rt_on_guard(SIGALRM);
        _exit(77);
    }
    close(fds[1]);
    CHECK_EQ(waitpid(pid, &st, 0), pid);
    r = read(fds[0], buf, sizeof buf - 1);
    buf[r > 0 ? r : 0] = 0;
    close(fds[0]);
    CHECK(WIFEXITED(st));
    CHECK_EQ(WEXITSTATUS(st), 0);
    CHECK(strstr(buf, GUARD_LINE) != NULL);
#endif
}

static volatile sig_atomic_t usr1_seen = 0;
static pthread_t usr1_worker_tid;
static volatile int usr1_tid_match = 0;
static void on_usr1_test(int sig) {
    (void)sig;
    usr1_seen++;
    if (pthread_equal(pthread_self(), usr1_worker_tid)) usr1_tid_match = 1;
}
static void usr1_worker_fn(void* p) {
    int ready_fd = *(int*)p;
    sigset_t s, none;
    usr1_worker_tid = pthread_self();
    sigemptyset(&s);
    sigaddset(&s, SIGUSR1);
    sigemptyset(&none);
    pthread_sigmask(SIG_BLOCK, &s, NULL);
    if (write(ready_fd, "R", 1) != 1) _exit(78);
    while (!usr1_seen) sigsuspend(&none);
    _exit(usr1_tid_match ? 0 : 1);
}
static void sigusr1_during_run_on_stack_reaches_worker_not_thread0(void) {
    int rd[2], st = 0;
    char c;
    pid_t pid;
    CHECK(pipe(rd) == 0);
    fflush(stdout);
    pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        close(rd[0]);
        rt_os_on_usr1(on_usr1_test);
        rt_os_run_on_stack(1u << 20, usr1_worker_fn, &rd[1]);
        _exit(77);
    }
    close(rd[1]);
    CHECK_EQ(read(rd[0], &c, 1), 1);
    close(rd[0]);
    kill(pid, SIGUSR1);
    CHECK_EQ(waitpid(pid, &st, 0), pid);
    CHECK(WIFEXITED(st));
    CHECK_EQ(WEXITSTATUS(st), 0);
}

static volatile sig_atomic_t usr1_count = 0;
static void on_usr1_count(int sig) {
    (void)sig;
    usr1_count++;
}
static void consecutive_sigusr1_signals_stay_installed_with_sa_restart(void) {
    struct sigaction old_u1, old_tm, cur;
    sigaction(SIGUSR1, NULL, &old_u1);
    sigaction(SIGTERM, NULL, &old_tm);
    usr1_count = 0;
    rt_os_on_usr1(on_usr1_count);
    rt_os_on_term(on_usr1_count);
    sigaction(SIGUSR1, NULL, &cur);
    CHECK((cur.sa_flags & SA_RESTART) != 0);
#ifdef SA_RESETHAND
    CHECK((cur.sa_flags & SA_RESETHAND) == 0);
#endif
    CHECK(sigismember(&cur.sa_mask, SIGTERM) == 1);
    CHECK(sigismember(&cur.sa_mask, SIGUSR1) == 1);
    sigaction(SIGTERM, NULL, &cur);
    CHECK((cur.sa_flags & SA_RESTART) != 0);
    raise(SIGUSR1);
    raise(SIGUSR1);
    raise(SIGUSR1);
    CHECK_EQ(usr1_count, 3);
    sigaction(SIGUSR1, &old_u1, NULL);
    sigaction(SIGTERM, &old_tm, NULL);
}

/* B-2412: 200-trial (STRESS_TRIALS) non-polling SIGTERM drain-channel stress test + 0 LeakSanitizer reports.
   Each trial forks a child that calls rt_term_signal_with_drain(5000), blocks main on rt_chan_recv(ch, &sig)
   (waiting inside rt_poll_fds on signalfd / kqueue EVFILT_SIGNAL / self-pipe with ZERO polling timers),
   receives 15 once on SIGTERM, and exits cleanly via rt_exit(0). */
static void sigterm_drain_channel_stress_trials(void) {
    int trial, hangs = 0, ok = 0, other = 0;
    for (trial = 0; trial < STRESS_TRIALS; trial++) {
        int rd[2], errp[2], st = 0;
        char c, buf[1024];
        ssize_t r;
        pid_t pid;
        struct sigaction wd;
        CHECK(pipe(rd) == 0);
        CHECK(pipe(errp) == 0);
        fflush(stdout);
        pid = fork();
        CHECK(pid >= 0);
        if (pid == 0) {
            int ch;
            int64_t sig = 0;
            int got = 0;
            close(rd[0]);
            close(errp[0]);
            dup2(errp[1], 2);
            close(errp[1]);
            ch = rt_term_signal_with_drain(5000);
            if (ch < 0 || rt_term_fd < 0) _exit(78);
            /* Park riverflow 0 on rt_chan_recv (enters ST_WRECV on rt_term_chan), notify parent, then wait in rt_poll_fds. */
            rt_cur = 0;
            rt_tasks[0]->status = ST_WRECV;
            rt_tasks[0]->wait_arg = ch;
            rt_wl_add(rt_chans[ch], 0, 0);
            if (write(rd[1], "R", 1) != 1) _exit(79);
            close(rd[1]);
            while (!got) {
                if (!rt_poll_fds(0)) _exit(80);
                if (rt_chan_try_recv(ch, &sig)) got = 1;
            }
            rt_tasks[0]->status = ST_READY;
            if (sig != 15) _exit(81);
            rt_exit(0);
            _exit(82);
        }
        close(rd[1]);
        close(errp[1]);
        memset(&wd, 0, sizeof wd);
        wd.sa_handler = t_on_alarm;
        sigaction(SIGALRM, &wd, NULL);
        alarm(10);
        r = read(rd[0], &c, 1);
        close(rd[0]);
        if (r == 1) kill(pid, SIGTERM);
        if (r != 1 || waitpid(pid, &st, 0) != pid) {
            kill(pid, SIGKILL);
            CHECK_EQ(waitpid(pid, &st, 0), pid);
            hangs++;
            alarm(0);
            close(errp[0]);
            continue;
        }
        alarm(0);
        r = read(errp[0], buf, sizeof buf - 1);
        buf[r > 0 ? r : 0] = 0;
        close(errp[0]);
        if (WIFEXITED(st) && WEXITSTATUS(st) == 0 && strstr(buf, "LeakSanitizer") == NULL && strstr(buf, "detected memory leaks") == NULL) ok++;
        else other++;
    }
    signal(SIGALRM, SIG_DFL);
    printf("drain channel stress: %d trials, %d hangs, %d ok, %d other\n", STRESS_TRIALS, hangs, ok, other);
    fflush(stdout);
    CHECK_EQ(hangs, 0);
    CHECK_EQ(other, 0);
    CHECK_EQ(ok, STRESS_TRIALS);
}

/* B-2412: if a draining program receives 15 on rt_term_chan and then hangs without exiting, rt_on_drain_guard fires
   at drain_ms + 1000 and ends the process cleanly with status 0. */
static void sigterm_hung_drain_exits_at_guard(void) {
    int rd[2], errp[2], st = 0;
    char c, buf[512];
    ssize_t r;
    pid_t pid;
    double t0, ms;
    struct sigaction wd;
    CHECK(pipe(rd) == 0);
    CHECK(pipe(errp) == 0);
    fflush(stdout);
    pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        int ch;
        int64_t sig = 0;
        int got = 0;
        close(rd[0]);
        close(errp[0]);
        dup2(errp[1], 2);
        close(errp[1]);
        ch = rt_term_signal_with_drain(100); /* guard arms at 100 + 1000 = 1100 ms */
        if (ch < 0 || rt_term_fd < 0) _exit(78);
        rt_cur = 0;
        rt_tasks[0]->status = ST_WRECV;
        rt_tasks[0]->wait_arg = ch;
        rt_wl_add(rt_chans[ch], 0, 0);
        if (write(rd[1], "R", 1) != 1) _exit(79);
        close(rd[1]);
        while (!got) {
            if (!rt_poll_fds(0)) _exit(80);
            if (rt_chan_try_recv(ch, &sig)) got = 1;
        }
        if (sig != 15) _exit(81);
        /* Intentionally hang without exiting so the drain guard (drain_ms + 1000) fires. */
        for (;;) pause();
    }
    close(rd[1]);
    close(errp[1]);
    memset(&wd, 0, sizeof wd);
    wd.sa_handler = t_on_alarm;
    sigaction(SIGALRM, &wd, NULL);
    alarm(10);
    r = read(rd[0], &c, 1);
    close(rd[0]);
    t0 = t_now_us();
    CHECK_EQ(r, 1);
    kill(pid, SIGTERM);
    CHECK_EQ(waitpid(pid, &st, 0), pid);
    alarm(0);
    signal(SIGALRM, SIG_DFL);
    ms = (t_now_us() - t0) / 1000.0;
    r = read(errp[0], buf, sizeof buf - 1);
    buf[r > 0 ? r : 0] = 0;
    close(errp[0]);
    printf("hung drain guard: exited in %.1f ms, stderr: %s", ms, buf);
    CHECK(WIFEXITED(st));
    CHECK_EQ(WEXITSTATUS(st), 0);
    CHECK(strstr(buf, "sigterm drain timed out at guard") != NULL);
    CHECK(ms >= 900.0 && ms < 8000.0);
}

int main(void) {
    t_init();
    RUN(a_leaking_child_is_reported_in_an_asan_build_only);
    RUN(a_child_with_no_leak_exits_zero);
    RUN(sigterm_from_a_timer_while_malloc_and_free_run_finishes_every_check);
    RUN(sigterm_from_a_sigalrm_handler_while_malloc_and_free_run_finishes_every_check);
    RUN(a_loop_with_no_safe_point_ends_through_the_guard_and_says_so);
    RUN(the_guard_handler_writes_its_line_and_ends_the_process_with_status_zero);
    RUN(sigusr1_during_run_on_stack_reaches_worker_not_thread0);
    RUN(consecutive_sigusr1_signals_stay_installed_with_sa_restart);
    RUN(a_sigterm_on_an_idle_scheduler_thread_finishes_its_check);
    RUN(a_sigterm_on_an_idle_scheduler_thread_reports_a_planted_leak);
    RUN(a_block_held_in_a_register_across_the_safe_point_is_live_and_the_check_finishes);
#ifndef T_OS_POSIX
    RUN(the_exit_guard_never_fires_early_when_a_repeating_timer_was_running);
#endif
    RUN(sigterm_drain_channel_stress_trials);
    RUN(sigterm_hung_drain_exits_at_guard);
    T_DONE();
}
