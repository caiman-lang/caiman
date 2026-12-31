/* Area prof: the allocation profile of a profile build (lane 020). Compiled with RT_ALLOC_PROFILE and a table of five
   sites: 1 bytes_new, 2 frame, 3 bytes_grow, 4 arena, 5 bytes_copy. The tests set the site by hand (RT_AT) as generated
   code does and check counters, frees, size classes, short-lived blocks, the arena link, the report file and the sampler. */
#define RT_ALLOC_PROFILE 1
#define RT_NSITES 5
#define RT_PROF_PROGRAM "test_prof.c"
#include "harness.h"

static const rt_site_info rt_site_tab[RT_NSITES] = {
    {0x1111111111111111ULL, "bytes_new", "t.cm", 10, "f", "main"},
    {0x2222222222222222ULL, "frame", "t.cm", 11, "f", "main"},
    {0x3333333333333333ULL, "bytes_grow", "t.cm", 12, "g", "std"},
    {0x4444444444444444ULL, "arena", "t.cm", 13, "g", "std"},
    {0x5555555555555555ULL, "bytes_copy", "t.cm", 14, "g", "std"},
};

static uint64_t sum_counts(void) {
    uint64_t s = 0;
    int i;
    for (i = 0; i < RT_PS_N; i++) s += rt_ps[i].count;
    return s;
}

static void a_site_counts_its_allocations_and_frees(void) {
    rt_bytes b;
    t_init();
    CHECK(rt_stats_on);
    RT_AT(1);
    b = rt_bytes_new(100);
    RT_AT(0);
    CHECK_EQ(rt_ps[1].count, 1);
    CHECK_EQ(rt_ps[1].bytes, 100);
    CHECK_EQ(rt_ps[1].zeroed, 100);
    CHECK_EQ(rt_ps[1].live, 1);
    CHECK_EQ(rt_ps[1].live_bytes, 100);
    CHECK_EQ(rt_ps[1].hist[2], 1);                      /* 100 <= 256 */
    rt_bytes_free(b);
    CHECK_EQ(rt_ps[1].frees, 1);
    CHECK_EQ(rt_ps[1].live, 0);
    CHECK_EQ(rt_ps[1].live_bytes, 0);
    CHECK_EQ(rt_ps[1].peak_live_bytes, 100);
    CHECK_EQ(rt_ps[1].short_lived, 1);                  /* freed in the dispatch that allocated it (both 0) */
    CHECK_EQ(sum_counts(), rt_st_allocs);               /* the task and its table were made outside any site: slot 0 and the queue zone */
    CHECK_EQ(rt_ps[0].count + rt_ps[RT_NSITES + RT_Z_QUEUE].count, rt_st_allocs - 1);
}

static void a_block_freed_in_a_later_dispatch_is_not_short_lived(void) {
    rt_bytes b;
    RT_AT(1);
    b = rt_bytes_new(10);
    RT_AT(0);
    rt_st_dispatches++;
    rt_bytes_free(b);
    CHECK_EQ(rt_ps[1].short_lived, 1);                  /* still the one from before */
    CHECK_EQ(rt_ps[1].frees, 2);
}

static void size_classes_and_zeroing(void) {
    rt_bytes a, b, c;
    uint64_t z = rt_ps[1].zeroed;
    RT_AT(1);
    a = rt_bytes_new(16);                               /* class 0 */
    b = rt_bytes_new(5000);                             /* 4096 < 5000 <= 16384: class 5 */
    c = rt_bytes_new(2000000);                          /* above the last class: bucket 8 */
    RT_AT(0);
    CHECK(rt_ps[1].hist[0] >= 1);
    CHECK(rt_ps[1].hist[5] >= 1);
    CHECK(rt_ps[1].hist[8] >= 1);
    CHECK_EQ(rt_ps[1].zeroed - z, 16 + 5000 + 2000000);
    RT_AT(3);
    {
        rt_bytes d = rt_bytes_with_cap(64);             /* not zeroed */
        RT_AT(0);
        CHECK_EQ(rt_ps[3].zeroed, 0);
        CHECK_EQ(rt_ps[3].count, 1);
        rt_bytes_free(d);
    }
    rt_bytes_free(a);
    rt_bytes_free(b);
    rt_bytes_free(c);
}

static void a_grow_belongs_to_the_site_that_grew_it(void) {
    rt_bytes b;
    uint64_t grows = rt_ps[3].count;
    int k;
    RT_AT(1);
    b = rt_bytes_with_cap(2);
    RT_AT(3);
    for (k = 0; k < 10; k++) rt_bytes_push_be(&b, 1, k);   /* 2 -> 4 -> 8 -> 16: three growths */
    RT_AT(0);
    CHECK_EQ(rt_ps[3].count - grows, 3);
    CHECK_EQ(rt_ps[1].frees > 0, 1);
    rt_bytes_free(b);
}

static void frames_are_counted_with_their_size(void) {
    rt_fhdr* f;
    uint64_t c = rt_ps[2].count;
    RT_AT(2);
    f = (rt_fhdr*)rt_frame_alloc(200, 0, 200);
    RT_AT(0);
    CHECK_EQ(rt_ps[2].count - c, 1);
    CHECK_EQ(rt_ps[2].live_bytes, 200);
    CHECK_EQ(((unsigned char*)f)[199], 0);              /* zeroed */
    rt_frame_free(f);
    CHECK_EQ(rt_ps[2].live_bytes, 0);
    CHECK_EQ(rt_ps[2].live, 0);
}

/* Lane 285: the profile build's rt_frame_free_n is the generic free (the size word holds the site). */
static void a_frame_freed_with_its_static_size_is_counted_too(void) {
    rt_fhdr* f;
    RT_AT(2);
    f = (rt_fhdr*)rt_frame_alloc(120, 0, 120);
    RT_AT(0);
    CHECK_EQ(rt_ps[2].live_bytes, 120);
    rt_frame_free_n(f, 120);
    CHECK_EQ(rt_ps[2].live_bytes, 0);
    CHECK_EQ(rt_ps[2].live, 0);
}

static void an_arena_links_its_buffers_and_records_its_peak(void) {
    int64_t h;
    rt_arena* a;
    rt_bytes b;
    RT_AT(4);
    h = rt_arena_new(1, 1000);
    RT_AT(1);
    b = rt_bytes_new_in(h, 100);
    RT_AT(0);
    (void)b;
    a = (rt_arena*)(intptr_t)h;
    CHECK_EQ(rt_ps[4].arena_count, 1);
    CHECK_EQ(rt_ps[4].arena_budget, 1000);
    CHECK_EQ(rt_ps[4].arena_bytes, 100);
    CHECK_EQ(rt_ps[1].arena, 4);                        /* the buffer's site now points at the arena's site */
    CHECK_EQ(a->used, 120);
    rt_arena_free(h);
    CHECK_EQ(rt_ps[4].arena_peak, 120);
    CHECK_EQ(rt_ps[1].live, 0);
}

static void copies_are_counted_at_the_site_that_copies(void) {
    rt_bytes a = rt_bytes_new(32), b = rt_bytes_new(32);
    RT_AT(5);
    rt_bytes_copy(&a, 0, b, 0, 32);
    RT_AT(0);
    CHECK_EQ(rt_ps[5].copied, 32);
    CHECK_EQ(rt_st_bytes_copied >= 32, 1);
    rt_bytes_free(a);
    rt_bytes_free(b);
}

static void the_totals_equal_the_sum_of_the_sites(void) {
    CHECK_EQ(sum_counts(), rt_st_allocs);
    {
        uint64_t f = 0, l = 0, lb = 0;
        int i;
        for (i = 0; i < RT_PS_N; i++) { f += rt_ps[i].frees; l += rt_ps[i].live; lb += rt_ps[i].live_bytes; }
        CHECK_EQ(f, rt_st_frees);
        CHECK_EQ(l, rt_st_live);
        CHECK_EQ(lb, rt_st_live_bytes);
    }
}

static void the_runtimes_own_allocations_go_to_a_zone_unless_a_site_is_active(void) {
    uint64_t z = rt_ps[RT_NSITES + RT_Z_QUEUE].count, s5 = rt_ps[5].count;
    int k;
    /* Growing the task table with no site active is the queue zone's. */
    for (k = 0; k < 30; k++) t_new_task("filler");
    CHECK(rt_ps[RT_NSITES + RT_Z_QUEUE].count > z);
    CHECK_EQ(rt_site_cur, 0);                           /* the zone is left on return */
    /* The same growth inside a call of site 5 stays with site 5. */
    z = rt_ps[RT_NSITES + RT_Z_QUEUE].count;
    RT_AT(5);
    for (k = 0; k < 200; k++) t_new_task("filler");
    CHECK_EQ(rt_site_cur, 5);
    RT_AT(0);
    CHECK_EQ(rt_ps[RT_NSITES + RT_Z_QUEUE].count, z);
    CHECK(rt_ps[5].count > s5);
}

static void a_riverflow_has_its_own_high_water_mark(void) {
    rt_bytes b;
    t_new_task("second");
    rt_cur = 1;
    rt_prof_rf = 1;                                     /* the figures are kept by riverflow number (lane 134), not by slot */
    RT_AT(1);
    b = rt_bytes_new(4000);
    RT_AT(0);
    rt_cur = 0;
    rt_prof_rf = 0;
    CHECK(rt_pt_peak[1] >= 4000);
    rt_cur = 1;
    rt_prof_rf = 1;
    rt_bytes_free(b);
    rt_cur = 0;
    rt_prof_rf = 0;
    CHECK_EQ(rt_pt_live[1], 0);
}

static void the_sampler_halves_its_rate_when_full(void) {
    int k;
    rt_prof_every = 10;
    rt_prof_ns = 0;
    for (k = 0; k < RT_PROF_MAXSAMPLES + 4; k++) { rt_st_dispatches = (uint64_t)k * 10; rt_prof_sample(); }
    CHECK(rt_prof_ns <= RT_PROF_MAXSAMPLES);
    CHECK_EQ(rt_prof_every, 20);
    CHECK_EQ(rt_prof_at[0], 0);
    CHECK_EQ(rt_prof_at[1], 20);                        /* every second sample kept */
}

static void the_allocation_clock_samples_a_program_that_never_dispatches(void) {
    int k;
    rt_bytes b;
    rt_prof_ns = 0;
    rt_prof_every_a = 5;
    rt_prof_since_a = 0;
    for (k = 0; k < 20; k++) {
        RT_AT(1);
        b = rt_bytes_new(8);
        RT_AT(0);
        rt_bytes_free(b);
    }
    rt_prof_every_a = 0;
    CHECK_EQ(rt_prof_ns, 4);
    CHECK_EQ(rt_prof_at_a[1] - rt_prof_at_a[0], 5);
}

static char* slurp(const char* path) {
    static char buf[1 << 16];
    FILE* f = fopen(path, "r");
    size_t n;
    CHECK(f != NULL);
    n = fread(buf, 1, sizeof buf - 1, f);
    buf[n] = 0;
    fclose(f);
    return buf;
}

static void the_report_has_the_schema_the_sites_the_leaks_and_the_growth(void) {
    char* t;
    char want[64];
    rt_bytes leak;
    rt_prof_path = "test_prof_report.json";
    RT_AT(1);
    leak = rt_bytes_new(777);                           /* never freed: a leak at site 1 */
    RT_AT(0);
    (void)leak;
    rt_prof_every = 10;
    rt_prof_ns = 0;
    rt_prof_write();
    t = slurp("test_prof_report.json");
    CHECK(strstr(t, "\"schema\":\"caiman-alloc-report/1\"") != NULL);
    CHECK(strstr(t, "\"program\":\"test_prof.c\"") != NULL);
    CHECK(strstr(t, "\"1111111111111111\":{\"kind\":\"bytes_new\",\"file\":\"t.cm\",\"line\":10,\"function\":\"f\",\"package\":\"main\"") != NULL);
    CHECK(strstr(t, "\"4444444444444444\":{\"kind\":\"arena\"") != NULL);
    CHECK(strstr(t, "\"leaks\":[") != NULL);
    CHECK(strstr(t, "{\"site\":\"1111111111111111\",\"live\":1,\"live_bytes\":777}") != NULL);
    CHECK(strstr(t, "\"growth\":{\"every_dispatches\":10,\"every_allocs\":0,\"at\":[") != NULL);
    CHECK(strstr(t, "\"riverflows\":{\"count\":") != NULL);
    CHECK(strstr(t, "\"0000000000000001\":{\"kind\":\"runtime\",\"file\":\"runtime\",\"line\":0,\"function\":\"rt_queue\"") != NULL);
    snprintf(want, sizeof want, "\"allocs\":%llu,", (unsigned long long)rt_st_allocs);
    CHECK(strstr(t, want) != NULL);
    CHECK(strstr(t, "\"size_classes\":[16,64,256,1024,4096,16384,65536,1048576]") != NULL);
    CHECK(access("test_prof_report.json.tmp", F_OK) != 0);   /* renamed into place */
    unlink("test_prof_report.json");
}

static void the_report_is_written_at_exit_and_sigterm(void) {
    pid_t pid;
    int st = 0;
    rt_prof_path = "test_prof_exit.json";
    unlink("test_prof_exit.json");
    fflush(stdout);
    pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) { rt_exit(0); }
    CHECK(waitpid(pid, &st, 0) == pid);
    CHECK(WIFEXITED(st) && WEXITSTATUS(st) == 0);
    CHECK(strstr(slurp("test_prof_exit.json"), "\"schema\":\"caiman-alloc-report/1\"") != NULL);
    unlink("test_prof_exit.json");
    pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) { raise(SIGTERM); RT_TERM_POINT(); _exit(3); } /* an AddressSanitizer build leaves the exit to the safe point */
    CHECK(waitpid(pid, &st, 0) == pid);
    CHECK(WIFEXITED(st) && WEXITSTATUS(st) == 0);
    CHECK(strstr(slurp("test_prof_exit.json"), "\"totals\"") != NULL);
    unlink("test_prof_exit.json");
    unlink("test_prof_exit.json.tmp");
    /* SIGUSR1 writes it while running */
    rt_prof_path = "test_prof_usr1.json";
    unlink("test_prof_usr1.json");
    raise(SIGUSR1);
    CHECK(strstr(slurp("test_prof_usr1.json"), "\"sites\":{") != NULL);
    unlink("test_prof_usr1.json");
}

int main(void) {
    RUN(a_site_counts_its_allocations_and_frees);
    RUN(a_block_freed_in_a_later_dispatch_is_not_short_lived);
    RUN(size_classes_and_zeroing);
    RUN(a_grow_belongs_to_the_site_that_grew_it);
    RUN(frames_are_counted_with_their_size);
    RUN(a_frame_freed_with_its_static_size_is_counted_too);
    RUN(an_arena_links_its_buffers_and_records_its_peak);
    RUN(copies_are_counted_at_the_site_that_copies);
    RUN(the_totals_equal_the_sum_of_the_sites);
    RUN(the_runtimes_own_allocations_go_to_a_zone_unless_a_site_is_active);
    RUN(a_riverflow_has_its_own_high_water_mark);
    RUN(the_sampler_halves_its_rate_when_full);
    RUN(the_allocation_clock_samples_a_program_that_never_dispatches);
    RUN(the_report_has_the_schema_the_sites_the_leaks_and_the_growth);
    RUN(the_report_is_written_at_exit_and_sigterm);
    T_DONE();
}
