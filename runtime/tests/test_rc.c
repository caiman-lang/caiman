/* Area rc: counted heap nodes (rt_rc.h; VALUE_LAYOUT L1, L2): retain and release, the immortal and shared bits, the
   iterative drop (a chain of 10^6 nodes is released on a 256 KiB stack), the sharing walk, and 3 threads retaining and
   releasing one shared tree (clean under -fsanitize=thread: run.sh builds this file with it too). */
#include "harness.h"
#include "../rt_rc.h"

typedef struct TN { rt_hdr h; struct TN* l; struct TN* r; } TN;

static void tn_drop(void* n_, void** wl) {
    TN* n = (TN*)n_;
    rt_dec_push(n->l, wl);
    rt_dec_push(n->r, wl);
    rt_free_block(n);
}
static void tn_share(void* n_, void*** stk, size_t* sn, size_t* scap) {
    TN* n = (TN*)n_;
    rt_share_push(n->l, stk, sn, scap);
    rt_share_push(n->r, stk, sn, scap);
}
static const rt_desc tn_desc = { "TN", sizeof(TN), tn_drop, tn_share };
static TN tn_static = { { 0, RT_F_IMMORTAL, &tn_desc }, NULL, NULL };

/* The node takes the counts of l and r it is given. */
static TN* tn_new(TN* l, TN* r) {
    TN* n = (TN*)rt_node_new(sizeof(TN), &tn_desc);
    n->l = l;
    n->r = r;
    return n;
}
static int live_blocks(void) {
    int n = 0;
    for (rt_blk* b = rt_blocks; b != NULL; b = b->next) n++;
    return n;
}
static TN* full(int d) { return d == 0 ? &tn_static : tn_new(full(d - 1), full(d - 1)); }

static void a_new_node_has_one_count_and_the_runtime_header(void) {
    int base = live_blocks();
    TN* n = tn_new(NULL, NULL);
    CHECK_EQ(sizeof(rt_hdr), 16);
    CHECK_EQ(n->h.count, 1);
    CHECK_EQ(n->h.flags, 0);
    CHECK(n->h.desc == &tn_desc);
    CHECK_EQ(live_blocks(), base + 1);
    rt_retain(n);
    CHECK_EQ(n->h.count, 2);
    rt_release(n);
    CHECK_EQ(n->h.count, 1);
    rt_release(n);
    CHECK_EQ(live_blocks(), base);               /* the last release frees the block */
}

static void null_is_accepted_everywhere(void) {
    TN* p = NULL;
    rt_retain(NULL);
    rt_release(NULL);
    rt_release_slot((void**)&p);
    CHECK(p == NULL);
    rt_share(NULL);
}

static void release_slot_empties_the_slot(void) {
    int base = live_blocks();
    TN* n = tn_new(NULL, NULL);
    TN* slot = n;
    RT_RELEASE_SLOT(&slot);
    CHECK(slot == NULL);
    RT_RELEASE_SLOT(&slot);                      /* idempotent: a cancelled frame's drop may run it again */
    CHECK_EQ(live_blocks(), base);
}

static void an_immortal_node_is_never_counted_or_freed(void) {
    rt_retain(&tn_static);
    rt_release(&tn_static);
    rt_release(&tn_static);
    CHECK_EQ(tn_static.h.count, 0);
    int base = live_blocks();
    TN* n = tn_new(&tn_static, &tn_static);      /* a node whose children are the static nullary node */
    rt_release(n);
    CHECK_EQ(live_blocks(), base);
    CHECK_EQ(tn_static.h.flags, RT_F_IMMORTAL);
}

static void a_shared_child_is_released_once_per_parent(void) {
    int base = live_blocks();
    TN* c = tn_new(NULL, NULL);
    rt_retain(c);
    TN* a = tn_new(c, NULL);                      /* two parents, one child: the child holds 2 counts */
    CHECK_EQ(c->h.count, 2);
    rt_retain(c);
    TN* b = tn_new(c, NULL);
    CHECK_EQ(c->h.count, 3);                      /* ours + a + b */
    rt_release(c);
    rt_release(a);
    CHECK_EQ(c->h.count, 1);
    CHECK_EQ(live_blocks(), base + 2);
    rt_release(b);
    CHECK_EQ(live_blocks(), base);
}

static void *chain_release(void *arg) {
    rt_release(arg);
    return NULL;
}

static void a_chain_of_a_million_nodes_is_released_on_a_small_stack(void) {
    int base = live_blocks();
    TN* head = NULL;
    for (int i = 0; i < 1000000; i++) head = tn_new(head, NULL);
    CHECK_EQ(live_blocks(), base + 1000000);
    pthread_attr_t at;
    pthread_t th;
    CHECK_EQ(pthread_attr_init(&at), 0);
    CHECK_EQ(pthread_attr_setstacksize(&at, 256 * 1024), 0);
    CHECK_EQ(pthread_create(&th, &at, chain_release, head), 0);
    CHECK_EQ(pthread_join(th, NULL), 0);
    CHECK_EQ(live_blocks(), base);
}

static void a_deep_left_spine_is_released_iteratively_too(void) {
    int base = live_blocks();
    TN* t = &tn_static;
    for (int i = 0; i < 100000; i++) t = tn_new(t, &tn_static);
    pthread_attr_t at;
    pthread_t th;
    CHECK_EQ(pthread_attr_init(&at), 0);
    CHECK_EQ(pthread_attr_setstacksize(&at, 256 * 1024), 0);
    CHECK_EQ(pthread_create(&th, &at, chain_release, t), 0);
    CHECK_EQ(pthread_join(th, NULL), 0);
    CHECK_EQ(live_blocks(), base);
}

static void share_marks_every_reachable_node_and_is_idempotent(void) {
    int base = live_blocks();
    TN* t = full(5);                              /* 31 inner nodes, 32 references to the static leaf */
    TN* keep = t->l;
    rt_retain(keep);
    rt_share(t);
    CHECK_EQ(t->h.flags, RT_F_SHARED);
    CHECK_EQ(keep->h.flags, RT_F_SHARED);
    CHECK_EQ(keep->l->h.flags, RT_F_SHARED);
    CHECK_EQ(tn_static.h.flags, RT_F_IMMORTAL);    /* an immortal node keeps its own flag */
    rt_share(t);                                   /* idempotent: a shared subtree is not walked again */
    CHECK_EQ(t->h.flags, RT_F_SHARED);
    rt_release(t);                                 /* atomic counts now; the kept subtree survives */
    CHECK_EQ(keep->h.count, 1);
    CHECK_EQ(live_blocks(), base + 15);            /* only the subtree under keep (15 inner nodes) is left */
    rt_release(keep);
    CHECK_EQ(live_blocks(), base);
}

static void a_long_chain_is_shared_without_the_c_stack(void) {
    int base = live_blocks();
    TN* head = NULL;
    for (int i = 0; i < 300000; i++) head = tn_new(head, NULL);
    pthread_attr_t at;
    pthread_t th;
    CHECK_EQ(pthread_attr_init(&at), 0);
    CHECK_EQ(pthread_attr_setstacksize(&at, 256 * 1024), 0);
    CHECK_EQ(pthread_create(&th, &at, (void *(*)(void *))(void *)rt_share, head), 0);
    CHECK_EQ(pthread_join(th, NULL), 0);
    CHECK_EQ(head->h.flags, RT_F_SHARED);
    rt_release(head);
    CHECK_EQ(live_blocks(), base);
}

#define THREADS 3
#define ROUNDS 200000
static TN* shared_root;
static void *hammer(void *arg) {
    (void)arg;
    for (int i = 0; i < ROUNDS; i++) {
        rt_retain(shared_root);
        rt_retain(shared_root->l);
        rt_release(shared_root->l);
        rt_release(shared_root);
    }
    return NULL;
}

static void three_threads_retain_and_release_one_shared_tree(void) {
    int base = live_blocks();
    shared_root = full(4);
    rt_share(shared_root);                         /* before the threads can see it (L2) */
    pthread_t th[THREADS];
    for (int i = 0; i < THREADS; i++) CHECK_EQ(pthread_create(&th[i], NULL, hammer, NULL), 0);
    for (int i = 0; i < THREADS; i++) CHECK_EQ(pthread_join(th[i], NULL), 0);
    CHECK_EQ(shared_root->h.count, 1);             /* no race, final count 1 */
    CHECK_EQ(shared_root->l->h.count, 1);
    rt_release(shared_root);
    CHECK_EQ(live_blocks(), base);
}

static void count_overflow_stops_the_program(void) {
    TN n = { { UINT32_MAX, 0, &tn_desc }, NULL, NULL };
    rt_retain(&n);
}

static void count_overflow_is_reported(void) {
    CHECK(t_expect_fail(count_overflow_stops_the_program, "reference count overflow"));
}

int main(void) {
    t_init();
    RUN(a_new_node_has_one_count_and_the_runtime_header);
    RUN(null_is_accepted_everywhere);
    RUN(release_slot_empties_the_slot);
    RUN(an_immortal_node_is_never_counted_or_freed);
    RUN(a_shared_child_is_released_once_per_parent);
    RUN(a_chain_of_a_million_nodes_is_released_on_a_small_stack);
    RUN(a_deep_left_spine_is_released_iteratively_too);
    RUN(share_marks_every_reachable_node_and_is_idempotent);
    RUN(a_long_chain_is_shared_without_the_c_stack);
    RUN(three_threads_retain_and_release_one_shared_tree);
    RUN(count_overflow_is_reported);
    T_DONE();
}
