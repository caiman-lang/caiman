/* Area file: host files (create, open, append, read at a position, size, truncate, sync), the read-only guard,
   conversions (parse_int, int_str), and the program arguments. */
#include "harness.h"

static char dir[] = "/tmp/rt_file_XXXXXX";
static rt_str path(const char* name) {
    static char buf[8][300];
    static int k;
    char* p = buf[k++ & 7];
    snprintf(p, 300, "%s/%s", dir, name);
    return (rt_str){p, strlen(p), NULL};
}
static rt_bytes bytes_of(const char* s) {
    rt_bytes b = rt_bytes_new((int64_t)strlen(s));
    memcpy(b.p, s, strlen(s));
    return b;
}

static void create_append_read_size(void) {
    int64_t fd, out = -1;
    rt_bytes a = bytes_of("hello "), b = bytes_of("world"), r = rt_bytes_with_cap(32);
    CHECK_EQ(rt_file_create(path("f1"), &fd), 0);
    CHECK_EQ(rt_file_append(fd, a, 0, 6, &out), 0);
    CHECK_EQ(out, 6);
    CHECK_EQ(rt_file_append(fd, b, 0, 5, &out), 0);
    CHECK_EQ(rt_file_size(fd, &out), 0);
    CHECK_EQ(out, 11);
    CHECK_EQ(rt_file_read_at(fd, 6, &r, 0, 5, &out), 0);   /* pread: a position, no seek */
    CHECK_EQ(out, 5);
    CHECK_EQ(r.n, 5);
    CHECK(memcmp(r.p, "world", 5) == 0);
    CHECK_EQ(rt_file_read_at(fd, 8, &r, 5, 10, &out), 0);  /* a short read at the end fills what is there */
    CHECK_EQ(out, 3);
    CHECK_EQ(r.n, 8);                                       /* len = max(len, off + r) */
    CHECK_EQ(rt_file_read_at(fd, 100, &r, 0, 4, &out), 0);  /* past the end: 0 bytes */
    CHECK_EQ(out, 0);
    CHECK_EQ(rt_file_read_at(fd, -1, &r, 0, 4, &out), 1);
    CHECK_EQ(rt_file_sync(fd), 0);
    CHECK_EQ(rt_file_truncate(fd, 4), 0);
    CHECK_EQ(rt_file_size(fd, &out), 0);
    CHECK_EQ(out, 4);
    CHECK_EQ(rt_file_truncate(fd, -1), 1);
    rt_host_close(fd);
    rt_bytes_free(a); rt_bytes_free(b); rt_bytes_free(r);
}

static void open_keeps_the_contents_and_create_empties_them(void) {
    int64_t fd, out;
    rt_bytes a = bytes_of("abc");
    CHECK_EQ(rt_file_create(path("f2"), &fd), 0);
    rt_file_append(fd, a, 0, 3, &out);
    rt_host_close(fd);
    CHECK_EQ(rt_file_open(path("f2"), &fd), 0);
    rt_file_append(fd, a, 0, 3, &out);                      /* O_APPEND: after the existing bytes */
    rt_file_size(fd, &out);
    CHECK_EQ(out, 6);
    rt_host_close(fd);
    CHECK_EQ(rt_file_create(path("f2"), &fd), 0);
    rt_file_size(fd, &out);
    CHECK_EQ(out, 0);
    rt_host_close(fd);
    CHECK_EQ(rt_file_open(path("new"), &fd), 0);            /* open creates a missing file */
    rt_host_close(fd);
    rt_bytes_free(a);
}

static void read_only_files_refuse_writes_and_missing_ones_fail(void) {
    int64_t fd, out;
    rt_bytes a = bytes_of("abc");
    CHECK_EQ(rt_file_open_read(path("nope"), &fd), 1);
    CHECK_EQ(rt_file_create(path("f3"), &fd), 0);
    rt_file_append(fd, a, 0, 3, &out);
    CHECK(!rt_fd_read_only(rt_h_fd(fd)));   /* rt_fd_read_only takes the descriptor, not the handle */
    rt_host_close(fd);
    CHECK_EQ(rt_file_open_read(path("f3"), &fd), 0);
    CHECK(rt_fd_read_only(rt_h_fd(fd)));
    CHECK_EQ(rt_file_append(fd, a, 0, 3, &out), 1);
    CHECK_EQ(rt_file_append(fd, a, 0, 0, &out), 1);         /* even an empty append checks the flag */
    CHECK_EQ(rt_file_truncate(fd, 0), 1);
    CHECK_EQ(rt_file_size(fd, &out), 0);
    CHECK_EQ(out, 3);
    rt_host_close(fd);
    rt_bytes_free(a);
}

static void parse_int_classifies_its_errors(void) {
    int64_t v = 0;
    CHECK_EQ(rt_parse_int((rt_str){"123", 3, NULL}, &v), 0);  CHECK_EQ(v, 123);
    CHECK_EQ(rt_parse_int((rt_str){"-9223372036854775808", 20, NULL}, &v), 0);  CHECK_EQ(v, INT64_MIN);
    CHECK_EQ(rt_parse_int((rt_str){"9223372036854775807", 19, NULL}, &v), 0);   CHECK_EQ(v, INT64_MAX);
    CHECK_EQ(rt_parse_int((rt_str){"+7", 2, NULL}, &v), 0);   CHECK_EQ(v, 7);
    CHECK_EQ(rt_parse_int((rt_str){"9223372036854775808", 19, NULL}, &v), 1);   /* Range */
    CHECK_EQ(rt_parse_int((rt_str){"-9223372036854775809", 20, NULL}, &v), 1);
    CHECK_EQ(rt_parse_int((rt_str){"1x", 2, NULL}, &v), 2);                     /* Format */
    CHECK_EQ(rt_parse_int((rt_str){"-", 1, NULL}, &v), 2);
    CHECK_EQ(rt_parse_int((rt_str){" 1", 2, NULL}, &v), 2);
    CHECK_EQ(rt_parse_int((rt_str){"", 0, NULL}, &v), 3);                       /* Short */
}

static void int_str_writes_decimal_digits(void) {
    rt_str s = rt_int_str(0);
    CHECK(rt_str_is(s, "0"));
    s = rt_int_str(-120);
    CHECK(rt_str_is(s, "-120"));
    s = rt_int_str(INT64_MIN);
    CHECK(rt_str_is(s, "-9223372036854775808"));
}

static void arguments_skip_the_program_name_and_default_to_empty(void) {
    char* argv[] = {(char*)"prog", (char*)"one", (char*)"two", NULL};
    rt_argc = 3; rt_argv = argv;
    CHECK(rt_str_is(rt_arg(0), "one"));
    CHECK(rt_str_is(rt_arg(1), "two"));
    CHECK_EQ(rt_arg(2).n, 0);
    CHECK_EQ(rt_arg(-1).n, 0);
    rt_str z = {"hi", 2, NULL};
    char* c = rt_cstr(z);
    CHECK(strcmp(c, "hi") == 0);
}

static void dir_create_makes_parents_and_accepts_an_existing_directory(void) {
    int64_t fd;
    CHECK_EQ(rt_dir_create(path("d1/a/b")), 0);
    CHECK_EQ(rt_dir_create(path("d1/a/b")), 0);             /* existing: done */
    CHECK_EQ(rt_dir_create(path("d1")), 0);
    CHECK_EQ(rt_file_create(path("d1/a/b/f"), &fd), 0);    /* the directory is there */
    rt_host_close(fd);
}

static void dir_create_fails_on_a_file_and_on_bad_paths(void) {
    int64_t fd;
    CHECK_EQ(rt_file_create(path("plain"), &fd), 0);
    rt_host_close(fd);
    CHECK_EQ(rt_dir_create(path("plain")), 1);
    CHECK_EQ(errno, EEXIST);
    CHECK_EQ(rt_dir_create(path("plain/x")), 1);           /* a file at a parent level: ENOTDIR (cause NotFound) */
    CHECK_EQ(errno, ENOTDIR);
    CHECK_EQ(rt_dir_create((rt_str){"", 0, NULL}), 1);
    CHECK_EQ(errno, ENOENT);
    CHECK_EQ(rt_dir_create((rt_str){"a\0b", 3, NULL}), 1);
    CHECK_EQ(errno, 0);
}

static void name_cmp_is_bytewise_with_the_shorter_prefix_first(void) {
    rt_str a = {"a", 1, NULL}, ab = {"ab", 2, NULL}, upper = {"B", 1, NULL}, a2 = {"a", 1, NULL}, hi = {"\xff", 1, NULL};
    CHECK(rt_name_cmp(&a, &ab) < 0);       /* a shorter prefix sorts first */
    CHECK(rt_name_cmp(&ab, &a) > 0);
    CHECK(rt_name_cmp(&upper, &a) < 0);    /* bytewise, not locale: "B" before "a" */
    CHECK(rt_name_cmp(&a, &a2) == 0);
    CHECK(rt_name_cmp(&ab, &hi) < 0);      /* bytes compare unsigned */
}

static void dir_sync_flushes_a_directory_and_fails_when_it_is_missing(void) {
    int64_t fd;
    CHECK_EQ(rt_dir_create(path("sync_d")), 0);
    CHECK_EQ(rt_dir_sync(path("sync_d")), 0);
    CHECK_EQ(rt_dir_sync(path("no_such_dir")), 1);
    CHECK_EQ(errno, ENOENT);
    CHECK_EQ(rt_file_create(path("sync_f"), &fd), 0);
    rt_host_close(fd);
    CHECK_EQ(rt_dir_sync(path("sync_f")), 1);               /* a file is not a directory */
    CHECK_EQ(errno, ENOTDIR);
    CHECK_EQ(rt_dir_sync((rt_str){"a\0b", 3, NULL}), 1);
    CHECK_EQ(errno, 0);
}

static void unlink_removes_a_file_and_an_open_descriptor_keeps_its_bytes(void) {
    int64_t fd, out;
    rt_bytes a = bytes_of("kept"), r = rt_bytes_with_cap(8);
    CHECK_EQ(rt_file_unlink(path("no_such_file")), 0);      /* missing: done */
    CHECK_EQ(rt_file_create(path("u1"), &fd), 0);
    CHECK_EQ(rt_file_append(fd, a, 0, 4, &out), 0);
    CHECK_EQ(rt_file_unlink(path("u1")), 0);
    CHECK_EQ(rt_file_open_read(path("u1"), &out), 1);       /* gone */
    CHECK_EQ(rt_file_read_at(fd, 0, &r, 0, 4, &out), 0);    /* the descriptor still reads the bytes */
    CHECK_EQ(out, 4);
    CHECK(memcmp(r.p, "kept", 4) == 0);
    rt_host_close(fd);
    CHECK_EQ(rt_dir_create(path("u_dir")), 0);
    CHECK_EQ(rt_file_unlink(path("u_dir")), 1);             /* a directory: normalized to EISDIR across macOS/linux/portable */
    CHECK_EQ(errno, EISDIR);
    CHECK_EQ(rt_os_cause_of(errno), 0);
    rt_bytes_free(a); rt_bytes_free(r);
}

static void mtime_of_a_fresh_file_is_now_in_milliseconds(void) {
    int64_t fd, ms = 0;
    CHECK_EQ(rt_file_create(path("m1"), &fd), 0);
    rt_host_close(fd);
    CHECK_EQ(rt_file_mtime(path("m1"), &ms), 0);
    long long d = (long long)ms - (long long)time(NULL) * 1000;
    CHECK(d > -5000 && d < 5000);
    CHECK_EQ(rt_file_mtime(path("no_such_file"), &ms), 1);
    CHECK_EQ(errno, ENOENT);
    CHECK_EQ(rt_file_mtime((rt_str){"a\0b", 3, NULL}, &ms), 1);
    CHECK_EQ(errno, 0);
}

/* Splits a listing (two-byte big-endian length, then the name) into names (malloc copies, freed by the caller). */
static int listing_names(rt_bytes b, const char* names[], int max) {
    int64_t off = 0;
    int k = 0;
    while (off < b.n && k < max) {
        int64_t len = (((int64_t)b.p[off]) << 8) | b.p[off + 1];
        names[k] = strndup((const char*)b.p + off + 2, (size_t)len);
        off += 2 + len;
        k++;
    }
    return k;
}

static void dir_list_is_bytewise_sorted_and_length_prefixed(void) {
    static const char* files[] = {"b", "a", "ab", "a.log", "C"}; /* not "B": a case-insensitive file system (macOS APFS) merges it with "b" */
    static const char* want[] = {"C", "a", "a.log", "ab", "b"};
    const char* got[8];
    int64_t fd;
    rt_bytes b = rt_bytes_new(0);
    CHECK_EQ(rt_dir_create(path("ls")), 0);
    for (int k = 0; k < 5; k++) {
        char nm[64];
        snprintf(nm, sizeof nm, "ls/%s", files[k]);
        CHECK_EQ(rt_file_create(path(nm), &fd), 0);
        rt_host_close(fd);
    }
    CHECK_EQ(rt_dir_list(path("ls"), &b), 0);
    CHECK_EQ(b.n, 5 * 2 + 1 + 1 + 5 + 2 + 1);               /* two-byte lengths, then the names */
    CHECK_EQ(listing_names(b, got, 8), 5);
    for (int k = 0; k < 5; k++) CHECK(strcmp(got[k], want[k]) == 0);
    for (int k = 0; k < 5; k++) free((void*)got[k]);
    rt_bytes_free(b);
}

static void dir_list_of_an_empty_directory_is_empty_and_a_missing_one_fails(void) {
    int64_t fd;
    rt_bytes b = rt_bytes_new(0);
    CHECK_EQ(rt_dir_create(path("empty")), 0);
    CHECK_EQ(rt_dir_list(path("empty"), &b), 0);
    CHECK_EQ(b.n, 0);
    rt_bytes_free(b);
    b = rt_bytes_new(0);
    CHECK_EQ(rt_dir_list(path("no_such_dir"), &b), 1);
    CHECK_EQ(errno, ENOENT);
    CHECK_EQ(rt_file_create(path("list_plain"), &fd), 0);
    rt_host_close(fd);
    CHECK_EQ(rt_dir_list(path("list_plain"), &b), 1);      /* a file is not a directory */
    CHECK_EQ(errno, ENOTDIR);
    CHECK_EQ(rt_dir_list((rt_str){"a\0b", 3, NULL}, &b), 1);
    CHECK_EQ(errno, 0);
}

static void read_all(rt_str p, char* buf, int cap) {
    int64_t fd, n = 0;
    rt_bytes r = rt_bytes_with_cap(cap);
    memset(buf, 0, (size_t)cap);
    if (rt_file_open_read(p, &fd) != 0) {
        strcpy(buf, "<missing>");
        rt_bytes_free(r);
        return;
    }
    CHECK_EQ(rt_file_read_at(fd, 0, &r, 0, cap - 1, &n), 0);
    memcpy(buf, r.p, (size_t)n);
    rt_host_close(fd);
    rt_bytes_free(r);
}

static void parent_of_a_path_is_the_text_before_the_last_slash(void) {
    rt_str p = rt_parent_of((rt_str){"d/a", 3, NULL});
    CHECK(p.n == 1 && p.p[0] == 'd');
    p = rt_parent_of((rt_str){"a", 1, NULL});
    CHECK(p.n == 1 && p.p[0] == '.');
    p = rt_parent_of((rt_str){"/a", 2, NULL});
    CHECK(p.n == 1 && p.p[0] == '/');
    p = rt_parent_of((rt_str){"x/y/z", 5, NULL});
    CHECK(p.n == 3 && memcmp(p.p, "x/y", 3) == 0);
}

static void dir_lock_refuses_a_second_holder_until_the_first_closes(void) {
    int64_t a, b;
    CHECK_EQ(rt_dir_create(path("lk")), 0);
    CHECK_EQ(rt_dir_lock(path("lk"), &a), 0);
    errno = 0;
    CHECK_EQ(rt_dir_lock(path("lk"), &b), 1);               /* same process, second open description: EWOULDBLOCK */
    CHECK_EQ(rt_os_cause_of(errno), 0);                     /* Failed */
    CHECK(rt_fd_read_only(rt_h_fd(a)));                              /* a write on it is refused */
    rt_host_close(a);
    CHECK_EQ(rt_dir_lock(path("lk"), &b), 0);               /* free again */
    rt_host_close(b);
    errno = 0;
    CHECK_EQ(rt_dir_lock(path("lk_missing"), &b), 1);
    CHECK_EQ(rt_os_cause_of(errno), 1);                     /* NotFound */
    CHECK_EQ(rt_dir_lock((rt_str){"a\0b", 3, NULL}, &b), 1);
    CHECK_EQ(errno, 0);
}

static void file_rename_replaces_the_target_and_keeps_an_open_descriptor_on_the_file(void) {
    int64_t fd, rd, out;
    char got[16];
    rt_bytes a = bytes_of("aa"), z = bytes_of("zz");
    CHECK_EQ(rt_dir_create(path("rn")), 0);
    CHECK_EQ(rt_file_create(path("rn/src"), &fd), 0);
    rt_file_append(fd, a, 0, 2, &out);
    rt_host_close(fd);
    CHECK_EQ(rt_file_create(path("rn/dst"), &fd), 0);
    rt_file_append(fd, z, 0, 2, &out);
    rt_host_close(fd);
    CHECK_EQ(rt_file_open_read(path("rn/src"), &rd), 0);
    CHECK_EQ(rt_file_rename(path("rn/src"), path("rn/dst")), 0);
    read_all(path("rn/dst"), got, sizeof got);
    CHECK(strcmp(got, "aa") == 0);
    read_all(path("rn/src"), got, sizeof got);
    CHECK(strcmp(got, "<missing>") == 0);
    rt_host_close(rd);
    errno = 0;
    CHECK_EQ(rt_file_rename(path("rn/nosuch"), path("rn/x")), 1);
    CHECK_EQ(rt_os_cause_of(errno), 1);                     /* NotFound */
    rt_bytes_free(a); rt_bytes_free(z);
}

static void file_rename_across_directories_is_refused_before_any_call(void) {
    int64_t fd;
    char got[16];
    CHECK_EQ(rt_dir_create(path("rx1")), 0);
    CHECK_EQ(rt_dir_create(path("rx2")), 0);
    CHECK_EQ(rt_file_create(path("rx1/f"), &fd), 0);
    rt_host_close(fd);
    errno = 7;
    CHECK_EQ(rt_file_rename(path("rx1/f"), path("rx2/f")), 1);
    CHECK_EQ(errno, 0);                                     /* no system call was made: cause Failed */
    read_all(path("rx1/f"), got, sizeof got);
    CHECK(strcmp(got, "<missing>") != 0);                   /* the source is intact */
    CHECK_EQ(rt_file_rename((rt_str){"/a", 2, NULL}, (rt_str){"a", 1, NULL}), 1);   /* root and current directory differ */
    CHECK_EQ(rt_file_rename((rt_str){"a\0b", 3, NULL}, (rt_str){"a\0c", 3, NULL}), 1);
}

static void file_replace_writes_the_bytes_whole_and_leaves_no_temporary_file(void) {
    int64_t fd, rd, out;
    char got[16];
    rt_bytes v1 = bytes_of("v1xx"), e = rt_bytes_new(0);
    CHECK_EQ(rt_dir_create(path("rp")), 0);
    CHECK_EQ(rt_file_replace(path("rp/a"), v1, 1, 2), 0);   /* b[1, 3) = "1x" */
    read_all(path("rp/a"), got, sizeof got);
    CHECK(strcmp(got, "1x") == 0);
    CHECK_EQ(rt_file_open_read(path("rp/a"), &rd), 0);
    CHECK_EQ(rt_file_create(path("rp/a.tmp"), &fd), 0);     /* a stale temporary file is emptied and then renamed away */
    rt_file_append(fd, v1, 0, 4, &out);
    rt_host_close(fd);
    CHECK_EQ(rt_file_replace(path("rp/a"), v1, 0, 2), 0);
    read_all(path("rp/a"), got, sizeof got);
    CHECK(strcmp(got, "v1") == 0);
    read_all(path("rp/a.tmp"), got, sizeof got);
    CHECK(strcmp(got, "<missing>") == 0);
    read_all(path("rp/a"), got, sizeof got);
    {
        rt_bytes r = rt_bytes_with_cap(8);
        CHECK_EQ(rt_file_read_at(rd, 0, &r, 0, 7, &out), 0);    /* the reader keeps the bytes it was opened on */
        CHECK_EQ(out, 2);
        CHECK(memcmp(r.p, "1x", 2) == 0);
        rt_bytes_free(r);
    }
    rt_host_close(rd);
    CHECK_EQ(rt_file_replace(path("rp/a"), e, 0, 0), 0);    /* empty content */
    CHECK_EQ(rt_file_open_read(path("rp/a"), &rd), 0);
    CHECK_EQ(rt_file_size(rd, &out), 0);
    CHECK_EQ(out, 0);
    rt_host_close(rd);
    errno = 0;
    CHECK_EQ(rt_file_replace(path("rp_no_dir/a"), v1, 0, 1), 1);
    CHECK_EQ(rt_os_cause_of(errno), 1);                     /* NotFound */
    rt_bytes_free(v1); rt_bytes_free(e);
}

/* ---- Lane 487: a host handle carries a generation (DECISIONS 117.487). A call on a closed handle answers Failed (return 1, an
   errno whose cause is 0) before any system call, even when the descriptor number has been given to another file. ---- */
static uint64_t sys_total(void) {
    uint64_t s = 0;
    int i;
    for (i = 0; i < RT_SYS_N; i++) s += rt_st_sys[i];
    return s;
}
/* The bytes of a file as the disk holds them, read without a host handle ("<missing>" when it does not open). */
static void disk_text(const char* name, char* buf, size_t cap) {
    char full[300];
    FILE* f;
    size_t n;
    snprintf(full, sizeof full, "%s/%s", dir, name);
    memset(buf, 0, cap);
    f = fopen(full, "rb");
    if (f == NULL) { strcpy(buf, "<missing>"); return; }
    n = fread(buf, 1, cap - 1, f);
    buf[n] = 0;
    fclose(f);
}
/* The call fails with Failed as the C backend reads it (errno not 0 and mapped to cause 0) and makes no system call. */
#define STALE_FAILS(call) do { uint64_t s0_ = sys_total(); int r_, e_; errno = 0; r_ = (call); e_ = errno; \
    CHECK_EQ(r_, 1); CHECK(e_ != 0); CHECK_EQ(rt_os_cause_of(e_), 0); CHECK(sys_total() == s0_); } while (0)

static void stale_handle_of_a_closed_file_fails_with_cause_failed_and_no_system_call(void) {
    int64_t a, out = 77;
    rt_bytes x = bytes_of("AAAA"), r = rt_bytes_with_cap(16);
    CHECK_EQ(rt_file_create(path("s1"), &a), 0);
    rt_host_close(a);
    STALE_FAILS(rt_file_append(a, x, 0, 4, &out));
    STALE_FAILS(rt_file_append(a, x, 0, 0, &out));          /* even an empty append: the flag check would be a system call */
    STALE_FAILS(rt_file_read_at(a, 0, &r, 0, 4, &out));
    STALE_FAILS(rt_file_sync(a));
    STALE_FAILS(rt_file_size(a, &out));
    STALE_FAILS(rt_file_truncate(a, 0));
    STALE_FAILS(rt_file_truncate(a, -1));                   /* the size check does not come first: the handle does */
    CHECK_EQ(out, 77);                                      /* no output written */
    CHECK_EQ(r.n, 0);
    rt_bytes_free(x); rt_bytes_free(r);
}

static void a_stale_handle_never_reaches_the_file_that_took_its_descriptor_number(void) {
    int64_t a, b, out = 77;
    char got[64];
    rt_bytes x = bytes_of("AAAA"), y = bytes_of("bbbb"), r = rt_bytes_with_cap(16);
    CHECK_EQ(rt_file_create(path("s2a"), &a), 0);
    rt_host_close(a);
    CHECK_EQ(rt_file_create(path("s2b"), &b), 0);           /* the kernel gives the lowest free number: a's, on Linux */
    CHECK_EQ(rt_file_append(b, y, 0, 4, &out), 0);
    out = 77;
    STALE_FAILS(rt_file_append(a, x, 0, 4, &out));
    disk_text("s2b", got, sizeof got);
    CHECK(strcmp(got, "bbbb") == 0);                        /* the base wrote AAAA into B */
    STALE_FAILS(rt_file_truncate(a, 0));
    STALE_FAILS(rt_file_sync(a));
    STALE_FAILS(rt_file_size(a, &out));
    STALE_FAILS(rt_file_read_at(a, 0, &r, 0, 4, &out));
    CHECK_EQ(r.n, 0);                                       /* B's bytes were not read through the stale handle */
    CHECK_EQ(out, 77);
    disk_text("s2b", got, sizeof got);
    CHECK(strcmp(got, "bbbb") == 0);                        /* not truncated */
    CHECK_EQ(rt_file_append(b, y, 0, 4, &out), 0);          /* B itself still works */
    disk_text("s2b", got, sizeof got);
    CHECK(strcmp(got, "bbbbbbbb") == 0);
    rt_host_close(b);
    rt_bytes_free(x); rt_bytes_free(y); rt_bytes_free(r);
}

static void a_second_close_of_a_handle_closes_nothing(void) {
    int64_t a, b, out = 0;
    char got[64];
    rt_bytes x = bytes_of("keep"), y = bytes_of("more");
    CHECK_EQ(rt_file_create(path("s3a"), &a), 0);
    rt_host_close(a);
    CHECK_EQ(rt_file_create(path("s3b"), &b), 0);
    CHECK_EQ(rt_file_append(b, x, 0, 4, &out), 0);
    {
        uint64_t c0 = rt_st_sys[RT_SYS_CLOSE];
        rt_host_close(a);                                   /* the second close of a: a stale handle */
        CHECK(rt_st_sys[RT_SYS_CLOSE] == c0);               /* no close(2) was made */
    }
    CHECK_EQ(rt_file_append(b, y, 0, 4, &out), 0);          /* B is still open and writable */
    CHECK_EQ(out, 4);
    disk_text("s3b", got, sizeof got);
    CHECK(strcmp(got, "keepmore") == 0);
    rt_host_close(b);
    rt_host_close(b);                                       /* and a double close of B itself closes nothing the second time */
    rt_bytes_free(x); rt_bytes_free(y);
}

/* The cause as the C backend computes it (cgen.rs, the `none` match): errno 0 gives the runtime's own answer, Denied (2) for
   file_append and for file_truncate with a non-negative size. */
static int cause_append(int ec) { return ec == 0 ? 2 : rt_os_cause_of(ec); }

static void the_read_only_guard_still_answers_denied_on_an_open_handle(void) {
    int64_t fd, out = 0;
    rt_bytes a = bytes_of("abc");
    int r, e;
    CHECK_EQ(rt_file_create(path("s4"), &fd), 0);
    rt_file_append(fd, a, 0, 3, &out);
    rt_host_close(fd);
    CHECK_EQ(rt_file_open_read(path("s4"), &fd), 0);
    errno = 0; r = rt_file_append(fd, a, 0, 3, &out); e = errno;
    CHECK_EQ(r, 1);
    CHECK_EQ(cause_append(e), 2);                           /* EBADF from the kernel: Denied, not Failed */
    errno = 0; r = rt_file_append(fd, a, 0, 0, &out); e = errno;
    CHECK_EQ(r, 1);
    CHECK_EQ(cause_append(e), 2);
    errno = 0; r = rt_file_truncate(fd, 0); e = errno;
    CHECK_EQ(r, 1);
    CHECK_EQ(cause_append(e), 2);
    rt_host_close(fd);
    rt_bytes_free(a);
}

/* Fills every free descriptor number below RT_MAXFD with /dev/null so the next open gets RT_MAXFD. Returns the numbers it
   took in `taken` (the caller closes them with unfill) or -1 when the host's soft limit forbids a descriptor at RT_MAXFD. */
static int fill_below_maxfd(unsigned char* taken) {
    struct rlimit rl;
    int nul, i;
    if (getrlimit(RLIMIT_NOFILE, &rl) != 0) return -1;
    if (rl.rlim_cur != RLIM_INFINITY && rl.rlim_cur <= (rlim_t)RT_MAXFD) return -1;
    nul = open("/dev/null", O_RDONLY);
    if (nul < 0) return -1;
    memset(taken, 0, RT_MAXFD);
    for (i = 3; i < RT_MAXFD; i++) {
        if (i == nul) continue;
        if (fcntl(i, F_GETFD) >= 0) continue;
        if (dup2(nul, i) == i) taken[i] = 1;
    }
    if (nul < RT_MAXFD) taken[nul] = 1;                     /* the source descriptor is one of the filled numbers */
    else close(nul);
    return 0;
}
static void unfill_below_maxfd(const unsigned char* taken) {
    int i;
    for (i = 0; i < RT_MAXFD; i++) if (taken[i]) close(i);
}

/* Ruling 118.21: a descriptor the kernel gives at or above RT_MAXFD is served as on the base (untagged: the handle is the bare
   descriptor, the generation table has no entry for it, the wait is the poll(2) one: test_reactor.c). The case fills the
   numbers below RT_MAXFD so the next open gets RT_MAXFD; it skips when the soft limit cannot reach it. */
static void a_descriptor_at_or_above_maxfd_is_served_untagged_and_closed_by_its_handle(void) {
    static unsigned char taken[RT_MAXFD];
    int64_t h = -5, out = 0, size = -1;
    int r, e, i;
    uint32_t g_before[4];
    rt_bytes x = bytes_of("abcd");
    if (fill_below_maxfd(taken) != 0) T_SKIP("maxfd: the soft descriptor limit is at most %d (the test needs a descriptor number at RT_MAXFD)", RT_MAXFD);
    for (i = 0; i < 4; i++) g_before[i] = rt_fd_page0[i].gen;
    errno = 0; r = rt_file_create(path("s5"), &h); e = errno;
    CHECK_EQ(r, 0);                                         /* served, not refused */
    CHECK_EQ(e, 0);
    CHECK_EQ(h, RT_MAXFD);                                  /* generation 0 on first use in paged table */
    CHECK_EQ(rt_h_fd(h), RT_MAXFD);
    CHECK(fcntl(RT_MAXFD, F_GETFD) >= 0);
    CHECK_EQ(rt_file_append(h, x, 0, 4, &out), 0);
    CHECK_EQ(out, 4);
    CHECK_EQ(rt_file_size(h, &size), 0);
    CHECK_EQ(size, 4);
    CHECK_EQ(rt_h_fd(h + ((int64_t)1 << 32)), -1);          /* wrong high half on RT_MAXFD is refused */
    rt_host_close(h);
    CHECK(fcntl(RT_MAXFD, F_GETFD) < 0);                    /* closed by its handle, once, not leaked */
    for (i = 0; i < 4; i++) CHECK_EQ(rt_fd_page0[i].gen, g_before[i]);   /* page 0 entries untouched */
    CHECK_EQ(rt_file_open(path("s5"), &h), 0);
    CHECK_EQ(rt_h_fd(h), RT_MAXFD);                         /* the number again (lane 491: with its next count in the high half) */
    CHECK_EQ(rt_file_size(h, &size), 0);
    CHECK_EQ(size, 4);
    rt_host_close(h);
    CHECK_EQ(rt_file_open_read(path("s5"), &h), 0);
    CHECK_EQ(rt_h_fd(h), RT_MAXFD);
    CHECK_EQ(rt_file_size(h, &size), 0);
    rt_host_close(h);
    CHECK(fcntl(RT_MAXFD, F_GETFD) < 0);
    unfill_below_maxfd(taken);
    rt_bytes_free(x);
}

/* Ruling 118.21: the generation is the high 32 bits of the handle. A handle of a small number whose high half is not the number's
   current count is stale; a non-zero high half on a low half at or above RT_MAXFD is no handle; neither makes a system call. */
static void a_handle_keeps_its_generation_in_the_high_half_and_a_wrong_half_is_refused_without_a_system_call(void) {
    int64_t a, b, out = 77;
    int fd;
    uint32_t g;
    rt_bytes x = bytes_of("zz");
    CHECK_EQ(rt_file_create(path("e1"), &a), 0);
    fd = rt_h_fd(a);
    CHECK(fd >= 0 && fd < RT_MAXFD);
    g = rt_fd_at(fd)->gen;
    CHECK_EQ(a, ((int64_t)g << 32) | fd);                   /* the encoding: generation in the high half, descriptor in the low half */
    rt_host_close(a);
    CHECK_EQ(rt_fd_at(fd)->gen, g + 1u);
    CHECK_EQ(rt_file_create(path("e1"), &b), 0);
    CHECK_EQ(b, ((int64_t)(g + 1u) << 32) | fd);            /* the number came back with the next count */
    CHECK_EQ(rt_h_fd(b), fd);
    STALE_FAILS(rt_file_size(a, &out));                     /* the old half */
    STALE_FAILS(rt_file_append(a, x, 0, 2, &out));
    STALE_FAILS(rt_file_size(((int64_t)(g + 2u) << 32) | fd, &out));   /* a half from the future */
    STALE_FAILS(rt_file_size(((int64_t)0x7fffffff << 32) | fd, &out));
    STALE_FAILS(rt_file_size(((int64_t)1 << 32) | RT_MAXFD, &out));    /* high half set, low half at RT_MAXFD */
    STALE_FAILS(rt_file_size(((int64_t)3 << 32) | (RT_MAXFD + 100), &out));
    STALE_FAILS(rt_file_size(((int64_t)(g + 1u) << 32) | 0x80000000LL, &out));   /* a low half that is no descriptor */
    STALE_FAILS(rt_file_size(a | (int64_t)INT64_MIN, &out));                     /* the sign bit */
    CHECK_EQ(out, 77);
    CHECK_EQ(rt_file_size(b, &out), 0);                     /* the live handle still works */
    CHECK_EQ(out, 0);
    rt_host_close(b);
    rt_bytes_free(x);
}

/* Lane 487, validator notes S2 and S4: the count is a uint32 (a narrower table would pass the cases above), a handle above the
   int range works, the count wraps to 0 at 2^32, and the unwind of a dead task closes a live queued handle once and a stale one not at all. */
static void a_number_closed_many_times_keeps_every_older_handle_stale_and_the_count_wraps(void) {
    int64_t first, h, h3, out = 0;
    int fd, i;
    uint32_t g0;
    rt_bytes x = bytes_of("abcd");
    CHECK_EQ(rt_file_create(path("w1"), &first), 0);
    fd = rt_h_fd(first);
    CHECK(fd >= 0);
    rt_host_close(first);
    g0 = rt_fd_at(fd)->gen;                                 /* earlier tests closed this number too */
    for (i = 0; i < 70000; i++) {                           /* the number comes back each time: more closes than a byte or a short holds */
        CHECK_EQ(rt_file_open(path("w1"), &h), 0);
        CHECK_EQ(rt_h_fd(h), fd);
        CHECK(h != first);
        rt_host_close(h);
        if ((i & 8191) == 0) CHECK_EQ(rt_h_fd(first), -1);
    }
    CHECK_EQ(rt_fd_at(fd)->gen, g0 + 70000u);
    CHECK_EQ(rt_h_fd(first), -1);
    rt_fd_at(fd)->gen = 0x7FFFFFFFu;                        /* the top of the 31-bit count */
    CHECK_EQ(rt_file_open(path("w1"), &h), 0);
    CHECK_EQ(rt_h_fd(h), fd);
    CHECK(h > 2147483647LL);                                /* a handle above the int range */
    CHECK_EQ(rt_file_append(h, x, 0, 4, &out), 0);
    CHECK_EQ(out, 4);
    rt_host_close(h);                                       /* the count wraps to 0 */
    CHECK_EQ(rt_fd_at(fd)->gen, 0u);
    CHECK_EQ(rt_h_fd(h), -1);
    CHECK_EQ(rt_file_open(path("w1"), &h3), 0);
    CHECK_EQ(h3, fd);                                       /* the bare number again */
    CHECK_EQ(rt_h_fd(-1), -1);
    CHECK_EQ(rt_h_fd(INT64_MIN), -1);
    CHECK_EQ(rt_h_fd(INT64_MAX), -1);
    CHECK_EQ(rt_h_fd((int64_t)RT_MAXFD * 4294967296LL + fd), -1);
    rt_host_close(h3);
    rt_bytes_free(x);
}

static rt_uwq* uw_entry(int64_t handle) {
    rt_uwq* q = (rt_uwq*)rt_alloc(sizeof(rt_uwq));
    int64_t* v = (int64_t*)rt_alloc(2 * sizeof(int64_t));
    v[0] = handle;
    v[1] = 1;
    memset(q, 0, sizeof *q);
    q->val = v;
    q->fname = "";                                          /* a host resource: no on_unwind, the descriptor is closed */
    q->tname = "";
    return q;
}
static void the_unwind_of_a_dead_task_closes_a_live_handle_once_and_a_stale_one_not_at_all(void) {
    int64_t h, h2;
    int fd;
    rt_task* t = rt_tasks[0];
    CHECK_EQ(rt_file_create(path("u1"), &h), 0);
    fd = rt_h_fd(h);
    t->uwq_head = t->uwq_tail = uw_entry(h);
    CHECK_EQ(rt_next_unwind(t), 0);
    CHECK(fcntl(fd, F_GETFD) < 0);                          /* closed */
    CHECK_EQ(rt_h_fd(h), -1);
    CHECK_EQ(rt_file_create(path("u2"), &h2), 0);
    CHECK_EQ(rt_h_fd(h2), fd);                              /* the number is another file's now */
    t->uwq_head = t->uwq_tail = uw_entry(h);                /* the dead task still holds the old handle */
    CHECK_EQ(rt_next_unwind(t), 0);
    CHECK(fcntl(fd, F_GETFD) >= 0);                         /* the other file stays open */
    CHECK_EQ(rt_h_fd(h2), fd);
    rt_host_close(h2);
}

/* ---- Paged descriptor table (B-2398): descriptors at or above RT_MAXFD live in lazily allocated 4096-entry pages
   with full 31-bit generation tracking, stale-handle refusal, and zero poll(2) cliff. ---- */
#define BIG_OR_SKIP(taken) do { if (fill_below_maxfd(taken) != 0) \
    T_SKIP("maxfd: the soft descriptor limit is at most %d (the test needs a descriptor number at RT_MAXFD)", RT_MAXFD); } while (0)
/* The generation a handle carries (its high half). */
static uint32_t gen_of(int64_t h) { return (uint32_t)((uint64_t)h >> 32); }

static void a_closed_big_handle_that_was_not_reused_fails_with_cause_failed_and_no_system_call(void) {
    static unsigned char taken[RT_MAXFD];
    int64_t a, out = 77;
    int fd;
    rt_bytes x = bytes_of("AAAA"), r = rt_bytes_with_cap(16);
    BIG_OR_SKIP(taken);
    CHECK_EQ(rt_file_create(path("g1"), &a), 0);
    fd = rt_h_fd(a);
    CHECK(fd >= RT_MAXFD);
    rt_host_close(a);
    CHECK(fcntl(fd, F_GETFD) < 0);                          /* the number is free: nobody took it */
    STALE_FAILS(rt_file_append(a, x, 0, 4, &out));          /* the base answered EBADF from the kernel: Denied, after a system call */
    STALE_FAILS(rt_file_append(a, x, 0, 0, &out));
    STALE_FAILS(rt_file_read_at(a, 0, &r, 0, 4, &out));
    STALE_FAILS(rt_file_sync(a));
    STALE_FAILS(rt_file_size(a, &out));
    STALE_FAILS(rt_file_truncate(a, 0));
    STALE_FAILS(rt_file_truncate(a, -1));
    CHECK_EQ(rt_h_fd(a), -1);
    {
        uint64_t c0 = rt_st_sys[RT_SYS_CLOSE];
        rt_host_close(a);                                   /* a second close: nothing */
        CHECK(rt_st_sys[RT_SYS_CLOSE] == c0);
    }
    CHECK_EQ(out, 77);
    CHECK_EQ(r.n, 0);
    unfill_below_maxfd(taken);
    rt_bytes_free(x); rt_bytes_free(r);
}

static void a_stale_big_handle_never_reaches_the_file_that_took_its_number(void) {
    static unsigned char taken[RT_MAXFD];
    int64_t a, b, out = 77, size = -1;
    int fd, e, rc;
    char got[64];
    rt_bytes x = bytes_of("AAAA"), y = bytes_of("bbbb"), r = rt_bytes_with_cap(16);
    BIG_OR_SKIP(taken);
    CHECK_EQ(rt_file_create(path("g2a"), &a), 0);
    fd = rt_h_fd(a);
    CHECK(fd >= RT_MAXFD);
    rt_host_close(a);
    CHECK_EQ(rt_file_create(path("g2b"), &b), 0);           /* the kernel gives the same number to file B */
    CHECK_EQ(rt_h_fd(b), fd);
    CHECK_EQ(rt_file_append(b, y, 0, 4, &out), 0);
    out = 77;
    {
        uint64_t s0 = sys_total();
        errno = 0; rc = rt_file_append(a, x, 0, 4, &out); e = errno;
        disk_text("g2b", got, sizeof got);
        printf("     file B after an append through the stale big handle: \"%s\" (return %d)\n", got, rc);
        CHECK(strcmp(got, "bbbb") == 0);                    /* the base wrote AAAA into B */
        CHECK_EQ(rc, 1);
        CHECK_EQ(rt_os_cause_of(e), 0);
        CHECK(sys_total() == s0);
    }
    CHECK(b != a);
    CHECK_EQ(gen_of(b), gen_of(a) + 1u);                    /* one more close of the number */
    STALE_FAILS(rt_file_append(a, x, 0, 4, &out));
    STALE_FAILS(rt_file_read_at(a, 0, &r, 0, 4, &out));
    CHECK_EQ(r.n, 0);                                       /* B's bytes were not read through the stale handle */
    STALE_FAILS(rt_file_sync(a));
    STALE_FAILS(rt_file_size(a, &out));
    STALE_FAILS(rt_file_truncate(a, 0));
    CHECK_EQ(out, 77);
    disk_text("g2b", got, sizeof got);
    CHECK(strcmp(got, "bbbb") == 0);                        /* B's size and bytes did not change */
    CHECK_EQ(rt_file_size(b, &size), 0);
    CHECK_EQ(size, 4);
    rt_host_close(b);
    CHECK_EQ(rt_file_open_read(path("g2b"), &b), 0);        /* the read-only guard on a big number: still Denied */
    CHECK_EQ(rt_h_fd(b), fd);
    errno = 0; rc = rt_file_append(b, x, 0, 4, &out); e = errno;
    CHECK_EQ(rc, 1);
    CHECK_EQ(cause_append(e), 2);
    STALE_FAILS(rt_file_append(a, x, 0, 4, &out));          /* and the older handle is still stale */
    rt_host_close(b);
    unfill_below_maxfd(taken);
    rt_bytes_free(x); rt_bytes_free(y); rt_bytes_free(r);
}

static void a_second_close_of_a_big_handle_closes_nothing(void) {
    static unsigned char taken[RT_MAXFD];
    int64_t a, b, out = 0;
    int fd;
    char got[64];
    rt_bytes x = bytes_of("keep"), y = bytes_of("more");
    BIG_OR_SKIP(taken);
    CHECK_EQ(rt_file_create(path("g3a"), &a), 0);
    fd = rt_h_fd(a);
    CHECK(fd >= RT_MAXFD);
    rt_host_close(a);
    CHECK_EQ(rt_file_create(path("g3b"), &b), 0);
    CHECK_EQ(rt_h_fd(b), fd);
    CHECK_EQ(rt_file_append(b, x, 0, 4, &out), 0);
    {
        uint64_t c0 = rt_st_sys[RT_SYS_CLOSE];
        rt_host_close(a);                                   /* the second close of a: the base closed B here */
        CHECK(rt_st_sys[RT_SYS_CLOSE] == c0);
    }
    CHECK(fcntl(fd, F_GETFD) >= 0);
    CHECK_EQ(rt_file_append(b, y, 0, 4, &out), 0);          /* B is still open and writable */
    CHECK_EQ(out, 4);
    disk_text("g3b", got, sizeof got);
    CHECK(strcmp(got, "keepmore") == 0);
    rt_host_close(b);
    {
        uint64_t c0 = rt_st_sys[RT_SYS_CLOSE];
        rt_host_close(b);                                   /* a double close of B itself: nothing the second time */
        CHECK(rt_st_sys[RT_SYS_CLOSE] == c0);
    }
    unfill_below_maxfd(taken);
    rt_bytes_free(x); rt_bytes_free(y);
}

/* The 31-bit count of a big number wraps to 0 as a small one does (ruling 118.21): the next handle is the bare number again. */
static void the_count_of_a_big_number_wraps_and_the_older_handle_is_stale(void) {
    static unsigned char taken[RT_MAXFD];
    int64_t a, h, h3, out = 0;
    int fd;
    rt_bytes x = bytes_of("abcd");
    BIG_OR_SKIP(taken);
    CHECK_EQ(rt_file_create(path("g4"), &a), 0);
    fd = rt_h_fd(a);
    CHECK(fd >= RT_MAXFD);
    rt_host_close(a);
    rt_fd_at(fd)->gen = 0x7FFFFFFFu;                        /* the top of the 31-bit count */
    CHECK_EQ(rt_file_open(path("g4"), &h), 0);
    CHECK_EQ(h, ((int64_t)0x7FFFFFFF << 32) | fd);
    CHECK_EQ(rt_h_fd(h), fd);
    CHECK_EQ(rt_file_append(h, x, 0, 4, &out), 0);
    CHECK_EQ(out, 4);
    rt_host_close(h);                                       /* the count wraps to 0 */
    CHECK_EQ(rt_h_fd(h), -1);
    CHECK_EQ(rt_file_open(path("g4"), &h3), 0);
    CHECK_EQ(h3, fd);                                       /* the bare number again */
    STALE_FAILS(rt_file_size(h, &out));
    rt_host_close(h3);
    unfill_below_maxfd(taken);
    rt_bytes_free(x);
}

/* Two big numbers closed and taken back in the opposite order: each count is its own number's. */
static void two_big_numbers_closed_and_reused_in_the_opposite_order_keep_their_own_counts(void) {
    static unsigned char taken[RT_MAXFD];
    int64_t a, b, c, d, out = 77;
    int fa, fb;
    char got[64];
    rt_bytes x = bytes_of("XX"), cc = bytes_of("cc"), dd = bytes_of("dd");
    BIG_OR_SKIP(taken);
    CHECK_EQ(rt_file_create(path("g5a"), &a), 0);
    CHECK_EQ(rt_file_create(path("g5b"), &b), 0);
    fa = rt_h_fd(a); fb = rt_h_fd(b);
    CHECK(fa >= RT_MAXFD && fb == fa + 1);
    rt_host_close(b);                                       /* the higher number first */
    rt_host_close(a);
    CHECK_EQ(rt_file_create(path("g5c"), &c), 0);           /* the lowest free number: a's */
    CHECK_EQ(rt_file_create(path("g5d"), &d), 0);           /* then b's */
    CHECK_EQ(rt_h_fd(c), fa);
    CHECK_EQ(rt_h_fd(d), fb);
    CHECK_EQ(gen_of(c), gen_of(a) + 1u);
    CHECK_EQ(gen_of(d), gen_of(b) + 1u);
    CHECK_EQ(rt_file_append(c, cc, 0, 2, &out), 0);
    CHECK_EQ(rt_file_append(d, dd, 0, 2, &out), 0);
    out = 77;
    STALE_FAILS(rt_file_append(a, x, 0, 2, &out));
    STALE_FAILS(rt_file_append(b, x, 0, 2, &out));
    STALE_FAILS(rt_file_truncate(a, 0));
    STALE_FAILS(rt_file_truncate(b, 0));
    disk_text("g5c", got, sizeof got);
    CHECK(strcmp(got, "cc") == 0);
    disk_text("g5d", got, sizeof got);
    CHECK(strcmp(got, "dd") == 0);
    rt_host_close(d);                                       /* closing one number leaves the other's handle live */
    CHECK_EQ(rt_h_fd(d), -1);
    CHECK_EQ(rt_h_fd(c), fa);
    CHECK_EQ(rt_file_size(c, &out), 0);
    CHECK_EQ(out, 2);
    rt_host_close(c);
    unfill_below_maxfd(taken);
    rt_bytes_free(x); rt_bytes_free(cc); rt_bytes_free(dd);
}

/* 40 distinct big numbers closed: the table grows past its first capacity (at least twice) and keeps every count. */
static void forty_closed_big_numbers_grow_the_table_and_every_old_handle_stays_stale(void) {
    static unsigned char taken[RT_MAXFD];
    int64_t h[40], h2[40], out = 77;
    int i;
    BIG_OR_SKIP(taken);
    for (i = 0; i < 40; i++) {
        CHECK_EQ(rt_file_create(path("g6"), &h[i]), 0);
        CHECK_EQ(rt_h_fd(h[i]), RT_MAXFD + i);
    }
    for (i = 0; i < 40; i++) rt_host_close(h[i]);
    for (i = 0; i < 40; i++) {
        CHECK_EQ(rt_h_fd(h[i]), -1);
        STALE_FAILS(rt_file_size(h[i], &out));
    }
    for (i = 0; i < 40; i++) {
        CHECK_EQ(rt_file_open(path("g6"), &h2[i]), 0);
        CHECK_EQ(rt_h_fd(h2[i]), RT_MAXFD + i);
        CHECK_EQ(gen_of(h2[i]), gen_of(h[i]) + 1u);
    }
    for (i = 0; i < 40; i++) {
        STALE_FAILS(rt_file_size(h[i], &out));
        CHECK_EQ(rt_file_size(h2[i], &out), 0);
    }
    for (i = 0; i < 40; i++) rt_host_close(h2[i]);
    for (i = 0; i < 40; i++) CHECK_EQ(rt_h_fd(h2[i]), -1);
    unfill_below_maxfd(taken);
}

static void file_writev_batches_parts_and_enforces_readonly_and_stale(void) {
    int64_t f = -1, out = -1, sz = -1;
    rt_bytes parts[1100];
    rt_bytes empty = rt_bytes_new(0);
    rt_bytes r = rt_bytes_with_cap(4096);
    int i;
    CHECK_EQ(rt_file_create(path("wv1"), &f), 0);
    CHECK_EQ(rt_file_writev(f, NULL, 0, &out), 0);
    CHECK_EQ(out, 0);
    for (i = 0; i < 1100; i++) {
        if ((i % 7) == 0) {
            parts[i] = rt_bytes_new(0);
        } else {
            parts[i] = rt_bytes_new(3);
            parts[i].p[0] = (uint8_t)('a' + (i % 26));
            parts[i].p[1] = (uint8_t)('0' + (i % 10));
            parts[i].p[2] = '\n';
        }
    }
    CHECK_EQ(rt_file_writev(f, parts, 1100, &out), 0);
    CHECK_EQ(rt_file_size(f, &sz), 0);
    CHECK_EQ(out, sz);
    CHECK(sz > 2800);
    CHECK_EQ(rt_file_read_at(f, 0, &r, 0, sz, &out), 0);
    CHECK_EQ(out, sz);
    {
        int64_t off = 0;
        for (i = 0; i < 1100; i++) {
            if (parts[i].n > 0) {
                CHECK(memcmp(r.p + off, parts[i].p, (size_t)parts[i].n) == 0);
                off += parts[i].n;
            }
        }
        CHECK_EQ(off, sz);
    }
    rt_host_close(f);
    STALE_FAILS(rt_file_writev(f, parts, 2, &out));
    CHECK_EQ(rt_file_open_read(path("wv1"), &f), 0);
    CHECK_EQ(rt_file_writev(f, &empty, 1, &out), 1); /* read-only empty write refused */
    CHECK_EQ(rt_file_writev(f, parts, 2, &out), 1);
    rt_host_close(f);
    for (i = 0; i < 1100; i++) rt_bytes_free(parts[i]);
    rt_bytes_free(empty);
    rt_bytes_free(r);
}

static void descriptor_past_cap_is_refused_cleanly_on_file_open(void) {
    int64_t f = -7;
    int orig = rt_fd_cap_get();
    rt_fd_set_cap_for_test(3); /* only 0, 1, 2 allowed: next open returns fd >= 3 */
    errno = 0;
    CHECK_EQ(rt_file_create(path("cap_fail"), &f), 1);
    CHECK_EQ(rt_os_cause_of(errno), 0); /* Failed */
    CHECK_EQ(f, -7);
    rt_fd_set_cap_for_test(orig);
}

int main(void) {
    t_init();
    CHECK(mkdtemp(dir) != NULL);
    RUN(create_append_read_size);
    RUN(open_keeps_the_contents_and_create_empties_them);
    RUN(read_only_files_refuse_writes_and_missing_ones_fail);
    RUN(parse_int_classifies_its_errors);
    RUN(int_str_writes_decimal_digits);
    RUN(arguments_skip_the_program_name_and_default_to_empty);
    RUN(dir_create_makes_parents_and_accepts_an_existing_directory);
    RUN(dir_create_fails_on_a_file_and_on_bad_paths);
    RUN(name_cmp_is_bytewise_with_the_shorter_prefix_first);
    RUN(dir_sync_flushes_a_directory_and_fails_when_it_is_missing);
    RUN(unlink_removes_a_file_and_an_open_descriptor_keeps_its_bytes);
    RUN(mtime_of_a_fresh_file_is_now_in_milliseconds);
    RUN(dir_list_is_bytewise_sorted_and_length_prefixed);
    RUN(dir_list_of_an_empty_directory_is_empty_and_a_missing_one_fails);
    RUN(parent_of_a_path_is_the_text_before_the_last_slash);
    RUN(dir_lock_refuses_a_second_holder_until_the_first_closes);
    RUN(file_rename_replaces_the_target_and_keeps_an_open_descriptor_on_the_file);
    RUN(file_rename_across_directories_is_refused_before_any_call);
    RUN(file_replace_writes_the_bytes_whole_and_leaves_no_temporary_file);
    RUN(stale_handle_of_a_closed_file_fails_with_cause_failed_and_no_system_call);
    RUN(a_stale_handle_never_reaches_the_file_that_took_its_descriptor_number);
    RUN(a_second_close_of_a_handle_closes_nothing);
    RUN(the_read_only_guard_still_answers_denied_on_an_open_handle);
    RUN(a_descriptor_at_or_above_maxfd_is_served_untagged_and_closed_by_its_handle);
    RUN(a_handle_keeps_its_generation_in_the_high_half_and_a_wrong_half_is_refused_without_a_system_call);
    RUN(a_number_closed_many_times_keeps_every_older_handle_stale_and_the_count_wraps);
    RUN(the_unwind_of_a_dead_task_closes_a_live_handle_once_and_a_stale_one_not_at_all);
    RUN(a_closed_big_handle_that_was_not_reused_fails_with_cause_failed_and_no_system_call);
    RUN(a_stale_big_handle_never_reaches_the_file_that_took_its_number);
    RUN(a_second_close_of_a_big_handle_closes_nothing);
    RUN(the_count_of_a_big_number_wraps_and_the_older_handle_is_stale);
    RUN(two_big_numbers_closed_and_reused_in_the_opposite_order_keep_their_own_counts);
    RUN(forty_closed_big_numbers_grow_the_table_and_every_old_handle_stays_stale);
    RUN(file_writev_batches_parts_and_enforces_readonly_and_stale);
    RUN(descriptor_past_cap_is_refused_cleanly_on_file_open);
    { char cmd[400]; snprintf(cmd, sizeof cmd, "rm -rf %s", dir); if (system(cmd) != 0) { /* leave it */ } }
    T_DONE();
}
