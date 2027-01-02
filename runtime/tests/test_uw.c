/* Area sched: the unwind of a resource held inside an abandoned riverflow result (rt_uw_drop). A host resource closes its handle;
   a user `resource type` runs its on_unwind state machine synchronously under the active riverflow and gives the riverflow back
   exactly as it was (frames, budget, status); an unwind whose budget is already spent drops its frame without stepping; and a
   riverflow whose record is gone unwinds nothing.

   This file does not include harness.h: the shared harness stubs rt_uwtab with one host entry and rt_uw_new with NULL, so the
   user-resource path would never run. The five symbols a generated program provides are defined here instead, with a three-entry
   rt_uwtab and a scripted step. */
#include "../rt.h"
#include <sys/wait.h>
#include <time.h>
#include <pthread.h>
#include <fcntl.h>

#pragma GCC diagnostic ignored "-Wunused-variable"
#pragma GCC diagnostic ignored "-Wunused-function"

static int t_checks = 0;
static int t_tests = 0;
#define CHECK(c) do { t_checks++; if (!(c)) { fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #c); exit(1); } } while (0)
#define CHECK_EQ(a, b) do { long long t_a = (long long)(a), t_b = (long long)(b); t_checks++; \
    if (t_a != t_b) { fprintf(stderr, "FAIL %s:%d: %s == %s (%lld vs %lld)\n", __FILE__, __LINE__, #a, #b, t_a, t_b); exit(1); } } while (0)
#define RUN(f) do { t_tests++; f(); printf("ok   %s\n", #f); fflush(stdout); } while (0)
#define T_DONE() do { printf("PASS %s: %d tests, %d checks\n", __FILE__, t_tests, t_checks); return 0; } while (0)

/* The scripted program: what the unwinder's step answers, and what it saw. */
static int t_steps = 0;
static int t_drops = 0;
static int t_enters = 0;
static int t_step_result = RT_RET;
static rt_fhdr* t_step_frame = NULL;
static int t_step_fn = -1;
static void* t_step_ret = NULL;
static int t_new_calls = 0;
static int t_new_k = -1;
static void* t_new_val = NULL;

int rt_step_dispatch(rt_fhdr* h) {
    t_steps++;
    t_step_frame = h;
    t_step_fn = h->fn;   /* read here: the frame is freed once the unwind returns */
    t_step_ret = h->ret;
    return t_step_result;
}
void rt_frame_drop(rt_fhdr* h) { (void)h; t_drops++; }
void rt_frame_enter(rt_fhdr* h) { (void)h; t_enters++; }

/* 0: a host handle (no on_unwind). 1: a user resource with no deadline. 2: a user resource whose unwind budget is spent at once. */
const rt_uwinfo rt_uwtab[3] = {
    { "", "", 0, 0 },
    { "res_unwind", "Res", 0, 0 },
    { "res_unwind_spent", "ResSpent", 1, 0 }
};

rt_fhdr* rt_uw_new(int k, void* v) {
    rt_fhdr* f = (rt_fhdr*)rt_frame_alloc(sizeof(rt_fhdr), 0, sizeof(rt_fhdr));
    f->fn = k;
    f->state = 0;
    f->ret = v;
    f->retsz = 0;
    f->child = NULL;
    t_new_calls++;
    t_new_k = k;
    t_new_val = v;
    return f;
}

static rt_task* t_main_task(void) { return rt_tasks[0]; }

static void t_init(void) {
    rt_trace_mode = 0;
    rt_init_process();
    if (rt_ntasks == 0) {
        rt_task* t = (rt_task*)rt_alloc(sizeof(rt_task));
        t->name = "main";
        t->status = ST_READY;
        t->wnext = -1;
        t->dl_heap_idx = -1;
        t->uring_slot = -1;
        t->num = 0;
        t->jw = -1;
        (void)rt_add_task(t);
    }
    rt_cur = 0;
}

static void t_reset_script(void) {
    t_steps = 0;
    t_drops = 0;
    t_enters = 0;
    t_new_calls = 0;
    t_new_k = -1;
    t_new_val = NULL;
    t_step_frame = NULL;
    t_step_fn = -1;
    t_step_ret = NULL;
    t_step_result = RT_RET;
}

static rt_fhdr* t_frame(int fn) {
    rt_fhdr* f = (rt_fhdr*)rt_frame_alloc(sizeof(rt_fhdr), 0, sizeof(rt_fhdr));
    f->fn = fn;
    return f;
}

static void a_host_handle_is_closed_and_no_unwind_runs(void) {
    int fds[2];
    int64_t h;
    CHECK(pipe(fds) == 0);
    h = rt_h_make(fds[0]);
    CHECK(h >= 0);
    t_reset_script();
    rt_uw_drop(0, &h);
    CHECK_EQ(t_new_calls, 0); /* a host resource has no unwinder */
    CHECK_EQ(t_steps, 0);
    CHECK_EQ(t_drops, 0);
    CHECK(fcntl(fds[0], F_GETFD) == -1); /* the descriptor is closed */
    CHECK_EQ(errno, EBADF);
    CHECK(fcntl(fds[1], F_GETFD) != -1); /* the other end of the pipe is untouched */
    /* The handle is stale now: unwinding it again closes nothing. */
    rt_uw_drop(0, &h);
    CHECK(fcntl(fds[1], F_GETFD) != -1);
    close(fds[1]);
}

static void a_user_resource_runs_its_unwind_and_gives_the_riverflow_back(void) {
    rt_task* me = t_main_task();
    rt_fhdr* sentinel = t_frame(77);
    int64_t val = 42;
    rt_fhdr** frames;
    int nf, cap, unw, st;
    rt_push_frame(me, sentinel); /* the caller's own frame stack, which the unwind must not disturb */
    frames = me->frames;
    nf = me->nframes;
    cap = me->capframes;
    unw = me->unwinding;
    st = me->status;
    CHECK_EQ(nf, 1);
    t_reset_script();
    t_step_result = RT_RET; /* the unwinder returns */
    rt_uw_drop(1, &val);
    CHECK_EQ(t_new_calls, 1);
    CHECK_EQ(t_new_k, 1);
    CHECK(t_new_val == &val); /* the value the abandoned result held */
    CHECK_EQ(t_steps, 1);     /* its on_unwind ran, synchronously, before the result block was freed */
    CHECK(t_step_frame != NULL && t_step_frame != sentinel);
    CHECK_EQ(t_step_fn, 1);        /* the unwinder's own frame, not the caller's */
    CHECK(t_step_ret == &val);
    CHECK_EQ(t_drops, 0);     /* a returning frame is not a dropped one */
    CHECK(me->frames == frames);
    CHECK_EQ(me->nframes, nf);
    CHECK_EQ(me->capframes, cap);
    CHECK_EQ(me->unwinding, unw);
    CHECK_EQ(me->status, st);
    CHECK(me->frames[0] == sentinel);
    /* The caller's frame is still its own; free it so the process ends clean. */
    me->nframes = 0;
    rt_frame_free(sentinel);
}

static void an_unwind_that_suspends_drops_its_frame(void) {
    rt_task* me = t_main_task();
    int64_t val = 7;
    t_reset_script();
    t_step_result = RT_SUSP; /* the unwinder gives up */
    rt_uw_drop(1, &val);
    CHECK_EQ(t_steps, 1);
    CHECK_EQ(t_drops, 1); /* its frame was dropped, not returned */
    CHECK_EQ(me->nframes, 0);
    CHECK_EQ(me->unwinding, 0);
    CHECK_EQ(me->status, ST_READY);
}

static void an_unwind_whose_budget_is_spent_never_steps(void) {
    rt_task* me = t_main_task();
    int64_t val = 9;
    t_reset_script();
    t_step_result = RT_RET; /* never reached: the budget is spent before the first step */
    rt_uw_drop(2, &val);
    CHECK_EQ(t_new_calls, 1);
    CHECK_EQ(t_steps, 0);
    CHECK_EQ(t_drops, 1); /* the frame went with the abandon */
    CHECK_EQ(me->nframes, 0);
    CHECK_EQ(me->unwinding, 0);
    CHECK_EQ(me->has_budget, 0);
    CHECK_EQ(me->status, ST_READY);
}

static void a_riverflow_whose_record_is_gone_unwinds_nothing(void) {
    rt_task* rec = (rt_task*)rt_alloc(sizeof(rt_task));
    int slot;
    int64_t val = 11;
    int saved_cur = rt_cur;
    rec->name = "gone";
    rec->status = ST_READY;
    rec->wnext = -1;
    rec->dl_heap_idx = -1;
    rec->uring_slot = -1;
    rec->num = 1;
    rec->jw = -1;
    slot = rt_add_task(rec);
    t_reset_script();
    rt_tasks[slot] = &rt_dead_task; /* the record was reclaimed */
    rt_cur = slot;
    rt_uw_drop(1, &val);
    CHECK_EQ(t_new_calls, 0); /* nothing was made, stepped or dropped */
    CHECK_EQ(t_steps, 0);
    CHECK_EQ(t_drops, 0);
    rt_tasks[slot] = rec;
    rt_cur = saved_cur;
}

int main(void) {
    t_init();
    RUN(a_host_handle_is_closed_and_no_unwind_runs);
    RUN(a_user_resource_runs_its_unwind_and_gives_the_riverflow_back);
    RUN(an_unwind_that_suspends_drops_its_frame);
    RUN(an_unwind_whose_budget_is_spent_never_steps);
    RUN(a_riverflow_whose_record_is_gone_unwinds_nothing);
    T_DONE();
}
