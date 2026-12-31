// area: blocking: bounded OS thread pool for @foreign(blocking: true, deadline: ms) calls (FFI stage F3)
// Embedded only when a program declares at least one blocking @foreign function (not listed in runtime/rt.h).
#define RT_BP_MAX_THREADS 64
#define RT_BP_MAX_QUEUE 64
#define RT_BP_MAX_JOBS (RT_BP_MAX_THREADS + RT_BP_MAX_QUEUE)
#define RT_BP_REFUSED 1
#define RT_BP_SUSPENDED 2

typedef struct {
    int in_use;
    int done;
    int orphan;
    int pipe_r;
    int pipe_w;
    int has_buf;
    int task_id;
    int64_t task_num;
    rt_bytes buf;
    rt_blk* buf_blk;
    uint64_t deadline_ns;
    int64_t saved_dl_ms_next;
    void (*fn)(void*);
    void* ctx;
} rt_bjob;

static int rt_bpool_inited = 0;
static int rt_bpool_nworkers = 0;
static int rt_bpool_qcap = 0;
static int rt_bq_head = 0;
static int rt_bq_count = 0;
static int rt_bq[RT_BP_MAX_QUEUE];
static rt_bjob rt_bjobs[RT_BP_MAX_JOBS];
static rt_os_mutex_t rt_bpool_mu;
static rt_os_cond_t rt_bpool_cv;

static inline int rt_bpool_parse_env(const char* name, int defval, int lo, int hi) {
    const char* s = getenv(name);
    long v = 0;
    const char* p;
    if (s == NULL || s[0] == '\0') return defval;
    for (p = s; *p != '\0'; p++) {
        if (*p < '0' || *p > '9') return defval;
        v = v * 10 + (*p - '0');
        if (v > hi) return defval;
    }
    if (v < lo) return defval;
    return (int)v;
}

static inline void rt_blocking_worker(void* unused) {
    (void)unused;
    for (;;) {
        int j;
        void (*fn)(void*);
        void* ctx;
        rt_os_mutex_lock(&rt_bpool_mu);
        while (rt_bq_count == 0) rt_os_cond_wait(&rt_bpool_cv, &rt_bpool_mu);
        j = rt_bq[rt_bq_head];
        rt_bq_head = (rt_bq_head + 1) % RT_BP_MAX_QUEUE;
        rt_bq_count--;
        fn = rt_bjobs[j].fn;
        ctx = rt_bjobs[j].ctx;
        rt_os_mutex_unlock(&rt_bpool_mu);

        fn(ctx);

        rt_os_mutex_lock(&rt_bpool_mu);
        rt_os_pipe_signal(rt_bjobs[j].pipe_w);
        rt_bjobs[j].done = 1;
        rt_os_mutex_unlock(&rt_bpool_mu);
    }
}

/* Lock precondition: caller MUST NOT hold rt_bpool_mu. */
static inline void rt_blocking_reap(void) {
    rt_bjob reaped[RT_BP_MAX_JOBS];
    int n = 0;
    int i;
    if (!rt_bpool_inited) return;
    rt_os_mutex_lock(&rt_bpool_mu);
    for (i = 0; i < RT_BP_MAX_JOBS; i++) {
        if (rt_bjobs[i].in_use && rt_bjobs[i].orphan && rt_bjobs[i].done) {
            reaped[n++] = rt_bjobs[i];
            rt_bjobs[i].in_use = 0;
            rt_bjobs[i].done = 0;
            rt_bjobs[i].orphan = 0;
            rt_bjobs[i].task_id = -1;
            rt_bjobs[i].task_num = 0;
            rt_bjobs[i].ctx = NULL;
            rt_bjobs[i].buf_blk = NULL;
            rt_bjobs[i].buf = (rt_bytes){ NULL, 0 };
        }
    }
    rt_os_mutex_unlock(&rt_bpool_mu);
    for (i = 0; i < n; i++) {
        rt_fd_close(reaped[i].pipe_r);
        rt_fd_close(reaped[i].pipe_w);
        if (reaped[i].has_buf && reaped[i].buf_blk != NULL) {
            rt_link_blk(reaped[i].buf_blk);
            rt_bytes_free(reaped[i].buf);
        }
        free(reaped[i].ctx);
    }
}

static inline int rt_blocking_pending(int me) {
    int i, found = 0;
    int64_t num;
    if (!rt_bpool_inited) return 0;
    if (me < 0 || me >= rt_ntasks || rt_tasks[me] == &rt_dead_task) return 0;
    num = rt_tasks[me]->num;
    rt_os_mutex_lock(&rt_bpool_mu);
    for (i = 0; i < RT_BP_MAX_JOBS; i++) {
        if (rt_bjobs[i].in_use && !rt_bjobs[i].orphan && rt_bjobs[i].task_id == me && rt_bjobs[i].task_num == num) {
            found = 1;
            break;
        }
    }
    rt_os_mutex_unlock(&rt_bpool_mu);
    return found;
}

static inline int rt_blocking_waiting(int me) {
    int i, found = 0;
    int64_t num;
    if (!rt_bpool_inited) return 0;
    if (me < 0 || me >= rt_ntasks || rt_tasks[me] == &rt_dead_task) return 0;
    num = rt_tasks[me]->num;
    rt_os_mutex_lock(&rt_bpool_mu);
    for (i = 0; i < RT_BP_MAX_JOBS; i++) {
        if (rt_bjobs[i].in_use && !rt_bjobs[i].orphan && !rt_bjobs[i].done && rt_bjobs[i].task_id == me && rt_bjobs[i].task_num == num) {
            found = 1;
            break;
        }
    }
    rt_os_mutex_unlock(&rt_bpool_mu);
    return found;
}

static inline int rt_blocking_submit(
    void (*fn)(void*), void* ctx,
    int has_buf, rt_bytes* moved_buf,
    int64_t deadline_ms, int* out_job_id
) {
    int fds[2];
    int j = -1, i;
    rt_task* t = rt_tasks[rt_cur];
    uint64_t add_ns, dl;

    rt_blocking_reap();

    if (!rt_bpool_inited) {
        if (rt_os_mutex_init(&rt_bpool_mu) != 0) return RT_BP_REFUSED;
        if (rt_os_cond_init(&rt_bpool_cv) != 0) {
            rt_os_mutex_destroy(&rt_bpool_mu);
            return RT_BP_REFUSED;
        }
        rt_bpool_nworkers = 0;
        rt_bpool_qcap = rt_bpool_parse_env("CAIMAN_POOL_QUEUE", 64, 1, RT_BP_MAX_QUEUE);
        rt_bq_head = 0;
        rt_bq_count = 0;
        {
            int want = rt_bpool_parse_env("CAIMAN_POOL_THREADS", 4, 1, RT_BP_MAX_THREADS);
            int k;
            rt_bpool_inited = 1;
            for (k = 0; k < want; k++) {
                if (rt_os_thread_spawn_detached(rt_blocking_worker, NULL) == 0) rt_bpool_nworkers++;
                else break;
            }
        }
    }

    rt_os_mutex_lock(&rt_bpool_mu);
    if (rt_bpool_nworkers == 0 || rt_bq_count >= rt_bpool_qcap) {
        rt_os_mutex_unlock(&rt_bpool_mu);
        return RT_BP_REFUSED;
    }
    for (i = 0; i < RT_BP_MAX_JOBS; i++) {
        if (!rt_bjobs[i].in_use) {
            j = i;
            break;
        }
    }
    if (j < 0) {
        rt_os_mutex_unlock(&rt_bpool_mu);
        return RT_BP_REFUSED;
    }
    if (rt_os_pipe_nb(fds) != 0) {
        rt_os_mutex_unlock(&rt_bpool_mu);
        return RT_BP_REFUSED;
    }

    if (deadline_ms < 1) deadline_ms = 1;
    add_ns = (uint64_t)deadline_ms * 1000000ull;
    dl = __builtin_add_overflow(rt_dl_clock_ns(), add_ns, &dl) ? UINT64_MAX : (dl == 0 ? 1 : dl);

    rt_bjobs[j].in_use = 1;
    rt_bjobs[j].done = 0;
    rt_bjobs[j].orphan = 0;
    rt_bjobs[j].pipe_r = fds[0];
    rt_bjobs[j].pipe_w = fds[1];
    rt_bjobs[j].has_buf = has_buf;
    rt_bjobs[j].task_id = rt_cur;
    rt_bjobs[j].task_num = t->num;
    rt_bjobs[j].deadline_ns = dl;
    rt_bjobs[j].saved_dl_ms_next = t->dl_ms_next;
    rt_bjobs[j].fn = fn;
    rt_bjobs[j].ctx = ctx;

    if (has_buf && moved_buf != NULL && moved_buf->p != NULL) {
        rt_blk* blk = (rt_blk*)moved_buf->p - 1;
        rt_unlink_blk(blk);
        rt_bjobs[j].buf = *moved_buf;
        rt_bjobs[j].buf_blk = blk;
        moved_buf->p = NULL;
        moved_buf->n = 0;
    } else {
        rt_bjobs[j].buf = (rt_bytes){ NULL, 0 };
        rt_bjobs[j].buf_blk = NULL;
    }

    rt_bq[(rt_bq_head + rt_bq_count) % RT_BP_MAX_QUEUE] = j;
    rt_bq_count++;
    rt_os_cond_signal(&rt_bpool_cv);
    rt_os_mutex_unlock(&rt_bpool_mu);

    t->dl_ms_next = deadline_ms;
    t->timed_out = 0;
    *out_job_id = j;
    rt_suspend_fd(fds[0], 0);
    return RT_BP_SUSPENDED;
}

static inline int rt_blocking_poll(int job_id, rt_bytes* out_buf, void** out_ctx) {
    int done, pipe_r;
    uint64_t deadline_ns, now;
    rt_task* t = rt_tasks[rt_cur];

    if (job_id < 0 || job_id >= RT_BP_MAX_JOBS) return 1;
    rt_os_mutex_lock(&rt_bpool_mu);
    done = rt_bjobs[job_id].done;
    pipe_r = rt_bjobs[job_id].pipe_r;
    deadline_ns = rt_bjobs[job_id].deadline_ns;
    now = rt_dl_clock_ns();

    if (!done) {
        if (!t->timed_out && now < deadline_ns) {
            uint64_t rem_ns = deadline_ns - now;
            int64_t rem_ms = (int64_t)((rem_ns + 999999ull) / 1000000ull);
            if (rem_ms < 1) rem_ms = 1;
            rt_os_mutex_unlock(&rt_bpool_mu);
            t->dl_ms_next = rem_ms;
            rt_suspend_fd(pipe_r, 0);
            return 2;
        } else {
            int64_t saved_dl = rt_bjobs[job_id].saved_dl_ms_next;
            rt_bjobs[job_id].orphan = 1;
            rt_bjobs[job_id].task_id = -1;
            rt_bjobs[job_id].task_num = 0;
            rt_os_mutex_unlock(&rt_bpool_mu);
            t->dl_ms_next = saved_dl;
            t->timed_out = 0;
            rt_blocking_reap();
            return 1;
        }
    } else {
        int pipe_w = rt_bjobs[job_id].pipe_w;
        int has_buf = rt_bjobs[job_id].has_buf;
        rt_bytes buf = rt_bjobs[job_id].buf;
        rt_blk* buf_blk = rt_bjobs[job_id].buf_blk;
        void* ctx = rt_bjobs[job_id].ctx;
        int64_t saved_dl = rt_bjobs[job_id].saved_dl_ms_next;
        rt_bjobs[job_id].in_use = 0;
        rt_bjobs[job_id].done = 0;
        rt_bjobs[job_id].orphan = 0;
        rt_bjobs[job_id].task_id = -1;
        rt_bjobs[job_id].task_num = 0;
        rt_bjobs[job_id].ctx = NULL;
        rt_bjobs[job_id].buf_blk = NULL;
        rt_bjobs[job_id].buf = (rt_bytes){ NULL, 0 };
        rt_os_mutex_unlock(&rt_bpool_mu);

        t->dl_ms_next = saved_dl;
        t->timed_out = 0;
        rt_fd_close(pipe_r);
        rt_fd_close(pipe_w);
        if (has_buf && buf_blk != NULL) rt_link_blk(buf_blk);
        if (out_buf != NULL) *out_buf = buf;
        if (out_ctx != NULL) *out_ctx = ctx;
        rt_blocking_reap();
        return 0;
    }
}
