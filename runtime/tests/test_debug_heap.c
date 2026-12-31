/* Area dheap: the debug-heap profile (lane 395, B-487, DECISIONS 103.8). Compiled with RT_ALLOC_PROFILE and RT_DEBUG_HEAP and a
   table of five sites like test_prof.c. The tests set the site by hand (RT_AT) as generated code does and check the record of
   each block and frame, the sequences, the growth of the table, the ring of freed records, the report of a free of an
   address that is not live, the dump file, and that the table's own memory is not a program block. */
#define RT_ALLOC_PROFILE 1
#define RT_DEBUG_HEAP 1
#define RT_NSITES 5
#define RT_PROF_PROGRAM "test_debug_heap.c"
#include "harness.h"

static const rt_site_info rt_site_tab[RT_NSITES] = {
    {0x1111111111111111ULL, "bytes_new", "t.cm", 10, "f", "main"},
    {0x2222222222222222ULL, "frame", "t.cm", 11, "f", "main"},
    {0x3333333333333333ULL, "bytes_grow", "t.cm", 12, "g", "std"},
    {0x4444444444444444ULL, "arena", "t.cm", 13, "g", "std"},
    {0x5555555555555555ULL, "bytes_copy", "t.cm", 14, "g", "std"},
};

#define DUMP_PATH "test_debug_heap.jsonl"

static const rt_dh_rec* live_of(void* payload) {
    return rt_dh_find((uint64_t)(uintptr_t)payload);
}

static void a_block_record_holds_size_kind_site_task_and_arena(void) {
    rt_bytes b;
    void* blk;
    const rt_dh_rec* r;
    void* first;
    CHECK_EQ(rt_dh_seq, 0);                    /* nothing was allocated yet: the first sequence is 1 */
    first = rt_alloc(8);
    CHECK_EQ(live_of(first)->seq, 1);
    t_init();
    rt_free_block(first);
    RT_AT(1);
    b = rt_bytes_new(100);
    RT_AT(0);
    r = live_of(b.p);
    CHECK(r != NULL);
    CHECK_EQ(r->size, 100);
    CHECK_EQ(r->kind, RT_DH_BLOCK);
    CHECK_EQ(r->site, 1);
    CHECK_EQ(r->task, 0);
    CHECK_EQ(r->arena, 0);
    CHECK(r->seq >= 1);
    CHECK_EQ(r->fseq, 0);
    RT_AT(2);
    blk = rt_alloc(40);
    RT_AT(0);
    r = live_of(blk);
    CHECK(r != NULL);
    CHECK_EQ(r->size, 40);
    CHECK_EQ(r->site, 2);
    rt_free_block(blk);
    rt_bytes_free(b);
}

static void a_bytes_buffer_made_in_an_arena_carries_the_arena(void) {
    int64_t h;
    rt_bytes b;
    const rt_dh_rec *r, *ar;
    RT_AT(4);
    h = rt_arena_new(0, 0);
    RT_AT(1);
    b = rt_bytes_new_in(h, 64);
    RT_AT(0);
    r = live_of(b.p);
    ar = rt_dh_find((uint64_t)h);
    CHECK(r != NULL);
    CHECK(ar != NULL);
    CHECK_EQ(r->arena, (uint64_t)h);
    CHECK_EQ(r->size, 64);
    CHECK_EQ(ar->site, 4);
    CHECK_EQ(ar->arena, 0);
    rt_arena_free(h);
    CHECK(live_of(b.p) == NULL);   /* the arena's end freed the buffer: its record left the live table */
    CHECK(rt_dh_find((uint64_t)h) == NULL);
}

static void a_frame_has_a_record_of_kind_frame(void) {
    rt_fhdr* f;
    const rt_dh_rec* r;
    RT_AT(2);
    f = (rt_fhdr*)rt_frame_alloc(96, 0, 16);
    RT_AT(0);
    r = live_of(f);
    CHECK(r != NULL);
    CHECK_EQ(r->kind, RT_DH_FRAME);
    CHECK_EQ(r->size, 96);
    CHECK_EQ(r->site, 2);
    rt_frame_free(f);
    CHECK(live_of(f) == NULL);
}

static void a_riverflow_number_is_recorded(void) {
    void* p;
    const rt_dh_rec* r;
    rt_prof_rf = 7;
    p = rt_alloc(8);
    rt_prof_rf = 0;
    r = live_of(p);
    CHECK(r != NULL);
    CHECK_EQ(r->task, 7);
    rt_free_block(p);
}

static void allocation_sequences_strictly_increase_from_one(void) {
    uint64_t last = rt_dh_seq;
    int i;
    void* p[20];
    for (i = 0; i < 20; i++) {
        const rt_dh_rec* r;
        p[i] = rt_alloc(16);
        r = live_of(p[i]);
        CHECK(r != NULL);
        CHECK(r->seq > last);
        CHECK_EQ(r->seq, last + 1);
        last = r->seq;
    }
    for (i = 0; i < 20; i++) rt_free_block(p[i]);
}

static void ten_thousand_live_blocks_grow_the_table_and_every_address_is_found(void) {
    enum { N = 10000 };
    static void* p[N];
    int i;
    uint64_t cap0 = rt_dh_cap, g0 = rt_dh_grows, live0 = rt_dh_live;
    for (i = 0; i < N; i++) p[i] = rt_alloc(24);
    CHECK(rt_dh_grows >= g0 + 2);              /* 4096 slots grow at 2,048 and at 4,096 live records (and at 8,192) */
    CHECK(rt_dh_cap > cap0);
    CHECK_EQ(rt_dh_live, live0 + N);
    for (i = 0; i < N; i++) {
        const rt_dh_rec* r = live_of(p[i]);
        CHECK(r != NULL);
        CHECK_EQ(r->size, 24);
    }
    for (i = 0; i < N; i += 2) rt_free_block(p[i]);
    for (i = 0; i < N; i++) CHECK((live_of(p[i]) != NULL) == (i % 2 == 1));   /* backward-shift removal kept the others reachable */
    for (i = 1; i < N; i += 2) rt_free_block(p[i]);
    CHECK_EQ(rt_dh_live, live0);
}

static void a_freed_block_moves_to_the_ring_with_its_free_sequence(void) {
    void* p;
    uint64_t live0 = rt_dh_live, ring0 = rt_dh_ring_n, fs0 = rt_dh_fseq;
    const rt_dh_rec* r;
    uint64_t seq;
    RT_AT(1);
    p = rt_alloc(48);
    RT_AT(0);
    seq = live_of(p)->seq;
    CHECK_EQ(rt_dh_live, live0 + 1);
    rt_free_block(p);
    CHECK_EQ(rt_dh_live, live0);
    CHECK(live_of(p) == NULL);
    CHECK_EQ(rt_dh_ring_n, ring0 + 1 > RT_DH_RING ? RT_DH_RING : ring0 + 1);   /* full after the earlier tests: it stays at its size */
    CHECK_EQ(rt_dh_fseq, fs0 + 1);
    r = rt_dh_ring_newest();
    CHECK_EQ(r->addr, (uint64_t)(uintptr_t)p);
    CHECK_EQ(r->seq, seq);
    CHECK_EQ(r->fseq, fs0 + 1);
    CHECK_EQ(r->size, 48);
    CHECK_EQ(r->site, 1);
}

static void the_ring_keeps_exactly_the_last_1024_of_3000_frees(void) {
    enum { N = 3000 };
    static void* p[N];
    static uint64_t seqs[N];
    int i, n = 0;
    uint64_t fs0 = rt_dh_fseq;
    for (i = 0; i < N; i++) { p[i] = rt_alloc(8); seqs[i] = live_of(p[i])->seq; }
    for (i = 0; i < N; i++) rt_free_block(p[i]);
    CHECK_EQ(rt_dh_ring_n, RT_DH_RING);
    CHECK_EQ(rt_dh_fseq, fs0 + N);
    for (i = 0; i < RT_DH_RING; i++) {                       /* newest first: the last allocation freed was p[N - 1] */
        const rt_dh_rec* r = rt_dh_ring_at(i);
        CHECK(r != NULL);
        CHECK_EQ(r->seq, seqs[N - 1 - i]);
        CHECK_EQ(r->fseq, fs0 + (uint64_t)(N - i));
        n++;
    }
    CHECK_EQ(n, RT_DH_RING);
    CHECK(rt_dh_ring_at(RT_DH_RING) == NULL);
}

static void free_twice(void) {
    void* p = rt_alloc(32);
    rt_free_block(p);
    rt_free_block(p);
}
static void free_of_a_stack_address(void) {
    char local[128];
    void* volatile q = local + 64;            /* laundered: gcc would warn about a free of a non-heap object */
    rt_free_block(q);
}
static void free_of_a_frame_twice(void) {
    rt_fhdr* f = (rt_fhdr*)rt_frame_alloc(64, 0, 0);
    rt_frame_free(f);
    rt_frame_free(f);
}

/* The frame is still on a riverflow's stack, so the exit path (rt_free_frames) frees it again: the run must still end with status 1. */
static void free_of_a_frame_that_is_still_on_a_stack_twice(void) {
    rt_task* t = t_new_task("holder");
    rt_fhdr* f = (rt_fhdr*)rt_frame_alloc(64, 0, 0);
    rt_push_frame(t, f);
    rt_frame_free(f);
    rt_frame_free(f);
}

static void a_second_free_and_a_foreign_pointer_are_reported_and_end_the_run(void) {
    CHECK(t_expect_fail(free_twice, "debug-heap: free of an address that is not live: 0x"));
    CHECK(t_expect_fail(free_twice, "last seen as seq "));
    CHECK(t_expect_fail(free_of_a_stack_address, "unknown address"));
    CHECK(t_expect_fail(free_of_a_frame_twice, "debug-heap: free of an address that is not live"));
    CHECK(t_expect_fail(free_of_a_frame_that_is_still_on_a_stack_twice, "debug-heap: free of an address that is not live"));
}

/* ----- the dump ----- */
static char* slurp(const char* path, size_t* n) {
    FILE* f = fopen(path, "rb");
    char* s;
    long len;
    CHECK(f != NULL);
    fseek(f, 0, SEEK_END);
    len = ftell(f);
    fseek(f, 0, SEEK_SET);
    s = (char*)malloc((size_t)len + 1);
    CHECK(fread(s, 1, (size_t)len, f) == (size_t)len);
    s[len] = 0;
    fclose(f);
    *n = (size_t)len;
    return s;
}
static int count_of(const char* hay, const char* needle) {
    int n = 0;
    const char* p = hay;
    while ((p = strstr(p, needle)) != NULL) { n++; p += strlen(needle); }
    return n;
}
/* Every line is one object (starts with { and ends with }); returns the number of lines. */
static int check_lines(const char* s) {
    int n = 0;
    const char* p = s;
    while (*p != 0) {
        const char* e = strchr(p, '\n');
        CHECK(e != NULL);
        CHECK(*p == '{');
        CHECK(e[-1] == '}');
        n++;
        p = e + 1;
    }
    return n;
}

static void the_dump_parses_line_by_line_and_its_live_count_matches(void) {
    void* keep[5];
    void* gone[3];
    int i, lines;
    size_t n;
    char* s;
    char* second;
    remove(DUMP_PATH);
    for (i = 0; i < 5; i++) { RT_AT(1); keep[i] = rt_alloc((size_t)(10 + i)); RT_AT(0); }
    for (i = 0; i < 3; i++) gone[i] = rt_alloc(7);
    for (i = 0; i < 3; i++) rt_free_block(gone[i]);
    rt_dh_write();
    s = slurp(DUMP_PATH, &n);
    lines = check_lines(s);
    CHECK(strncmp(s, "{\"schema\":\"caiman-heap-dump/1\"", 30) == 0);
    CHECK(strstr(s, "\"profile\":\"debug-heap\"") != NULL);
    CHECK_EQ(count_of(s, "\"state\":\"live\""), rt_dh_live);
    CHECK_EQ(count_of(s, "\"state\":\"freed\""), rt_dh_ring_n);
    CHECK_EQ(lines, 1 + rt_dh_live + rt_dh_ring_n);
    CHECK(count_of(s, "\"state\":\"freed\",\"fseq\":") == (int)rt_dh_ring_n);
    CHECK(strstr(s, "\"site\":\"1111111111111111\"") != NULL);
    CHECK(strstr(s, "\"kind\":\"block\"") != NULL);
    /* the live rows come before the freed ones */
    second = strstr(s, "\"state\":\"freed\"");
    CHECK(second != NULL);
    CHECK(strstr(second, "\"state\":\"live\"") == NULL);
    free(s);
    for (i = 0; i < 5; i++) rt_free_block(keep[i]);
}

static void the_dump_at_exit_is_written_by_rt_exit(void) {
    pid_t pid;
    int st = 0;
    remove(DUMP_PATH);
    fflush(stdout);
    pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        int i;
        for (i = 0; i < 4; i++) (void)rt_alloc(100);   /* left allocated on purpose */
        rt_exit(0);
    }
    CHECK(waitpid(pid, &st, 0) == pid);
    CHECK(WIFEXITED(st) && WEXITSTATUS(st) == 0);
    {
        size_t n;
        char* s = slurp(DUMP_PATH, &n);
        CHECK(strncmp(s, "{\"schema\":\"caiman-heap-dump/1\"", 30) == 0);
        CHECK(count_of(s, "\"size\":100,") >= 4);
        free(s);
    }
}

static void the_dump_is_written_on_sigusr1_and_on_sigterm(void) {
    pid_t pid;
    int st = 0;
    size_t n;
    char* s;
    remove(DUMP_PATH);
    rt_alloc(55);
    raise(SIGUSR1);                                       /* the handler of rt_init_process (t_init) */
    s = slurp(DUMP_PATH, &n);
    CHECK(strstr(s, "\"size\":55,") != NULL);
    CHECK(strstr(s, "\"reason\":\"sigusr1\"") != NULL);
    free(s);
    /* train T41: the handler called directly (the signal path above reaches it through a function pointer, which the call graph of
       the core map does not follow, so matrix_gen --check found no unit for rt_dh_on_usr1) */
    remove(DUMP_PATH);
    rt_dh_on_usr1(SIGUSR1);
    s = slurp(DUMP_PATH, &n);
    CHECK(strstr(s, "\"size\":55,") != NULL);
    CHECK(strstr(s, "\"reason\":\"sigusr1\"") != NULL);
    free(s);
    remove(DUMP_PATH);
    fflush(stdout);
    pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        (void)rt_alloc(66);
        raise(SIGTERM);
        RT_TERM_POINT();                                  /* an AddressSanitizer build ends at its safe point, not in the handler (lanes 393, 461; empty in a plain build) */
        _exit(3);
    }
    CHECK(waitpid(pid, &st, 0) == pid);
    CHECK(WIFEXITED(st) && WEXITSTATUS(st) == 0);
    s = slurp(DUMP_PATH, &n);
    CHECK(strstr(s, "\"size\":66,") != NULL);
    free(s);
}

static void the_tables_own_memory_is_not_a_program_block(void) {
    enum { N = 20000 };                                            /* more than half of the 32,768 slots the earlier test left */
    static void* p[N];
    uint64_t a0 = rt_st_allocs, f0 = rt_st_frees, l0 = rt_st_live, lb0 = rt_st_live_bytes;
    uint64_t grows0 = rt_dh_grows;
    int i;
    for (i = 0; i < N; i++) p[i] = rt_alloc(40);
    CHECK(rt_dh_grows > grows0);                                   /* the table grew while these were counted */
    CHECK_EQ(rt_st_allocs, a0 + N);
    CHECK_EQ(rt_st_live, l0 + N);
    CHECK_EQ(rt_st_live_bytes, lb0 + (uint64_t)N * 40);
    for (i = 0; i < N; i++) rt_free_block(p[i]);
    CHECK_EQ(rt_st_frees, f0 + N);
    CHECK_EQ(rt_st_live, l0);
    CHECK_EQ(rt_st_live_bytes, lb0);
}

int main(void) {
    setenv("CAIMAN_HEAP_DUMP", DUMP_PATH, 1);
    RUN(a_block_record_holds_size_kind_site_task_and_arena);
    RUN(a_bytes_buffer_made_in_an_arena_carries_the_arena);
    RUN(a_frame_has_a_record_of_kind_frame);
    RUN(a_riverflow_number_is_recorded);
    RUN(allocation_sequences_strictly_increase_from_one);
    RUN(ten_thousand_live_blocks_grow_the_table_and_every_address_is_found);
    RUN(a_freed_block_moves_to_the_ring_with_its_free_sequence);
    RUN(the_ring_keeps_exactly_the_last_1024_of_3000_frees);
    RUN(a_second_free_and_a_foreign_pointer_are_reported_and_end_the_run);
    RUN(the_dump_parses_line_by_line_and_its_live_count_matches);
    RUN(the_dump_at_exit_is_written_by_rt_exit);
    RUN(the_dump_is_written_on_sigusr1_and_on_sigterm);
    RUN(the_tables_own_memory_is_not_a_program_block);
    T_DONE();
}
