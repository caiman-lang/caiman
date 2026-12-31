// area: trace: trace lines, failure messages
// Part of the embedded C runtime (runtime/rt.h lists the order). Lines starting with // are not embedded.
/* A message: "riverflow <number> " is the start of most of them. `id` is a slot of rt_tasks (a live record); the number is the
   riverflow's own (lane 134: the interpreter's task index, never reused). */
// core: id=runtime.rt_trace.rt_rf cost=On alloc=bounded syscalls=0 hot=none tune=none
static inline void rt_rf(rt_buf* m, int id) {
    rt_b_str(m, "riverflow ");
    rt_b_int(m, rt_tasks[id]->num);
    rt_b_str(m, " ");
}

/* One trace line, numbered like interp.rs's log(). */
/* Where trace lines go (R-OUT-2): 3 quiet (the default: `print` writes its text as a plain stdout line, every other
   trace line is dropped), 1 stdout with the full trace (CAIMAN_TRACE=on), 2 stderr, 0 nowhere (`print` too). Set from
   CAIMAN_TRACE in rt_init_process. The step counter advances in every mode, so numbering does not depend on the sink. */
static int rt_trace_mode = 3;
/* A trace line is built only when this holds (D1: one predicted branch). */
// core: id=runtime.rt_trace.rt_tracing cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int rt_tracing(void) {
    return rt_trace_mode == 1 || rt_trace_mode == 2;
}
/* The text of a `print` is built when this holds: the full trace, or the plain default. */
// core: id=runtime.rt_trace.rt_printing cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int rt_printing(void) {
    return rt_trace_mode != 0;
}
/* The step counter advances for a line that is not built, so numbering is the same in every mode. */
// core: id=runtime.rt_trace.rt_untraced cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_untraced(void) {
    rt_step++;
}
// core: id=runtime.rt_trace.rt_logbuf cost=syscall alloc=no syscalls=1 hot=none tune=none
static inline void rt_logbuf(rt_buf* m) {
    FILE* sink;
    rt_step++;
    if (rt_trace_mode == 0 || rt_trace_mode == 3) { rt_buf_free(m); return; }
    sink = rt_trace_mode == 2 ? stderr : stdout;
    fprintf(sink, "step %llu: ", (unsigned long long)rt_step);
    if (m->n > 0) fwrite(m->p, 1, m->n, sink);
    putc('\n', sink);
    rt_buf_free(m);
}
/* A bare line on stdout (R-OUT-1): the broker's READY line. */
// core: id=runtime.rt_trace.rt_raw_line cost=syscall alloc=no syscalls=1 hot=none tune=none
static inline void rt_raw_line(rt_bytes s) {
    if (s.n > 0) fwrite(s.p, 1, (size_t)s.n, stdout);
    putchar('\n');
}

/* One plain line on fd 2 (R-OUT-4, lane 076): the text in rt_sb and a newline, written at once, whatever CAIMAN_TRACE says. It is
   not a trace step (rt_step does not move). With CAIMAN_TRACE=stderr it keeps program order with the trace lines, which are also
   written at once on stderr. */
// core: id=runtime.rt_trace.rt_eprint_text cost=syscall alloc=bounded syscalls=1 hot=none tune=none
static inline void rt_eprint_text(void) {
    rt_b_str(&rt_sb, "\n");
    fwrite(rt_sb.p, 1, (size_t)rt_sb.n, stderr);
}

// core: id=runtime.rt_trace.rt_trace_text cost=On alloc=bounded syscalls=0 hot=none tune=none
static inline void rt_trace_text(const char* verb) {
    rt_buf m;
    if (rt_trace_mode == 3 && verb[0] == 'p') {          /* the default: `print` is a plain line */
        rt_step++;
        if (rt_sb.n > 0) fwrite(rt_sb.p, 1, rt_sb.n, stdout);
        putc('\n', stdout);
        return;
    }
    if (!rt_tracing()) { rt_untraced(); return; }
    memset(&m, 0, sizeof m);
    rt_rf(&m, rt_cur);
    rt_b_str(&m, verb);
    rt_b_str(&m, ": ");
    rt_b_bytes(&m, rt_sb.p, rt_sb.n);
    rt_logbuf(&m);
}

static inline void rt_begin_unwind(void);
__attribute__((noinline, cold)) static void rt_pclean_drain(rt_task* t);

// core: id=runtime.rt_trace.rt_fail_b cost=syscall alloc=bounded syscalls=1 hot=none tune=none
static inline void rt_fail_b(rt_buf* msg) {
    int me = rt_cur;
    rt_buf m;
#ifdef RT_PROFILER
    rt_hp_arena_pending = NULL;
#endif
    memset(&m, 0, sizeof m);
    rt_rf(&m, me);
    rt_b_str(&m, "fails: ");
    rt_b_bytes(&m, msg->p, msg->n);
    rt_logbuf(&m);
    /* The main program is riverflow 0: its stop is named by the function only (layer 0 to 3 text has no riverflow). */
    if (me == 0) fprintf(stderr, "error: runtime error in `%s`: %.*s\n", rt_tasks[me]->name, (int)msg->n, msg->p == NULL ? "" : msg->p);
    else fprintf(stderr, "error: runtime error in riverflow %lld (`%s`): %.*s\n", (long long)rt_tasks[me]->num, rt_tasks[me]->name,
            (int)msg->n, msg->p == NULL ? "" : msg->p);
    /* Lane 284 (F1, F3): a failure in main ends the program with status 1; so does one outside a riverflow's own step (the
       scheduler's, where the running riverflow is not ready) and an internal error (rt_fail_fatal). Any other ends only its
       riverflow: it jumps back to the scheduler (rt_fail_jb, rt_main), skipping the plain C frames in between (F7: a Bytes one
       of them holds is not freed). An on_unwind that fails is abandoned like one past its deadline (F4): its frames go, the
       next one starts. */
    if (me == 0 || rt_fail_fatal || !rt_fail_armed || rt_tasks[me]->status != ST_READY) rt_exit(1);
    rt_buf_free(msg);
#ifdef RT_ALLOC_PROFILE
    rt_site_cur = 0; /* the jump skips the RT_AT and RT_ZONE resets of the frames in between */
#endif
    if (rt_tasks[me]->unwinding) {
        rt_task* t = rt_tasks[me];
        int i, nf = t->nframes;
        t->nframes = 0;
        t->has_budget = 0;
        __asm__ volatile("" ::: "memory");
        if (t->pclean != NULL) rt_pclean_drain(t);
        for (i = 0; i < nf; i++) { rt_frame_drop(t->frames[i]); rt_frame_free(t->frames[i]); }
        longjmp(rt_abandon_jb, 1);
    }
    /* Snapshot resource slots into rt_uwq and unwind plain/wrapped C stack frames BEFORE longjmp destroys them (B-2298). */
    rt_tasks[me]->failed = 1;
    rt_begin_unwind();
    longjmp(rt_fail_jb, 1);
}

// core: id=runtime.rt_trace.rt_fail_s cost=On alloc=bounded syscalls=0 hot=none tune=none
static inline void rt_fail_s(const char* s) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_b_str(&m, s);
    rt_fail_b(&m);
}

/* to_int: truncate toward zero; NaN and values outside Int stop the program. */
// core: id=runtime.rt_trace.rt_f_to_int cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int64_t rt_f_to_int(double x) {
    if (!(x >= -9223372036854775808.0 && x < 9223372036854775808.0)) rt_fail_s("float out of range for Int");
    return (int64_t)x;
}
