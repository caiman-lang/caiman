// area: sched: dispatch, suspend, unwind, spawn, cancel, join, race
// Part of the embedded C runtime (runtime/rt.h lists the order). Lines starting with // are not embedded.
/* Lane 077 (DECISIONS 103.76 AD1): the seeded dispatch, a port of interp.rs `dispatch_seeded`. The ready queue plays no part in a seeded
   run (the interpreter's enqueue does nothing there): it is emptied, and the runnable riverflows are listed by riverflow number
   (not by slot: a freed slot is reused). With two or more, one draw picks the next, uniformly; the tick advances by one. The pick is
   then the only entry of the queue, so rt_dispatch's own loop starts it (its "runs" line, the descriptor bookkeeping). With none
   runnable but a message not yet visible, the tick jumps to the smallest visible tick and the trace says so. A descriptor wait
   (ST_WFD) is runnable only when the host reported it ready (fd_ready, or a deadline that passed), and the host is asked only when
   nothing else can run, as in an unseeded run. Returns 1 when a riverflow was queued, 0 when the run is over (all done) or
   deadlocked (halted). */
static inline int rt_sim_drain_next_tick(uint64_t now_tick, uint64_t* out_tick);
static inline void rt_sim_drain_fire_due(uint64_t now_tick);
static inline __attribute__((noinline, cold)) void rt_sel_wake_list(rt_sel_list* list, int wake_all);

// core: id=runtime.rt_sched.rt_sel_sim_mask cost=On alloc=no syscalls=0 hot=none tune=seeded runs only; computes bitmask of ready select arms for ST_WSELECT task
static inline uint64_t rt_sel_sim_mask(int i) {
    rt_task* t = rt_tasks[i];
    uint64_t mask = 0;
    uint64_t now = rt_dl_clock_ns();
    uint64_t ctx_dl = t->sel_ctx_dl_ns > 0 ? t->sel_ctx_dl_ns : rt_ctx_top_deadline_ns(i);
    int k;
    if (t->sel_nodes != NULL && t->sel_n > 0) {
        for (k = 0; k < t->sel_n; k++) {
            rt_sel_node* nd = &t->sel_nodes[k];
            int ci;
            if (nd->list == NULL || nd->arm_idx < 0 || nd->arm_idx >= 64) continue;
            for (ci = 0; ci < rt_nchans; ci++) {
                rt_chan* c = rt_chans[ci];
                if (c == &rt_dead_chan) continue;
                if (nd->list == &c->sel_rw) {
                    if (rt_front_visible(c)) mask |= (UINT64_C(1) << nd->arm_idx);
                    break;
                }
                if (nd->list == &c->sel_sw) {
                    if (rt_has_room(ci)) mask |= (UINT64_C(1) << nd->arm_idx);
                    break;
                }
            }
        }
    }
    if (t->sel_ctx_arm >= 0 && t->sel_ctx_arm < 64) {
        int c_fired = (t->cwait_slot > 0 && rt_cancel_tab != NULL && t->cwait_slot < rt_cancel_n && rt_cancel_tab[t->cwait_slot].fired) ||
                      rt_cancel_is_fired(rt_ctx_top_cancel(i));
        int c_dl = (t->wait_deadline_ns > 0 && now >= t->wait_deadline_ns &&
                    (t->sel_after_arm < 0 || (ctx_dl > 0 && ctx_dl <= now)));
        if (c_fired || c_dl) mask |= (UINT64_C(1) << t->sel_ctx_arm);
    }
    if (t->sel_after_arm >= 0 && t->sel_after_arm < 64) {
        if (t->wait_deadline_ns > 0 && now >= t->wait_deadline_ns &&
            !(t->sel_ctx_arm >= 0 && ctx_dl > 0 && ctx_dl <= now)) {
            mask |= (UINT64_C(1) << t->sel_after_arm);
        }
    }
    return mask;
}

// core: id=runtime.rt_sched.rt_sel_sim_ready cost=On alloc=no syscalls=0 hot=none tune=seeded runs only; true when ST_WSELECT task is cancelled, claimed, or has a ready arm
static inline int rt_sel_sim_ready(int i) {
    rt_task* t = rt_tasks[i];
    if (rt_forced(i) || t->sel_winner >= 0) return 1;
    return rt_sel_sim_mask(i) != 0;
}

static rt_numslot* rt_sim_pickbuf = NULL;
static int rt_sim_pickcap = 0;
// core: id=runtime.rt_sched.rt_sim_pick cost=On alloc=bounded syscalls=1 hot=none tune=seeded runs only; a scan of the tasks and the channels per dispatch, a sort by number when two or more can run
static inline __attribute__((noinline, cold)) int rt_sim_pick(void) {
    int i, k, n;
    for (;;) {
        rt_buf m;
        rt_sim_drain_fire_due(rt_sim_tick);
        if (rt_drain_active && rt_drain_phase == 1 && rt_drain_dl_ns > 0 && rt_dl_clock_ns() >= rt_drain_dl_ns) {
            rt_drain_to_stopped(rt_drain_sig);
        }
        for (k = 0; k < rt_qn; k++) {
            rt_task* q = rt_tasks[rt_q[(rt_qhead + k) & (rt_qcap - 1)]];
            if (q != &rt_dead_task) q->queued = 0;
        }
        rt_qn = 0;
        if (rt_ntasks > rt_sim_pickcap) {
            free(rt_sim_pickbuf);
            rt_sim_pickcap = rt_ntasks * 2;
            rt_sim_pickbuf = (rt_numslot*)malloc(sizeof(rt_numslot) * (size_t)rt_sim_pickcap);
            if (rt_sim_pickbuf == NULL) rt_fail_s("out of memory");
        }
        n = 0;
        for (i = 0; i < rt_ntasks; i++) {
            rt_task* t = rt_tasks[i];
            if (t == &rt_dead_task) continue;
            if (t->status == ST_WFD ? (rt_forced(i) || t->fd_ready || t->timed_out) : rt_runnable(i)) {
                rt_sim_pickbuf[n].num = t->num;
                rt_sim_pickbuf[n].slot = i;
                n++;
            } else if (t->status == ST_WSELECT && rt_sel_sim_ready(i)) {
                rt_sim_pickbuf[n].num = t->num;
                rt_sim_pickbuf[n].slot = i;
                n++;
            }
        }
        if (n > 0) {
            rt_task* t;
            k = 0;
            if (n > 1) {
                qsort(rt_sim_pickbuf, (size_t)n, sizeof *rt_sim_pickbuf, rt_cmp_numslot);
                k = (int)rt_sim_below((uint64_t)n);
            }
            i = rt_sim_pickbuf[k].slot;
            t = rt_tasks[i];
            rt_sim_tick++;
            if (t->status == ST_WSELECT) {
                if (rt_forced(i)) {
                    rt_sel_cancel_cleanup(i);
                } else if (t->sel_winner >= 0) {
                    rt_enqueue(i);
                } else {
                    uint64_t mask = rt_sel_sim_mask(i);
                    if (mask != 0) {
                        int win = 0;
                        if ((mask & (mask - 1)) == 0) {
                            win = __builtin_ctzll(mask);
                        } else {
                            int cnt = __builtin_popcountll(mask);
                            int pick_k = (int)rt_sim_below((uint64_t)cnt);
                            int b = 0;
                            for (b = 0; b < 64; b++) {
                                if ((mask & (UINT64_C(1) << b)) != 0) {
                                    if (pick_k == 0) { win = b; break; }
                                    pick_k--;
                                }
                            }
                        }
                        (void)rt_sel_try_claim_raw(i, win);
                    } else {
                        rt_enqueue(i);
                    }
                }
                return 1;
            }
            /* A receiver or sender that became runnable without being woken (a message that turned visible) may still be on its wait
               list; it retries now and may block again, so it leaves the list first. */
            if (t->status == ST_WSEND || t->status == ST_WRECV) rt_wl_remove(i);
            rt_enqueue(i);
            return 1;
        }
        for (k = 0; k < rt_ntasks; k++)
            if (rt_tasks[k]->status != ST_DONE) break;
        if (k == rt_ntasks) return 0;
        {
            int found = 0;
            uint64_t best = 0;
            uint64_t base_ns = (uint64_t)rt_sim_mono0 * 1000000ull;
            uint64_t sig_tick = 0;
            for (k = 0; k < rt_nchans; k++) {
                rt_chan* c = rt_chans[k];
                if (c->count > 0 && c->vis[c->head] > rt_sim_tick && (!found || c->vis[c->head] < best)) {
                    best = c->vis[c->head];
                    found = 1;
                }
            }
            for (k = 0; k < rt_nghosts; k++) {
                rt_ghost* g = &rt_ghosts[k];
                if (g->count > 0 && g->tick[g->head] > rt_sim_tick && (!found || g->tick[g->head] < best)) {
                    best = g->tick[g->head];
                    found = 1;
                }
            }
            for (k = 0; k < rt_ntasks; k++) {
                rt_task* wt = rt_tasks[k];
                if (wt != &rt_dead_task && wt->status == ST_WSELECT && wt->wait_deadline_ns > 0) {
                    uint64_t tt = wt->wait_deadline_ns > base_ns ? (wt->wait_deadline_ns - base_ns + 999999ull) / 1000000ull : 0;
                    if (tt > rt_sim_tick && (!found || tt < best)) {
                        best = tt;
                        found = 1;
                    }
                }
            }
            if (rt_drain_active && rt_drain_phase == 1 && rt_drain_dl_ns > 0) {
                uint64_t tt = rt_drain_dl_ns > base_ns ? (rt_drain_dl_ns - base_ns + 999999ull) / 1000000ull : 0;
                if (tt > rt_sim_tick && (!found || tt < best)) {
                    best = tt;
                    found = 1;
                }
            }
            if (rt_sim_drain_next_tick(rt_sim_tick, &sig_tick)) {
                if (!found || sig_tick < best) {
                    best = sig_tick;
                    found = 1;
                }
            }
            if (found) {
                rt_sim_tick = best;
                if (rt_tracing()) {
                    memset(&m, 0, sizeof m);
                    rt_b_str(&m, "clock advances to tick ");
                    rt_b_int(&m, (int64_t)best);
                    rt_logbuf(&m);
                } else rt_untraced();
                continue;
            }
        }
        if (rt_poll_fds(0)) continue;
        rt_error = 1;
        if (rt_tracing()) {
            memset(&m, 0, sizeof m);
            rt_b_str(&m, "deadlock: every unfinished riverflow is blocked; halting");
            rt_logbuf(&m);
        } else rt_untraced();
        rt_halted = 1;
        return 0;
    }
}

/* Lane 396 (B-1062, L2): the body of a trace site is a call to a helper that stays out of line, so the test at the site is the
   whole cost of the site while nothing is traced. A helper builds the same line as the site did and ends in rt_logbuf. */
__attribute__((noinline, cold)) static void rt_trace_runs(int i) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_rf(&m, i);
    rt_b_str(&m, "runs");
    rt_logbuf(&m);
}
__attribute__((noinline, cold)) static void rt_trace_deadlock(void) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_b_str(&m, "deadlock: every unfinished riverflow is blocked; halting");
    rt_logbuf(&m);
}

// core: id=runtime.rt_sched.rt_dispatch_slow cost=On alloc=no syscalls=0 hot=none tune=out-of-line slow path of rt_dispatch for ST_WSELECT, ST_WFD, and join/race/all
static inline __attribute__((noinline, cold)) int rt_dispatch_slow(int i, rt_task* t, int st) {
    int woke = 0;
    if (st == ST_WSELECT) {
        rt_sel_detach_all(i);
        rt_cwait_detach(i);
        if (t->wait_deadline_ns != 0) {
            rt_dl_heap_remove(i);
            t->wait_deadline_ns = 0;
            rt_ndl--;
        }
        if (rt_forced(i)) {
            t->sel_winner = -1;
            t->sel_nodes = NULL;
            t->sel_n = 0;
            t->sel_after_arm = -1;
            t->sel_ctx_arm = -1;
        }
        t->sel_ctx_dl_ns = 0;
    } else if (st == ST_WFD) {
        woke = 1;
        rt_nwfd--;
        rt_cwait_detach(i);
        if (t->wait_deadline_ns != 0) {
            rt_dl_heap_remove(i);
            t->wait_deadline_ns = 0;
            rt_ndl--;
        }
        if (t->uring_slot < 0) {
            rt_fdent* ent = rt_fd_at_ro(t->wait_arg);
            if (ent != NULL) {
                if (ent->task == i + 1) ent->task = 0;
                if (t->poll_only) {
                    t->poll_only = 0;
                    rt_npollonly--;
                }
            } else if (t->poll_only) {
                t->poll_only = 0;
                rt_npollonly--;
            }
        }
        t->fd_ready = 0;
    } else if (st == ST_WJOIN || st == ST_WRACE || st == ST_WALL) {
        rt_njoin--;
    }
    t->status = ST_READY;
    return woke;
}

/* Runs the front of the ready queue. When the queue is empty and some riverflows wait on a descriptor, the scheduler
   waits with poll(2) (no timeout: the wait is only for those descriptors) and queues the ready ones in slot order (the
   index in rt_tasks, which is the riverflow-number order only while no slot was reused; the epoll path queues them in the
   order the kernel reports them, and rt_dl_expire queues the timed-out ones in slot order too). */
#ifdef RT_PROFILER
RT_SM_NOFP
#endif
// core: id=runtime.rt_sched.rt_dispatch cost=syscall alloc=bounded syscalls=1 hot=cg-produce,cg-fetch tune=queue pop is O(1); the one syscall is the descriptor wait when the queue is empty
static inline void rt_dispatch(int from) {
    int k;
    (void)from;
    if (__builtin_expect(rt_seeded, 0) && !rt_sim_pick()) return; /* lane 077: the seeded pick leaves the riverflow to run in the queue */
    for (;;) {
        while (rt_qn > 0) {
            int i = rt_q[rt_qhead];
            rt_task* t = rt_tasks[i];
            int st, woke = 0;
            rt_qhead = (rt_qhead + 1) & (rt_qcap - 1);
            rt_qn--;
            if (t == &rt_dead_task) continue; /* a freed record's id: the shared placeholder is never written (B-510) */
            t->queued = 0;
            st = t->status;
            if (st == ST_DONE) continue;
            if (__builtin_expect(st >= ST_WJOIN, 0)) {
                woke = rt_dispatch_slow(i, t, st);
            } else if (st != ST_READY) {
                /* lane 470 (B-838): a sender woken by a receive is dispatched in ST_WSEND: its claim ends here, and the slice names the
                   channel it was woken for (rt_woken_now) */
                if (__builtin_expect(st == ST_WSEND, 0)) {
                    rt_woken_for = t->wait_arg;
                    rt_woken_disp = rt_st_dispatches + 1; /* the dispatch that is under way counts next */
                }
                t->status = ST_READY;
            }
            rt_cur = i;
            rt_st_dispatches++;
#ifdef RT_PROFILER
            if (rt_stats_on) rt_sample_switch_in(i);
#endif
#ifdef RT_ALLOC_PROFILE
            rt_prof_rf = t->num;
            rt_prof_tick();
#endif
            if (!woke) {
                if (rt_tracing()) rt_trace_runs(i);
                else rt_untraced();
            }
            return;
        }
        if (!rt_poll_fds(0)) break;
    }
    for (k = 0; k < rt_ntasks; k++)
        if (rt_tasks[k]->status != ST_DONE) break;
    if (k == rt_ntasks) return;
    rt_error = 1;
    if (rt_tracing()) rt_trace_deadlock();
    else rt_untraced();
    rt_halted = 1;
}

// Train T20: rt_suspend_on below is `static inline` with noinline (gcc warns, -Wattributes, that the two disagree, as rt_alloc.h
// says); rt_alloc.h switches the warning off only outside RT_ALLOC_PROFILE, so the profile builds need it here too.
#pragma GCC diagnostic ignored "-Wattributes"
/* The wait it describes is already recorded in the riverflow's record (rt_suspend_on stores it first), so one argument is enough. */
__attribute__((noinline, cold)) static void rt_trace_blocks(int me) {
    rt_task* t = rt_tasks[me];
    int st = t->status, arg = t->wait_arg, n = t->wait_n;
    int* ids = t->wait_ids;
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_rf(&m, me);
    if (st == ST_WSEND) {
        rt_b_str(&m, "blocks on send to channel ");
        rt_b_int(&m, rt_cnum(arg));
    } else if (st == ST_WRECV) {
        rt_b_str(&m, "blocks on recv from channel ");
        rt_b_int(&m, rt_cnum(arg));
    } else if (st == ST_WJOIN) {
        rt_b_str(&m, "blocks on join of riverflow ");
        rt_b_int(&m, rt_tasks[arg]->num);
    } else if (st == ST_WRACE) {
        int k;
        rt_b_str(&m, "blocks in race over riverflows [");
        for (k = 0; k < n; k++) {
            if (k > 0) rt_b_str(&m, ", ");
            rt_b_int(&m, rt_tasks[ids[k]]->num);
        }
        rt_b_str(&m, "]");
    } else {
        int k;
        rt_b_str(&m, "waits for cancelled riverflows [");
        for (k = 0; k < n; k++) {
            if (k > 0) rt_b_str(&m, ", ");
            rt_b_int(&m, rt_tasks[ids[k]]->num);
        }
        rt_b_str(&m, "]");
    }
    rt_logbuf(&m);
}

/* A join, race or cancel-wait registers its waiter itself, right before it calls this (rt_jw_add in rt_block_join, rt_race_block
   and rt_race_step): with the registration in here gcc stopped inlining rt_chan_recv into the step functions (lane 134, K3:
   +5.2 percent instructions). rt_jw_add never reads the status of the riverflow that registers, so the order is free. */
// core: id=runtime.rt_sched.rt_suspend_on cost=On alloc=bounded syscalls=0 hot=none tune=blocks the riverflow, counts a join, race or cancel-wait (rt_njoin; its caller registered it as the waiter with rt_jw_add first), and enters rt_dispatch, which waits on descriptors only when the ready queue is empty
static inline __attribute__((noinline, cold)) void rt_suspend_on(int me, int st, int arg, int* ids, int n) {
    rt_task* t = rt_tasks[me];
    t->status = st;
    t->wait_arg = arg;
    t->wait_ids = ids;
    t->wait_n = n;
    if (st == ST_WSEND) {
        /* lane 470 (B-838): blocking again on the channel this slice was woken for keeps the head of the list (D2) */
        if (rt_woken_now() == arg) rt_wl_add_front(rt_chans[arg], 1, me);
        else rt_wl_add(rt_chans[arg], 1, me);
    }
    else if (st == ST_WRECV) rt_wl_add(rt_chans[arg], 0, me);
    else rt_njoin++;
    if (rt_tracing()) rt_trace_blocks(me);
    else rt_untraced();
    rt_dispatch(me);
}

// core: id=runtime.rt_sched.rt_slot_mark cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int rt_slot_mark(void) {
    return rt_tasks[rt_cur]->nslots;
}

// core: id=runtime.rt_sched.rt_slot_pop cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_slot_pop(int mark) {
    rt_tasks[rt_cur]->nslots = mark;
}

// core: id=runtime.rt_sched.rt_slot_push cost=O1 alloc=bounded syscalls=0 hot=cg-produce,cg-fetch tune=amortized O(1): the slot array doubles when full
static inline void rt_slot_push(void* val, int64_t* serial, size_t sz, int k) {
#ifdef RT_ALLOC_PROFILE
    RT_ZONE(RT_Z_SCHED);
#endif
    rt_task* t = rt_tasks[rt_cur];
    if (t->slots == NULL) { t->slots = t->slots_inl; t->capslots = 8; }
    else if (t->nslots == t->capslots) {
        int nc = t->capslots * 2;
        rt_slot* ns = (rt_slot*)rt_alloc(sizeof(rt_slot) * (size_t)nc);
        if (t->nslots > 0) memcpy(ns, t->slots, sizeof(rt_slot) * (size_t)t->nslots);
        if (t->slots != t->slots_inl) rt_free_block(t->slots);
        t->slots = ns; t->capslots = nc;
    }
    t->slots[t->nslots].val = val;
    t->slots[t->nslots].serial = serial;
    t->slots[t->nslots].sz = sz;
    t->slots[t->nslots].k = k;
    t->nslots++;
}

__attribute__((noinline, cold)) static void rt_pclean_drain(rt_task* t) {
    while (t->pclean != NULL) {
        rt_pclean* c = t->pclean;
        t->pclean = c->next;
        c->fn(c);
    }
}

__attribute__((noinline, cold)) static void rt_trace_abandon(void) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_rf(&m, rt_cur);
    rt_b_str(&m, "exceeds the deadline of its on_unwind; abandoned");
    rt_logbuf(&m);
}

/* The deadline of the running on_unwind is spent by the operations it runs (interp.rs `exec`): each operation
   costs one, and an operation with no budget left abandons the unwind. `k` operations run together. */
// core: id=runtime.rt_sched.rt_abandon_log cost=On alloc=bounded syscalls=0 hot=none tune=hands the slot of a woken sender on (one rt_slot_hand_on)
static inline void rt_abandon_log(void) {
    rt_task* t = rt_tasks[rt_cur];
    int i, nf = t->nframes;
    if (rt_tracing()) rt_trace_abandon();
    else rt_untraced();
    t->nframes = 0;
    t->has_budget = 0;
    __asm__ volatile("" ::: "memory");
    if (t->pclean != NULL) rt_pclean_drain(t);
    for (i = 0; i < nf; i++) { rt_frame_drop(t->frames[i]); rt_frame_free(t->frames[i]); }
    if (rt_woken_now() >= 0) rt_slot_hand_on(rt_woken_now()); /* lane 470 (B-838, BD1): a woken sender that gives up before it sends passes its slot on */
}

// core: id=runtime.rt_sched.rt_tick cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_tick(int64_t k) {
    rt_task* t = rt_tasks[rt_cur];
    if (!t->unwinding || !t->has_budget) return;
    if (t->budget >= k) {
        t->budget -= k;
        return;
    }
    rt_abandon_log();
    longjmp(rt_abandon_jb, 1);
}

__attribute__((noinline, cold)) static void rt_trace_unwinds(void) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_rf(&m, rt_cur);
    rt_b_str(&m, "is cancelled; it unwinds");
    rt_logbuf(&m);
}

// core: id=runtime.rt_sched.rt_begin_unwind cost=On alloc=bounded syscalls=0 hot=none tune=none
static inline void rt_begin_unwind(void) {
#ifdef RT_ALLOC_PROFILE
    RT_ZONE(RT_Z_SCHED);
#endif
    rt_task* t = rt_tasks[rt_cur];
    int i, j;
    if (t->failed) {
        /* Lane 284: a failed riverflow (rt_main, after rt_fail_b) unwinds the same way; its `fails:` line was its trace line. */
    } else if (rt_tracing()) rt_trace_unwinds();
    else rt_untraced();
    t->unwinding = 1;
    /* Innermost binding first; a value is unwound once (by serial); a moved value (serial 0) is not. The values
       are copied before the frames that hold them are freed. */
    for (i = t->nslots - 1; i >= 0; i--) {
        rt_slot* sl = &t->slots[i];
        int64_t sv = *sl->serial;
        int dup = 0;
        void* copy;
        rt_uwq* q;
        if (sv == 0) continue;
        for (j = t->nslots - 1; j > i; j--)
            if (*t->slots[j].serial == sv) dup = 1;
        if (dup) continue;
        copy = rt_alloc(sl->sz);
        memcpy(copy, sl->val, sl->sz);
        q = (rt_uwq*)rt_alloc(sizeof(rt_uwq));
        q->k = sl->k;
        q->val = copy;
        q->fname = rt_uwtab[sl->k].fname;
        q->tname = rt_uwtab[sl->k].tname;
        q->has_dl = rt_uwtab[sl->k].has_dl;
        q->dl = rt_uwtab[sl->k].dl;
        q->next = NULL;
        if (t->uwq_tail) t->uwq_tail->next = q;
        else t->uwq_head = q;
        t->uwq_tail = q;
    }
    {
        int nf = t->nframes;
        t->nframes = 0;
        t->nslots = 0;
        __asm__ volatile("" ::: "memory");
        if (t->pclean != NULL) rt_pclean_drain(t);
        for (i = 0; i < nf; i++) { rt_frame_drop(t->frames[i]); rt_frame_free(t->frames[i]); }
    }
}

__attribute__((noinline, cold)) static void rt_trace_uwrun(const rt_uwq* q) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_rf(&m, rt_cur);
    rt_b_str(&m, "runs ");
    rt_b_str(&m, q->fname);
    rt_b_str(&m, " for ");
    rt_b_str(&m, q->tname);
    rt_logbuf(&m);
}

/* Start the next on_unwind of a riverflow that is unwinding. False when none is left. A host resource (an empty
   name) has no on_unwind: its descriptor is closed here, and the next entry is taken. */
// core: id=runtime.rt_sched.rt_next_unwind cost=On alloc=bounded syscalls=0 hot=none tune=starts the next on_unwind call of a cancelled riverflow
static inline int rt_next_unwind(rt_task* t) {
    rt_uwq* q;
  again:
    q = t->uwq_head;
    if (q == NULL) return 0;
    t->uwq_head = q->next;
    if (t->uwq_head == NULL) t->uwq_tail = NULL;
    if (q->fname[0] == 0) {
        rt_host_close(*(int64_t*)q->val);
        rt_free_block(q->val);
        rt_free_block(q);
        goto again;
    }
    t->has_budget = q->has_dl;
    t->budget = q->dl;
    if (rt_tracing()) rt_trace_uwrun(q);
    else rt_untraced();
#ifdef RT_PROFILER
    rt_push_frame(t, rt_sm_root(rt_uw_new(q->k, q->val))); /* the frame holds its own copy of the value */
#else
    rt_push_frame(t, rt_uw_new(q->k, q->val)); /* the frame holds its own copy of the value */
#endif
    rt_free_block(q->val);
    rt_free_block(q);
    return 1;
}

/* The frames still on a riverflow's stack (abandoned or failed riverflows) are freed at exit. */
// core: id=runtime.rt_sched.rt_free_frames cost=On alloc=no syscalls=0 hot=none tune=none
static inline void rt_free_frames(void) {
    int i, k;
    for (i = 0; i < rt_ntasks; i++) {
        int nf;
        if (rt_tasks[i] == &rt_dead_task) continue;
        nf = rt_tasks[i]->nframes;
        rt_tasks[i]->nframes = 0;
        __asm__ volatile("" ::: "memory");
        for (k = 0; k < nf; k++) rt_frame_free(rt_tasks[i]->frames[k]);
        /* Lane 492: a riverflow that never finished (abandoned, deadlocked) still owns the block of its third and later held channels. */
        if (rt_tasks[i]->heldx != NULL) { rt_free_block(rt_tasks[i]->heldx); rt_tasks[i]->heldx = NULL; }
        if (rt_tasks[i]->ctx_stk != NULL) { rt_free_block(rt_tasks[i]->ctx_stk); rt_tasks[i]->ctx_stk = NULL; rt_tasks[i]->ctx_depth = 0; rt_tasks[i]->ctx_cap = 0; }
        rt_tasks[i]->pclean = NULL;
    }
    if (rt_sim_pickbuf != NULL) { free(rt_sim_pickbuf); rt_sim_pickbuf = NULL; rt_sim_pickcap = 0; }
}

/* A riverflow that finished frees what it owns: its frame list, slot array, race lists and (when nobody will join it)
   its result and its record; rt_tasks[id] then points to rt_dead_task (done, not cancelled), which every status read
   accepts. Lane 029: 6 blocks per accepted connection were never freed before exit. Lane 134: the freed record's slot is
   given back (rt_free_slot) for the next riverflow; a handle to the old occupant is then stale (rt_th). */
// core: id=runtime.rt_sched.rt_reclaim_parts cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_reclaim_parts(rt_task* t) {
    rt_fhdr** old_frames = t->frames;
    rt_slot* old_slots = t->slots;
    int* old_race = t->race_ids;
    int* old_rest = t->rest;
    rt_ctx_frame* old_ctx = t->ctx_stk;
    t->frames = NULL; t->slots = NULL; t->race_ids = NULL; t->rest = NULL; t->wait_ids = NULL; t->pclean = NULL;
    t->ctx_stk = NULL; t->ctx_depth = t->ctx_cap = 0;
    t->nframes = t->nslots = t->capframes = t->capslots = 0;
    __asm__ volatile("" ::: "memory");
    if (old_frames != NULL) rt_free_block(old_frames);
    if (old_slots != NULL && old_slots != t->slots_inl) rt_free_block(old_slots);
    if (old_race != NULL) rt_free_block(old_race);
    if (old_rest != NULL) rt_free_block(old_rest);
    if (old_ctx != NULL) rt_free_block(old_ctx);
}

// core: id=runtime.rt_sched.rt_reclaim_all cost=O1 alloc=no syscalls=0 hot=none tune=frees the record and gives its slot back to the FIFO free list
static inline void rt_reclaim_all(int id) {
    rt_task* t = rt_tasks[id];
    void (*rdrop)(void*); int has;
    if (t == &rt_dead_task) return;
    rt_cwait_detach(id);
    rt_sel_detach_all(id);
    if (t->dl_heap_idx >= 0) rt_dl_heap_remove(id);
    if (t->uring_slot >= 0) {
        rt_os_uring_cancel_slot(t->uring_slot);
        t->uring_slot = -1;
        t->uring_dl_ns = 0;
    }
    rdrop = t->rdrop; has = t->has_result;
    t->rdrop = NULL;
    if (t->result != NULL && rdrop != NULL && has) rdrop(t->result);
    rt_tasks[id] = &rt_dead_task; __asm__ volatile("" ::: "memory");
    rt_reclaim_parts(t);
    if (t->result != NULL) rt_free_block(t->result);
    rt_free_block(t); if (id > 0) rt_free_slot(id);
}

/* The channels a finishing riverflow created and the compiler proved nobody else can receive on (rt_chan_new, local):
   freed, buffered messages dropped (DECISIONS 21.7); a sender blocked on a full one stays blocked, as in the interpreter.
   A later send to one follows rt_dead_info (rt_send_dead). A channel with a receiver still waiting is kept.
   Lane 134: a sealed channel (local 2: its value never left the creating riverflow, so no sender can exist once that
   finished) leaves a tombstone no send can reach (policy -1: a send on it is a compiler bug) and its slot goes on the free
   list for the next channel; a local one (1) keeps its tombstone and its slot, since a sender elsewhere may still name it. */
// core: id=runtime.rt_sched.rt_reclaim_chans cost=On alloc=bounded syscalls=0 hot=none tune=frees the creator's local channels; a sealed channel's slot goes back to the free list (never under RT_NO_CHAN_REUSE)
static inline void rt_reclaim_chans(rt_task* t) {
    rt_chan* c = t->chans;
    t->chans = NULL;
    while (c != NULL) {
        rt_chan* n = c->onext;
        if (c->rw_head < 0 && c->sel_rw.head == NULL) {
            size_t i;
            int cid = c->id;
            int sealed = c->local == 2 && c->sw_head < 0 && c->sel_sw.head == NULL;
            if (cid >= rt_dead_cap) {
                int nc = rt_dead_cap ? rt_dead_cap * 2 : 16;
                rt_dead_info* nt;
                while (nc <= cid) nc *= 2;
                nt = (rt_dead_info*)rt_alloc(sizeof(rt_dead_info) * (size_t)nc);
                memset(nt, 0, sizeof(rt_dead_info) * (size_t)nc);
                if (rt_dead_tab != NULL) {
                    memcpy(nt, rt_dead_tab, sizeof(rt_dead_info) * (size_t)rt_dead_cap);
                    rt_free_block(rt_dead_tab);
                }
                rt_dead_tab = nt;
                rt_dead_cap = nc;
            }
            rt_dead_tab[cid].room = c->cap - (int64_t)c->count;
            rt_dead_tab[cid].policy = sealed ? -1 : c->policy;
            rt_dead_tab[cid].drop = c->drop;
            rt_dead_tab[cid].num = c->num;
            /* Lane 077: the interpreter keeps the messages of a freed channel; their ticks still move the clock (rt_sim_pick). A sealed
               channel with nothing buffered can never hold one. */
            rt_dead_tab[cid].ghost1 = (rt_seeded && (c->count > 0 || !sealed)) ? rt_sim_ghost_new(c) : 0;
            if (c->drop != NULL)
                for (i = 0; i < c->count; i++) c->drop(c->buf + ((c->head + i) % c->bcap) * c->esz);
            rt_st_chans_freed++;
            /* Lane 470 (B-838, BD2): a sender still listed has not been woken (a receive wakes one); with room left it retries against the
               dead channel's room as it did when every receive woke them all, so the list of a freed channel never keeps one. */
            if (c->sw_head >= 0 && c->cap - (int64_t)c->count > 0) rt_wl_wake(c, 1);
            if (c->sel_sw.head != NULL && c->cap - (int64_t)c->count > 0) rt_sel_wake_list(&c->sel_sw, 1);
            rt_chans[cid] = &rt_dead_chan;
            if (c->buf != NULL) rt_free_block(c->buf);
            if (c->vis != NULL) rt_free_block(c->vis); /* lane 077: the ticks of a seeded run go with the buffer */
            rt_free_block(c);
#ifndef RT_NO_CHAN_REUSE
            if (sealed) {
                rt_cfree[cid] = -1;
                if (rt_cft < 0) rt_cfh = cid;
                else rt_cfree[rt_cft] = cid;
                rt_cft = cid;
            }
#endif
        }
        c = n;
    }
}

/* A handle was dropped (lane 134): the spawn statement's, a handle binding at its scope end, a frame dropped by a cancel, and
   the race branches of a cancelled racer. Nobody can join or cancel the riverflow through it any more: a finished one is
   freed now (its slot is reused), a running one when it finishes. A stale handle, or 0 (a moved-from place), does nothing. */
// core: id=runtime.rt_sched.rt_detach cost=O1 alloc=no syscalls=0 hot=none tune=a finished riverflow is freed now (rt_reclaim_all), a running one is marked and freed when it finishes
static inline void rt_detach(int64_t h) {
    rt_task* t = rt_th(h);
    if (t == &rt_dead_task) return;
    if (t->status == ST_DONE) rt_reclaim_all((int)(h >> 32));
    else t->detached = 1;
}

/* Lane 916 (B-2201, B-2202): the spawn of a riverflow whose result owns a buffer, or is counted, attaches the result's by-tag drop `rd` at
   once. The result block has one owner, the task record, until rt_result_copy moves it out (which clears rdrop): a result nobody takes
   is freed through rd when the record is reclaimed (a detach, a finished task, a race loser). A handle that is never joined keeps it. */
// core: id=runtime.rt_sched.rt_result_drop cost=O1 alloc=no syscalls=0 hot=none tune=one slot lookup (rt_th) and a store; the drop runs later, in rt_reclaim_all
static inline void rt_result_drop(int64_t h, void (*rd)(void*)) {
    rt_task* t = rt_th(h);
    if (t != &rt_dead_task) t->rdrop = rd;
}

__attribute__((noinline, cold)) static void rt_trace_spawns(int me, int64_t num, const char* name) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_rf(&m, me);
    rt_b_str(&m, "spawns riverflow ");
    rt_b_int(&m, num);
    rt_b_str(&m, " (");
    rt_b_str(&m, name);
    rt_b_str(&m, ")");
    rt_logbuf(&m);
}

// core: id=runtime.rt_sched.rt_spawn cost=alloc alloc=yes syscalls=0 hot=none tune=takes the oldest free slot (rt_add_task); the handle carries the slot and the riverflow's number
static inline int64_t rt_spawn(const char* name, rt_fhdr* fr) {
    int me = rt_cur;
    int s;
    rt_task* t = (rt_task*)rt_alloc(sizeof(rt_task));
#ifdef RT_ALLOC_PROFILE
    t->psite = rt_site_cur;
#endif
    t->name = name;
    t->status = ST_READY;
    t->dl_heap_idx = -1;
    t->uring_slot = -1;
    t->num = ++rt_nspawned;
    t->jw = -1;
    t->rdrop = NULL; /* Lane 904 (B-1934) */
    t->cwait_slot = -1;
    t->cwait_prev = -1;
    t->cwait_next = -1;
    t->sel_winner = -1;
    t->sel_after_arm = -1;
    t->sel_ctx_arm = -1;
    t->sel_ctx_dl_ns = 0;
    if (me >= 0 && me < rt_ntasks && rt_tasks[me] != &rt_dead_task && rt_tasks[me]->ctx_depth > 0) {
        t->ctx_inl[0] = *rt_ctx_frame_at(rt_tasks[me], rt_tasks[me]->ctx_depth - 1);
        t->ctx_depth = 1;
    }
    rt_push_frame(t, fr);
    s = rt_add_task(t);
    rt_enqueue(s);
    if (__builtin_expect(rt_seeded, 0)) rt_sim_skew_draw(t->num); /* lane 077: after the riverflow exists, before the `spawns` line */
    rt_st_frames_spawn++;
#ifdef RT_PROFILER
    if (rt_stats_on) fr->prun = 1;
#endif
    if (rt_tracing()) rt_trace_spawns(me, t->num, name);
    else rt_untraced();
    return rt_handle(s);
}

__attribute__((noinline, cold)) static void rt_trace_cancels(int64_t num) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_rf(&m, rt_cur);
    rt_b_str(&m, "cancels riverflow ");
    rt_b_int(&m, num);
    rt_logbuf(&m);
}

// core: id=runtime.rt_sched.rt_cancel cost=On alloc=bounded syscalls=0 hot=none tune=none
static inline void rt_cancel(int64_t h) {
    rt_task* t = rt_th(h);
    if (t->status != ST_DONE) {
        int slot = (int)(h >> 32);
        t->cancelled = 1;
        if (t->status == ST_WSELECT) rt_sel_cancel_cleanup(slot);
        rt_wake_cancelled(slot);
        if (rt_tracing()) rt_trace_cancels(t->num);
        else rt_untraced();
    }
}

__attribute__((noinline, cold)) static void rt_trace_yields(void) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_rf(&m, rt_cur);
    rt_b_str(&m, "yields");
    rt_logbuf(&m);
}

#define RT_YIELD_POLL_EVERY 64
static unsigned rt_yield_n = 0;
// core: id=runtime.rt_sched.rt_yield cost=On alloc=bounded syscalls=0 hot=none tune=re-queues the riverflow and enters rt_dispatch; every 64th yield while a riverflow waits on a descriptor asks the reactor with timeout 0 (one epoll_wait or poll)
static inline void rt_yield(void) {
    if (rt_tracing()) rt_trace_yields();
    else rt_untraced();
    /* B-1173 (lane 396): rt_dispatch polls descriptors only when the ready queue is empty, which a loop of yields never lets happen. While a
       riverflow waits on a descriptor, every RT_YIELD_POLL_EVERYth yield asks the reactor without waiting; the ready waiters are queued ahead
       of the yielder. A seeded run is left alone: its pick asks the host only when nothing else can run. */
    if ((rt_nwfd > 0 || rt_term_waiting()) && !__builtin_expect(rt_seeded, 0) && ++rt_yield_n % RT_YIELD_POLL_EVERY == 0) rt_poll_fds(1);
    rt_enqueue(rt_cur);
    rt_dispatch(rt_cur);
}

// core: id=runtime.rt_sched.rt_task_done cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int rt_task_done(int64_t h) {
    return rt_th(h)->status == ST_DONE;
}

// core: id=runtime.rt_sched.rt_block_join cost=On alloc=bounded syscalls=0 hot=none tune=registers the waiter on the target slot (rt_jw_add), then suspends through rt_suspend_on
static inline void rt_block_join(int64_t h) {
    int s = (int)(h >> 32);
    rt_jw_add(rt_cur, &s, 1);
    rt_suspend_on(rt_cur, ST_WJOIN, s, NULL, 0);
}

// core: id=runtime.rt_sched.rt_join_check cost=On alloc=bounded syscalls=0 hot=none tune=none
static inline void rt_join_check(int64_t h) {
    rt_task* t = rt_th(h);
    /* Lane 284 (F2): a failed riverflow has no result either. The join consumes the handle, so the record is freed before the
       joiner fails (its failure may be contained, lane 284 F1). */
    if (t->cancelled || t->failed) {
        rt_buf m;
        memset(&m, 0, sizeof m);
        rt_b_str(&m, "riverflow ");
        rt_b_int(&m, t->num);
        rt_b_str(&m, t->cancelled ? " was cancelled and has no result to join" : " failed and has no result to join");
        rt_reclaim_all((int)(h >> 32));
        rt_fail_b(&m);
    }
}

/* Lane 916 (B-2201): the join or the race winner moves the result out, so the drop is disarmed before the record is reclaimed (the only reader
   of t->result that moves it out; rt_reclaim_all is the only one that frees it). */
// core: id=runtime.rt_sched.rt_result_copy cost=On alloc=no syscalls=0 hot=none tune=none
static inline void rt_result_copy(int64_t h, void* out, size_t n) {
    rt_task* t = rt_th(h);
    if (t->has_result) memcpy(out, t->result, n);
    else memset(out, 0, n);
    if (t != &rt_dead_task) {
        t->rdrop = NULL; /* the result was moved out */
        rt_reclaim_all((int)(h >> 32)); /* a join consumes the handle (R-SCP-1), and a race takes the winner once */
    }
}

// core: id=runtime.rt_sched.rt_race_active cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int rt_race_active(void) {
#ifdef RT_ALLOC_PROFILE
    RT_ZONE(RT_Z_SCHED);
#endif
    return rt_tasks[rt_cur]->race_active;
}

// core: id=runtime.rt_sched.rt_race_start cost=On alloc=bounded syscalls=0 hot=none tune=none
static inline void rt_race_start(int n) {
    rt_task* t = rt_tasks[rt_cur];
    t->race_active = 1;
    t->race_n = n;
    if (t->race_ids != NULL) rt_free_block(t->race_ids);
    t->race_ids = (int*)rt_alloc(sizeof(int) * (size_t)(n > 0 ? n : 1));
    t->race_winner = -1;
}

// core: id=runtime.rt_sched.rt_race_set cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_race_set(int i, int64_t h) {
    rt_tasks[rt_cur]->race_ids[i] = (int)(h >> 32); /* the branch's slot: a race holds its branches until it ends */
}

/* Lane 916 (B-2202): the spawn of a race attaches the result's by-tag drop to every branch: the losers and the branches of a cancelled racer
   are freed through it; the winner is moved out by rt_result_copy, which clears it. */
// core: id=runtime.rt_sched.rt_race_drop cost=On alloc=no syscalls=0 hot=none tune=a store per race branch (race_n, at most the race width)
static inline void rt_race_drop(void (*rd)(void*)) {
    rt_task* t = rt_tasks[rt_cur];
    int k;
    for (k = 0; k < t->race_n; k++) {
        int id = t->race_ids[k];
        if (id >= 0 && id < rt_ntasks && rt_tasks[id] != &rt_dead_task) rt_tasks[id]->rdrop = rd;
    }
}

// core: id=runtime.rt_sched.rt_race_block cost=On alloc=bounded syscalls=0 hot=none tune=registers the waiter on every branch (rt_jw_add), then suspends through rt_suspend_on
static inline void rt_race_block(void) {
    rt_task* t = rt_tasks[rt_cur];
    rt_jw_add(rt_cur, t->race_ids, t->race_n);
    rt_suspend_on(rt_cur, ST_WRACE, -1, t->race_ids, t->race_n);
}

__attribute__((noinline, cold)) static void rt_trace_takes(int me, int64_t num) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_rf(&m, me);
    rt_b_str(&m, "takes riverflow ");
    rt_b_int(&m, num);
    rt_b_str(&m, " first and cancels the others");
    rt_logbuf(&m);
}

/* The retry of a race (R-SCP-2). Returns the winner's handle, or -1 when it has suspended again. */
// core: id=runtime.rt_sched.rt_race_step cost=On alloc=bounded syscalls=0 hot=none tune=a scan over the race branches; registers the waiter (rt_jw_add) and suspends through rt_suspend_on
static inline int64_t rt_race_step(void) {
#ifdef RT_ALLOC_PROFILE
    RT_ZONE(RT_Z_SCHED);
#endif
    int me = rt_cur;
    rt_task* t = rt_tasks[me];
    int w = t->race_winner;
    int k;
    int* rest;
    int nrest = 0;
    if (w < 0) {
        for (k = 0; k < t->race_n; k++) {
            if (rt_tasks[t->race_ids[k]]->status == ST_DONE) {
                w = t->race_ids[k];
                break;
            }
        }
    }
    if (w < 0) {
        rt_jw_add(me, t->race_ids, t->race_n);
        rt_suspend_on(me, ST_WRACE, -1, t->race_ids, t->race_n);
        return -1;
    }
    if (t->rest != NULL) rt_free_block(t->rest);
    rest = (int*)rt_alloc(sizeof(int) * (size_t)(t->race_n > 0 ? t->race_n : 1));
    t->rest = rest;
    for (k = 0; k < t->race_n; k++) {
        int id = t->race_ids[k];
        if (id != w && rt_tasks[id]->status != ST_DONE) rest[nrest++] = id;
    }
    if (t->race_winner < 0) {
        for (k = 0; k < nrest; k++) {
            rt_tasks[rest[k]]->cancelled = 1;
            if (rt_tasks[rest[k]]->status == ST_WSELECT) rt_sel_cancel_cleanup(rest[k]);
            rt_wake_cancelled(rest[k]);
        }
        if (rt_tracing()) rt_trace_takes(me, rt_tasks[w]->num);
        else rt_untraced();
    }
    t->race_winner = w;
    if (nrest > 0) {
        rt_jw_add(me, rest, nrest);
        rt_suspend_on(me, ST_WALL, -1, rest, nrest);
        return -1;
    }
    if (rt_tasks[w]->cancelled || rt_tasks[w]->failed) {
        rt_buf m;
        memset(&m, 0, sizeof m);
        rt_b_str(&m, "race branch riverflow ");
        rt_b_int(&m, rt_tasks[w]->num);
        rt_b_str(&m, rt_tasks[w]->cancelled ? " was cancelled and has no result" : " failed and has no result");
        rt_fail_b(&m);
    }
    t->race_active = 0;
    /* The losers are done and nobody holds their handles. */
    for (k = 0; k < t->race_n; k++)
        if (t->race_ids[k] != w) rt_reclaim_all(t->race_ids[k]);
    return rt_handle(w);
}

/* Lane B-2220 (DECISIONS 118.72): unwind a resource held inside an abandoned riverflow result (dropped handle,
   cancelled holder, or race loser) before the result block is freed. Host resources close their handle directly;
   user `resource type` values run their `on_unwind` state machine synchronously under the active task `rt_cur`. */
// core: id=runtime.rt_sched.rt_uw_drop cost=On alloc=bounded syscalls=0 hot=none tune=runs on_unwind synchronously (or closes a host handle) for an abandoned riverflow result
static inline __attribute__((noinline, cold)) void rt_uw_drop(int k, void* val) {
    rt_task* me;
    rt_fhdr* frame;
    rt_fhdr** saved_frames;
    int saved_cap, saved_nf, saved_unw, saved_hb, saved_st, saved_nslots;
    int64_t saved_b;
    rt_pclean* saved_pclean;
    jmp_buf saved_jb;
    if (rt_uwtab[k].fname[0] == 0) {
        rt_host_close(*(int64_t*)val);
        return;
    }
    me = rt_tasks[rt_cur];
    if (me == &rt_dead_task) return;
    frame = rt_uw_new(k, val);
    if (frame == NULL) return;
    if (rt_tracing()) {
        rt_uwq tmp;
        tmp.fname = rt_uwtab[k].fname;
        tmp.tname = rt_uwtab[k].tname;
        rt_trace_uwrun(&tmp);
    } else rt_untraced();
    saved_frames = me->frames;
    saved_cap = me->capframes;
    saved_nf = me->nframes;
    saved_unw = me->unwinding;
    saved_hb = me->has_budget;
    saved_b = me->budget;
    saved_st = me->status;
    saved_nslots = me->nslots;
    saved_pclean = me->pclean;
    memcpy(saved_jb, rt_abandon_jb, sizeof(jmp_buf));
    me->frames = NULL;
    me->capframes = 0;
    me->nframes = 0;
    me->pclean = NULL;
    me->unwinding = 1;
    me->has_budget = rt_uwtab[k].has_dl;
    me->budget = rt_uwtab[k].dl;
    rt_push_frame(me, frame);
    if (setjmp(rt_abandon_jb) != 0) {
        me = rt_tasks[rt_cur];
        if (me->pclean != NULL) rt_pclean_drain(me);
        while (me->nframes > 0) {
            rt_fhdr* f = me->frames[--me->nframes];
            rt_frame_drop(f);
            rt_frame_free(f);
        }
    } else {
        while (me->nframes > 0) {
            int b = me->nframes - 1;
            rt_fhdr* top;
            int r;
            while (b > 0 && me->frames[b - 1]->state < 0) b--;
            top = me->frames[b];
            if (me->has_budget && me->budget <= 0) {
                rt_abandon_log();
                longjmp(rt_abandon_jb, 1);
            }
            rt_st_steps++;
            r = rt_step_dispatch(top);
            if (r == RT_CALL || r == RT_UNWOUND) continue;
            if (r == RT_RET) {
                me->nframes--;
                rt_frame_free(top);
                continue;
            }
            if (me->status == ST_WSEND || me->status == ST_WRECV) rt_wl_remove(rt_cur);
            if (me->pclean != NULL) rt_pclean_drain(me);
            while (me->nframes > 0) {
                rt_fhdr* f = me->frames[--me->nframes];
                rt_frame_drop(f);
                rt_frame_free(f);
            }
            break;
        }
    }
    if (me->frames != NULL) rt_free_block(me->frames);
    me->frames = saved_frames;
    me->capframes = saved_cap;
    me->nframes = saved_nf;
    memcpy(rt_abandon_jb, saved_jb, sizeof(jmp_buf));
    me->nslots = saved_nslots;
    me->pclean = saved_pclean;
    me->unwinding = saved_unw;
    me->has_budget = saved_hb;
    me->budget = saved_b;
    me->status = saved_st;
}

