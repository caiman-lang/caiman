/* Area chan: the select waiter link on a channel (rt_sel_link_chan). A select arm that waits on a channel puts its node on the
   channel's send list (sel_sw) or receive list (sel_rw), doubly linked at the tail, and a send arm on a channel with no blocked
   sender (sw_head == -1) marks sw_head == -2 so the channel is known to have select waiters. The two lists are independent and
   the mark is written once. */
#include "harness.h"

static int new_chan(void) { return rt_chan_new(2, POL_BLOCK, sizeof(int64_t), 0, NULL); }

static void a_send_arm_is_linked_at_the_tail_of_the_send_list_and_marks_the_channel(void) {
    int ci = new_chan();
    rt_chan* c = rt_chans[ci];
    rt_sel_node n1, n2;
    CHECK_EQ(c->sw_head, -1);
    CHECK(c->sel_sw.head == NULL && c->sel_sw.tail == NULL);
    CHECK(c->sel_rw.head == NULL && c->sel_rw.tail == NULL);
    rt_sel_link_chan(c, 1, &n1, 3, 0);
    CHECK(c->sel_sw.head == &n1 && c->sel_sw.tail == &n1);
    CHECK(n1.prev == NULL && n1.next == NULL);
    CHECK(n1.list == &c->sel_sw);
    CHECK_EQ(n1.task_id, 3);
    CHECK_EQ(n1.arm_idx, 0);
    CHECK_EQ(c->sw_head, -2); /* no blocked sender: the channel now has select waiters */
    CHECK(c->sel_rw.head == NULL && c->sel_rw.tail == NULL); /* the receive list is untouched */
    /* A second send arm goes after the first, and the mark is not written again. */
    rt_sel_link_chan(c, 1, &n2, 4, 1);
    CHECK(c->sel_sw.head == &n1 && c->sel_sw.tail == &n2);
    CHECK(n1.next == &n2 && n2.prev == &n1 && n2.next == NULL && n1.prev == NULL);
    CHECK(n2.list == &c->sel_sw);
    CHECK_EQ(n2.task_id, 4);
    CHECK_EQ(n2.arm_idx, 1);
    CHECK_EQ(c->sw_head, -2);
}

static void a_receive_arm_goes_on_the_receive_list_and_leaves_the_send_mark_alone(void) {
    int ci = new_chan();
    rt_chan* c = rt_chans[ci];
    rt_sel_node r1, r2;
    rt_sel_link_chan(c, 0, &r1, 0, 2);
    CHECK(c->sel_rw.head == &r1 && c->sel_rw.tail == &r1);
    CHECK(r1.list == &c->sel_rw);
    CHECK_EQ(r1.task_id, 0); /* main's slot */
    CHECK_EQ(r1.arm_idx, 2);
    CHECK(c->sel_sw.head == NULL && c->sel_sw.tail == NULL);
    CHECK_EQ(c->sw_head, -1); /* a receive arm never marks the send side */
    rt_sel_link_chan(c, 0, &r2, 5, -1);
    CHECK(c->sel_rw.head == &r1 && c->sel_rw.tail == &r2);
    CHECK(r1.next == &r2 && r2.prev == &r1);
    CHECK_EQ(r2.arm_idx, -1); /* the arm index is stored as it is given */
    CHECK_EQ(c->sw_head, -1);
}

static void a_send_arm_on_a_channel_with_a_blocked_sender_keeps_the_sender(void) {
    int ci = new_chan();
    rt_chan* c = rt_chans[ci];
    rt_sel_node n;
    c->sw_head = 7; /* a riverflow blocked on room */
    c->sw_tail = 7;
    rt_sel_link_chan(c, 1, &n, 2, 0);
    CHECK(c->sel_sw.head == &n && c->sel_sw.tail == &n);
    CHECK_EQ(c->sw_head, 7); /* the blocked sender stays the head of the fast path */
    CHECK_EQ(c->sw_tail, 7);
    /* The mark is written only while sw_head is -1: put it back and the next send arm marks it again. */
    c->sw_head = -1;
    rt_sel_link_chan(c, 1, &n, 2, 1);
    CHECK_EQ(c->sw_head, -2);
}

static void the_two_lists_of_one_channel_hold_their_own_waiters(void) {
    int ci = new_chan();
    rt_chan* c = rt_chans[ci];
    rt_sel_node s, r;
    rt_sel_link_chan(c, 1, &s, 1, 0);
    rt_sel_link_chan(c, 0, &r, 2, 0);
    CHECK(c->sel_sw.head == &s && c->sel_sw.tail == &s);
    CHECK(c->sel_rw.head == &r && c->sel_rw.tail == &r);
    CHECK(s.list == &c->sel_sw && r.list == &c->sel_rw);
    CHECK(s.next == NULL && s.prev == NULL && r.next == NULL && r.prev == NULL);
    CHECK_EQ(c->sw_head, -2);
    CHECK_EQ(c->rw_head, -1); /* the receive fast path is not marked by a select arm */
}

int main(void) {
    t_init();
    RUN(a_send_arm_is_linked_at_the_tail_of_the_send_list_and_marks_the_channel);
    RUN(a_receive_arm_goes_on_the_receive_list_and_leaves_the_send_mark_alone);
    RUN(a_send_arm_on_a_channel_with_a_blocked_sender_keeps_the_sender);
    RUN(the_two_lists_of_one_channel_hold_their_own_waiters);
    T_DONE();
}
