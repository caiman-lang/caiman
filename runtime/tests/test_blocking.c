/* Area blocking: bounded OS blocking thread pool (rt_blocking.h + os/{linux,macos,portable}/blocking.h).
   Tests pool concurrency, queue capacity refusal and immediate buffer free, deadline timeout and orphan cleanup
   (both descriptors closed and buffer freed once on scheduler thread), cancellation deferral while pending, exit
   with a running job, lazy thread creation, and worker signal masking. */
#include "harness.h"
#if defined(RT_OS_PORTABLE)
#include "../os/portable/blocking.h"
#elif defined(RT_OS_MACOS)
#include "../os/macos/blocking.h"
#else
#include "../os/linux/blocking.h"
#endif
#include "../rt_blocking.h"

#include <signal.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

static void sleep_us_posix(uint32_t us) {
    struct timespec ts;
    ts.tv_sec = (time_t)(us / 1000000u);
    ts.tv_nsec = (long)(us % 1000000u) * 1000L;
    while (nanosleep(&ts, &ts) == -1 && errno == EINTR) {}
}

#ifdef __linux__
static int read_proc_threads(void) {
    FILE* f = fopen("/proc/self/status", "r");
    char line[256];
    int n = -1;
    CHECK(f != NULL);
    while (fgets(line, sizeof line, f) != NULL) {
        if (strncmp(line, "Threads:", 8) == 0) {
            n = atoi(line + 8);
            break;
        }
    }
    fclose(f);
    CHECK(n > 0);
    return n;
}
#endif

static void run_in_child(void (*fn)(void)) {
    pid_t pid;
    int st = 0;
    fflush(stdout);
    fflush(stderr);
    pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        fn();
        _exit(0);
    }
    CHECK(waitpid(pid, &st, 0) == pid);
    if (!(WIFEXITED(st) && WEXITSTATUS(st) == 0)) {
        fprintf(stderr, "child failed: status=%d exit=%d sig=%d\n",
                st, WIFEXITED(st) ? WEXITSTATUS(st) : -1, WIFSIGNALED(st) ? WTERMSIG(st) : -1);
        exit(1);
    }
}

typedef struct {
    int idx;
    uint32_t sleep_us;
    uint8_t fill_byte;
    int has_buf;
    int out_val;
    int sig_term;
    int sig_usr1;
    int sig_prof;
    int notify_fd;
    uint8_t* buf_p;
    size_t buf_n;
} test_job_ctx;

static void job_worker_fn(void* arg) {
    test_job_ctx* c = (test_job_ctx*)arg;
    sigset_t m;
    if (c->notify_fd >= 0) {
        char b = 1;
        ssize_t w = write(c->notify_fd, &b, 1);
        (void)w;
    }
    if (pthread_sigmask(SIG_SETMASK, NULL, &m) == 0) {
        c->sig_term = sigismember(&m, SIGTERM) == 1;
        c->sig_usr1 = sigismember(&m, SIGUSR1) == 1;
        c->sig_prof = sigismember(&m, SIGPROF) == 1;
    }
    if (c->sleep_us > 0) sleep_us_posix(c->sleep_us);
    if (c->has_buf && c->buf_p != NULL) {
        for (size_t i = 0; i < c->buf_n; i++) c->buf_p[i] = c->fill_byte;
    }
    c->out_val = c->idx * 7 + 3;
}

typedef struct {
    int job_id;
    int rc;
    int prc;
    int64_t ret;
    uint64_t live_pre_free;
    uint64_t live_post_free;
    double submit_us;
    double finish_us;
} job_result;

static job_result g_res[32];

typedef struct {
    rt_fhdr h;
    int64_t ret;
    int idx;
    uint32_t sleep_us;
    int64_t deadline_ms;
    int has_buf;
    size_t buf_len;
    uint8_t fill_byte;
    int notify_fd;
    int job_id;
    rt_bytes buf;
    test_job_ctx* ctx;
} blk_frame;

static blk_frame* make_blk_frame(int idx, uint32_t sleep_us, int64_t deadline_ms, int has_buf, size_t buf_len, uint8_t fill_byte) {
    blk_frame* f = (blk_frame*)rt_frame_alloc(sizeof(blk_frame), 0, sizeof(blk_frame));
    memset(&f->ret, 0, sizeof(blk_frame) - sizeof(rt_fhdr));
    f->h.ret = &f->ret;
    f->h.retsz = sizeof f->ret;
    f->idx = idx;
    f->sleep_us = sleep_us;
    f->deadline_ms = deadline_ms;
    f->has_buf = has_buf;
    f->buf_len = buf_len;
    f->fill_byte = fill_byte;
    f->notify_fd = -1;
    f->job_id = -1;
    memset(&g_res[idx], 0, sizeof g_res[idx]);
    g_res[idx].job_id = -1;
    return f;
}

static int blk_step(rt_fhdr* hh) {
    blk_frame* f = (blk_frame*)hh;
    job_result* res = &g_res[f->idx];
    if (f->h.state == 0) {
        f->ctx = (test_job_ctx*)calloc(1, sizeof(test_job_ctx));
        CHECK(f->ctx != NULL);
        f->ctx->idx = f->idx;
        f->ctx->sleep_us = f->sleep_us;
        f->ctx->fill_byte = f->fill_byte;
        f->ctx->has_buf = f->has_buf;
        f->ctx->notify_fd = f->notify_fd;
        if (f->has_buf) {
            f->buf = rt_bytes_new((int64_t)f->buf_len);
            f->ctx->buf_p = f->buf.p;
            f->ctx->buf_n = (size_t)f->buf.n;
        }
        res->submit_us = t_now_us();
        res->rc = rt_blocking_submit(job_worker_fn, f->ctx, f->has_buf, &f->buf, f->deadline_ms, &f->job_id);
        res->job_id = f->job_id;
        if (res->rc == 1) {
            res->live_pre_free = rt_st_live;
            if (f->has_buf) {
                rt_bytes_free(f->buf);
                f->buf.p = NULL;
                f->buf.n = 0;
            }
            res->live_post_free = rt_st_live;
            free(f->ctx);
            f->ctx = NULL;
            res->finish_us = t_now_us();
            f->ret = -1;
            res->ret = -1;
            return RT_RET;
        }
        f->h.state = 1;
        return RT_SUSP;
    } else {
        rt_bytes out_b = { NULL, 0 };
        void* out_ctx = NULL;
        res->prc = rt_blocking_poll(f->job_id, &out_b, &out_ctx);
        if (res->prc == 2) return RT_SUSP;
        res->finish_us = t_now_us();
        if (res->prc == 0) {
            test_job_ctx* c = (test_job_ctx*)out_ctx;
            CHECK_EQ(c->out_val, f->idx * 7 + 3);
            CHECK_EQ(c->sig_term, 1);
            CHECK_EQ(c->sig_usr1, 1);
            CHECK_EQ(c->sig_prof, 1);
            if (f->has_buf) {
                CHECK_EQ(out_b.n, (int64_t)f->buf_len);
                for (size_t i = 0; i < f->buf_len; i++) CHECK_EQ(out_b.p[i], f->fill_byte);
                rt_bytes_free(out_b);
            }
            f->ret = c->out_val;
            res->ret = c->out_val;
            free(c);
            f->ctx = NULL;
        } else {
            f->ret = -2;
            res->ret = -2;
        }
        if (rt_forced(rt_cur)) {
            rt_begin_unwind();
            return RT_UNWOUND;
        }
        return RT_RET;
    }
}

/* Case 1: lazy thread creation (0 threads before first submit, +4 after), 16 jobs on 4 threads, signal mask. */
static void child_lazy_and_16_jobs(void) {
    uint64_t live0;
    int slots[16];
#ifdef __linux__
    int th_start = read_proc_threads();
#endif
    t_init();
    t_step = blk_step;
    live0 = rt_st_live;
#ifdef __linux__
    CHECK_EQ(read_proc_threads(), th_start);
#endif
    for (int i = 0; i < 16; i++) {
        blk_frame* f = make_blk_frame(i, 20000, 5000, 1, 64, (uint8_t)(i + 1));
        slots[i] = t_new_slot("j");
        rt_push_frame(rt_tasks[slots[i]], (rt_fhdr*)f);
        rt_enqueue(slots[i]);
    }
    rt_tasks[0]->status = ST_DONE;
    rt_dispatch(0);
    while (!rt_halted) {
        int me = rt_cur;
        int all_done = 1;
        if (rt_run_task(me) == STEP_FINISHED) {
            rt_tasks[me]->status = ST_DONE;
            rt_reclaim_all(me);
            for (int i = 0; i < 16; i++) {
                if (rt_tasks[slots[i]] != &rt_dead_task && rt_tasks[slots[i]]->status != ST_DONE) { all_done = 0; break; }
            }
            if (all_done) {
                rt_halted = 1;
                break;
            }
            rt_dispatch(me);
        }
    }
#ifdef __linux__
#ifdef __SANITIZE_THREAD__
    /* TSan spawns an internal helper thread on first pthread_create. */
    CHECK(read_proc_threads() >= th_start + 4);
#else
    CHECK_EQ(read_proc_threads(), th_start + 4);
#endif
    CHECK_EQ(rt_bpool_nworkers, 4);
#endif
    for (int i = 0; i < 16; i++) {
        CHECK_EQ(g_res[i].rc, 2);
        CHECK_EQ(g_res[i].prc, 0);
        CHECK_EQ(g_res[i].ret, i * 7 + 3);
    }
    CHECK_EQ(rt_st_live, live0);
    rt_exit(0);
}

/* Case 2: CAIMAN_POOL_THREADS=2, CAIMAN_POOL_QUEUE=4 -> 7th simultaneous submit refused immediately (<20ms) and buffer freed at once. */
static void child_queue_cap_refuses_7th(void) {
    uint64_t live0;
    int slots[7];
    int started[2];
    setenv("CAIMAN_POOL_THREADS", "2", 1);
    setenv("CAIMAN_POOL_QUEUE", "4", 1);
    CHECK(pipe(started) == 0);
    t_init();
    t_step = blk_step;
    live0 = rt_st_live;
    for (int i = 0; i < 7; i++) {
        blk_frame* f = make_blk_frame(i, i < 2 ? 250000 : 120000, 5000, 1, 128, (uint8_t)(0x40 + i));
        if (i < 2) f->notify_fd = started[1];
        slots[i] = t_new_slot("q");
        rt_push_frame(rt_tasks[slots[i]], (rt_fhdr*)f);
    }
    rt_tasks[0]->status = ST_DONE;

    /* Submit first 2 jobs and wait until both worker threads have popped them (so queue is empty before 4 queued jobs). */
    rt_enqueue(slots[1]);
    rt_cur = slots[0];
    CHECK_EQ(rt_run_task(slots[0]), STEP_SUSPENDED);
    CHECK_EQ(rt_cur, slots[1]);
    /* Keep a dummy ready task so slots[1]'s submit switches back to it without blocking in rt_poll_fds yet. */
    int gate = t_new_slot("gate");
    rt_enqueue(gate);
    CHECK_EQ(rt_run_task(slots[1]), STEP_SUSPENDED);
    CHECK_EQ(rt_cur, gate);
    for (int k = 0; k < 2; k++) {
        char ch;
        ssize_t n;
        do { n = read(started[0], &ch, 1); } while (n < 0 && errno == EINTR);
        CHECK_EQ(n, 1);
    }
    close(started[0]);
    close(started[1]);
    rt_tasks[gate]->status = ST_DONE;
    rt_reclaim_all(gate);

    /* Now both workers are busy; enqueue jobs 2..6 (4 queued + 7th refused). */
    for (int i = 2; i < 7; i++) rt_enqueue(slots[i]);
    rt_dispatch(gate);
    while (!rt_halted) {
        int me = rt_cur;
        int r = rt_run_task(me);
        if (me == slots[6]) {
            CHECK_EQ(r, STEP_FINISHED);
            CHECK_EQ(g_res[6].rc, 1);
            CHECK((g_res[6].finish_us - g_res[6].submit_us) < 20000.0);
            CHECK_EQ(g_res[6].live_post_free, g_res[6].live_pre_free - 1);
        }
        if (r == STEP_FINISHED) {
            int all_done = 1;
            rt_tasks[me]->status = ST_DONE;
            rt_reclaim_all(me);
            for (int i = 0; i < 7; i++) {
                if (rt_tasks[slots[i]] != &rt_dead_task && rt_tasks[slots[i]]->status != ST_DONE) { all_done = 0; break; }
            }
            if (all_done) {
                rt_halted = 1;
                break;
            }
            rt_dispatch(me);
        }
    }
    for (int i = 0; i < 6; i++) {
        CHECK_EQ(g_res[i].rc, 2);
        CHECK_EQ(g_res[i].prc, 0);
        CHECK_EQ(g_res[i].ret, i * 7 + 3);
    }
    CHECK_EQ(rt_st_live, live0);
    rt_exit(0);
}

/* Case 3: 300ms job with 50ms deadline wakes in [50ms, 250ms]; after worker finishes, orphan fds closed & buffer freed once. */
static void child_timeout_and_orphan_reap(void) {
    uint64_t live0;
    blk_frame* f0;
    blk_frame* f1;
    int s0, s1;
    int rfd, wfd, j0;
    struct stat st;
    setenv("CAIMAN_POOL_THREADS", "2", 1);
    t_init();
    t_step = blk_step;
    live0 = rt_st_live;
    f0 = make_blk_frame(0, 300000, 50, 1, 256, 0x7a);
    s0 = t_new_slot("orphan");
    rt_push_frame(rt_tasks[s0], (rt_fhdr*)f0);
    rt_tasks[0]->status = ST_DONE;
    rt_cur = s0;
    CHECK_EQ(rt_run_task(s0), STEP_SUSPENDED);
    j0 = g_res[0].job_id;
    CHECK(j0 >= 0);
    rfd = rt_bjobs[j0].pipe_r;
    wfd = rt_bjobs[j0].pipe_w;
    CHECK(rfd >= 0 && wfd >= 0);
    CHECK_EQ(rt_run_task(s0), STEP_FINISHED);
    CHECK_EQ(g_res[0].prc, 1);
    double dt_ms = (g_res[0].finish_us - g_res[0].submit_us) / 1000.0;
    CHECK(dt_ms >= 50.0 && dt_ms <= 250.0);
    CHECK_EQ(rt_blocking_pending(s0), 0);
    rt_tasks[s0]->status = ST_DONE;
    rt_reclaim_all(s0);

    /* Run a 450ms job on the second worker so the 300ms orphan finishes before reap runs on completion. */
    f1 = make_blk_frame(1, 450000, 5000, 0, 0, 0);
    s1 = t_new_slot("reaper");
    rt_push_frame(rt_tasks[s1], (rt_fhdr*)f1);
    rt_cur = s1;
    CHECK_EQ(rt_run_task(s1), STEP_SUSPENDED);
    CHECK_EQ(rt_run_task(s1), STEP_FINISHED);
    CHECK_EQ(g_res[1].prc, 0);
    rt_tasks[s1]->status = ST_DONE;
    rt_reclaim_all(s1);

    /* If scheduling jitter let f1 finish slightly early, run a short job until reap cleans up j0. */
    while (rt_bjobs[j0].in_use) {
        blk_frame* fw = make_blk_frame(2, 50000, 5000, 0, 0, 0);
        int sw = t_new_slot("wait");
        rt_push_frame(rt_tasks[sw], (rt_fhdr*)fw);
        rt_cur = sw;
        CHECK_EQ(rt_run_task(sw), STEP_SUSPENDED);
        CHECK_EQ(rt_run_task(sw), STEP_FINISHED);
        rt_tasks[sw]->status = ST_DONE;
        rt_reclaim_all(sw);
    }

    errno = 0;
    CHECK_EQ(fstat(rfd, &st), -1);
    CHECK_EQ(errno, EBADF);
    errno = 0;
    CHECK_EQ(fstat(wfd, &st), -1);
    CHECK_EQ(errno, EBADF);
    CHECK_EQ(rt_st_live, live0);
    rt_exit(0);
}

/* Mirrors cgen.rs's R-CAN-3 patch on rt_run_task so cancelled riverflows defer unwinding while a blocking job is pending. */
static int run_task_deferred(int me) {
    rt_task* t = rt_tasks[me];
    if (rt_forced(me) && !rt_blocking_pending(me)) {
        rt_begin_unwind();
    }
    for (;;) {
        int n = t->nframes;
        if (n == 0) return STEP_FINISHED;
        int r = rt_step_dispatch(t->frames[n - 1]);
        if (r == RT_UNWOUND) {
            t->nframes = 0;
            return STEP_FINISHED;
        }
        if (r == RT_RET) {
            t->nframes--;
            if (t->nframes == 0) return STEP_FINISHED;
            continue;
        }
        if (r == RT_SUSP) return STEP_SUSPENDED;
        return STEP_FINISHED;
    }
}

/* Case 4: cancelled riverflow holding moved buffer stays asleep until 150ms job completes, then unwinds cleanly. */
static void child_cancel_waits_for_completion(void) {
    uint64_t live0;
    blk_frame* f;
    int s, helper;
    t_init();
    t_step = blk_step;
    live0 = rt_st_live;
    f = make_blk_frame(3, 150000, 5000, 1, 256, 0x33);
    s = t_new_slot("canc");
    helper = t_new_slot("helper");
    rt_push_frame(rt_tasks[s], (rt_fhdr*)f);
    rt_tasks[0]->status = ST_DONE;

    rt_cur = s;
    rt_enqueue(helper);
    CHECK_EQ(run_task_deferred(s), STEP_SUSPENDED);
    CHECK_EQ(rt_cur, helper);
    CHECK_EQ(rt_blocking_pending(s), 1);

    /* Cancel `s` while the 150ms job is running! */
    rt_tasks[s]->cancelled = 1;
    rt_wake_cancelled(s);
    CHECK_EQ(rt_blocking_pending(s), 1);
    CHECK_EQ(rt_blocking_waiting(s), 1);
    rt_tasks[helper]->status = ST_DONE;
    rt_reclaim_all(helper);
    rt_dispatch(helper);

    /* `s` was woken by cancel: it must NOT unwind; its step calls rt_blocking_poll -> returns RT_SUSP and waits for 150ms job! */
    CHECK_EQ(rt_cur, s);
    CHECK(rt_forced(s) && rt_blocking_pending(s));
    CHECK_EQ(run_task_deferred(s), STEP_SUSPENDED);
    CHECK_EQ(rt_blocking_waiting(s), 0);
    CHECK_EQ(run_task_deferred(s), STEP_FINISHED);
    CHECK_EQ(g_res[3].prc, 0);
    CHECK((g_res[3].finish_us - g_res[3].submit_us) >= 130000.0);
    CHECK_EQ(rt_blocking_pending(s), 0);
    CHECK_EQ(rt_tasks[s]->unwinding, 1);
    rt_tasks[s]->status = ST_DONE;
    rt_reclaim_all(s);
    CHECK_EQ(rt_st_live, live0);
    rt_exit(0);
}

/* Case 5: rt_exit(0) with a job still running exits 0 with 0 sanitizer/LSan leaks. */
static void child_exit_with_running_job(void) {
    blk_frame* f;
    int s, helper;
    t_init();
    t_step = blk_step;
    f = make_blk_frame(4, 300000, 5000, 1, 256, 0x55);
    s = t_new_slot("runner");
    helper = t_new_slot("exiter");
    rt_push_frame(rt_tasks[s], (rt_fhdr*)f);
    rt_enqueue(helper);
    rt_cur = s;
    CHECK_EQ(run_task_deferred(s), STEP_SUSPENDED);
    CHECK_EQ(rt_cur, helper);
    /* Exit immediately while `s`'s 300ms job is still running on a worker thread. */
    rt_exit(0);
}

static void test_lazy_and_16_jobs(void) { run_in_child(child_lazy_and_16_jobs); }
static void test_queue_cap_refuses_7th(void) { run_in_child(child_queue_cap_refuses_7th); }
static void test_timeout_and_orphan_reap(void) { run_in_child(child_timeout_and_orphan_reap); }
static void test_cancel_waits_for_completion(void) { run_in_child(child_cancel_waits_for_completion); }
static void test_exit_with_running_job(void) { run_in_child(child_exit_with_running_job); }

int main(void) {
    RUN(test_lazy_and_16_jobs);
    RUN(test_queue_cap_refuses_7th);
    RUN(test_timeout_and_orphan_reap);
    RUN(test_cancel_waits_for_completion);
    RUN(test_exit_with_running_job);
    T_DONE();
}
