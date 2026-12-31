/* Area sched/queue: the task table, the runnable test, the ready queue (FIFO, once each), channel wait lists, wake-ups,
   channels, and the deadlock stop. Tasks are made by hand; nothing here runs a generated function. */
#include "harness.h"

static int new_task(void) { return t_new_slot("t"); }
static int new_chan(int64_t cap, int pol) { return rt_chan_new(cap, pol, sizeof(int64_t), 0, NULL); }
static int next_from_queue(void) { rt_dispatch(0); return rt_cur; }

static void drain_queue(void) {
    while (rt_qn > 0) rt_dispatch(0);
    rt_cur = 0;
}

static void the_queue_is_first_in_first_out_and_holds_a_task_once(void) {
    int a = new_task(), b = new_task(), c = new_task();
    rt_enqueue(c); rt_enqueue(a); rt_enqueue(c); rt_enqueue(b); rt_enqueue(a);
    CHECK_EQ(rt_qn, 3);
    CHECK_EQ(rt_tasks[c]->queued, 1);
    CHECK_EQ(next_from_queue(), c);
    CHECK_EQ(rt_tasks[c]->queued, 0);
    CHECK_EQ(rt_tasks[c]->status, ST_READY);
    CHECK_EQ(next_from_queue(), a);
    CHECK_EQ(next_from_queue(), b);
    CHECK_EQ(rt_qn, 0);
    rt_enqueue(c);                                      /* a task that ran can be queued again */
    CHECK_EQ(next_from_queue(), c);
    rt_cur = 0;
}

static void a_finished_task_is_never_queued_and_one_that_finishes_while_queued_is_skipped(void) {
    int a = new_task(), b = new_task(), c = new_task();
    rt_tasks[a]->status = ST_DONE;
    rt_enqueue(a);
    CHECK_EQ(rt_qn, 0);
    rt_enqueue(b); rt_enqueue(c);
    rt_tasks[b]->status = ST_DONE;
    CHECK_EQ(next_from_queue(), c);
    CHECK_EQ(rt_qn, 0);
    rt_cur = 0;
}

static void the_queue_wraps_and_grows_in_order(void) {
    enum { N = 300 };
    int ids[N], i, expect = 0;
    for (i = 0; i < N; i++) ids[i] = new_task();
    for (i = 0; i < 10; i++) rt_enqueue(ids[i]);
    for (i = 0; i < 7; i++) CHECK_EQ(next_from_queue(), ids[expect++]);   /* head moves off zero */
    for (i = 10; i < N; i++) rt_enqueue(ids[i]);                          /* wraps, then doubles at least twice */
    CHECK(rt_qcap >= 256 && (rt_qcap & (rt_qcap - 1)) == 0);              /* a power of two: the mask relies on it */
    CHECK_EQ(rt_qn, N - 7);
    while (rt_qn > 0) CHECK_EQ(next_from_queue(), ids[expect++]);
    CHECK_EQ(expect, N);
    rt_cur = 0;
}

static void wait_lists_wake_in_blocking_order_and_skip_stale_entries(void) {
    int ci = new_chan(2, POL_BLOCK), a = new_task(), b = new_task(), c = new_task(), d = new_task();
    rt_chan* ch = rt_chans[ci];
    int ids[4] = {a, b, c, d}, k;
    for (k = 0; k < 4; k++) { rt_tasks[ids[k]]->status = ST_WRECV; rt_tasks[ids[k]]->wait_arg = ci; rt_wl_add(ch, 0, ids[k]); }
    rt_wl_remove(b);                                    /* a cancelled one leaves from the middle */
    rt_tasks[d]->status = ST_READY;                     /* stale: it stopped waiting without leaving the list */
    CHECK_EQ(ch->rw_head, a);
    CHECK_EQ(ch->rw_tail, d);
    rt_wl_wake(ch, 0);
    CHECK_EQ(ch->rw_head, -1);
    CHECK_EQ(ch->rw_tail, -1);
    CHECK_EQ(rt_qn, 2);
    CHECK_EQ(next_from_queue(), a);
    CHECK_EQ(next_from_queue(), c);
    rt_wl_remove(a);                                    /* removing the head and the tail of a list */
    rt_cur = 0;
    ch->rw_head = ch->rw_tail = -1;
    rt_tasks[a]->status = ST_WRECV; rt_tasks[c]->status = ST_WRECV;
    rt_tasks[a]->wait_arg = rt_tasks[c]->wait_arg = ci;
    rt_wl_add(ch, 0, a); rt_wl_add(ch, 0, c);
    rt_wl_remove(c);
    CHECK_EQ(ch->rw_tail, a);
    rt_wl_remove(a);
    CHECK_EQ(ch->rw_head, -1);
    CHECK_EQ(ch->rw_tail, -1);
    rt_tasks[a]->status = rt_tasks[c]->status = ST_READY;
}

static void runnable_follows_the_state_each_task_waits_on(void) {
    int ci = new_chan(1, POL_BLOCK), a = new_task(), tgt = new_task(), x = new_task(), y = new_task();
    int64_t v = 5;
    int ids[2];
    rt_task* t = rt_tasks[a];
    CHECK(rt_runnable(a));                              /* ready */
    t->status = ST_WRECV; t->wait_arg = ci;
    CHECK(!rt_runnable(a));
    rt_chan_push(rt_chans[ci], &v);
    CHECK(rt_runnable(a));                              /* a message is there */
    t->status = ST_WSEND;
    CHECK(!rt_runnable(a));                             /* cap 1, full */
    rt_chan_pop(rt_chans[ci], NULL);
    CHECK(rt_runnable(a));
    t->status = ST_WJOIN; t->wait_arg = tgt;
    CHECK(!rt_runnable(a));
    rt_tasks[tgt]->status = ST_DONE;
    CHECK(rt_runnable(a));
    ids[0] = x; ids[1] = y;
    t->status = ST_WRACE; t->wait_ids = ids; t->wait_n = 2;
    CHECK(!rt_runnable(a));
    rt_tasks[y]->status = ST_DONE;
    CHECK(rt_runnable(a));                              /* any one finished */
    t->status = ST_WALL;
    CHECK(!rt_runnable(a));
    rt_tasks[x]->status = ST_DONE;
    CHECK(rt_runnable(a));                              /* all finished */
    t->status = ST_WFD; t->fd_ready = 0;
    CHECK(!rt_runnable(a));
    t->fd_ready = 1;
    CHECK(rt_runnable(a));
    t->status = ST_DONE;
    CHECK(!rt_runnable(a));
    t->status = ST_WJOIN; t->wait_arg = new_task();     /* a cancelled task is runnable wherever it waits */
    t->cancelled = 1;
    CHECK(rt_runnable(a));
    t->unwinding = 1;                                   /* once it is unwinding it is not forced again */
    CHECK(!rt_runnable(a));
    t->status = ST_READY; t->cancelled = t->unwinding = 0;
}

/* Lane 134: a finished riverflow wakes the riverflow registered on it (rt_jw_add) through its waiter field: no scan. */
static void a_finished_task_wakes_the_joiner_registered_on_it_without_a_scan(void) {
    int j = new_task(), tgt = new_task(), other = new_task(), other_tgt = new_task();
    uint64_t fb;
    rt_stats_on = 1;
    fb = rt_st_scan_fallbacks;
    rt_wake_done(tgt);                                  /* nobody is joining: nothing happens */
    CHECK_EQ(rt_qn, 0);
    CHECK_EQ(rt_st_scan_fallbacks, fb);
    rt_tasks[j]->status = ST_WJOIN; rt_tasks[j]->wait_arg = tgt; rt_njoin++;
    rt_jw_add(j, &tgt, 1);
    rt_tasks[other]->status = ST_WJOIN; rt_tasks[other]->wait_arg = other_tgt; rt_njoin++;
    rt_jw_add(other, &other_tgt, 1);
    CHECK_EQ(rt_tasks[tgt]->jw, j);
    CHECK_EQ(rt_tasks[tgt]->jwn, rt_tasks[j]->num);
    CHECK_EQ(rt_jscan, 0);
    rt_wake_done(tgt);                                  /* tgt has not finished: the joiner cannot run, it stays blocked */
    CHECK_EQ(rt_qn, 0);
    rt_jw_add(j, &tgt, 1);                              /* registering again (the join is retried) is not a second waiter */
    CHECK_EQ(rt_jscan, 0);
    rt_tasks[tgt]->status = ST_DONE;
    rt_wake_done(tgt);
    CHECK_EQ(rt_st_scan_fallbacks, fb);                 /* no scan */
    CHECK_EQ(rt_qn, 1);
    CHECK_EQ(next_from_queue(), j);                     /* the joiner, not the one waiting on another riverflow */
    CHECK_EQ(rt_njoin, 1);                              /* dispatch took the joiner off the count */
    CHECK_EQ(rt_tasks[tgt]->jw, -1);                    /* read once */
    rt_tasks[other]->status = ST_READY; rt_njoin--;
    rt_stats_on = 0;
    rt_cur = 0;
}

/* A registration that no longer names a waiting riverflow wakes nobody: the waiter moved on, or its slot was reused. */
static void a_registration_of_a_riverflow_that_moved_on_or_was_freed_wakes_nobody(void) {
    int j = new_task(), tgt = new_task(), k = new_task(), ktgt = new_task(), j2;
    rt_tasks[k]->status = ST_WJOIN; rt_tasks[k]->wait_arg = ktgt; rt_njoin++;   /* keeps rt_njoin above 0 */
    rt_tasks[j]->status = ST_WJOIN; rt_tasks[j]->wait_arg = tgt; rt_njoin++;
    rt_jw_add(j, &tgt, 1);
    rt_tasks[j]->status = ST_READY; rt_njoin--;         /* it stopped waiting (cancelled, say) and runs on */
    rt_tasks[tgt]->status = ST_DONE;
    rt_wake_done(tgt);
    CHECK_EQ(rt_qn, 0);
    tgt = new_task();
    rt_jw_add(j, &tgt, 1);                              /* registered, then freed, and the slot is taken by a later riverflow */
    rt_tasks[j]->status = ST_DONE;
    rt_reclaim_all(j);
    j2 = new_task();
    CHECK_EQ(j2, j);
    rt_tasks[j2]->status = ST_WJOIN; rt_tasks[j2]->wait_arg = ktgt; rt_njoin++;
    rt_tasks[tgt]->status = ST_DONE;
    rt_wake_done(tgt);
    CHECK_EQ(rt_qn, 0);                                 /* the number differs: j2 is not the registered waiter */
    rt_tasks[j2]->status = ST_READY; rt_tasks[k]->status = ST_READY; rt_njoin -= 2;
    CHECK_EQ(rt_njoin, 0);
}

/* A target that gets a second live waiter sets rt_jscan: the finish then scans, counted, and wakes by riverflow number. */
static void a_second_live_waiter_makes_the_finish_scan_and_wake_by_number(void) {
    int tgt = new_task(), a = new_task(), b = new_task();
    int64_t x;
    uint64_t fb;
    rt_stats_on = 1;
    fb = rt_st_scan_fallbacks;
    x = rt_tasks[a]->num; rt_tasks[a]->num = rt_tasks[b]->num; rt_tasks[b]->num = x;   /* slot order is not number order */
    CHECK(rt_tasks[b]->num < rt_tasks[a]->num);
    rt_tasks[a]->status = ST_WJOIN; rt_tasks[a]->wait_arg = tgt; rt_njoin++; rt_jw_add(a, &tgt, 1);
    CHECK_EQ(rt_jscan, 0);
    rt_tasks[b]->status = ST_WJOIN; rt_tasks[b]->wait_arg = tgt; rt_njoin++; rt_jw_add(b, &tgt, 1);
    CHECK_EQ(rt_jscan, 1);                              /* a is live and still waiting on tgt */
    rt_tasks[tgt]->status = ST_DONE;
    rt_wake_done(tgt);
    CHECK_EQ(rt_st_scan_fallbacks, fb + 1);             /* one scan, counted */
    CHECK_EQ(rt_qn, 2);
    CHECK_EQ(next_from_queue(), b);                     /* the lower number first, though it has the higher slot */
    CHECK_EQ(next_from_queue(), a);
    CHECK_EQ(rt_njoin, 0);
    rt_jscan = 0;
    rt_stats_on = 0;
    rt_cur = 0;
}

static void cancelling_a_blocked_task_takes_it_off_its_list_and_queues_it(void) {
    int ci = new_chan(1, POL_BLOCK), a = new_task(), b = new_task();
    rt_chan* ch = rt_chans[ci];
    rt_tasks[a]->status = ST_WRECV; rt_tasks[a]->wait_arg = ci; rt_wl_add(ch, 0, a);
    rt_tasks[b]->status = ST_WRECV; rt_tasks[b]->wait_arg = ci; rt_wl_add(ch, 0, b);
    rt_wake_cancelled(a);
    CHECK_EQ(ch->rw_head, b);
    CHECK_EQ(rt_qn, 1);
    rt_wake_cancelled(b);
    CHECK_EQ(rt_qn, 2);
    CHECK_EQ(ch->rw_head, -1);
    rt_tasks[b]->unwinding = 1;
    rt_wake_cancelled(b);                               /* already queued: no second entry */
    CHECK_EQ(rt_qn, 2);
    drain_queue();
    rt_tasks[a]->unwinding = rt_tasks[b]->unwinding = 0;
    rt_wake_cancelled(0);                               /* a ready task: nothing to wake */
    CHECK_EQ(rt_qn, 0);
}

/* ---- Lane 470 (B-838, ruling 118.11): a receive wakes one blocked sender, and every way a woken sender leaves without sending hands
   the slot on exactly once ---- */

/* A channel of capacity 1 that is full, with n senders blocked on it in the order of ids[]. */
static int full_chan_with_senders(int n, int* ids, int local) {
    int ci, k, cur = rt_cur;
    int64_t v = 5;
    if (local) rt_cur = ids[n];   /* ids[n] is the creating riverflow */
    ci = rt_chan_new(1, POL_BLOCK, sizeof(int64_t), local, NULL);
    rt_cur = cur;
    CHECK_EQ(rt_chan_send(ci, &v), 0);
    for (k = 0; k < n; k++) {
        rt_tasks[ids[k]]->status = ST_WSEND;
        rt_tasks[ids[k]]->wait_arg = ci;
        rt_wl_add(rt_chans[ci], 1, ids[k]);
    }
    return ci;
}

static void a_pop_wakes_one_sender_and_the_others_stay_listed(void) {
    int ids[3], ci, k;
    int64_t out;
    rt_chan* ch;
    for (k = 0; k < 3; k++) ids[k] = new_task();
    CHECK_EQ(rt_qn, 0);
    ci = full_chan_with_senders(3, ids, 0);
    ch = rt_chans[ci];
    rt_chan_pop(ch, &out);
    CHECK_EQ(rt_qn, 1);                                 /* one freed slot, one woken sender: the one that waited longest */
    CHECK_EQ(next_from_queue(), ids[0]);
    CHECK_EQ(ch->sw_head, ids[1]);
    CHECK_EQ(ch->sw_tail, ids[2]);
    CHECK_EQ(rt_qn, 0);
    for (k = 0; k < 3; k++) rt_tasks[ids[k]]->status = ST_READY;
    ch->sw_head = ch->sw_tail = -1;
    rt_cur = 0;
}

/* BD2 of lanes/done/453a-VALIDATION.md: the creator finishes while a woken sender waits and a second sender is on the list. */
static void a_freed_channel_wakes_every_sender_still_on_its_list(void) {
    int ids[3], ci, k;
    int64_t out;
    for (k = 0; k < 3; k++) ids[k] = new_task();        /* ids[2] is the creator */
    ci = full_chan_with_senders(2, ids, 1);
    rt_chan_pop(rt_chans[ci], &out);                    /* room 1; the first sender is woken, the second is listed */
    rt_tasks[ids[2]]->status = ST_DONE;
    rt_reclaim_chans(rt_tasks[ids[2]]);
    CHECK(rt_chans[ci] == &rt_dead_chan);
    CHECK_EQ(rt_qn, 2);                                 /* both retry against the dead channel's room, as the base's wake-all did */
    CHECK_EQ(rt_tasks[ids[0]]->queued, 1);
    CHECK_EQ(rt_tasks[ids[1]]->queued, 1);
    CHECK_EQ(next_from_queue(), ids[0]);
    CHECK_EQ(next_from_queue(), ids[1]);
    for (k = 0; k < 2; k++) rt_tasks[ids[k]]->status = ST_READY;
    rt_cur = 0;
}

/* BD3: a woken sender cancelled twice hands the slot on once. */
static void a_woken_sender_cancelled_twice_hands_the_slot_on_once(void) {
    int ids[3], ci, k;
    int64_t out;
    rt_chan* ch;
    for (k = 0; k < 3; k++) ids[k] = new_task();
    ci = full_chan_with_senders(3, ids, 0);
    ch = rt_chans[ci];
    rt_chan_pop(ch, &out);                              /* ids[0] is woken */
    rt_tasks[ids[0]]->cancelled = 1;
    rt_wake_cancelled(ids[0]);                          /* it will unwind without sending: the next sender gets the slot */
    CHECK_EQ(rt_qn, 2);
    CHECK_EQ(rt_tasks[ids[1]]->queued, 1);
    CHECK_EQ(ch->sw_head, ids[2]);
    rt_wake_cancelled(ids[0]);                          /* a second cancel finds nothing to hand on */
    CHECK_EQ(rt_qn, 2);
    CHECK_EQ(ch->sw_head, ids[2]);
    CHECK_EQ(next_from_queue(), ids[0]);
    CHECK_EQ(next_from_queue(), ids[1]);
    for (k = 0; k < 3; k++) { rt_tasks[ids[k]]->status = ST_READY; rt_tasks[ids[k]]->cancelled = 0; }
    ch->sw_head = ch->sw_tail = -1;
    rt_cur = 0;
}

/* The room of a channel is covered by the woken senders that have not run: handing a slot on again wakes nobody while they cover it. */
static void handing_a_slot_on_wakes_nobody_while_the_woken_senders_cover_the_room(void) {
    int ids[4], ci, k, cur = rt_cur;
    int64_t out, v = 5;
    rt_chan* ch;
    for (k = 0; k < 4; k++) ids[k] = new_task();
    ci = rt_chan_new(2, POL_BLOCK, sizeof(int64_t), 0, NULL);
    ch = rt_chans[ci];
    CHECK_EQ(rt_chan_send(ci, &v), 0);
    CHECK_EQ(rt_chan_send(ci, &v), 0);
    for (k = 0; k < 4; k++) {
        rt_tasks[ids[k]]->status = ST_WSEND;
        rt_tasks[ids[k]]->wait_arg = ci;
        rt_wl_add(ch, 1, ids[k]);
    }
    rt_chan_pop(ch, &out);
    rt_chan_pop(ch, &out);                              /* room 2, two senders woken, two listed */
    CHECK_EQ(rt_qn, 2);
    rt_slot_hand_on(ci);                                /* the room is covered: nobody else wakes */
    CHECK_EQ(rt_qn, 2);
    CHECK_EQ(ch->sw_head, ids[2]);
    rt_tasks[ids[0]]->cancelled = 1;
    rt_wake_cancelled(ids[0]);                          /* one woken sender leaves: its slot goes to the third */
    CHECK_EQ(rt_qn, 3);
    CHECK_EQ(ch->sw_head, ids[3]);
    rt_slot_hand_on(ci);
    rt_slot_hand_on(ci);                                /* handed on again and again: still nobody */
    CHECK_EQ(rt_qn, 3);
    CHECK_EQ(ch->sw_head, ids[3]);
    drain_queue();
    for (k = 0; k < 4; k++) { rt_tasks[ids[k]]->status = ST_READY; rt_tasks[ids[k]]->cancelled = 0; }
    ch->sw_head = ch->sw_tail = -1;
    rt_cur = cur;
}

static void a_channel_delivers_in_order_and_grows_its_buffer(void) {
    int ci = new_chan(10, POL_BLOCK);
    int64_t v, out;
    for (v = 1; v <= 9; v++) CHECK_EQ(rt_chan_send(ci, &v), 0);
    CHECK_EQ(rt_chans[ci]->count, 9);
    CHECK(rt_chans[ci]->bcap >= 9 && rt_chans[ci]->bcap <= 10);
    for (v = 1; v <= 4; v++) { CHECK_EQ(rt_chan_recv(ci, &out), 0); CHECK_EQ(out, v); }
    for (v = 10; v <= 13; v++) CHECK_EQ(rt_chan_send(ci, &v), 0);        /* the ring wraps */
    for (v = 5; v <= 13; v++) { CHECK_EQ(rt_chan_recv(ci, &out), 0); CHECK_EQ(out, v); }
    CHECK_EQ(rt_chans[ci]->count, 0);
}

/* Lane 453 (B-874): the element copy of push and pop is exact for every size: the classes 8, 16 and 24 (constant-size moves) and others (memcpy). */
static void a_channel_copies_elements_of_every_size_exactly_through_a_wrapping_ring(void) {
    static const size_t sizes[] = {1, 5, 8, 12, 16, 17, 24, 25, 32, 48, 72};
    size_t k;
    for (k = 0; k < sizeof sizes / sizeof sizes[0]; k++) {
        size_t esz = sizes[k], i, j;
        int ci = rt_chan_new(3, POL_BLOCK, esz, 0, NULL);
        unsigned char in[80], out[80];
        int round;
        for (round = 0; round < 8; round++) {           /* capacity 3: the ring wraps and grows from 0 to 3 slots */
            int n = 1 + round % 3;
            for (i = 0; i < (size_t)n; i++) {
                for (j = 0; j < esz; j++) in[j] = (unsigned char)(round * 31 + i * 7 + j + 1);
                CHECK_EQ(rt_chan_send(ci, in), 0);
            }
            for (i = 0; i < (size_t)n; i++) {
                memset(out, 0xEE, sizeof out);
                CHECK_EQ(rt_chan_recv(ci, out), 0);
                for (j = 0; j < esz; j++) CHECK_EQ(out[j], (unsigned char)(round * 31 + i * 7 + j + 1));
                CHECK_EQ(out[esz], 0xEE);               /* not a byte past the element */
            }
        }
        CHECK_EQ(rt_chans[ci]->count, 0);
    }
}

static void full_channel_policies(void) {
    int drop_new = new_chan(2, POL_DROPNEWEST), drop_old = new_chan(2, POL_DROPOLDEST), fail = new_chan(2, POL_FAIL);
    int64_t v, out;
    for (v = 1; v <= 2; v++) { rt_chan_send(drop_new, &v); rt_chan_send(drop_old, &v); rt_chan_send(fail, &v); }
    v = 3;
    CHECK_EQ(rt_chan_send(drop_new, &v), 0);
    CHECK_EQ(rt_chan_send(drop_old, &v), 0);
    CHECK_EQ(rt_chan_send(fail, &v), 2);                                /* Err(Full) */
    rt_chan_recv(drop_new, &out); CHECK_EQ(out, 1);
    rt_chan_recv(drop_new, &out); CHECK_EQ(out, 2);                     /* 3 was dropped */
    rt_chan_recv(drop_old, &out); CHECK_EQ(out, 2);                     /* 1 was dropped */
    rt_chan_recv(drop_old, &out); CHECK_EQ(out, 3);
    rt_chan_recv(fail, &out); CHECK_EQ(out, 1);
    CHECK_EQ(rt_chans[fail]->count, 1);
}

/* Lane 135 N3: try_recv takes a queued message in order and reports an empty channel at once; it never suspends. */
static void try_recv_never_waits_and_keeps_the_order(void) {
    int ci = new_chan(3, POL_BLOCK);
    int64_t v, out = 0;
    CHECK_EQ(rt_chan_try_recv(ci, &out), 0);            /* empty: no message, no suspend */
    CHECK_EQ(rt_tasks[rt_cur]->status, ST_READY);
    for (v = 1; v <= 3; v++) rt_chan_send(ci, &v);
    for (v = 1; v <= 3; v++) { CHECK_EQ(rt_chan_try_recv(ci, &out), 1); CHECK_EQ(out, v); }
    CHECK_EQ(rt_chan_try_recv(ci, &out), 0);            /* drained */
    CHECK_EQ(rt_chans[ci]->count, 0);
}

static void a_receiver_that_blocks_is_woken_by_the_send(void) {
    int ci = new_chan(1, POL_BLOCK), rx = new_task(), tx = new_task();
    int64_t v = 42, out = 0;
    rt_enqueue(tx);                                     /* something to run while rx is blocked */
    rt_cur = rx;
    CHECK_EQ(rt_chan_recv(ci, &out), 1);                /* blocked; the dispatcher took tx */
    CHECK_EQ(rt_tasks[rx]->status, ST_WRECV);
    CHECK_EQ(rt_cur, tx);
    CHECK_EQ(rt_qn, 0);
    CHECK_EQ(rt_chan_send(ci, &v), 0);
    CHECK_EQ(rt_qn, 1);                                 /* the send queued the receiver */
    CHECK_EQ(next_from_queue(), rx);
    CHECK_EQ(rt_chan_recv(ci, &out), 0);                /* it retries and gets the value */
    CHECK_EQ(out, 42);
    rt_cur = 0;
}

static void with_nothing_runnable_the_dispatcher_stops_with_a_deadlock(void) {
    int a = new_task();
    int saved_halted = rt_halted, saved_error = rt_error;
    rt_tasks[a]->status = ST_WJOIN;                      /* blocked, and nobody can finish */
    rt_tasks[a]->wait_arg = a;
    rt_njoin++;
    CHECK_EQ(rt_qn, 0);
    rt_dispatch(0);
    CHECK_EQ(rt_halted, 1);
    CHECK_EQ(rt_error, 1);
    rt_halted = saved_halted; rt_error = saved_error;
    rt_njoin--;
    rt_tasks[a]->status = ST_DONE;
    rt_cur = 0;
}

/* Lane 029: a finished riverflow gives back what it owns. */
static int64_t live_blocks(void) { int64_t n = 0; for (rt_blk* p = rt_blocks; p != NULL; p = p->next) n++; return n; }

static void a_finished_task_frees_its_state_and_a_detached_one_its_record_and_result_too(void) {
    int a = new_task(), b = new_task();
    int cur = rt_cur;
    int64_t before = live_blocks();
    rt_cur = a;
    for (int i = 0; i < 9; i++) rt_slot_push(NULL, NULL, 8, 0); /* spill past slots_inl[8] to a heap slot array */
    rt_cur = cur;
    rt_tasks[a]->frames = (rt_fhdr**)rt_alloc(32);
    rt_tasks[a]->capframes = 4;
    rt_tasks[a]->race_ids = (int*)rt_alloc(16);
    rt_tasks[a]->rest = (int*)rt_alloc(16);
    rt_tasks[a]->result = rt_alloc(8);
    rt_tasks[a]->has_result = 1;
    rt_tasks[a]->status = ST_DONE;
    rt_tasks[b]->status = ST_DONE;
    {
        int64_t held = live_blocks();                   /* a: 5 owned blocks and its record; b: its record */
        rt_task* ta = rt_tasks[a];
        int64_t ha = rt_handle(a);
        rt_reclaim_parts(ta);
        CHECK_EQ(rt_tasks[a], ta);                      /* the record stays for a join */
        CHECK(ta->frames == NULL && ta->slots == NULL && ta->race_ids == NULL && ta->rest == NULL);
        CHECK(ta->result != NULL);
        rt_reclaim_all(a);
        CHECK(rt_tasks[a] == &rt_dead_task);
        CHECK_EQ(rt_task_done(ha), 1);                  /* the handle is stale now: a freed record reads done */
        rt_reclaim_all(a);                              /* twice is harmless (the slot is freed once) */
        rt_reclaim_all(b);
        CHECK(rt_tasks[b] == &rt_dead_task);
        CHECK_EQ(held - live_blocks(), 7);              /* a: slots, frames, race_ids, rest, result, record; b: record */
        (void)before;
    }
}

static void a_join_takes_the_result_once_and_frees_the_record(void) {
    int a = new_task();
    int64_t out = 0;
    rt_task* t = rt_tasks[a];
    int64_t* r = (int64_t*)rt_alloc(8);
    *r = 42;
    t->result = r;
    t->resultsz = 8;
    t->has_result = 1;
    t->status = ST_DONE;
    rt_result_copy(rt_handle(a), &out, sizeof out);
    CHECK_EQ(out, 42);
    CHECK(rt_tasks[a] == &rt_dead_task);
    CHECK_EQ(rt_tasks[a]->status, ST_DONE);
    CHECK_EQ(rt_tasks[a]->cancelled, 0);
    CHECK_EQ(rt_tft, a);                                /* the slot is free: the next riverflow takes it (lane 134) */
}

static void blocks_made_and_reclaimed_leave_the_block_list_as_it_was(void) {
    rt_blk* head = rt_blocks;
    int a = new_task(), nblocks = 0;
    rt_blk* p;
    rt_task* t = rt_tasks[a];
    int cur = rt_cur;
    rt_cur = a;
    rt_slot_push(NULL, NULL, 8, 0);
    rt_cur = cur;
    t->frames = (rt_fhdr**)rt_alloc(32);
    t->result = rt_alloc(8);
    t->detached = 1;
    t->status = ST_DONE;
    rt_reclaim_all(a);
    for (p = rt_blocks; p != head; p = p->next) nblocks++;
    CHECK_EQ(nblocks, 0);
    CHECK(rt_blocks == head);
}

static int dropped_n = 0;
static void count_drop(void* p) { (void)p; dropped_n++; }

/* Lane 029: a local channel is freed when its creator finishes; a later send acts as on a channel nobody receives on
   (lane 029c): the free room is dropped, then the policy decides (Block waits for ever, Fail gets Err(Full)). */
static void a_local_channel_is_freed_with_its_creator_and_a_late_send_follows_its_policy(void) {
    int a = new_task();
    int cur = rt_cur;
    int ci, keep, fl;
    int64_t v = 5;
    rt_cur = a;
    ci = rt_chan_new(2, POL_BLOCK, sizeof(int64_t), 1, NULL);
    keep = rt_chan_new(2, POL_BLOCK, sizeof(int64_t), 0, NULL);   /* not local: stays */
    fl = rt_chan_new(1, POL_FAIL, sizeof(int64_t), 1, count_drop);
    rt_cur = cur;
    CHECK(rt_tasks[a]->chans != NULL);
    rt_chan_send(keep, &v);
    rt_tasks[a]->status = ST_DONE;
    rt_reclaim_chans(rt_tasks[a]);
    CHECK(rt_chans[ci] == &rt_dead_chan);
    CHECK(rt_chans[fl] == &rt_dead_chan);
    CHECK(rt_chans[keep] != &rt_dead_chan);
    CHECK_EQ(rt_chan_send(ci, &v), 0);                  /* room 2: dropped, not blocked */
    CHECK_EQ(rt_chan_send(ci, &v), 0);
    CHECK_EQ(rt_chans[keep]->count, 1);
    /* Fail: the first send fits (capacity 1, as in the interpreter), the next ones are Err(Full); every value is dropped */
    CHECK_EQ(rt_chan_send(fl, &v), 0);
    CHECK_EQ(rt_chan_send(fl, &v), 2);
    CHECK_EQ(rt_chan_send(fl, &v), 2);
    CHECK_EQ(dropped_n, 3);
}

/* A local channel with buffered messages is freed too: the messages are dropped, the free room is what is left. */
static void a_local_channel_with_buffered_messages_is_freed_and_they_are_dropped(void) {
    int a = new_task();
    int cur = rt_cur;
    int ci;
    int64_t v = 5;
    rt_cur = a;
    ci = rt_chan_new(3, POL_FAIL, sizeof(int64_t), 1, count_drop);
    rt_cur = cur;
    dropped_n = 0;
    rt_chan_send(ci, &v);
    rt_chan_send(ci, &v);
    rt_tasks[a]->status = ST_DONE;
    rt_reclaim_chans(rt_tasks[a]);
    CHECK(rt_chans[ci] == &rt_dead_chan);
    CHECK_EQ(dropped_n, 2);
    CHECK_EQ(rt_chan_send(ci, &v), 0);                  /* 3 - 2 = 1 free */
    CHECK_EQ(rt_chan_send(ci, &v), 2);
    CHECK_EQ(dropped_n, 4);
}

/* Lane 537 (B-1292, D1): a send that does not suspend leaves nothing behind. The runtime frees, through the channel's drop helper, the
   value a full Fail channel refuses (Err(Full)), the new value a full DropNewest channel drops, and the oldest value a full DropOldest
   channel pushes out; a send with room drops nothing. The helper here records the value it gets. */
static int64_t drop_log[32];
static int drop_nlog = 0;
static void rec_drop(void* p) { if (drop_nlog < 32) drop_log[drop_nlog] = *(int64_t*)p; drop_nlog++; }
static int rec_chan(int64_t cap, int pol) { drop_nlog = 0; return rt_chan_new(cap, pol, sizeof(int64_t), 0, rec_drop); }

static void a_full_dropnewest_channel_drops_the_new_value_and_a_send_with_room_drops_nothing(void) {
    int ci = rec_chan(2, POL_DROPNEWEST);
    int64_t v, out;
    for (v = 1; v <= 2; v++) CHECK_EQ(rt_chan_send(ci, &v), 0);
    CHECK_EQ(drop_nlog, 0);                              /* room: stored, nothing dropped */
    v = 3;
    CHECK_EQ(rt_chan_send(ci, &v), 0);
    CHECK_EQ(drop_nlog, 1);
    CHECK_EQ(drop_log[0], 3);                            /* the new value */
    v = 4;
    CHECK_EQ(rt_chan_send(ci, &v), 0);
    CHECK_EQ(drop_nlog, 2);
    CHECK_EQ(drop_log[1], 4);
    rt_chan_recv(ci, &out); CHECK_EQ(out, 1);
    rt_chan_recv(ci, &out); CHECK_EQ(out, 2);
    CHECK_EQ(drop_nlog, 2);                              /* a receive drops nothing: the receiver owns what it gets */
}

static void a_full_dropoldest_channel_drops_the_oldest_value_and_keeps_the_rest_in_order(void) {
    int ci = rec_chan(2, POL_DROPOLDEST);
    int64_t v, out;
    for (v = 1; v <= 2; v++) CHECK_EQ(rt_chan_send(ci, &v), 0);
    CHECK_EQ(drop_nlog, 0);
    v = 3;
    CHECK_EQ(rt_chan_send(ci, &v), 0);
    CHECK_EQ(drop_nlog, 1);
    CHECK_EQ(drop_log[0], 1);                            /* the oldest, not the new value */
    v = 4;
    CHECK_EQ(rt_chan_send(ci, &v), 0);
    CHECK_EQ(drop_nlog, 2);
    CHECK_EQ(drop_log[1], 2);
    rt_chan_recv(ci, &out); CHECK_EQ(out, 3);
    rt_chan_recv(ci, &out); CHECK_EQ(out, 4);
    CHECK_EQ(drop_nlog, 2);
}

static void a_full_fail_channel_drops_the_refused_value_and_answers_err_full(void) {
    int ci = rec_chan(2, POL_FAIL);
    int64_t v, out;
    for (v = 1; v <= 2; v++) CHECK_EQ(rt_chan_send(ci, &v), 0);
    CHECK_EQ(drop_nlog, 0);
    v = 3;
    CHECK_EQ(rt_chan_send(ci, &v), 2);
    CHECK_EQ(drop_nlog, 1);
    CHECK_EQ(drop_log[0], 3);
    v = 4;
    CHECK_EQ(rt_chan_send(ci, &v), 2);
    CHECK_EQ(drop_nlog, 2);
    CHECK_EQ(drop_log[1], 4);
    rt_chan_recv(ci, &out); CHECK_EQ(out, 1);
    rt_chan_recv(ci, &out); CHECK_EQ(out, 2);
    CHECK_EQ(drop_nlog, 2);
}

/* The ring of capacity 3 wraps once: the oldest value is the slot at head, not at the start of the buffer. */
static void a_dropoldest_ring_that_wraps_drops_the_slot_at_its_head(void) {
    int ci = rec_chan(3, POL_DROPOLDEST);
    int64_t v, out;
    for (v = 1; v <= 3; v++) CHECK_EQ(rt_chan_send(ci, &v), 0);
    rt_chan_recv(ci, &out); CHECK_EQ(out, 1);            /* head moves to the second slot */
    v = 4; CHECK_EQ(rt_chan_send(ci, &v), 0);            /* room: the tail slot wraps to the first */
    CHECK_EQ(drop_nlog, 0);
    v = 5; CHECK_EQ(rt_chan_send(ci, &v), 0);            /* full: 2 is the oldest */
    CHECK_EQ(drop_nlog, 1);
    CHECK_EQ(drop_log[0], 2);
    v = 6; CHECK_EQ(rt_chan_send(ci, &v), 0);            /* 3 */
    CHECK_EQ(drop_nlog, 2);
    CHECK_EQ(drop_log[1], 3);
    v = 7; CHECK_EQ(rt_chan_send(ci, &v), 0);            /* 4 */
    CHECK_EQ(drop_nlog, 3);
    CHECK_EQ(drop_log[2], 4);
    rt_chan_recv(ci, &out); CHECK_EQ(out, 5);
    rt_chan_recv(ci, &out); CHECK_EQ(out, 6);
    rt_chan_recv(ci, &out); CHECK_EQ(out, 7);
    CHECK_EQ(drop_nlog, 3);
}

/* A channel with a NULL drop helper (a Str, an Int) still works: the policies drop nothing and call nothing. */
static void a_full_channel_without_a_drop_helper_follows_its_policy_and_calls_nothing(void) {
    int dn = new_chan(1, POL_DROPNEWEST), dold = new_chan(1, POL_DROPOLDEST), fl = new_chan(1, POL_FAIL);
    int64_t v = 1, out;
    CHECK_EQ(rt_chan_send(dn, &v), 0); CHECK_EQ(rt_chan_send(dold, &v), 0); CHECK_EQ(rt_chan_send(fl, &v), 0);
    v = 2;
    CHECK_EQ(rt_chan_send(dn, &v), 0); CHECK_EQ(rt_chan_send(dold, &v), 0); CHECK_EQ(rt_chan_send(fl, &v), 2);
    rt_chan_recv(dn, &out); CHECK_EQ(out, 1);
    rt_chan_recv(dold, &out); CHECK_EQ(out, 2);
    rt_chan_recv(fl, &out); CHECK_EQ(out, 1);
}

/* ---- Lane 134: riverflow numbers, handles, slot reuse, the sealed channel ---- */
static void drain_free_slots(void) { while (rt_tfh >= 0) new_task(); }

static void freed_slots_are_reused_first_in_first_out_and_the_table_does_not_grow(void) {
    int a, b, c, d, e, n, cap;
    int64_t na, nb;
    drain_free_slots();
    a = new_task(); b = new_task();
    na = rt_tasks[a]->num; nb = rt_tasks[b]->num;
    CHECK(na > 0 && nb == na + 1);                      /* one number per riverflow, in order */
    n = rt_ntasks; cap = rt_captasks;
    rt_tasks[a]->status = rt_tasks[b]->status = ST_DONE;
    rt_reclaim_all(a);                                  /* a is freed first, then b */
    rt_reclaim_all(b);
    CHECK(rt_tasks[a] == &rt_dead_task && rt_tasks[b] == &rt_dead_task);
    c = new_task(); d = new_task();
    CHECK_EQ(c, a);                                     /* first in, first out */
    CHECK_EQ(d, b);
    CHECK_EQ(rt_ntasks, n);
    CHECK_EQ(rt_captasks, cap);                         /* the table did not grow */
    CHECK_EQ(rt_tfh, -1);
    CHECK_EQ(rt_tft, -1);
    CHECK(rt_tasks[c]->num > nb && rt_tasks[d]->num == rt_tasks[c]->num + 1);   /* a number is never reused */
    e = new_task();                                     /* the list is empty: the table gets a new slot */
    CHECK_EQ(e, n);
    CHECK_EQ(rt_ntasks, n + 1);
    CHECK(rt_tfree != NULL);
}

static void a_handle_names_its_riverflow_and_a_stale_one_reads_done_and_not_cancelled(void) {
    int s, s2;
    int64_t h, old, out = 7;
    drain_free_slots();
    s = new_task();
    h = rt_handle(s);
    old = rt_tasks[s]->num;
    CHECK(rt_th(h) == rt_tasks[s]);
    CHECK_EQ(rt_hnum(h), old);
    CHECK_EQ(rt_task_done(h), 0);
    rt_tasks[s]->status = ST_DONE;
    rt_reclaim_all(s);
    CHECK(rt_th(h) == &rt_dead_task);                   /* its record is freed */
    s2 = new_task();                                    /* a later riverflow takes the slot */
    CHECK_EQ(s2, s);
    CHECK(rt_th(h) == &rt_dead_task);                   /* the old handle still reads as dead, not as the new occupant */
    CHECK_EQ(rt_task_done(h), 1);
    rt_cancel(h);
    CHECK_EQ(rt_tasks[s2]->cancelled, 0);               /* a no-op */
    CHECK_EQ(rt_qn, 0);
    rt_join_check(h);                                   /* does not fail */
    rt_result_copy(h, &out, sizeof out);                /* zero-fills, leaves the new occupant's record */
    CHECK_EQ(out, 0);
    CHECK(rt_tasks[s2] != &rt_dead_task);
    rt_detach(h);
    CHECK_EQ(rt_tasks[s2]->detached, 0);
    CHECK_EQ(rt_hnum(h), old);                          /* it prints the number it had */
    CHECK_EQ(rt_hnum(rt_handle(s2)), rt_tasks[s2]->num);
    CHECK(rt_tasks[s2]->num != old);
    CHECK(rt_th(0) == &rt_dead_task);                   /* a moved-from or never-assigned place */
    CHECK(rt_th(-1) == &rt_dead_task);
    CHECK(rt_th(-((int64_t)1 << 32) | 5) == &rt_dead_task);
    CHECK(rt_th(((int64_t)(rt_ntasks + 3) << 32) | 5) == &rt_dead_task);   /* beyond the table */
    CHECK_EQ(rt_task_done(0), 1);
    rt_cancel(0);
    rt_detach(0);
    rt_join_check(0);
    CHECK_EQ(rt_tasks[0]->cancelled, 0);
    rt_tasks[s2]->status = ST_DONE;
    rt_reclaim_all(s2);
}

/* B-1312: hand-written fixture pinning the rt_th generation check `(uint32_t)t->num == (uint32_t)h` across slot reuse
   even when the new occupant is running or cancelled. Removing the generation compare fails every assertion here. */
static void stale_handle_generation_check_reads_done_not_cancelled(void) {
    int s, s2;
    int64_t h;
    drain_free_slots();
    s = new_task();
    h = rt_handle(s);
    rt_tasks[s]->status = ST_DONE;
    rt_reclaim_all(s);

    s2 = new_task();
    CHECK_EQ(s2, s);
    rt_tasks[s2]->status = ST_READY;
    rt_tasks[s2]->cancelled = 1;

    CHECK(rt_th(h) == &rt_dead_task);
    CHECK_EQ(rt_task_done(h), 1);
    CHECK_EQ(rt_th(h)->cancelled, 0);
    rt_cancel(h);
    rt_detach(h);
    rt_join_check(h);
    CHECK_EQ(rt_tasks[s2]->detached, 0);

    rt_tasks[s2]->status = ST_DONE;
    CHECK(rt_th(h) == &rt_dead_task);
    CHECK_EQ(rt_task_done(h), 1);
    CHECK_EQ(rt_th(h)->cancelled, 0);
    rt_reclaim_all(s2);
}

static void detach_frees_a_finished_riverflow_at_once_and_marks_a_running_one(void) {
    int a, b;
    int64_t ha, hb;
    drain_free_slots();
    a = new_task(); b = new_task();
    ha = rt_handle(a); hb = rt_handle(b);
    rt_detach(ha);                                      /* running: freed when it finishes */
    CHECK_EQ(rt_tasks[a]->detached, 1);
    CHECK(rt_tasks[a] != &rt_dead_task);
    CHECK_EQ(rt_tfh, -1);
    rt_tasks[b]->status = ST_DONE;
    rt_detach(hb);                                      /* finished: freed now, and its slot is free */
    CHECK(rt_tasks[b] == &rt_dead_task);
    CHECK_EQ(rt_tfh, b);
    rt_detach(hb);                                      /* the handle is stale now: nothing, the slot is listed once */
    CHECK_EQ(rt_tfh, b);
    CHECK_EQ(rt_tft, b);
    rt_detach(rt_handle(a));
    CHECK_EQ(rt_tasks[a]->detached, 1);                 /* again: still just marked */
    rt_tasks[a]->status = ST_DONE;
    rt_reclaim_all(a);
    CHECK_EQ(rt_tft, a);                                /* the finish of a detached riverflow frees the record and the slot */
}

static int64_t g_h = 0;
static void join_check_of_g_h(void) { rt_join_check(g_h); }

static void spawn_numbers_the_riverflow_and_the_handle_carries_slot_and_number(void) {
    rt_fhdr* fr = (rt_fhdr*)rt_frame_alloc(sizeof(rt_fhdr), 0, sizeof(rt_fhdr));
    int64_t before, h;
    int s;
    drain_free_slots();
    before = rt_nspawned;
    h = rt_spawn("w", fr);
    s = (int)(h >> 32);
    CHECK(s > 0);
    CHECK(h > 0);
    CHECK_EQ(rt_nspawned, before + 1);
    CHECK_EQ(rt_tasks[s]->num, before + 1);
    CHECK_EQ((uint32_t)h, (uint32_t)(before + 1));
    CHECK_EQ(rt_tasks[s]->jw, -1);
    CHECK_EQ(rt_tasks[s]->queued, 1);
    CHECK(rt_th(h) == rt_tasks[s]);
    CHECK_EQ(rt_task_done(h), 0);
    rt_cancel(h);                                       /* live and running: marked, and woken to unwind */
    CHECK_EQ(rt_tasks[s]->cancelled, 1);
    g_h = h;
    {
        char want[96];
        snprintf(want, sizeof want, "riverflow %lld was cancelled and has no result to join", (long long)(before + 1));
        CHECK(t_expect_fail(join_check_of_g_h, want));  /* the message names the riverflow by its number */
    }
    drain_queue();
    rt_frame_free(fr);                                  /* a finished riverflow has returned its frames */
    rt_tasks[s]->nframes = 0;
    rt_tasks[s]->status = ST_DONE;
    rt_reclaim_all(s);
}

/* rt_finish of a riverflow other than main: its waiter is woken before its record is reclaimed, a detached one is freed
   (record and slot), the branches of a race it was cancelled in are let go, and the next riverflow runs. */
static void finishing_wakes_the_waiter_then_frees_a_detached_record_and_the_branches_of_a_cancelled_race(void) {
    int a, w, x, y, z, nxt;
    int saved_halted = rt_halted, saved_error = rt_error;
    drain_free_slots();
    a = new_task(); w = new_task(); nxt = new_task();
    rt_tasks[a]->detached = 1;                          /* artificial: a detached riverflow that something waits on */
    rt_tasks[w]->status = ST_WJOIN; rt_tasks[w]->wait_arg = a; rt_njoin++;
    rt_jw_add(w, &a, 1);
    rt_enqueue(nxt);
    rt_cur = a;
    rt_finish(a);                                       /* wakes w (reads a's waiter field first), frees a, runs nxt */
    CHECK(rt_tasks[a] == &rt_dead_task);
    CHECK_EQ(rt_tft, a);
    CHECK_EQ(rt_cur, nxt);
    CHECK_EQ(rt_qn, 1);
    CHECK_EQ(next_from_queue(), w);
    rt_tasks[w]->status = ST_READY;
    /* a racer cancelled inside a race: x finished, y still runs; z is not in the race */
    x = new_task(); y = new_task(); z = new_task();
    rt_tasks[w]->race_active = 1; rt_tasks[w]->race_n = 2;
    rt_tasks[w]->race_ids = (int*)rt_alloc(sizeof(int) * 2);
    rt_tasks[w]->race_ids[0] = x; rt_tasks[w]->race_ids[1] = y;
    rt_tasks[x]->status = ST_DONE;
    rt_enqueue(z);
    rt_cur = w;
    rt_finish(w);                                       /* not detached: its record stays for a join */
    CHECK(rt_tasks[x] == &rt_dead_task);                /* the finished branch is freed */
    CHECK_EQ(rt_tasks[y]->detached, 1);                 /* the running one when it finishes */
    CHECK(rt_tasks[w] != &rt_dead_task);
    CHECK(rt_tasks[w]->race_ids == NULL);               /* its parts were reclaimed */
    CHECK_EQ(rt_cur, z);
    rt_halted = saved_halted; rt_error = saved_error;
    rt_tasks[w]->status = ST_DONE; rt_reclaim_all(w);
    rt_cur = 0;
    drain_queue();
}

/* The main riverflow's finish abandons the others in riverflow-number order, which is the interpreter's id order and not
   the slot order once slots are reused. Runs in a child: it prints the trace lines to stderr and exits with status 1. */
static void main_finish_abandons_in_number_order(void) {
    int i, a, b, c;
    rt_trace_mode = 2;
    for (i = 1; i < rt_ntasks; i++) rt_tasks[i]->status = ST_DONE;
    a = new_task(); b = new_task(); c = new_task();
    rt_tasks[a]->num = 9; rt_tasks[b]->num = 3; rt_tasks[c]->num = 6;     /* slots a < b < c; numbers b < c < a */
    rt_step = 0;
    rt_finish(0);
    rt_exit(1);
}

static void a_failure_names_the_riverflow_by_its_number(void) {
    int a = new_task();
    rt_tasks[a]->num = 42;
    rt_cur = a;
    rt_fail_s("boom");
}

static void the_scheduler_names_riverflows_by_number_not_by_slot(void) {
    CHECK(t_expect_fail(main_finish_abandons_in_number_order,
                        "step 2: riverflow 3 abandoned at exit\nstep 3: riverflow 6 abandoned at exit\nstep 4: riverflow 9 abandoned at exit\n"));
    CHECK(t_expect_fail(a_failure_names_the_riverflow_by_its_number, "error: runtime error in riverflow 42 (`t`): boom"));
}

/* A sealed channel (local 2): once its creator finishes nobody can name it, so it leaves no usable tombstone and its slot
   goes to the next channel. A local one (1) keeps its tombstone and its slot. Under RT_NO_CHAN_REUSE no slot is reused. */
static int g_ci = 0;
static void send_on_g_ci(void) { int64_t v = 1; (void)rt_chan_send(g_ci, &v); }

static void a_sealed_channel_gives_its_slot_to_the_next_channel_and_a_local_one_does_not(void) {
    int a = new_task(), cur = rt_cur, s1, s2, l1, n1, n2, ci, cj;
    int64_t v = 5, num1, num2, numl;
    rt_cur = a;
    s1 = rt_chan_new(2, POL_BLOCK, sizeof(int64_t), 2, NULL);
    s2 = rt_chan_new(1, POL_FAIL, sizeof(int64_t), 2, count_drop);
    l1 = rt_chan_new(2, POL_FAIL, sizeof(int64_t), 1, NULL);
    rt_cur = cur;
    num1 = rt_chans[s1]->num; num2 = rt_chans[s2]->num; numl = rt_chans[l1]->num;
    CHECK(num2 == num1 + 1 && numl == num2 + 1);        /* creation numbers, in order */
    CHECK_EQ(rt_cnum(s1), num1);
    CHECK_EQ(rt_chans[s1]->local, 2);
    dropped_n = 0;
    rt_chan_send(s1, &v);
    rt_chan_send(s2, &v);                               /* buffered: dropped when the channel is freed */
    rt_tasks[a]->status = ST_DONE;
    rt_reclaim_chans(rt_tasks[a]);
    CHECK(rt_chans[s1] == &rt_dead_chan && rt_chans[s2] == &rt_dead_chan && rt_chans[l1] == &rt_dead_chan);
    CHECK_EQ(dropped_n, 1);
    CHECK_EQ(rt_cnum(s1), num1);                        /* a freed channel is still named by its number */
    CHECK_EQ(rt_cnum(s2), num2);
    CHECK_EQ(rt_cnum(l1), numl);
    CHECK_EQ(rt_dead_tab[s1].policy, -1);               /* sealed: no sender can exist */
    CHECK_EQ(rt_dead_tab[l1].policy, POL_FAIL);         /* local: a late send follows the policy */
    CHECK_EQ(rt_dead_tab[l1].room, 2);
    g_ci = s1;
    CHECK(t_expect_fail(send_on_g_ci, "send on a freed channel: internal error"));
    g_ci = s2;
    CHECK(t_expect_fail(send_on_g_ci, "send on a freed channel: internal error"));
    CHECK_EQ(rt_chan_send(l1, &v), 0);                  /* the local one still takes its free room */
    n1 = rt_chan_new(1, POL_BLOCK, sizeof(int64_t), 0, NULL);
    n2 = rt_chan_new(1, POL_BLOCK, sizeof(int64_t), 0, NULL);
#ifndef RT_NO_CHAN_REUSE
    CHECK_EQ(n1, s2);                                   /* first in, first out: the creator's list is newest first, so s2 was freed before s1 */
    CHECK_EQ(n2, s1);
#else
    CHECK(n1 != s1 && n2 != s2);                        /* under AddressSanitizer a sealed slot is never reused */
#endif
    CHECK(n1 != l1 && n2 != l1);                        /* a local channel's slot is never reused */
    CHECK(rt_chans[n1] != &rt_dead_chan && rt_chans[n2] != &rt_dead_chan);
    CHECK(rt_chans[n1]->num == numl + 1 && rt_chans[n2]->num == numl + 2);   /* the numbers go on */
    CHECK_EQ(rt_cnum(n1), numl + 1);
    CHECK_EQ(rt_chan_send(n1, &v), 0);                  /* the new channel works */
    ci = n1; cj = n2; (void)ci; (void)cj;
    CHECK_EQ(rt_chan_send(l1, &v), 0);
    CHECK_EQ(rt_chan_send(l1, &v), 2);                  /* room used up: Fail gets Err(Full), as with any freed local channel */
}

/* The free list by hand: a slot given back joins the tail, the next riverflow takes the head. */
static void a_slot_given_back_by_hand_goes_to_the_tail_of_the_free_list(void) {
    int a, b, c;
    rt_task *ta, *tb;
    drain_free_slots();
    a = new_task(); b = new_task();
    ta = rt_tasks[a]; tb = rt_tasks[b];
    rt_tasks[a] = &rt_dead_task; rt_free_slot(a);
    rt_tasks[b] = &rt_dead_task; rt_free_slot(b);
    CHECK_EQ(rt_tfh, a);
    CHECK_EQ(rt_tft, b);
    CHECK_EQ(rt_tfree[a], b);
    CHECK_EQ(rt_tfree[b], -1);
    rt_free_block(ta); rt_free_block(tb);
    c = new_task();
    CHECK_EQ(c, a);
    CHECK_EQ(rt_tfh, b);
    c = new_task();
    CHECK_EQ(c, b);
    CHECK_EQ(rt_tfh, -1);
    CHECK_EQ(rt_tft, -1);
}

/* What the ordered scan and main's exit sort by: the riverflow number. */
static void the_number_order_puts_the_lower_number_first(void) {
    rt_numslot a = {3, 9}, b = {7, 1}, c = {3, 4};
    rt_numslot v[4] = {{9, 0}, {2, 1}, {5, 2}, {1, 3}};
    CHECK(rt_cmp_numslot(&a, &b) < 0);
    CHECK(rt_cmp_numslot(&b, &a) > 0);
    CHECK_EQ(rt_cmp_numslot(&a, &c), 0);
    qsort(v, 4, sizeof v[0], rt_cmp_numslot);
    CHECK(v[0].num == 1 && v[1].num == 2 && v[2].num == 5 && v[3].num == 9);
    CHECK(v[0].slot == 3 && v[3].slot == 0);
}

/* Lane 213 (B-510): a queued id whose record was freed (rt_tasks[id] is the shared placeholder rt_dead_task) is skipped
   before anything is written, so rt_dead_task stays byte-identical. Its queued field holds a sentinel during the
   dispatch: a write of 0 there would show. */
static void a_queued_id_whose_record_was_freed_leaves_the_placeholder_unwritten(void) {
    int a = new_task(), b = new_task();
    unsigned char before[sizeof rt_dead_task], after[sizeof rt_dead_task];
    rt_enqueue(a);
    rt_enqueue(b);
    rt_tasks[a]->status = ST_DONE;                      /* a finished while queued */
    rt_reclaim_all(a);                                  /* and its record was freed */
    CHECK(rt_tasks[a] == &rt_dead_task);
    rt_dead_task.queued = 0x5a5a;                       /* the sentinel */
    memcpy(before, &rt_dead_task, sizeof before);
    CHECK_EQ(next_from_queue(), b);                     /* the freed id is skipped */
    memcpy(after, &rt_dead_task, sizeof after);
    CHECK(memcmp(before, after, sizeof before) == 0);
    CHECK_EQ(rt_dead_task.queued, 0x5a5a);
    CHECK_EQ(rt_qn, 0);
    rt_dead_task.queued = 0;
    rt_cur = 0;
}

static void dummy_rdrop(void* p) { (void)p; }
static void sentinel_rdrop(void* p) { (void)p; }

/* B-2242: rt_race_drop skips reclaimed branches (rt_tasks[id] == &rt_dead_task) so rt_dead_task stays byte-identical. */
static void race_drop_skips_reclaimed_branch_and_leaves_dead_task_unwritten(void) {
    int parent = new_task(), live = new_task(), dead = new_task();
    unsigned char before[sizeof rt_dead_task], after[sizeof rt_dead_task];
    rt_tasks[dead]->status = ST_DONE;
    rt_reclaim_all(dead);
    CHECK(rt_tasks[dead] == &rt_dead_task);

    int race_arr[2] = { live, dead };
    rt_tasks[parent]->race_n = 2;
    rt_tasks[parent]->race_ids = race_arr;
    rt_cur = parent;

    rt_dead_task.rdrop = sentinel_rdrop;
    memcpy(before, &rt_dead_task, sizeof before);
    rt_race_drop(dummy_rdrop);
    memcpy(after, &rt_dead_task, sizeof after);
    CHECK(memcmp(before, after, sizeof before) == 0);
    CHECK(rt_dead_task.rdrop == sentinel_rdrop);
    CHECK(rt_tasks[live]->rdrop == dummy_rdrop);

    rt_dead_task.rdrop = NULL;
    rt_tasks[parent]->race_n = 0;
    rt_tasks[parent]->race_ids = NULL;
    rt_tasks[live]->rdrop = NULL;
    rt_tasks[parent]->status = ST_DONE;
    rt_tasks[live]->status = ST_DONE;
    rt_reclaim_all(live);
    rt_reclaim_all(parent);
    rt_cur = 0;
}

/* B-2243: rt_result_copy on a stale or reclaimed handle leaves rt_dead_task byte-identical and zeroes out. */
static void result_copy_on_stale_handle_leaves_dead_task_unwritten(void) {
    int id = new_task();
    int64_t h = ((int64_t)id << 32) | (uint32_t)rt_tasks[id]->num;
    unsigned char before[sizeof rt_dead_task], after[sizeof rt_dead_task];
    uint64_t out = 0xdeadbeefcafebabeULL;

    rt_tasks[id]->status = ST_DONE;
    rt_reclaim_all(id);
    CHECK(rt_th(h) == &rt_dead_task);

    rt_dead_task.rdrop = sentinel_rdrop;
    memcpy(before, &rt_dead_task, sizeof before);
    rt_result_copy(h, &out, sizeof out);
    memcpy(after, &rt_dead_task, sizeof after);
    CHECK(memcmp(before, after, sizeof before) == 0);
    CHECK(rt_dead_task.rdrop == sentinel_rdrop);
    CHECK_EQ(out, 0);

    rt_dead_task.rdrop = NULL;
}

int main(void) {
    t_init();
    RUN(the_queue_is_first_in_first_out_and_holds_a_task_once);
    RUN(a_finished_task_is_never_queued_and_one_that_finishes_while_queued_is_skipped);
    RUN(the_queue_wraps_and_grows_in_order);
    RUN(wait_lists_wake_in_blocking_order_and_skip_stale_entries);
    RUN(runnable_follows_the_state_each_task_waits_on);
    RUN(a_finished_task_wakes_the_joiner_registered_on_it_without_a_scan);
    RUN(a_registration_of_a_riverflow_that_moved_on_or_was_freed_wakes_nobody);
    RUN(a_second_live_waiter_makes_the_finish_scan_and_wake_by_number);
    RUN(cancelling_a_blocked_task_takes_it_off_its_list_and_queues_it);
    RUN(a_pop_wakes_one_sender_and_the_others_stay_listed);
    RUN(a_freed_channel_wakes_every_sender_still_on_its_list);
    RUN(a_woken_sender_cancelled_twice_hands_the_slot_on_once);
    RUN(handing_a_slot_on_wakes_nobody_while_the_woken_senders_cover_the_room);
    RUN(a_channel_delivers_in_order_and_grows_its_buffer);
    RUN(a_channel_copies_elements_of_every_size_exactly_through_a_wrapping_ring);
    RUN(full_channel_policies);
    RUN(try_recv_never_waits_and_keeps_the_order);
    RUN(a_receiver_that_blocks_is_woken_by_the_send);
    RUN(with_nothing_runnable_the_dispatcher_stops_with_a_deadlock);
    RUN(a_finished_task_frees_its_state_and_a_detached_one_its_record_and_result_too);
    RUN(a_join_takes_the_result_once_and_frees_the_record);
    RUN(blocks_made_and_reclaimed_leave_the_block_list_as_it_was);
    RUN(a_local_channel_is_freed_with_its_creator_and_a_late_send_follows_its_policy);
    RUN(a_local_channel_with_buffered_messages_is_freed_and_they_are_dropped);
    RUN(a_full_dropnewest_channel_drops_the_new_value_and_a_send_with_room_drops_nothing);
    RUN(a_full_dropoldest_channel_drops_the_oldest_value_and_keeps_the_rest_in_order);
    RUN(a_full_fail_channel_drops_the_refused_value_and_answers_err_full);
    RUN(a_dropoldest_ring_that_wraps_drops_the_slot_at_its_head);
    RUN(a_full_channel_without_a_drop_helper_follows_its_policy_and_calls_nothing);
    RUN(freed_slots_are_reused_first_in_first_out_and_the_table_does_not_grow);
    RUN(a_handle_names_its_riverflow_and_a_stale_one_reads_done_and_not_cancelled);
    RUN(stale_handle_generation_check_reads_done_not_cancelled);
    RUN(a_slot_given_back_by_hand_goes_to_the_tail_of_the_free_list);
    RUN(the_number_order_puts_the_lower_number_first);
    RUN(detach_frees_a_finished_riverflow_at_once_and_marks_a_running_one);
    RUN(spawn_numbers_the_riverflow_and_the_handle_carries_slot_and_number);
    RUN(finishing_wakes_the_waiter_then_frees_a_detached_record_and_the_branches_of_a_cancelled_race);
    RUN(the_scheduler_names_riverflows_by_number_not_by_slot);
    RUN(a_sealed_channel_gives_its_slot_to_the_next_channel_and_a_local_one_does_not);
    RUN(a_queued_id_whose_record_was_freed_leaves_the_placeholder_unwritten);
    RUN(race_drop_skips_reclaimed_branch_and_leaves_dead_task_unwritten);
    RUN(result_copy_on_stale_handle_leaves_dead_task_unwritten);
    T_DONE();
}
