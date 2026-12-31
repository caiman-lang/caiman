// area: main: run one step, finish, process setup, rt_main
// Part of the embedded C runtime (runtime/rt.h lists the order). Lines starting with // are not embedded.
/* One step of riverflow `me`: run its frames until it suspends, finishes, or is unwound. */
/* Recursion of a function that cannot suspend runs on the C stack (decision 22.3 as amended by 103.60). The program runs on one
   stack of CAIMAN_STACK_MB megabytes (default 128, or the `stack_mb` number of the entry package's manifest, which the compiler
   passes as a #define ahead of this text; the environment variable overrides both); a recursive plain function compares its
   frame address with rt_stack_limit on entry (about three instructions) and fails with an explicit error before the stack
   is gone. */
#ifndef RT_STACK_MB_DEFAULT
#define RT_STACK_MB_DEFAULT 128
#endif
#define RT_STACK_RESERVE (256 * 1024) /* below the limit: room for the runtime and the C library while the error is reported */
#define RT_STACK_FALLBACK (4 * 1024 * 1024) /* when the big stack could not be made: stay inside a usual 8 MiB main stack */
static char* rt_stack_limit;
__attribute__((noinline, cold, noreturn, unused)) static void rt_deep(const char* fn) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_b_str(&m, "recursion too deep in `");
    rt_b_str(&m, fn);
    rt_b_str(&m, "` (stack exhausted; CAIMAN_STACK_MB raises it)");
    rt_fail_b(&m);
    rt_exit(1);
    for (;;) {}
}
#define RT_STACK_CHECK(fn) do { if (__builtin_expect((char*)__builtin_frame_address(0) < rt_stack_limit, 0)) rt_deep(fn); } while (0)

/* Lane 285: the lowest frame of the run of frames under the top that wait in direct calls (a negative state), from top b. */
// core: id=runtime.rt_main.rt_chain_base cost=On alloc=no syscalls=0 hot=cg-produce,cg-fetch tune=out of line: a riverflow with one frame does not call it
static inline __attribute__((noinline)) int rt_chain_base(rt_task* t, int b) {
    while (b > 0 && t->frames[b - 1]->state < 0) b--;
    return b;
}

#ifdef RT_PROFILER
RT_SM_NOFP
#endif
// core: id=runtime.rt_main.rt_run_task cost=On alloc=bounded syscalls=0 hot=cg-produce,cg-fetch tune=step loop of one riverflow; a pooled frame and a direct step call (R5, R18) remove the dispatch through rt_step_dispatch
static inline int rt_run_task(int me) {
    rt_task* t = rt_tasks[me];
    if (rt_forced(me)) {
        /* Lane 522 (B-1209): a riverflow cancelled before its first step holds a frame that never ran its state-0 prologue,
           which is what registers the frame's resource parameters for unwinding. The frame registers them here, so each one's
           on_unwind runs (a host resource closes its descriptor) as at a cancel after the first step. */
        if (t->nframes == 1 && t->frames[0]->state == 0) rt_frame_enter(t->frames[0]);
        rt_begin_unwind();
    }
    for (;;) {
        rt_fhdr* top;
        int r, b, n;
        /* An on_unwind whose deadline runs out longjmps back here; its frames are gone and the next one starts. Only an
           unwinding riverflow can be abandoned (rt_tick), so no other step pays for the jump buffer. */
        if (t->unwinding) (void)setjmp(rt_abandon_jb);
        /* Lane 285: a frame with a negative state waits on the frame above it in a direct call. The lowest frame of such a
           run is resumed, and it calls its callee's step again, down to the frame that suspended; so a task step is one
           dispatch, and a frame that returns is the top one (every frame above it returned to it directly). A riverflow
           with one frame pays one compare; the walk is out of line, so the step loop keeps its
           registers (K3). */
        n = t->nframes;
        if (__builtin_expect(n == 1, 1)) {
            b = 0;
        } else if (n > 1) {
            b = rt_chain_base(t, n - 1);
        } else {
            if (!t->unwinding) return STEP_FINISHED;
            if (t->has_budget && t->budget <= 0) rt_abandon_log();
            if (rt_next_unwind(t)) continue;
            return STEP_FINISHED;
        }
        top = t->frames[b];
        rt_st_steps++;
        r = rt_step_dispatch(top);
        if (r == RT_CALL || r == RT_UNWOUND) continue;
        if (r == RT_RET) {
            t->nframes--;
            if (t->nframes == 0) {
                if (!t->unwinding) {
#ifdef RT_ALLOC_PROFILE
                    RT_AT(t->psite);
#endif
                    t->result = rt_alloc(top->retsz);
#ifdef RT_ALLOC_PROFILE
                    RT_AT(0);
#endif
                    memcpy(t->result, top->ret, top->retsz);
                    t->resultsz = top->retsz;
                    t->has_result = 1;
                    rt_frame_free(top);
                    return STEP_FINISHED;
                }
                rt_frame_free(top);
                continue;
            }
            /* The caller reads this frame's result and frees it. */
            continue;
        }
        if (r == RT_SUSP) return STEP_SUSPENDED;
        return STEP_FINISHED;
    }
}

/* A finished riverflow (lane 134): the main one ends the program (every riverflow still unfinished is abandoned, in
   number order); any other frees its local channels, lets go of the branches of a race it was cancelled in, wakes the
   riverflow waiting on it (before its record is reclaimed: the waiter field is in the record) and frees what it owns, its
   record too when it was detached; then the next riverflow runs. */
// core: id=runtime.rt_main.rt_finish cost=On alloc=bounded syscalls=0 hot=none tune=wakes its waiter through the waiter field (rt_wake_done), then enters rt_dispatch; the exit path sorts the unfinished riverflows by number
static inline void rt_finish(int id) {
    rt_task* t = rt_tasks[id];
    rt_buf m;
    t->status = ST_DONE;
    memset(&m, 0, sizeof m);
    if (rt_tracing()) {
        rt_rf(&m, id);
        rt_b_str(&m, !t->unwinding ? "finishes" : t->failed ? "finishes after failure" : "finishes after cancellation");
        rt_logbuf(&m);
    } else rt_untraced();
    if (id == 0) {
        int i, n = 0;
        rt_numslot* a = (rt_numslot*)malloc(sizeof(rt_numslot) * (size_t)(rt_ntasks > 0 ? rt_ntasks : 1));
        if (a == NULL) rt_fail_s("out of memory");
        for (i = 1; i < rt_ntasks; i++) {
            if (rt_tasks[i]->status != ST_DONE) {
                a[n].num = rt_tasks[i]->num;
                a[n].slot = i;
                n++;
            }
        }
        qsort(a, (size_t)n, sizeof *a, rt_cmp_numslot); /* the interpreter's order: by riverflow number, not by slot */
        for (i = 0; i < n; i++) {
            rt_buf b;
            memset(&b, 0, sizeof b);
            rt_tasks[a[i].slot]->status = ST_DONE;
            if (rt_tracing()) {
                rt_rf(&b, a[i].slot);
                rt_b_str(&b, "abandoned at exit");
                rt_logbuf(&b);
            } else rt_untraced();
        }
        free(a);
        rt_halted = 1;
    } else {
        if (rt_woken_now() >= 0) rt_slot_hand_on(rt_woken_now()); /* lane 470 (B-838): a woken sender that finishes without sending passes its slot on */
        rt_reclaim_chans(t);
        rt_release_held(t); /* lane 492: the counted channels named by this riverflow's spawn arguments; after the slot hand-on above, which may name one */
        if (t->race_active) {
            int k;
            /* Cancelled inside a race: its branches are no longer kept until exit; a finished one is freed, a running one
               when it finishes. */
            for (k = 0; k < t->race_n; k++) {
                int s = t->race_ids[k];
                if (rt_tasks[s] == &rt_dead_task) continue;
                if (rt_tasks[s]->status == ST_DONE) rt_reclaim_all(s);
                else rt_tasks[s]->detached = 1;
            }
        }
        rt_wake_done(id);
        if (t->detached) rt_reclaim_all(id);
        else rt_reclaim_parts(t);
        rt_dispatch(id);
    }
}

/* Process setup, run before main. stdout is line-buffered, so each print or trace line reaches a pipe as
   soon as it is written (a reader waiting for a READY line does not block). SIGTERM ends the process with
   status 0 (the clean stop of the broker, broker/FINDINGS.md). The handler writes the stats line and the stats record
   when they are asked for (write, open, getrusage and close; no allocation and no lock) and then calls rt_os_exit_now,
   which is async-signal-safe; it does not sync files, so a program must sync what it needs before the signal.
   In an AddressSanitizer build (gcc defines __SANITIZE_ADDRESS__; whether clang's ASan does is unverified here, and without the macro a build is unchanged) the
   leak check that _exit would skip (B-472) runs, but not in the handler (B-1147, lane 393): the check takes the allocator
   lock, which a signal that lands inside malloc or free holds, so it is not async-signal-safe. The handler writes the stats,
   records the request (rt_term_pending), arms the guard (rt_lsan_guard_ms, 3 seconds: the time the program may take to
   reach a safe point) and returns. RT_TERM_POINT, at the top of the scheduler loop (rt_main) and after an interrupted wait
   (rt_poll_fds), calls rt_term_safe_point: ordinary code, with no allocator lock held, which re-arms the guard for the check
   itself (RT_LSAN_CHECK_MS, 30 seconds), runs __lsan_do_leak_check (in rt_term_check, which first spills the callee-saved
   registers, 461v FINDING P1) and ends the process with status 0. Every Caiman block stays reachable from rt_blocks until
   rt_exit, so the check finds raw malloc memory that nothing points to, not Caiman blocks. A second SIGTERM while one is pending is absorbed. An AddressSanitizer build runs the scheduler on a thread of its own
   (rt_os_run_on_stack), and that function blocks SIGTERM on the main thread, which waits in the join, so a SIGTERM from outside
   is delivered to the scheduler thread: the handler runs there and a wait in epoll_wait or poll returns EINTR into the safe point
   (lane 461, 393v FINDING P1). A program that never reaches a safe point (one long plain
   function) ends at the guard (rt_on_guard: one line on stderr, status 0, no leak report). A plain build has no safe point
   (RT_TERM_POINT is empty) and the handler ends the process at once.
   runtime/tests/test_sigterm_lsan.c runs the cases 200 times. */
#if RT_ASAN
void __lsan_do_leak_check(void);
#define RT_LSAN_CHECK_MS 30000u
static volatile unsigned rt_lsan_guard_ms = 3000;
static volatile int rt_term_pending = 0;
/* inline: the split C build (cgen split_runtime) reads a plain `static` line as a global */
// core: id=runtime.rt_main.rt_on_guard cost=syscall alloc=no syscalls=2 hot=none tune=AddressSanitizer build only
static inline void rt_on_guard(int sig) {
    static const char msg[] = "caiman: leak check cut at the guard, no leak report\n";
    (void)sig;
    if (rt_os_write(2, msg, sizeof msg - 1) < 0) { /* nothing to report it to */ }
    rt_os_exit_now(0);
}
/* The check itself (lane 461 fix round 461b, 461v FINDING P1). It runs on the thread it scans, and LeakSanitizer misses a
   block that only a callee-saved register of that thread holds (rt_poll_fds keeps pf in r14 across the safe point), so the
   check would report a live block as a leak. __builtin_unwind_init makes this function save every callee-saved register in
   its own frame, which the scan covers as stack. It has to sit in a function that is not inlined: in an inlined one the
   registers stay in the caller and nothing is spilled. It has no `// core:` entry: its cost is that of rt_term_safe_point, which
   calls it (the entry of a new function would need a baseline in bench/core_baselines.json, which only core_map.py writes). */
__attribute__((noinline, cold)) static void rt_term_check(void) {
    __builtin_unwind_init();
    rt_os_arm_exit_guard(RT_LSAN_CHECK_MS, rt_on_guard);
    __lsan_do_leak_check();
    rt_os_exit_now(0);
}
// core: id=runtime.rt_main.rt_term_safe_point cost=syscall alloc=no syscalls=4 hot=none tune=AddressSanitizer build only: one call per scheduler step, a load and a branch while no SIGTERM is pending
static inline void rt_term_safe_point(void) {
    if (!rt_term_pending) return;
    rt_term_check();
}
#endif
// core: id=runtime.rt_main.rt_on_sigterm cost=syscall alloc=no syscalls=1 hot=none tune=the common case of a plain build; the leak-check path of an AddressSanitizer build also calls rt_os_arm_exit_guard (3 more) and is not counted
static inline void rt_on_sigterm(int sig) {
    (void)sig;
#if RT_ASAN
    if (rt_term_pending) return; /* a second request while the first waits for its safe point */
    rt_term_pending = 1;
#endif
#ifdef RT_ALLOC_PROFILE
    rt_prof_write();
#ifdef RT_DEBUG_HEAP
    rt_dh_write_r("sigterm");
#endif
    rt_stats_report(rt_stats_print);
#else
#ifdef RT_PROFILER
    rt_stats_report(rt_stats_print);
#else
    rt_stats_report(rt_stats_on);
#endif
#endif
#ifdef RT_PROFILER
    rt_sample_write();
#endif
#if RT_ASAN
    rt_os_arm_exit_guard(rt_lsan_guard_ms, rt_on_guard); /* unblocks SIGALRM (the guard must fire even when this signal came out of the profiler's SIGALRM handler), then one timer */
#else
#ifdef RT_PROFILER
    if (rt_sm_final_req) return; /* lane 474: a snapshot write was running; the final write and the exit follow its rename (rt_sm_emit) */
#endif
    rt_os_exit_now(0);
#endif
}
#ifdef RT_PROFILER
/* SIGUSR1 writes every report this build has: the allocation report (lane 020) and a snapshot of the profile (lane 403: the
   sampler goes on, the file is renamed whole over the profile path). The final write is the exit and SIGTERM path. */
// core: id=runtime.rt_main.rt_on_usr1 cost=syscall alloc=no syscalls=5 hot=none tune=profile build only: calls rt_sample_snapshot (5 syscalls), and rt_prof_write (4 more) when the allocation profile is built too
static void rt_on_usr1(int sig) {
    (void)sig;
#ifdef RT_ALLOC_PROFILE
    rt_prof_write();
#endif
    rt_sample_snapshot();
}
#endif
// core: id=runtime.rt_main.rt_on_drain_guard cost=syscall alloc=no syscalls=2 hot=none tune=drain guard handler if program does not exit within drain_ms + 1000
static inline void rt_on_drain_guard(int sig) {
    static const char msg[] = "caiman: sigterm drain timed out at guard\n";
    (void)sig;
    if (rt_os_write(2, msg, sizeof msg - 1) < 0) { /* nothing to report it to */ }
    rt_os_exit_now(0);
}

// core: id=runtime.rt_main.rt_term_waiting cost=O1 alloc=no syscalls=0 hot=none tune=true when a riverflow waits on B-2412 rt_term_chan or B-2395 drain channel/cancel tokens
static inline int rt_term_waiting(void) {
    if (rt_drain_active && rt_drain_phase < 2 && rt_term_fd >= 0) {
        if (rt_drain_ev_chan >= 0 && rt_chans != NULL && rt_drain_ev_chan < rt_nchans &&
            rt_chans[rt_drain_ev_chan] != &rt_dead_chan) {
            rt_chan* dc = rt_chans[rt_drain_ev_chan];
            if (dc->rw_head >= 0 || dc->sel_rw.head != NULL) return 1;
        }
        if (rt_cancel_tab != NULL) {
            int as = rt_cancel_lookup(rt_drain_accept_cancel);
            int is = rt_cancel_lookup(rt_drain_inflight_cancel);
            if ((as > 0 && rt_cancel_tab[as].waiter_head >= 0) ||
                (is > 0 && rt_cancel_tab[is].waiter_head >= 0)) return 1;
        }
    }
    return rt_term_fd >= 0 && !rt_term_delivered &&
           rt_term_chan >= 0 && rt_chans != NULL && rt_term_chan < rt_nchans &&
           rt_chans[rt_term_chan] != &rt_dead_chan &&
           rt_chans[rt_term_chan]->rw_head >= 0;
}

// core: id=runtime.rt_main.rt_drain_push_ev cost=O1 alloc=bounded syscalls=0 hot=none tune=pushes drain phase into non-blocking POL_DROPOLDEST drain event channel
static inline void rt_drain_push_ev(int64_t ev) {
    if (rt_drain_ev_chan >= 0 && rt_chans != NULL && rt_drain_ev_chan < rt_nchans &&
        rt_chans[rt_drain_ev_chan] != &rt_dead_chan) {
        (void)rt_chan_send(rt_drain_ev_chan, &ev);
    }
}

// core: id=runtime.rt_main.rt_drain_to_draining cost=On alloc=bounded syscalls=1 hot=none tune=transitions Running -> Draining, fires accept_cancel, arms grace deadline and guard
static inline void rt_drain_to_draining(int sig, int64_t grace_ms) {
    uint64_t now, add_ns, dl;
    int64_t gms;
    if (!rt_drain_active || rt_drain_phase != 0) return;
    gms = grace_ms > 0 ? (grace_ms > 3600000 ? 3600000 : grace_ms) : 0;
    now = rt_dl_clock_ns();
    add_ns = (uint64_t)gms * 1000000ull;
    dl = __builtin_add_overflow(now, add_ns, &dl) ? UINT64_MAX : (dl == 0 ? 1 : dl);
    rt_drain_phase = 1;
    rt_drain_sig = sig;
    rt_drain_dl_ns = dl;
    if (!rt_seeded) {
        rt_os_arm_exit_guard((unsigned)(gms + 1000), rt_on_drain_guard);
        rt_drain_guard_armed = 1;
    }
    if (rt_drain_accept_cancel > 0) rt_cancel_fire(rt_drain_accept_cancel);
    rt_drain_push_ev(1);
}

// core: id=runtime.rt_main.rt_drain_to_stopped cost=On alloc=bounded syscalls=1 hot=none tune=transitions Draining -> Stopped, fires inflight_cancel, closes signal descriptor
static inline void rt_drain_to_stopped(int sig) {
    if (!rt_drain_active || rt_drain_phase >= 2) return;
    rt_drain_phase = 2;
    rt_drain_sig = sig;
    rt_drain_dl_ns = 0;
    if (rt_drain_accept_cancel > 0) rt_cancel_fire(rt_drain_accept_cancel);
    if (rt_drain_inflight_cancel > 0) rt_cancel_fire(rt_drain_inflight_cancel);
    rt_drain_push_ev(2);
    if (rt_term_fd >= 0) {
        if (rt_term_ep_reg && rt_ep_fd >= 0) {
            rt_os_rx_forget(rt_ep_fd, rt_term_fd);
            rt_term_ep_reg = 0;
        }
        rt_os_term_close(rt_term_fd);
        rt_term_fd = -1;
    }
}

// core: id=runtime.rt_main.rt_drain_fire_sig cost=On alloc=bounded syscalls=1 hot=none tune=dispatches first signal to Draining and second signal to immediate Stopped
static inline void rt_drain_fire_sig(int sig) {
    if (!rt_drain_active) return;
    if (rt_drain_phase == 0) {
        rt_drain_to_draining(sig, rt_drain_grace_ms);
    } else if (rt_drain_phase == 1) {
        rt_drain_to_stopped(sig);
    }
}

/* Consumes SIGTERM/SIGINT from rt_term_fd; routes to B-2395 two-phase drain when active, else legacy B-2412 single-shot channel. */
// core: id=runtime.rt_main.rt_term_on_ready cost=syscall alloc=bounded syscalls=5 hot=none tune=non-polling SIGTERM/SIGINT delivery
static inline void rt_term_on_ready(void) {
    int sig_got;
    int64_t sig15 = 15;
    if (rt_term_fd < 0) return;
    sig_got = rt_os_term_consume(rt_term_fd);
    if (sig_got == 0) return;
    if (rt_drain_active) {
        rt_drain_fire_sig(sig_got);
        return;
    }
    if (rt_term_delivered) return;
    rt_term_delivered = 1;
    if (rt_term_ep_reg && rt_ep_fd >= 0) {
        rt_os_rx_forget(rt_ep_fd, rt_term_fd);
        rt_term_ep_reg = 0;
    }
    rt_os_term_close(rt_term_fd);
    rt_term_fd = -1;
    rt_os_arm_exit_guard((unsigned)(rt_term_drain_ms + 1000), rt_on_drain_guard);
    if (rt_term_chan >= 0 && rt_chans != NULL && rt_term_chan < rt_nchans &&
        rt_chans[rt_term_chan] != &rt_dead_chan) {
        rt_chan* c = rt_chans[rt_term_chan];
        if ((int64_t)c->count < c->cap) rt_chan_push(c, &sig15);
    }
}

// core: id=runtime.rt_main.rt_drain_install cost=syscall alloc=bounded syscalls=2 hot=none tune=installs opt-in two-phase SIGTERM/SIGINT drain state and opens signal descriptor
static inline int rt_drain_install(int64_t grace_ms) {
    int64_t gms, ac, ic;
    int fd, ch;
    if (grace_ms < 0) return -1;
    gms = grace_ms > 3600000 ? 3600000 : grace_ms;
    if (rt_drain_active) {
        rt_drain_grace_ms = gms;
        return 1;
    }
    ac = rt_cancel_new(0);
    ic = rt_cancel_new(0);
    if (ac <= 0 || ic <= 0) {
        if (ac > 0) rt_cancel_release(ac);
        if (ic > 0) rt_cancel_release(ic);
        return -1;
    }
    fd = rt_os_term_open();
    if (fd < 0 && !rt_seeded) {
        rt_cancel_release(ac);
        rt_cancel_release(ic);
        return -1;
    }
    ch = rt_chan_new(4, POL_DROPOLDEST, sizeof(int64_t), 0, NULL);
    rt_chans[ch]->seeded = 0; /* internal drain event channel delivers immediately without perturbing rt_sim_rng */
    rt_drain_accept_cancel = ac;
    rt_drain_inflight_cancel = ic;
    rt_drain_ev_chan = ch;
    rt_drain_phase = 0;
    rt_drain_sig = 0;
    rt_drain_dl_ns = 0;
    rt_drain_grace_ms = gms;
    rt_drain_guard_armed = 0;
    rt_term_delivered = 0;
    rt_term_ep_reg = 0;
    rt_term_fd = fd;
    rt_drain_active = 1;
    return 1;
}

// core: id=runtime.rt_main.rt_drain_trigger cost=On alloc=bounded syscalls=1 hot=none tune=programmatic Running -> Draining transition
static inline void rt_drain_trigger(int64_t grace_ms) {
    int64_t g;
    if (!rt_drain_active) return;
    g = grace_ms >= 0 ? (grace_ms > 3600000 ? 3600000 : grace_ms) : rt_drain_grace_ms;
    if (rt_drain_phase == 0) rt_drain_to_draining(0, g);
}

// core: id=runtime.rt_main.rt_drain_cleanup cost=syscall alloc=no syscalls=2 hot=none tune=disarms guard, releases drain tokens/channel/cancel_tab at exit for 0 LSan leaks
static inline void rt_drain_cleanup(void) {
    if (rt_drain_guard_armed) {
        rt_os_disarm_exit_guard();
        rt_drain_guard_armed = 0;
    }
    if (rt_drain_active) {
        rt_drain_active = 0;
        rt_drain_phase = 0;
        rt_drain_sig = 0;
        rt_drain_dl_ns = 0;
        if (rt_drain_accept_cancel > 0) {
            rt_cancel_release(rt_drain_accept_cancel);
            rt_drain_accept_cancel = 0;
        }
        if (rt_drain_inflight_cancel > 0) {
            rt_cancel_release(rt_drain_inflight_cancel);
            rt_drain_inflight_cancel = 0;
        }
        if (rt_drain_ev_chan >= 0 && rt_chans != NULL && rt_drain_ev_chan < rt_nchans &&
            rt_chans[rt_drain_ev_chan] != &rt_dead_chan) {
            rt_chan* c = rt_chans[rt_drain_ev_chan];
            c->sw_head = c->sw_tail = c->rw_head = c->rw_tail = -1;
            c->sel_rw.head = c->sel_rw.tail = c->sel_sw.head = c->sel_sw.tail = NULL;
            if (c->buf != NULL) rt_free_block(c->buf);
            if (c->vis != NULL) rt_free_block(c->vis);
            rt_free_block(c);
            rt_chans[rt_drain_ev_chan] = &rt_dead_chan;
        }
        rt_drain_ev_chan = -1;
    }
    if (rt_term_fd >= 0) {
        if (rt_term_ep_reg && rt_ep_fd >= 0) {
            rt_os_rx_forget(rt_ep_fd, rt_term_fd);
            rt_term_ep_reg = 0;
        }
        rt_os_term_close(rt_term_fd);
        rt_term_fd = -1;
    }
    rt_cancel_tab_release();
    rt_sim_drain_reset();
}

/* Program-visible SIGTERM drain channel (B-2412). Programs that never call this keep rt_on_sigterm unchanged. */
// core: id=runtime.rt_main.rt_term_signal_with_drain cost=syscall alloc=bounded syscalls=2 hot=none tune=creates 1-slot SIGTERM drain channel once and opens OS signal descriptor
static inline int rt_term_signal_with_drain(int64_t drain_ms) {
    if (drain_ms >= 0) rt_term_drain_ms = drain_ms > 3600000 ? 3600000 : drain_ms;
    if (rt_term_chan >= 0) return rt_term_chan;
    rt_term_chan = rt_chan_new(1, POL_BLOCK, sizeof(int64_t), 0, NULL);
    rt_term_delivered = 0;
    rt_term_ep_reg = 0;
    rt_term_fd = rt_os_term_open();
    return rt_term_chan;
}

// core: id=runtime.rt_main.rt_term_signal cost=syscall alloc=bounded syscalls=2 hot=none tune=default 25000 ms SIGTERM drain channel
static inline int rt_term_signal(void) {
    return rt_term_signal_with_drain(25000);
}

// core: id=runtime.rt_main.rt_term_cleanup cost=syscall alloc=no syscalls=1 hot=none tune=closes unwatched SIGTERM descriptor and cleans up drain/context runtime tables at exit
static inline void rt_term_cleanup(void) {
    int i;
    rt_drain_cleanup();
    for (i = 0; i < rt_ntasks; i++) {
        if (rt_tasks[i] != &rt_dead_task && rt_tasks[i]->ctx_stk != NULL) {
            rt_free_block(rt_tasks[i]->ctx_stk);
            rt_tasks[i]->ctx_stk = NULL;
            rt_tasks[i]->ctx_depth = 0;
            rt_tasks[i]->ctx_cap = 0;
        }
    }
}

// core: id=runtime.rt_main.rt_init_process cost=syscall alloc=no syscalls=2 hot=none tune=none
static inline void rt_init_process(void) {
    const char* tm = getenv("CAIMAN_TRACE");
    rt_stdin_ok = rt_os_sanitize_stdin();
    (void)rt_fd_cap_get();
    setvbuf(stdout, NULL, _IOLBF, 0);
    if (tm != NULL && strcmp(tm, "off") == 0) rt_trace_mode = 0;
    if (tm != NULL && strcmp(tm, "stderr") == 0) rt_trace_mode = 2;
    if (tm != NULL && (strcmp(tm, "on") == 0 || strcmp(tm, "stdout") == 0)) rt_trace_mode = 1;
    {
        /* Lane 077: CAIMAN_SEED=<decimal u64> runs the interpreter's seeded model (rt_sim_init); the whole trace goes to stdout, as the
           interpreter's --seed prints it, unless CAIMAN_TRACE says otherwise. Anything else is refused before main runs. */
        const char* sd = getenv("CAIMAN_SEED");
        if (sd != NULL) {
            uint64_t seed = 0;
            if (!rt_sim_parse_seed(sd, &seed)) {
                fprintf(stderr, "error: CAIMAN_SEED expects a number, got %s\n", sd);
                exit(2);
            }
            rt_sim_init(seed);
            rt_dl_virt_clock = rt_sim_dl_clock_ns;
            if (tm == NULL) rt_trace_mode = 1;
        }
    }
    {
        const char* st = getenv("CAIMAN_STATS");
        const char* sj = getenv("CAIMAN_STATS_JSON"); /* the stats record's path (lane 209, docs/spec/STATS_JSON.md) */
        size_t k = sj != NULL ? strlen(sj) : 0;
        if (st != NULL && strcmp(st, "1") == 0) rt_stats_on = 1;
        if (k >= sizeof rt_stats_json_path) fprintf(stderr, "warning: CAIMAN_STATS_JSON is longer than %d bytes: no stats record\n", (int)sizeof rt_stats_json_path - 1);
        else if (k > 0) memcpy(rt_stats_json_path, sj, k + 1);
    }
#ifdef RT_PROFILER
    rt_stats_print = rt_stats_on; /* rt_sample_init sets rt_stats_on for its hooks; only CAIMAN_STATS=1 prints the line */
#endif
#ifdef RT_ALLOC_PROFILE
    rt_prof_init();
#ifdef RT_DEBUG_HEAP
    rt_dh_init();
#endif
#endif
#ifdef RT_PROFILER
    rt_sample_init();
    rt_os_on_usr1(rt_on_usr1);
#endif
    rt_crc_select();
    rt_os_on_term(rt_on_sigterm);
    rt_os_ignore_broken_pipe(); /* a closed peer must be an Err, not a signal (a send may not be able to say so itself) */
}

// core: id=runtime.rt_main.rt_main cost=On alloc=bounded syscalls=0 hot=none tune=program driver: the syscalls are the program's own; the scheduler waits only through rt_dispatch
static inline int rt_main(rt_fhdr* root) {
    rt_task* t = (rt_task*)rt_alloc(sizeof(rt_task));
    (void)rt_serial_ctr; /* read by the serial of each resource (MkRecord); a program may build none */
    rt_buf m;
    memset(&m, 0, sizeof m);
    t->name = "main";
    t->status = ST_READY;
    t->dl_heap_idx = -1;
    t->uring_slot = -1;
    t->num = 0;
    t->jw = -1;
    t->cwait_slot = -1;
    t->cwait_prev = -1;
    t->cwait_next = -1;
    t->sel_winner = -1;
    t->sel_after_arm = -1;
    t->sel_ctx_arm = -1;
    t->sel_ctx_dl_ns = 0;
#ifdef RT_PROFILER
    rt_push_frame(t, rt_sm_root(root));
#else
    rt_push_frame(t, root);
#endif
    rt_add_task(t);
#ifdef RT_ALLOC_PROFILE
    rt_prof_rf = 0;
#endif
    rt_cur = 0;
    if (rt_tracing()) {
        rt_rf(&m, 0);
        rt_b_str(&m, "runs");
        rt_logbuf(&m);
    } else rt_untraced();
#ifdef RT_PROFILER
    rt_sample_switch_in(0); /* the first run of main is not a dispatch: the profiler counts it here */
#endif
    /* Lane 284 (F1): a riverflow other than main failed; rt_fail_b logged it and jumped here. It unwinds like a cancelled riverflow
       (the on_unwind of its resource bindings, its frames freed), marked failed, and finishes when the unwind is done (rt_finish).
       rt_run_task calls setjmp too, so gcc never inlines it here: this loop stays a call per step. */
    rt_fail_armed = 1;
    if (setjmp(rt_fail_jb)) {
        /* rt_fail_b already set failed = 1 and ran rt_begin_unwind() + rt_pclean_drain() before longjmp popped C stack frames. */
    }
    while (!rt_halted) {
        int me = rt_cur;
        RT_TERM_POINT(); /* AddressSanitizer builds only: a SIGTERM waiting for its leak check (B-1147) */
        if (rt_run_task(me) == STEP_FINISHED) rt_finish(me);
    }
    if (rt_error) {
        fprintf(stderr, "error: deadlock: every unfinished riverflow is blocked\n");
        rt_exit(1);
    }
    rt_exit(0);
    return 0;
}

/* rt_main on a stack of the configured budget; the limit is set from the frame address where the program starts. */
// core: id=runtime.rt_main.rt_stack_bytes cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline size_t rt_stack_bytes(void) {
    const char* e = getenv("CAIMAN_STACK_MB");
    long mb = RT_STACK_MB_DEFAULT;
    if (e != NULL && atol(e) > 0) mb = atol(e);
    return (size_t)mb * 1024 * 1024;
}
static int rt_big_ret;
/* Lane 256: with CAIMAN_TRACE on (stdout or stderr) one line on stderr says which stack the program runs on, so the silent
   fallback is visible; the quiet default and CAIMAN_TRACE=off print nothing, and stdout never changes. */
// core: id=runtime.rt_main.rt_stack_note cost=syscall alloc=no syscalls=1 hot=none tune=none
static inline void rt_stack_note(size_t bytes, const char* path) {
    if (rt_tracing()) fprintf(stderr, "trace: stack %lu MiB (%s)\n", (unsigned long)(bytes / (1024 * 1024)), path);
}
// core: id=runtime.rt_main.rt_big_run cost=On alloc=bounded syscalls=0 hot=none tune=none
static inline void rt_big_run(void* root) {
    size_t b = rt_stack_bytes();
    rt_stack_limit = (char*)__builtin_frame_address(0) - (b - RT_STACK_RESERVE - 4096);
    rt_stack_note(b, "big");
    rt_big_ret = rt_main((rt_fhdr*)root);
}
// core: id=runtime.rt_main.rt_main_big cost=On alloc=bounded syscalls=0 hot=none tune=none
static inline int rt_main_big(rt_fhdr* root) {
    if (rt_os_run_on_stack(rt_stack_bytes(), rt_big_run, root) != 0) {
        rt_stack_limit = (char*)__builtin_frame_address(0) - RT_STACK_FALLBACK;
        rt_stack_note(RT_STACK_FALLBACK, "fallback");
        rt_big_ret = rt_main(root);
    }
    return rt_big_ret;
}

/* Lane 528 (B-473, DECISIONS 117.528): at exit, when no channel record is left (every used slot of rt_chans is the dead sentinel), the three
   tables the channels lived in are freed: the slot table rt_chans and its free list rt_cfree (the first channel of a program allocates them)
   and the tombstone table rt_dead_tab (the first creator-finish reclaim allocates it). Without it a test unit whose channels are all freed
   still measures 2 or 3 live blocks, and a program leaves 3 more than its channel-free twin. A program that still holds a channel record
   keeps its tables and its numbers. rt_exit calls it after the profiler's final write (the one exit-time reader of the tables) and before
   every report that counts blocks. The pointers are cleared before the first free, so a re-entry of rt_exit (the debug heap's bad-free path)
   finds nothing to free, and a second call does nothing; rt_capchans and rt_dead_cap keep their values (they print as chan_cap and dead_cap);
   rt_nchans is cleared too, so a loop over the used slots reads no slot. Nothing makes a channel after it: the process ends. Not
   async-signal-safe: the SIGTERM handler does not call it. */
#define RT_HAS_SYNCX_CLEANUP 1
static void (*rt_syncx_cleanup_fn)(void) = NULL;

// core: id=runtime.rt_main.rt_chan_tables_release cost=On alloc=no syscalls=0 hot=none tune=one scan of the used channel slots at exit, once; no hot path
static inline void rt_chan_tables_release(void) {
    rt_chan** chans;
    int* cfree;
    rt_dead_info* dead;
    int k;
    rt_drain_cleanup();
    if (rt_syncx_cleanup_fn != NULL) rt_syncx_cleanup_fn();
    if (rt_chans == NULL) return;
    for (k = 0; k < rt_nchans; k++)
        if (rt_chans[k] != &rt_dead_chan) return;
    chans = rt_chans;
    cfree = rt_cfree;
    dead = rt_dead_tab;
    rt_chans = NULL;
    rt_cfree = NULL;
    rt_dead_tab = NULL;
    rt_nchans = 0;
    rt_free_block(chans);
    if (cfree != NULL) rt_free_block(cfree);
    if (dead != NULL) rt_free_block(dead);
}
