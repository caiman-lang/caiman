/* Area file: the two descriptor waits of a riverflow, each on its own contract. rt_suspend_fd waits for a descriptor to be
   ready: it records the descriptor and the direction in the riverflow, registers the descriptor in the paged descriptor table
   (and in the persistent reactor when there is one), arms the deadline heap when the riverflow carries a deadline, and hands the
   scheduler to another riverflow; a descriptor that is ready already is served at once. rt_suspend_uring waits for an in-flight
   io_uring send slot instead: same suspend code and same deadline arming, and it leaves the descriptor table and the reactor
   registration alone, so the descriptor reactor never serves such a waiter. */
#include "harness.h"

static int epoll_mode(void) { return rt_ep_on(); }

static void make_pair(int sv[2]) {
    CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, sv) == 0);
    rt_fd_nonblock(sv[0]);
    rt_fd_nonblock(sv[1]);
}
static void poke(int fd) { char c = 'x'; CHECK_EQ(write(fd, &c, 1), 1); }
static void eat(int fd) { char c; CHECK_EQ(read(fd, &c, 1), 1); }

static void a_ready_descriptor_wakes_its_waiter_at_once(void) {
    int sv[2];
    make_pair(sv);
    poke(sv[1]);
    rt_cur = 0;
    CHECK_EQ(rt_suspend_fd(sv[0], 0), 2); /* the suspend code */
    CHECK_EQ(rt_cur, 0);                  /* it was the only waiter and it was ready */
    CHECK_EQ(rt_tasks[0]->status, ST_READY);
    CHECK_EQ(rt_nwfd, 0);
    CHECK_EQ(rt_fd_at(sv[0])->task, 0);
    if (epoll_mode()) CHECK_EQ(rt_fd_at(sv[0])->ep_mode, 1); /* registered once, for reading, and it stays */
    eat(sv[0]);
    rt_fd_close(sv[0]);
    rt_fd_close(sv[1]);
    CHECK_EQ(rt_fd_at(sv[0])->ep_mode, 0);
}

static void an_unready_descriptor_suspends_the_riverflow_and_another_one_runs(void) {
    int sv[2], t1 = t_new_slot("t1");
    make_pair(sv); /* nothing written: not readable */
    rt_enqueue(t1);
    rt_cur = 0;
    CHECK_EQ(rt_suspend_fd(sv[0], 0), 2);
    CHECK_EQ(rt_tasks[0]->status, ST_WFD);
    CHECK_EQ(rt_tasks[0]->wait_arg, sv[0]);
    CHECK_EQ(rt_tasks[0]->wait_write, 0);
    CHECK_EQ(rt_tasks[0]->fd_ready, 0);
    CHECK_EQ(rt_tasks[0]->timed_out, 0);
    CHECK_EQ(rt_tasks[0]->poll_only, 0);
    CHECK_EQ(rt_nwfd, 1);
    CHECK_EQ(rt_fd_at(sv[0])->task, 1); /* the waiting riverflow's id + 1 */
    if (epoll_mode()) CHECK_EQ(rt_fd_at(sv[0])->ep_mode, 1);
    CHECK_EQ(rt_cur, t1); /* the scheduler ran the other riverflow meanwhile */
    /* The descriptor becomes ready: the reactor serves the waiter without a further suspend. */
    poke(sv[1]);
    CHECK(rt_poll_fds(1) == 1);
    CHECK_EQ(rt_tasks[0]->fd_ready, 1);
    while (rt_qn > 0) rt_dispatch(0);
    CHECK_EQ(rt_tasks[0]->status, ST_READY);
    CHECK_EQ(rt_tasks[0]->fd_ready, 0); /* the dispatch consumed the readiness */
    CHECK_EQ(rt_nwfd, 0);
    CHECK_EQ(rt_fd_at(sv[0])->task, 0);
    eat(sv[0]);
    rt_fd_close(sv[0]);
    rt_fd_close(sv[1]);
}

static void a_deadline_on_the_wait_is_armed_and_dropped_when_the_descriptor_is_served(void) {
    int sv[2], t1 = t_new_slot("t1");
    make_pair(sv);
    rt_enqueue(t1);
    rt_cur = 0;
    rt_tasks[0]->dl_ms_next = 50;
    CHECK_EQ(rt_suspend_fd(sv[0], 0), 2);
    CHECK_EQ(rt_tasks[0]->dl_ms_next, 0); /* the deadline was consumed */
    CHECK(rt_tasks[0]->wait_deadline_ns > 0);
    CHECK_EQ(rt_ndl, 1);
    CHECK_EQ(rt_dl_heap_n, 1);
    poke(sv[1]);
    CHECK(rt_poll_fds(1) == 1);
    while (rt_qn > 0) rt_dispatch(0);
    CHECK_EQ(rt_ndl, 0);
    CHECK_EQ(rt_dl_heap_n, 0);
    CHECK_EQ(rt_tasks[0]->wait_deadline_ns, 0);
    CHECK_EQ(rt_tasks[0]->status, ST_READY);
    eat(sv[0]);
    rt_fd_close(sv[0]);
    rt_fd_close(sv[1]);
}

static void a_wait_for_writing_records_the_direction_and_registers_for_writing(void) {
    int sv[2];
    make_pair(sv); /* an empty socket pair is writable */
    rt_cur = 0;
    CHECK_EQ(rt_suspend_fd(sv[0], 1), 2);
    CHECK_EQ(rt_tasks[0]->wait_write, 1);
    CHECK_EQ(rt_tasks[0]->status, ST_READY); /* writable at once */
    if (epoll_mode()) CHECK_EQ(rt_fd_at(sv[0])->ep_mode, 2); /* the registration is for writing */
    rt_fd_close(sv[0]);
    rt_fd_close(sv[1]);
}

static void a_send_slot_suspends_without_touching_the_descriptor_table(void) {
    int sv[2], t1 = t_new_slot("t1");
    make_pair(sv);
    rt_enqueue(t1);
    rt_cur = 0;
    rt_tasks[0]->dl_ms_next = 0;
    CHECK_EQ(rt_suspend_uring(sv[0], 7), 2);
    CHECK_EQ(rt_tasks[0]->status, ST_WFD);
    CHECK_EQ(rt_tasks[0]->wait_arg, sv[0]);
    CHECK_EQ(rt_tasks[0]->wait_write, 1);
    CHECK_EQ(rt_tasks[0]->fd_ready, 0);
    CHECK_EQ(rt_tasks[0]->poll_only, 0);
    CHECK_EQ(rt_tasks[0]->timed_out, 0);
    CHECK_EQ(rt_tasks[0]->uring_slot, 7);
    CHECK_EQ(rt_tasks[0]->uring_dl_ns, 0);
    CHECK_EQ(rt_nwfd, 1);
    CHECK_EQ(rt_fd_at(sv[0])->task, 0);   /* no descriptor-table waiter and no reactor registration: that is the point */
    CHECK_EQ(rt_fd_at(sv[0])->ep_mode, 0);
    CHECK_EQ(rt_cur, t1);
    /* A ready descriptor does not serve a riverflow that waits on a send slot. */
    poke(sv[1]);
    rt_poll_fds(1);
    CHECK_EQ(rt_tasks[0]->fd_ready, 0);
    CHECK_EQ(rt_tasks[0]->status, ST_WFD);
    eat(sv[0]);
    /* The wait is given up the way a cancelled send does. */
    rt_wfd_detach(0);
    rt_tasks[0]->status = ST_READY;
    rt_enqueue(0);
    while (rt_qn > 0) rt_dispatch(0);
    CHECK_EQ(rt_nwfd, 0);
    CHECK_EQ(rt_tasks[0]->uring_slot, -1);
    CHECK_EQ(rt_tasks[0]->status, ST_READY);
    rt_fd_close(sv[0]);
    rt_fd_close(sv[1]);
}

static void a_send_slot_wait_with_a_deadline_arms_the_heap_and_keeps_the_slot_deadline(void) {
    int sv[2], t1 = t_new_slot("t1");
    make_pair(sv);
    rt_enqueue(t1);
    rt_cur = 0;
    rt_tasks[0]->dl_ms_next = 40;
    CHECK_EQ(rt_suspend_uring(sv[0], 3), 2);
    CHECK_EQ(rt_tasks[0]->dl_ms_next, 0);
    CHECK(rt_tasks[0]->wait_deadline_ns > 0);
    CHECK_EQ(rt_tasks[0]->uring_dl_ns, rt_tasks[0]->wait_deadline_ns);
    CHECK_EQ(rt_ndl, 1);
    CHECK_EQ(rt_dl_heap_n, 1);
    CHECK_EQ(rt_tasks[0]->uring_slot, 3);
    rt_wfd_detach(0);
    rt_tasks[0]->status = ST_READY;
    rt_enqueue(0);
    while (rt_qn > 0) rt_dispatch(0);
    CHECK_EQ(rt_ndl, 0);
    CHECK_EQ(rt_dl_heap_n, 0);
    CHECK_EQ(rt_tasks[0]->wait_deadline_ns, 0);
    CHECK_EQ(rt_tasks[0]->uring_dl_ns, 0);
    CHECK_EQ(rt_tasks[0]->uring_slot, -1);
    rt_fd_close(sv[0]);
    rt_fd_close(sv[1]);
}

int main(void) {
    t_init();
    RUN(a_ready_descriptor_wakes_its_waiter_at_once);
    RUN(an_unready_descriptor_suspends_the_riverflow_and_another_one_runs);
    RUN(a_deadline_on_the_wait_is_armed_and_dropped_when_the_descriptor_is_served);
    RUN(a_wait_for_writing_records_the_direction_and_registers_for_writing);
    RUN(a_send_slot_suspends_without_touching_the_descriptor_table);
    RUN(a_send_slot_wait_with_a_deadline_arms_the_heap_and_keeps_the_slot_deadline);
    T_DONE();
}
