/* Area sched: one step of a riverflow (rt_run_task) and the finish of one (rt_finish), with the step function scripted
   through the harness hook t_step instead of generated code (B-128). Riverflows come from rt_spawn, their frames from
   rt_frame_alloc. Every step call is counted; a script that runs out returns STEP_FINISHED, so a runaway loop ends. */
#include "harness.h"

static int64_t g_cell[256];
static int g_ncell = 0;
static int64_t* next_cell(void) { CHECK(g_ncell < 256); return &g_cell[g_ncell++]; }

/* A frame whose result (8 bytes) the scripted step writes into its own cell. */
static rt_fhdr* make_frame(void) {
    rt_fhdr* f = (rt_fhdr*)rt_frame_alloc(sizeof(rt_fhdr), 0, sizeof(rt_fhdr));
    f->ret = next_cell();
    f->retsz = sizeof(int64_t);
    return f;
}

/* The script: one entry per step call. res is what the step returns; val is written to the frame's result; push pushes
   a callee on the task (RT_CALL); free_callee frees the callee an earlier step pushed (the caller reads its result and
   frees it, as the generated code does). */
typedef struct { int res; int64_t val; int push; int free_callee; } t_entry;
static t_entry g_sc[8];
static int g_nsc = 0, g_isc = 0;
static int g_calls = 0;        /* step calls since the last script() */
static int g_seen[8];          /* the frame count at each of the first 8 step calls */
static int g_nseen = 0;
static rt_fhdr* g_callee = NULL;
static rt_fhdr* g_stepped = NULL; /* the frame of the last step call */

/* A result no step returns: rt_run_task finishes on it. (STEP_FINISHED is 1, the value of RT_CALL, so it cannot serve:
   a spent script would loop.) */
#define T_SPENT 99

static int script_step(rt_fhdr* h) {
    rt_task* t = rt_tasks[rt_cur];
    t_entry* e;
    g_calls++;
    g_stepped = h;
    if (g_nseen < 8) g_seen[g_nseen++] = t->nframes;
    if (g_isc >= g_nsc) return T_SPENT; /* the script is spent: the test's checks fail on the counts */
    e = &g_sc[g_isc++];
    if (e->free_callee) {
        rt_frame_free(g_callee);
        g_callee = NULL;
    }
    *(int64_t*)h->ret = e->val;
    if (e->push) {
        g_callee = make_frame();
        rt_push_frame(t, g_callee);
    }
    return e->res;
}

static void script(const t_entry* sc, int n) {
    int i;
    CHECK(n <= 8);
    for (i = 0; i < n; i++) g_sc[i] = sc[i];
    g_nsc = n;
    g_isc = 0;
    g_calls = 0;
    g_nseen = 0;
    g_callee = NULL;
    t_step = script_step;
}

/* The ready queue is emptied by hand: a test queues what it needs. */
static void clear_ready_queue(void) {
    while (rt_qn > 0) {
        rt_tasks[rt_q[rt_qhead]]->queued = 0;
        rt_qhead = (rt_qhead + 1) & (rt_qcap - 1);
        rt_qn--;
    }
}

/* Every riverflow but main is marked finished, so a task left by an earlier test is neither run nor reported. */
static void settle_tasks(void) {
    int i;
    for (i = 1; i < rt_ntasks; i++)
        if (rt_tasks[i] != &rt_dead_task) rt_tasks[i]->status = ST_DONE;
}

/* The state every test starts from: no task but main is live, nothing queued or halted, the trace off, and an empty
   script (any step call is counted and finishes). */
static void reset(void) {
    settle_tasks();
    clear_ready_queue();
    rt_tasks[0]->status = ST_READY;
    rt_njoin = 0;
    rt_halted = 0;
    rt_error = 0;
    rt_trace_mode = 0;
    rt_cur = 0;
    script(NULL, 0);
}

/* Takes every free slot with a finished placeholder, so the next task takes a slot that was freed on purpose. */
static void drain_free_slots(void) {
    while (rt_tfh >= 0) {
        int s = t_new_slot("pad");
        rt_tasks[s]->status = ST_DONE;
    }
}

static int spawn_one(const char* name) {
    int64_t h;
    rt_cur = 0;                                 /* rt_spawn reads the spawner for its trace line */
    h = rt_spawn(name, make_frame());
    CHECK((h >> 32) > 0);
    return (int)(h >> 32);
}

static int run_slot(int s) {
    rt_cur = s;
    return rt_run_task(s);
}

static int64_t result_of(int s) { return *(int64_t*)rt_tasks[s]->result; }

/* The trace goes to stdout: it is captured in a temporary file by pointing fd 1 at it for a while. */
static FILE* g_cap = NULL;
static int g_savedfd = -1;
static void cap_begin(void) {
    fflush(stdout);
    g_cap = tmpfile();
    CHECK(g_cap != NULL);
    g_savedfd = dup(1);
    CHECK(g_savedfd >= 0);
    CHECK(dup2(fileno(g_cap), 1) == 1);
}
/* Ends the capture: what was written is in buf, NUL-terminated and cut to n - 1 bytes. */
static void cap_end(char* buf, size_t n) {
    size_t got;
    fflush(stdout);
    CHECK(dup2(g_savedfd, 1) == 1);
    close(g_savedfd);
    rewind(g_cap);
    got = fread(buf, 1, n - 1, g_cap);
    buf[got] = 0;
    fclose(g_cap);
    g_cap = NULL;
}

static int count_of(const char* hay, const char* needle) {
    int n = 0;
    const char* p = hay;
    while ((p = strstr(p, needle)) != NULL) {
        n++;
        p += strlen(needle);
    }
    return n;
}

/* ---- rt_run_task ---- */

/* RT_RET on the only frame: the frame's result becomes the riverflow's result and the frame is gone. */
static void ret_on_one_frame_sets_the_result(void) {
    t_entry sc[] = {{RT_RET, 42, 0, 0}};
    int s;
    reset();
    script(sc, 1);
    s = spawn_one("a");
    CHECK_EQ(run_slot(s), STEP_FINISHED);
    CHECK_EQ(g_calls, 1);
    CHECK_EQ(rt_tasks[s]->has_result, 1);
    CHECK_EQ(rt_tasks[s]->resultsz, 8);
    CHECK_EQ(result_of(s), 42);
    CHECK_EQ(rt_tasks[s]->nframes, 0);
}

/* RT_CALL pushes a callee; its RT_RET pops it and the loop goes on with the caller, whose RT_RET is the result. The
   frame count seen at each step is 1 (caller), 2 (callee on top), 1 (caller again). */
static void call_then_ret_returns_to_the_caller(void) {
    t_entry sc[] = {{RT_CALL, 0, 1, 0}, {RT_RET, 3, 0, 0}, {RT_RET, 7, 0, 1}};
    int s;
    reset();
    script(sc, 3);
    s = spawn_one("a");
    CHECK_EQ(run_slot(s), STEP_FINISHED);
    CHECK_EQ(g_calls, 3);
    CHECK_EQ(g_nseen, 3);
    CHECK_EQ(g_seen[0], 1);
    CHECK_EQ(g_seen[1], 2);
    CHECK_EQ(g_seen[2], 1);
    CHECK_EQ(result_of(s), 7);                  /* the caller's value, not the callee's 3 */
    CHECK_EQ(rt_tasks[s]->nframes, 0);
}

/* RT_SUSP leaves the frame on the task and reports a suspension, with no result. */
static void susp_returns_step_suspended(void) {
    t_entry sc[] = {{RT_SUSP, 0, 0, 0}};
    int s;
    reset();
    script(sc, 1);
    s = spawn_one("a");
    CHECK_EQ(run_slot(s), STEP_SUSPENDED);
    CHECK_EQ(g_calls, 1);
    CHECK_EQ(rt_tasks[s]->nframes, 1);
    CHECK_EQ(rt_tasks[s]->has_result, 0);
}

/* Lane 285: a frame with a negative state waits on the frame above it in a direct call; rt_chain_base finds the lowest
   frame of such a run under the top, and rt_run_task steps that frame, not the top one. */
static void chain_base_is_the_lowest_frame_waiting_in_direct_calls(void) {
    rt_task t;
    rt_fhdr f[4];
    rt_fhdr* fs[4] = {&f[0], &f[1], &f[2], &f[3]};
    memset(&t, 0, sizeof t);
    memset(f, 0, sizeof f);
    t.frames = fs;
    t.nframes = 4;
    f[0].state = 0; f[1].state = -2; f[2].state = -3; f[3].state = 5;
    CHECK_EQ(rt_chain_base(&t, 3), 1);
    f[1].state = 4;
    CHECK_EQ(rt_chain_base(&t, 3), 2);
    f[2].state = 1;
    CHECK_EQ(rt_chain_base(&t, 3), 3);              /* nobody waits directly: the top */
    f[0].state = -1; f[1].state = -1; f[2].state = -1;
    CHECK_EQ(rt_chain_base(&t, 3), 0);
}

static void a_resumed_direct_chain_steps_its_lowest_frame(void) {
    t_entry sc[] = {{RT_SUSP, 0, 0, 0}};
    rt_fhdr* callee;
    int s;
    reset();
    script(sc, 1);
    s = spawn_one("d");
    rt_tasks[s]->frames[0]->state = -1;            /* the root waits on its callee in a direct call */
    callee = make_frame();
    callee->state = 3;
    rt_push_frame(rt_tasks[s], callee);
    CHECK_EQ(run_slot(s), STEP_SUSPENDED);
    CHECK_EQ(g_calls, 1);
    CHECK(g_stepped == rt_tasks[s]->frames[0]);
    rt_tasks[s]->nframes = 1;
    rt_frame_free(callee);
}

/* A riverflow cancelled while it has frames starts to unwind before any step runs: its frames are dropped and it finishes. */
static int cancelled_with_two_frames(void) {
    int s = spawn_one("c");
    rt_push_frame(rt_tasks[s], make_frame());
    rt_tasks[s]->cancelled = 1;
    return s;
}

static void forced_task_starts_unwinding(void) {
    int s;
    reset();
    s = cancelled_with_two_frames();
    CHECK_EQ(run_slot(s), STEP_FINISHED);
    CHECK_EQ(rt_tasks[s]->unwinding, 1);
    CHECK_EQ(g_calls, 0);
    CHECK_EQ(rt_tasks[s]->nframes, 0);
}

/* The unwinding riverflow drops and frees each of its frames (rt_frame_drop is counted; ASan checks the frees). */
static void unwinding_task_frees_its_frames(void) {
    int s, before;
    reset();
    s = cancelled_with_two_frames();
    before = t_drops;
    CHECK_EQ(run_slot(s), STEP_FINISHED);
    CHECK_EQ(t_drops - before, 2);
    CHECK_EQ(rt_tasks[s]->nframes, 0);
    CHECK_EQ(rt_tasks[s]->nslots, 0);
    CHECK_EQ(rt_tasks[s]->unwinding, 1);
    CHECK_EQ(g_calls, 0);
}

/* Lane 522 (B-1209): a forced riverflow whose only frame never stepped (state 0) enters the frame once, before it is dropped,
   so the frame's resource parameters reach the slot list; a frame that stepped (state 1), or a riverflow with two frames, does
   not (the state-0 prologue already registered, or the callee's own). */
static void forced_riverflow_whose_frame_never_stepped_enters_it_once(void) {
    int s, before_e, before_d;
    reset();
    s = spawn_one("n");
    rt_tasks[s]->cancelled = 1;
    CHECK_EQ(rt_tasks[s]->nframes, 1);
    CHECK_EQ(rt_tasks[s]->frames[0]->state, 0);
    before_e = t_enters;
    before_d = t_drops;
    CHECK_EQ(run_slot(s), STEP_FINISHED);
    CHECK_EQ(t_enters - before_e, 1);
    CHECK_EQ(t_drops - before_d, 1);
    CHECK_EQ(rt_tasks[s]->unwinding, 1);
    CHECK_EQ(g_calls, 0);
}

static void forced_riverflow_whose_frame_stepped_does_not_enter_it(void) {
    int s, before_e, before_d;
    reset();
    s = spawn_one("n");
    rt_tasks[s]->frames[0]->state = 1;
    rt_tasks[s]->cancelled = 1;
    before_e = t_enters;
    before_d = t_drops;
    CHECK_EQ(run_slot(s), STEP_FINISHED);
    CHECK_EQ(t_enters - before_e, 0);
    CHECK_EQ(t_drops - before_d, 1);
    CHECK_EQ(rt_tasks[s]->unwinding, 1);
}

static void forced_riverflow_with_two_frames_does_not_enter_them(void) {
    int s, before_e;
    reset();
    s = cancelled_with_two_frames();
    before_e = t_enters;
    CHECK_EQ(run_slot(s), STEP_FINISHED);
    CHECK_EQ(t_enters - before_e, 0);
}

/* An on_unwind deadline already spent: the abandon is logged once, the budget is cleared, and the riverflow finishes. */
static void spent_unwind_budget_logs_the_abandon(void) {
    int s;
    rt_task* t;
    char buf[1024];
    reset();
    s = t_new_slot("u");
    t = rt_tasks[s];
    t->unwinding = 1;
    t->has_budget = 1;
    t->budget = 0;
    rt_trace_mode = 1;
    cap_begin();
    CHECK_EQ(run_slot(s), STEP_FINISHED);
    cap_end(buf, sizeof buf);
    rt_trace_mode = 0;
    CHECK_EQ(count_of(buf, "exceeds the deadline of its on_unwind; abandoned"), 1);
    CHECK_EQ(t->has_budget, 0);
    CHECK_EQ(g_calls, 0);
}

/* Lane 470 (B-838, BD1 of lanes/done/453a-VALIDATION.md): a woken sender whose on_unwind deadline is spent abandons before it sends; the slot
   it was woken for goes to the next sender on the list, which is queued once. */
static void a_woken_sender_that_abandons_its_unwind_hands_the_slot_on(void) {
    int ci, ids[3], k;
    int64_t v = 7, out;
    rt_task* t;
    rt_chan* ch;
    reset();
    for (k = 0; k < 3; k++) ids[k] = t_new_slot("s");
    ci = rt_chan_new(1, POL_BLOCK, sizeof(int64_t), 0, NULL);
    ch = rt_chans[ci];
    CHECK_EQ(rt_chan_send(ci, &v), 0);
    for (k = 0; k < 3; k++) {
        rt_tasks[ids[k]]->status = ST_WSEND;
        rt_tasks[ids[k]]->wait_arg = ci;
        rt_wl_add(ch, 1, ids[k]);
    }
    rt_chan_pop(ch, &out);                              /* the first sender is woken */
    rt_dispatch(0);
    CHECK_EQ(rt_cur, ids[0]);
    t = rt_tasks[ids[0]];
    t->unwinding = 1;
    t->has_budget = 1;
    t->budget = 0;
    rt_abandon_log();                                   /* the deadline is spent before the retry of the send */
    CHECK_EQ(rt_qn, 1);
    CHECK_EQ(rt_q[rt_qhead], ids[1]);
    CHECK_EQ(ch->sw_head, ids[2]);
    clear_ready_queue();
    for (k = 0; k < 3; k++) rt_tasks[ids[k]]->status = ST_DONE;
    ch->sw_head = ch->sw_tail = -1;
    rt_cur = 0;
}

/* RT_UNWOUND is not a result: the loop steps the same riverflow again. */
static void unwound_result_steps_the_same_frame_again(void) {
    t_entry sc[] = {{RT_UNWOUND, 0, 0, 0}, {RT_RET, 5, 0, 0}};
    int s;
    reset();
    script(sc, 2);
    s = spawn_one("a");
    CHECK_EQ(run_slot(s), STEP_FINISHED);
    CHECK_EQ(g_calls, 2);
    CHECK_EQ(result_of(s), 5);
}

/* A riverflow with no frames and no unwind finishes without a step call. */
static void a_riverflow_with_no_frames_finishes_without_a_step(void) {
    int s;
    reset();
    s = t_new_slot("e");
    CHECK_EQ(run_slot(s), STEP_FINISHED);
    CHECK_EQ(g_calls, 0);
    CHECK_EQ(rt_tasks[s]->has_result, 0);
}

/* A step result that is none of the four finishes the riverflow and leaves its frame where it is. */
static void an_unknown_step_result_finishes_the_riverflow(void) {
    t_entry sc[] = {{99, 0, 0, 0}};
    int s;
    reset();
    script(sc, 1);
    s = spawn_one("a");
    CHECK_EQ(run_slot(s), STEP_FINISHED);
    CHECK_EQ(g_calls, 1);
    CHECK_EQ(rt_tasks[s]->nframes, 1);
    CHECK_EQ(rt_tasks[s]->has_result, 0);
}

/* ---- rt_finish ---- */

/* rt_finish of main ends the program: every riverflow still unfinished is abandoned in riverflow-number order. Slot
   order differs from number order here: A is reclaimed, and the next spawn (D) takes its slot, so slots are D, B, C
   while numbers are B, C, D. */
static void finish_of_task_0_abandons_the_others_in_number_order(void) {
    int a, b, c, d;
    int64_t nb, nc, nd;
    char buf[2048], wb[64], wc[64], wd[64];
    const char *pb, *pc, *pd;
    reset();
    drain_free_slots();
    a = spawn_one("a");
    b = spawn_one("b");
    c = spawn_one("c");
    rt_frame_free(rt_tasks[a]->frames[0]);      /* A finished and is reclaimed by hand: its frame goes first */
    rt_tasks[a]->nframes = 0;
    rt_tasks[a]->status = ST_DONE;
    rt_reclaim_all(a);
    d = spawn_one("d");
    CHECK_EQ(d, a);                              /* the freed slot of A is the one D takes */
    CHECK(b > d && c > b);                       /* slots: D, then B, then C */
    nb = rt_tasks[b]->num;
    nc = rt_tasks[c]->num;
    nd = rt_tasks[d]->num;
    CHECK(nb < nc && nc < nd);                   /* numbers: B, then C, then D */
    clear_ready_queue();
    rt_trace_mode = 1;
    cap_begin();
    rt_cur = 0;
    rt_finish(0);
    cap_end(buf, sizeof buf);
    rt_trace_mode = 0;
    CHECK_EQ(count_of(buf, "abandoned at exit"), 3);
    snprintf(wb, sizeof wb, "riverflow %lld abandoned at exit", (long long)nb);
    snprintf(wc, sizeof wc, "riverflow %lld abandoned at exit", (long long)nc);
    snprintf(wd, sizeof wd, "riverflow %lld abandoned at exit", (long long)nd);
    pb = strstr(buf, wb);
    pc = pb != NULL ? strstr(pb + strlen(wb), wc) : NULL;
    pd = pc != NULL ? strstr(pc + strlen(wc), wd) : NULL;
    CHECK(pb != NULL && pc != NULL && pd != NULL);
    CHECK_EQ(rt_tasks[b]->status, ST_DONE);
    CHECK_EQ(rt_tasks[c]->status, ST_DONE);
    CHECK_EQ(rt_tasks[d]->status, ST_DONE);
    CHECK_EQ(rt_halted, 1);
    CHECK_EQ(rt_error, 0);
}

/* rt_finish of a riverflow wakes the one waiting on it: main is queued and dispatched, and nothing is deadlocked. The
   finished riverflow's record is kept until its waiter has read it (only its frames and parts are reclaimed here). */
static void finish_wakes_the_waiter(void) {
    int a;
    rt_task* m = rt_tasks[0];
    reset();
    a = spawn_one("a");
    rt_frame_free(rt_tasks[a]->frames[0]);
    rt_tasks[a]->nframes = 0;
    clear_ready_queue();                         /* the ready queue holds nothing but what rt_finish queues */
    m->status = ST_WJOIN;
    m->wait_arg = a;
    rt_njoin++;
    rt_jw_add(0, &a, 1);
    CHECK_EQ(rt_qn, 0);
    rt_finish(a);
    CHECK_EQ(rt_tasks[a]->status, ST_DONE);
    CHECK_EQ(rt_cur, 0);
    CHECK_EQ(m->status, ST_READY);
    CHECK_EQ(rt_njoin, 0);
    CHECK_EQ(rt_qn, 0);
    CHECK_EQ(rt_halted, 0);
    CHECK_EQ(rt_error, 0);
}

/* Lane 078: the two real clocks are apart from rt_now (the step count). */
static void the_wall_and_monotonic_clocks_read_the_host(void) {
    int64_t w = rt_wall_clock_ms();
    int64_t m = rt_monotonic_ms();
    int64_t last = m;
    int i;
    CHECK(w > 1600000000000LL);
    CHECK(m >= 0);
    for (i = 0; i < 100000; i++) { int64_t t = rt_monotonic_ms(); CHECK(t >= last); last = t; }
    CHECK(rt_wall_clock_ms() - w < 1000);
    CHECK(rt_now() == (int64_t)rt_step);
}

int main(void) {
    t_init();
    RUN(ret_on_one_frame_sets_the_result);
    RUN(call_then_ret_returns_to_the_caller);
    RUN(susp_returns_step_suspended);
    RUN(chain_base_is_the_lowest_frame_waiting_in_direct_calls);
    RUN(a_resumed_direct_chain_steps_its_lowest_frame);
    RUN(forced_task_starts_unwinding);
    RUN(unwinding_task_frees_its_frames);
    RUN(forced_riverflow_whose_frame_never_stepped_enters_it_once);
    RUN(forced_riverflow_whose_frame_stepped_does_not_enter_it);
    RUN(forced_riverflow_with_two_frames_does_not_enter_them);
    RUN(spent_unwind_budget_logs_the_abandon);
    RUN(a_woken_sender_that_abandons_its_unwind_hands_the_slot_on);
    RUN(unwound_result_steps_the_same_frame_again);
    RUN(a_riverflow_with_no_frames_finishes_without_a_step);
    RUN(an_unknown_step_result_finishes_the_riverflow);
    RUN(finish_of_task_0_abandons_the_others_in_number_order);
    RUN(finish_wakes_the_waiter);
    RUN(the_wall_and_monotonic_clocks_read_the_host);
    T_DONE();
}
