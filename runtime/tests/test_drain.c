/* Area main: the programmatic drain trigger (rt_drain_trigger), the drain guard handler (rt_on_drain_guard) and the default
   SIGTERM drain channel (rt_term_signal). The trigger moves a Running program to Draining with the grace deadline and the
   guard, fires the accept-cancel token and pushes the phase into the drain event channel; it is a no-op when no drain is
   installed and when the program is already draining. The guard writes its one line to descriptor 2 and ends the process with
   status 0, so it runs in a forked child. rt_term_signal makes the one-slot SIGTERM channel once and opens the OS signal
   descriptor; the default drain window is 25000 ms. */
#include "harness.h"
#include <signal.h>
#include <fcntl.h>

static const char guard_msg[] = "caiman: sigterm drain timed out at guard\n";

static uint64_t (*saved_clock)(void);
static int saved_seeded;
static int64_t saved_mono0;
static uint64_t saved_tick;

static void install_virtual_clock(void) {
    saved_clock = rt_dl_virt_clock;
    saved_seeded = rt_seeded;
    saved_mono0 = rt_sim_mono0;
    saved_tick = rt_sim_tick;
    rt_sim_mono0 = 1000; /* one second, so now is 1000000000 ns and every deadline below is exact */
    rt_sim_tick = 0;
    rt_seeded = 0;       /* not seeded: the real guard is armed, as in a production run */
    rt_dl_virt_clock = rt_sim_dl_clock_ns;
}
static void restore_clock(void) {
    rt_dl_virt_clock = saved_clock;
    rt_seeded = saved_seeded;
    rt_sim_mono0 = saved_mono0;
    rt_sim_tick = saved_tick;
}

static void the_trigger_is_a_no_op_when_no_drain_is_installed(void) {
    install_virtual_clock();
    CHECK_EQ(rt_drain_active, 0);
    CHECK_EQ(rt_drain_phase, 0);
    CHECK_EQ(rt_drain_dl_ns, 0);
    rt_drain_trigger(100);
    CHECK_EQ(rt_drain_active, 0);
    CHECK_EQ(rt_drain_phase, 0);
    CHECK_EQ(rt_drain_dl_ns, 0);
    CHECK_EQ(rt_drain_guard_armed, 0);
    restore_clock();
}

static void the_trigger_moves_a_running_program_to_draining(void) {
    uint64_t now;
    int64_t ev = -1;
    int as, is;
    install_virtual_clock();
    CHECK_EQ(rt_drain_install(200), 1);
    CHECK_EQ(rt_drain_active, 1);
    CHECK_EQ(rt_drain_phase, 0);
    CHECK_EQ(rt_drain_grace_ms, 200);
    CHECK(rt_drain_ev_chan >= 0);
    now = rt_dl_clock_ns();
    CHECK_EQ(now, UINT64_C(1000000000));
    rt_drain_trigger(300);
    CHECK_EQ(rt_drain_phase, 1); /* Draining */
    CHECK_EQ(rt_drain_sig, 0);   /* programmatic: no signal is recorded */
    CHECK_EQ(rt_drain_dl_ns, now + UINT64_C(300000000)); /* the grace deadline of this trigger */
    CHECK_EQ(rt_drain_guard_armed, 1); /* a real guard is armed behind the grace */
    as = rt_cancel_lookup(rt_drain_accept_cancel);
    is = rt_cancel_lookup(rt_drain_inflight_cancel);
    CHECK(as > 0 && is > 0);
    CHECK_EQ(rt_cancel_tab[as].fired, 1); /* accept stops at once */
    CHECK_EQ(rt_cancel_tab[is].fired, 0); /* in-flight work is not cancelled yet */
    CHECK_EQ(rt_chan_try_recv(rt_drain_ev_chan, &ev), 1);
    CHECK_EQ(ev, 1); /* the phase event */
    CHECK_EQ(rt_chan_try_recv(rt_drain_ev_chan, &ev), 0);
    /* Already draining: a second trigger changes nothing. */
    rt_drain_trigger(999);
    CHECK_EQ(rt_drain_phase, 1);
    CHECK_EQ(rt_drain_dl_ns, now + UINT64_C(300000000));
    rt_drain_cleanup();
    CHECK_EQ(rt_drain_active, 0);
    CHECK_EQ(rt_drain_phase, 0);
    CHECK_EQ(rt_drain_dl_ns, 0);
    CHECK_EQ(rt_drain_guard_armed, 0);
    restore_clock();
}

static void a_negative_grace_keeps_the_installed_one_and_a_huge_grace_is_clamped(void) {
    uint64_t now;
    install_virtual_clock();
    CHECK_EQ(rt_drain_install(200), 1);
    now = rt_dl_clock_ns();
    rt_drain_trigger(-1); /* negative: the grace the install gave */
    CHECK_EQ(rt_drain_phase, 1);
    CHECK_EQ(rt_drain_dl_ns, now + UINT64_C(200000000));
    rt_drain_cleanup();
    CHECK_EQ(rt_drain_install(200), 1); /* a second install after a cleanup */
    now = rt_dl_clock_ns();
    rt_drain_trigger(3600001); /* above the hour: clamped */
    CHECK_EQ(rt_drain_phase, 1);
    CHECK_EQ(rt_drain_dl_ns, now + UINT64_C(3600000) * UINT64_C(1000000));
    rt_drain_cleanup();
    CHECK_EQ(rt_drain_install(200), 1);
    now = rt_dl_clock_ns();
    rt_drain_trigger(0); /* no grace: the deadline is now */
    CHECK_EQ(rt_drain_phase, 1);
    CHECK_EQ(rt_drain_dl_ns, now);
    CHECK_EQ(rt_dl_wait_ms(), 0); /* already due */
    rt_drain_cleanup();
    restore_clock();
}

static void the_guard_reports_on_descriptor_two_and_ends_the_process_with_status_zero(void) {
    int round;
    for (round = 0; round < 2; round++) {
        int fds[2], st = 0;
        pid_t pid;
        char buf[256];
        size_t n = 0;
        CHECK(pipe(fds) == 0);
        fflush(stdout);
        fflush(stderr);
        pid = fork();
        CHECK(pid >= 0);
        if (pid == 0) {
            close(fds[0]);
            dup2(fds[1], 2);
            rt_trace_mode = 0;
            rt_on_drain_guard(round == 0 ? SIGTERM : 0); /* the argument is not used */
            _exit(77); /* the guard ends the process */
        }
        close(fds[1]);
        for (;;) {
            ssize_t r = read(fds[0], buf + n, sizeof buf - 1 - n);
            if (r <= 0) break;
            n += (size_t)r;
            if (n >= sizeof buf - 1) break;
        }
        buf[n] = 0;
        close(fds[0]);
        CHECK(waitpid(pid, &st, 0) == pid);
        CHECK(WIFEXITED(st));
        CHECK_EQ(WEXITSTATUS(st), 0);
        CHECK_EQ(n, strlen(guard_msg));
        CHECK(strcmp(buf, guard_msg) == 0);
    }
}

static void the_term_signal_channel_is_made_once_and_carries_one_value(void) {
    int ch, fd;
    int64_t v = 15, out = 0;
    CHECK_EQ(rt_term_chan, -1);
    ch = rt_term_signal();
    CHECK(ch >= 0 && ch < rt_nchans);
    CHECK(rt_chans[ch] != &rt_dead_chan);
    CHECK_EQ(rt_term_chan, ch);
    CHECK_EQ(rt_chans[ch]->cap, 1);
    CHECK_EQ(rt_chans[ch]->policy, POL_BLOCK);
    CHECK_EQ(rt_chans[ch]->esz, sizeof(int64_t));
    CHECK_EQ(rt_term_drain_ms, 25000); /* the default drain window */
    CHECK_EQ(rt_term_delivered, 0);
    CHECK(rt_term_fd >= 0);
    CHECK(fcntl(rt_term_fd, F_GETFD) != -1); /* a real open descriptor */
    fd = rt_term_fd;
    CHECK_EQ(rt_term_signal(), ch); /* made once: the same channel and the same descriptor */
    CHECK_EQ(rt_term_fd, fd);
    /* One value fits, and the channel is empty again after it is taken. */
    CHECK_EQ(rt_chan_send(ch, &v), 0);
    CHECK_EQ(rt_chans[ch]->count, 1);
    CHECK_EQ(rt_chan_try_recv(ch, &out), 1);
    CHECK_EQ(out, 15);
    CHECK_EQ(rt_chan_try_recv(ch, &out), 0);
    rt_term_cleanup();
    CHECK_EQ(rt_term_fd, -1); /* the unwatched descriptor is closed */
}

int main(void) {
    t_init();
    RUN(the_term_signal_channel_is_made_once_and_carries_one_value);
    RUN(the_trigger_is_a_no_op_when_no_drain_is_installed);
    RUN(the_trigger_moves_a_running_program_to_draining);
    RUN(a_negative_grace_keeps_the_installed_one_and_a_huge_grace_is_clamped);
    RUN(the_guard_reports_on_descriptor_two_and_ends_the_process_with_status_zero);
    T_DONE();
}
