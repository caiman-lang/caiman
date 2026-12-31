/* Lane 077 (DECISIONS 103.76 AD1): the seeded schedule of the C runtime. The generator (splitmix64, as interp.rs `Rng`), the seed
   parser, the clock skew drawn per riverflow, the pick among the runnable riverflows by riverflow number (not by slot), the
   visible tick of each buffered message, the clock advance when only delayed messages are left, the virtual clocks, the
   refusal of the simulated disk, and the tick ring freed with its channel. Tasks are made by hand; nothing runs a generated
   function. The reference generator below is written again here on purpose: it is what the interpreter does. */
#include "harness.h"

static uint64_t rs;
static uint64_t ref_next(void) {
    uint64_t z;
    rs += 0x9E3779B97F4A7C15ull;
    z = rs;
    z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9ull;
    z = (z ^ (z >> 27)) * 0x94D049BB133111EBull;
    return z ^ (z >> 31);
}
static uint64_t ref_below(uint64_t n) { return ref_next() % n; }

/* The interpreter's start of the virtual clocks (interp.rs virtual_clock_start). */
static int64_t ref_start(uint64_t seed, int wall) {
    uint64_t z = seed + (wall ? 0x9E3779B97F4A7C15ull : 0xD1B54A32D192ED03ull);
    z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9ull;
    z = (z ^ (z >> 27)) * 0x94D049BB133111EBull;
    z ^= z >> 31;
    return wall ? (int64_t)(1700000000000ull + z % 300000000000ull) : (int64_t)(z % 1000000000ull);
}

static int new_task(void) { return t_new_slot("t"); }
static int new_chan(int64_t cap, int pol) { return rt_chan_new(cap, pol, sizeof(int64_t), 0, NULL); }

/* Every riverflow but main is finished; main is ready; the run is not seeded. */
static void settle(void) {
    int i;
    for (i = 1; i < rt_ntasks; i++) if (rt_tasks[i] != &rt_dead_task) rt_tasks[i]->status = ST_DONE;
    rt_tasks[0]->status = ST_READY;
    rt_cur = 0;
    rt_seeded = 0;
    rt_sim_tick = 0;
    rt_qn = 0;
}

static void the_generator_is_splitmix64_and_the_seed_a_decimal_u64(void) {
    uint64_t v = 99;
    rt_sim_rng = 0;
    CHECK(rt_sim_next() == 0xE220A8397B1DCDAFull);   /* the published first outputs of splitmix64 from state 0 */
    CHECK(rt_sim_next() == 0x6E789E6AA1B965F4ull);
    CHECK(rt_sim_next() == 0x06C45D188009454Full);
    rs = 12345;
    rt_sim_rng = 12345;
    CHECK(rt_sim_below(7) == ref_below(7));
    CHECK(rt_sim_below(3) == ref_below(3));
    CHECK(rt_sim_rng == rs);
    CHECK(rt_sim_parse_seed("7", &v) == 1 && v == 7);
    CHECK(rt_sim_parse_seed("0", &v) == 1 && v == 0);
    CHECK(rt_sim_parse_seed("+7", &v) == 1 && v == 7);   /* what the interpreter's --seed (Rust u64 parse) takes */
    CHECK(rt_sim_parse_seed("+", &v) == 0);
    CHECK(rt_sim_parse_seed("++7", &v) == 0);
    CHECK(rt_sim_parse_seed("18446744073709551615", &v) == 1 && v == 18446744073709551615ull);
    CHECK(rt_sim_parse_seed("18446744073709551616", &v) == 0);
    CHECK(rt_sim_parse_seed("99999999999999999999999", &v) == 0);
    CHECK(rt_sim_parse_seed("", &v) == 0);
    CHECK(rt_sim_parse_seed("x1", &v) == 0);
    CHECK(rt_sim_parse_seed("-1", &v) == 0);
    CHECK(rt_sim_parse_seed(" 7", &v) == 0);
    CHECK(rt_sim_parse_seed("7 ", &v) == 0);
    CHECK(rt_sim_parse_seed("0x10", &v) == 0);
    CHECK(rt_sim_parse_seed("7a", &v) == 0);
}

static void init_seeds_the_generator_and_draws_the_skew_of_main_first(void) {
    uint64_t seed = 424242;
    int64_t want;
    t_init();
    rt_sim_init(seed);
    rs = seed;
    want = (int64_t)ref_below(7) - 3;
    CHECK_EQ(rt_seeded, 1);
    CHECK_EQ(rt_sim_tick, 0);
    CHECK(rt_sim_rng == rs);                      /* exactly one draw */
    CHECK_EQ(rt_sim_skew[0], want);
    CHECK_EQ(rt_sim_wall0, ref_start(seed, 1));
    CHECK_EQ(rt_sim_mono0, ref_start(seed, 0));
    settle();
}

static void the_clocks_follow_the_tick_and_the_skew_of_the_caller(void) {
    uint64_t seed = 31;
    int64_t sk;
    int a;
    t_init();
    a = new_task();
    rt_sim_init(seed);
    rt_sim_skew_draw(rt_tasks[a]->num);
    sk = rt_sim_skew[rt_tasks[a]->num];
    CHECK(sk >= -3 && sk <= 3);
    rt_sim_tick = 10;
    rt_cur = 0;
    CHECK_EQ(rt_now(), (10 + rt_sim_skew[0] < 0) ? 0 : 10 + rt_sim_skew[0]);
    rt_cur = a;
    CHECK_EQ(rt_now(), (10 + sk < 0) ? 0 : 10 + sk);
    rt_sim_tick = 0;
    CHECK_EQ(rt_now(), (sk < 0) ? 0 : sk);        /* never below 0 */
    rt_sim_tick = 25;
    CHECK_EQ(rt_wall_clock_ms(), ref_start(seed, 1) + 25);
    CHECK_EQ(rt_monotonic_ms(), ref_start(seed, 0) + 25);
    rt_cur = 0;
    settle();
    rt_step = 5;                                   /* unseeded again: now() is the step count and the clocks are the host's */
    CHECK_EQ(rt_now(), 5);
    CHECK(rt_wall_clock_ms() > 1600000000000ll);
}

/* The runnable riverflows are listed by riverflow number, whatever slot they sit in. */
static void the_pick_draws_among_the_runnable_by_number_not_by_slot(void) {
    uint64_t seed = 77;
    int s1, s2, s3, s4, step, i, j, order[8], n;
    t_init();
    s1 = new_task(); s2 = new_task(); s3 = new_task();
    rt_tasks[s2]->status = ST_DONE;
    rt_reclaim_all(s2);                            /* its slot goes to the next riverflow, which has the highest number */
    s4 = new_task();
    CHECK_EQ(s4, s2);
    CHECK(rt_tasks[s4]->num > rt_tasks[s3]->num);
    rt_sim_init(seed);
    rs = seed;
    (void)ref_below(7);                            /* the skew of main */
    for (step = 0; step < 10; step++) {
        n = 0;
        order[n++] = 0; order[n++] = s1; order[n++] = s3; order[n++] = s4;   /* by number: main, s1, s3, then the reused slot */
        for (i = 0; i < n; i++)
            for (j = i + 1; j < n; j++)
                if (rt_tasks[order[j]]->num < rt_tasks[order[i]]->num) { int x = order[i]; order[i] = order[j]; order[j] = x; }
        CHECK_EQ(order[0], 0); CHECK_EQ(order[1], s1); CHECK_EQ(order[2], s3); CHECK_EQ(order[3], s4);
        i = order[ref_below(4)];
        rt_dispatch(0);
        CHECK_EQ(rt_cur, i);
        CHECK_EQ(rt_sim_tick, step + 1);           /* each pick advances the tick by one */
        CHECK(rt_sim_rng == rs);
        CHECK_EQ(rt_qn, 0);
        CHECK_EQ(rt_tasks[rt_cur]->status, ST_READY);
    }
    settle();
}

static void a_single_runnable_riverflow_is_run_without_a_draw(void) {
    int a, b, ch;
    uint64_t before;
    t_init();
    a = new_task(); b = new_task();
    ch = new_chan(2, POL_BLOCK);
    rt_sim_init(5);
    rt_tasks[a]->status = ST_WRECV; rt_tasks[a]->wait_arg = ch;
    rt_tasks[b]->status = ST_WRECV; rt_tasks[b]->wait_arg = ch;
    before = rt_sim_rng;
    rt_dispatch(0);
    CHECK_EQ(rt_cur, 0);                           /* only main is runnable */
    CHECK(rt_sim_rng == before);
    CHECK_EQ(rt_sim_tick, 1);
    rt_tasks[a]->status = ST_DONE; rt_tasks[b]->status = ST_DONE;
    settle();
}

/* A seed whose first delay draw (after main's skew) is at least 1 tick, and the delay it gives. */
static uint64_t seed_with_delay(uint64_t* k) {
    uint64_t s;
    for (s = 1;; s++) {
        rs = s;
        (void)ref_below(7);
        *k = ref_below(3);
        if (*k > 0) return s;
    }
}

static void a_delayed_message_is_invisible_until_its_tick_and_still_counts_against_the_capacity(void) {
    uint64_t k, seed = seed_with_delay(&k);
    int ch, a;
    int64_t v = 55, out = 0;
    t_init();
    a = new_task();
    ch = new_chan(1, POL_FAIL);
    rt_sim_init(seed);
    rt_cur = 0;
    CHECK_EQ(rt_chan_send(ch, &v), 0);
    rs = seed; (void)ref_below(7);
    CHECK_EQ(rt_chans[ch]->vis[rt_chans[ch]->head], k);
    CHECK_EQ(rt_chans[ch]->count, 1);
    CHECK_EQ(rt_has_room(ch), 0);                  /* a buffered message counts, visible or not */
    CHECK_EQ(rt_chan_send(ch, &v), 2);             /* so the next send gets Err(Full) under Fail */
    CHECK_EQ(rt_chan_try_recv(ch, &out), 0);       /* nothing is visible yet */
    rt_tasks[a]->status = ST_WRECV; rt_tasks[a]->wait_arg = ch;
    CHECK_EQ(rt_runnable(a), 0);                   /* a blocked receiver sees only visible messages */
    rt_sim_tick = k - 1;
    CHECK_EQ(rt_chan_try_recv(ch, &out), 0);
    CHECK_EQ(rt_runnable(a), 0);
    rt_sim_tick = k;                               /* visible from tick + k on */
    CHECK_EQ(rt_runnable(a), 1);
    CHECK_EQ(rt_chan_try_recv(ch, &out), 1);
    CHECK_EQ(out, 55);
    CHECK_EQ(rt_chans[ch]->count, 0);
    rt_tasks[a]->status = ST_DONE;
    settle();
}

static void with_nobody_runnable_the_tick_jumps_to_the_smallest_visible_tick(void) {
    uint64_t k, seed = seed_with_delay(&k);
    int ch;
    int64_t v = 9;
    uint64_t steps;
    t_init();
    ch = new_chan(2, POL_BLOCK);
    rt_sim_init(seed);
    rt_cur = 0;
    CHECK_EQ(rt_chan_send(ch, &v), 0);             /* the message is delayed by k ticks */
    rt_tasks[0]->status = ST_WRECV;                /* main waits for it; nobody else exists */
    rt_tasks[0]->wait_arg = ch;
    steps = rt_step;
    rt_dispatch(0);
    CHECK_EQ(rt_sim_tick, k + 1);                  /* the jump to tick k, then the pick of main costs one tick */
    CHECK_EQ(rt_step, steps + 2);                  /* the trace line of the advance, then the one of the run */
    CHECK_EQ(rt_cur, 0);
    CHECK_EQ(rt_tasks[0]->status, ST_READY);
    CHECK_EQ(rt_halted, 0);
    CHECK_EQ(rt_chan_try_recv(ch, &v), 1);
    settle();
}

static void with_nothing_runnable_and_no_message_in_flight_the_run_stops_with_a_deadlock(void) {
    int ch;
    int saved_halted = rt_halted, saved_error = rt_error;
    t_init();
    ch = new_chan(2, POL_BLOCK);
    rt_sim_init(3);
    rt_tasks[0]->status = ST_WRECV;
    rt_tasks[0]->wait_arg = ch;
    rt_dispatch(0);
    CHECK_EQ(rt_halted, 1);
    CHECK_EQ(rt_error, 1);
    rt_halted = saved_halted; rt_error = saved_error;
    settle();
}

/* The interpreter never frees a channel: the message a freed local channel still holds keeps moving the clock. */
static void a_freed_channel_keeps_the_tick_of_its_message_for_the_clock_advance(void) {
    uint64_t k, seed = seed_with_delay(&k);
    int64_t v = 4;
    int creator, mine, other, saved_halted = rt_halted, saved_error = rt_error;
    t_init();
    creator = new_task();
    rt_sim_init(seed);
    rt_cur = creator;
    mine = rt_chan_new(2, POL_BLOCK, sizeof(int64_t), 1, NULL);
    CHECK_EQ(rt_chan_send(mine, &v), 0);           /* delayed by k ticks */
    rt_tasks[creator]->status = ST_DONE;
    rt_reclaim_chans(rt_tasks[creator]);           /* freed with its creator: nobody can receive the message */
    CHECK(rt_chans[mine] == &rt_dead_chan);
    other = new_chan(1, POL_BLOCK);
    rt_cur = 0;
    rt_tasks[0]->status = ST_WRECV;                /* main waits on a channel nothing will ever send on */
    rt_tasks[0]->wait_arg = other;
    rt_dispatch(0);
    CHECK_EQ(rt_sim_tick, k);                      /* the interpreter advances to the held message's tick, then finds a deadlock */
    CHECK_EQ(rt_halted, 1);
    CHECK_EQ(rt_error, 1);
    rt_halted = saved_halted; rt_error = saved_error;
    settle();
}

static int dropped = 0;
static void count_drop(void* p) { (void)p; dropped++; }

static void the_tick_ring_grows_with_the_buffer_and_is_freed_with_its_channel(void) {
    rt_blk* head;
    rt_blk* p;
    int64_t v, i, out = 0, ch0;
    int nblocks = 0, ci, creator;
    t_init();
    creator = new_task();
    rt_sim_init(11);
    /* warm up: the first freed channel makes the dead table */
    rt_cur = creator;
    ch0 = rt_chan_new(2, POL_FAIL, sizeof(int64_t), 1, NULL);
    rt_reclaim_chans(rt_tasks[creator]);
    (void)ch0;
    head = rt_blocks;
    rt_cur = creator;
    ci = rt_chan_new(40, POL_FAIL, sizeof(int64_t), 1, count_drop);
    for (i = 0; i < 40; i++) {                    /* the ring doubles 4, 8, 16, 32, 40: the ticks must follow the messages */
        v = 100 + i;
        CHECK_EQ(rt_chan_send(ci, &v), 0);
    }
    for (i = 0; i < 40; i++) {
        rt_chan* c = rt_chans[ci];
        uint64_t at = c->vis[c->head];
        rt_sim_tick = at;                         /* the front is visible now */
        CHECK_EQ(rt_chan_try_recv(ci, &out), 1);
        CHECK_EQ(out, 100 + i);                   /* in order, whatever the delays */
        if (i == 20) {                            /* a wrapped ring: send more behind the head */
            int j;
            for (j = 0; j < 10; j++) { v = 500 + j; CHECK_EQ(rt_chan_send(ci, &v), 0); }
        }
        if (i >= 20) break;
    }
    dropped = 0;
    rt_cur = creator;
    rt_tasks[creator]->status = ST_DONE;
    rt_reclaim_chans(rt_tasks[creator]);          /* the buffered messages are dropped, the ring of ticks goes with the buffer */
    CHECK(dropped > 0);
    for (p = rt_blocks; p != head; p = p->next) nblocks++;
    CHECK_EQ(nblocks, 0);
    CHECK(rt_blocks == head);
    settle();
}

static void the_simulated_disk_is_refused_in_a_seeded_run(void) {
    t_init();
    rt_sim_init(3);
    rt_sb.n = 0;
    CHECK(t_expect_fail(rt_disk_write, "disk simulation is interpreter only"));
    CHECK(t_expect_fail(rt_disk_sync, "disk simulation is interpreter only"));
    settle();
}

static void an_unseeded_run_keeps_its_queue_clock_and_channels(void) {
    int a, ch;
    int64_t v = 3, out = 0;
    t_init();
    settle();
    a = new_task();
    CHECK_EQ(rt_seeded, 0);
    rt_enqueue(a);
    rt_dispatch(0);
    CHECK_EQ(rt_cur, a);                           /* the FIFO queue decides, no draw */
    CHECK_EQ(rt_sim_tick, 0);
    ch = new_chan(2, POL_BLOCK);
    CHECK_EQ(rt_chan_send(ch, &v), 0);
    CHECK(rt_chans[ch]->vis == NULL);              /* no tick ring without a seed */
    CHECK_EQ(rt_chan_try_recv(ch, &out), 1);
    CHECK_EQ(out, 3);
    rt_tasks[a]->status = ST_DONE;
    rt_cur = 0;
}

int main(void) {
    RUN(the_generator_is_splitmix64_and_the_seed_a_decimal_u64);
    RUN(init_seeds_the_generator_and_draws_the_skew_of_main_first);
    RUN(the_clocks_follow_the_tick_and_the_skew_of_the_caller);
    RUN(the_pick_draws_among_the_runnable_by_number_not_by_slot);
    RUN(a_single_runnable_riverflow_is_run_without_a_draw);
    RUN(a_delayed_message_is_invisible_until_its_tick_and_still_counts_against_the_capacity);
    RUN(with_nobody_runnable_the_tick_jumps_to_the_smallest_visible_tick);
    RUN(with_nothing_runnable_and_no_message_in_flight_the_run_stops_with_a_deadlock);
    RUN(a_freed_channel_keeps_the_tick_of_its_message_for_the_clock_advance);
    RUN(the_tick_ring_grows_with_the_buffer_and_is_freed_with_its_channel);
    RUN(the_simulated_disk_is_refused_in_a_seeded_run);
    RUN(an_unseeded_run_keeps_its_queue_clock_and_channels);
    T_DONE();
}
