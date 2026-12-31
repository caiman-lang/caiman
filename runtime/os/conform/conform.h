#ifndef CAIMAN_RUNTIME_OS_CONFORM_H
#define CAIMAN_RUNTIME_OS_CONFORM_H

#include "../portable/features.h"
#include "../portable/index.h"

#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#if defined(__APPLE__)
#define CF_FD_DIR "/dev/fd"
#else
#define CF_FD_DIR "/proc/self/fd"
#endif

#if defined(__GNUC__) || defined(__clang__)
#define CF_UNUSED __attribute__((unused))
#else
#define CF_UNUSED
#endif

CF_UNUSED static int cf_checks = 0;
CF_UNUSED static int cf_tests = 0;
CF_UNUSED static int cf_skips = 0;

#define CF_CHECK(c) do { \
    cf_checks++; \
    if (!(c)) { \
        fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #c); \
        exit(1); \
    } \
} while (0)

#define CF_CHECK_EQ(a, b) do { \
    long long cf_a_ = (long long)(a); \
    long long cf_b_ = (long long)(b); \
    cf_checks++; \
    if (cf_a_ != cf_b_) { \
        fprintf(stderr, "FAIL %s:%d: %s == %s (%lld vs %lld)\n", \
                __FILE__, __LINE__, #a, #b, cf_a_, cf_b_); \
        exit(1); \
    } \
} while (0)

#define CF_SKIP(...) do { \
    cf_skips++; \
    printf("SKIP: " __VA_ARGS__); \
    printf("\n"); \
    fflush(stdout); \
    return; \
} while (0)

#define CF_RUN(f) do { \
    int cf_sk0_ = cf_skips; \
    cf_tests++; \
    f(); \
    if (cf_skips > cf_sk0_) printf("skip %s\n", #f); \
    else printf("ok   %s\n", #f); \
    fflush(stdout); \
} while (0)

#define CF_DONE() do { \
    if (cf_skips > 0) { \
        printf("SKIP %s: %d tests, %d skipped, %d checks\n", __FILE__, cf_tests, cf_skips, cf_checks); \
        return 77; \
    } \
    printf("PASS %s: %d tests, %d checks\n", __FILE__, cf_tests, cf_checks); \
    return 0; \
} while (0)

static inline const char*
cf_err_name(rt_os_err e) {
    switch (e) {
    case RT_OS_OK:              return "RT_OS_OK";
    case RT_OS_ERR_AGAIN:       return "RT_OS_ERR_AGAIN";
    case RT_OS_ERR_INTR:        return "RT_OS_ERR_INTR";
    case RT_OS_ERR_INPROGRESS:  return "RT_OS_ERR_INPROGRESS";
    case RT_OS_ERR_CANCELED:    return "RT_OS_ERR_CANCELED";
    case RT_OS_ERR_NOTSUP:      return "RT_OS_ERR_NOTSUP";
    case RT_OS_ERR_NOT_FOUND:   return "RT_OS_ERR_NOT_FOUND";
    case RT_OS_ERR_DENIED:      return "RT_OS_ERR_DENIED";
    case RT_OS_ERR_CLOSED:      return "RT_OS_ERR_CLOSED";
    case RT_OS_ERR_TIMED_OUT:   return "RT_OS_ERR_TIMED_OUT";
    case RT_OS_ERR_STALE:       return "RT_OS_ERR_STALE";
    case RT_OS_ERR_EXIST:       return "RT_OS_ERR_EXIST";
    case RT_OS_ERR_ISDIR:       return "RT_OS_ERR_ISDIR";
    case RT_OS_ERR_BUSY:        return "RT_OS_ERR_BUSY";
    case RT_OS_ERR_ADDRINUSE:   return "RT_OS_ERR_ADDRINUSE";
    case RT_OS_ERR_CONNREFUSED: return "RT_OS_ERR_CONNREFUSED";
    case RT_OS_ERR_NAMETOOLONG: return "RT_OS_ERR_NAMETOOLONG";
    case RT_OS_ERR_INVALID:     return "RT_OS_ERR_INVALID";
    case RT_OS_ERR_NOMEM:       return "RT_OS_ERR_NOMEM";
    case RT_OS_ERR_IO:          return "RT_OS_ERR_IO";
    default:                    return "RT_OS_ERR_UNKNOWN";
    }
}

static inline const char*
cf_op_kind_name(uint8_t kind) {
    switch (kind) {
    case RT_OS_OP_NONE:       return "NONE";
    case RT_OS_OP_ACCEPT:     return "ACCEPT";
    case RT_OS_OP_CONNECT:    return "CONNECT";
    case RT_OS_OP_RECV:       return "RECV";
    case RT_OS_OP_SEND:       return "SEND";
    case RT_OS_OP_SENDFILE:   return "SENDFILE";
    case RT_OS_OP_PREAD:      return "PREAD";
    case RT_OS_OP_PWRITE:     return "PWRITE";
    case RT_OS_OP_FSYNC:      return "FSYNC";
    case RT_OS_OP_TIMER:      return "TIMER";
    case RT_OS_OP_STDIN_READ: return "STDIN_READ";
    default:                  return "UNKNOWN";
    }
}

/* ---- Symbolic handle & port mapping ---- */

typedef struct cf_sym_entry {
    rt_os_handle h;
    uint32_t     id;
    uint16_t     port;
} cf_sym_entry;

typedef struct cf_sym_tab {
    cf_sym_entry* items;
    uint32_t      len;
    uint32_t      cap;
    uint32_t      next_id;
} cf_sym_tab;

static inline void
cf_sym_init(cf_sym_tab* tab) {
    memset(tab, 0, sizeof(*tab));
}

static inline void
cf_sym_destroy(cf_sym_tab* tab) {
    free(tab->items);
    memset(tab, 0, sizeof(*tab));
}

static inline uint32_t
cf_sym_register(cf_sym_tab* tab, rt_os_handle h) {
    uint32_t i;
    if (h == RT_OS_INVALID_HANDLE) return UINT32_MAX;
    for (i = 0u; i < tab->len; i++) {
        if (tab->items[i].h == h) return tab->items[i].id;
    }
    if (tab->len >= tab->cap) {
        uint32_t nc = tab->cap > 0u ? tab->cap * 2u : 32u;
        cf_sym_entry* grown = (cf_sym_entry*)realloc(tab->items, (size_t)nc * sizeof(cf_sym_entry));
        CF_CHECK(grown != NULL);
        tab->items = grown;
        tab->cap = nc;
    }
    {
        uint32_t id = tab->next_id++;
        tab->items[tab->len].h = h;
        tab->items[tab->len].id = id;
        tab->items[tab->len].port = 0u;
        tab->len++;
        return id;
    }
}

static inline void
cf_sym_set_port(cf_sym_tab* tab, rt_os_handle h, uint16_t port) {
    uint32_t i;
    (void)cf_sym_register(tab, h);
    for (i = 0u; i < tab->len; i++) {
        if (tab->items[i].h == h) {
            tab->items[i].port = port;
            return;
        }
    }
}

static inline void
cf_sym_name(const cf_sym_tab* tab, rt_os_handle h, char* out, size_t out_sz) {
    uint32_t i;
    if (h == RT_OS_INVALID_HANDLE) {
        snprintf(out, out_sz, "NONE");
        return;
    }
    for (i = 0u; i < tab->len; i++) {
        if (tab->items[i].h == h) {
            snprintf(out, out_sz, "H%u", tab->items[i].id);
            return;
        }
    }
    snprintf(out, out_sz, "H?");
}

static inline void
cf_sym_port_name(const cf_sym_tab* tab, uint16_t port, char* out, size_t out_sz) {
    uint32_t i;
    for (i = 0u; i < tab->len; i++) {
        if (tab->items[i].port == port && port != 0u) {
            snprintf(out, out_sz, "PORT(H%u)", tab->items[i].id);
            return;
        }
    }
    snprintf(out, out_sz, "%u", (unsigned)port);
}

/* ---- Normalized trace recorder ---- */

typedef struct cf_trace {
    char*  data;
    size_t len;
    size_t cap;
} cf_trace;

typedef struct cf_cqe_item {
    rt_os_cqe cqe;
    uint8_t   op_kind;
    char      norm_res[32];
} cf_cqe_item;

static inline void
cf_trace_init(cf_trace* tr) {
    memset(tr, 0, sizeof(*tr));
}

static inline void
cf_trace_destroy(cf_trace* tr) {
    free(tr->data);
    memset(tr, 0, sizeof(*tr));
}

static inline void
cf_trace_append(cf_trace* tr, const char* s, size_t n) {
    if (tr->len + n + 1u > tr->cap) {
        size_t nc = tr->cap > 0u ? tr->cap : 4096u;
        char* grown;
        while (nc < tr->len + n + 1u) nc *= 2u;
        grown = (char*)realloc(tr->data, nc);
        CF_CHECK(grown != NULL);
        tr->data = grown;
        tr->cap = nc;
    }
    memcpy(tr->data + tr->len, s, n);
    tr->len += n;
    tr->data[tr->len] = '\0';
}

static inline void
cf_trace_step(cf_trace* tr, const cf_sym_tab* sym, uint32_t seq, const char* op_name, rt_os_handle h, int64_t norm_res, rt_os_err err) {
    char hbuf[32];
    char line[256];
    int n;
    cf_sym_name(sym, h, hbuf, sizeof(hbuf));
    n = snprintf(line, sizeof(line), "STEP %u %s h=%s res=%lld err=%s\n",
                 seq, op_name, hbuf, (long long)norm_res, cf_err_name(err));
    CF_CHECK(n > 0 && (size_t)n < sizeof(line));
    cf_trace_append(tr, line, (size_t)n);
}

static inline int
cf_cqe_cmp(const void* a, const void* b) {
    const cf_cqe_item* ca = (const cf_cqe_item*)a;
    const cf_cqe_item* cb = (const cf_cqe_item*)b;
    if (ca->cqe.user_data < cb->cqe.user_data) return -1;
    if (ca->cqe.user_data > cb->cqe.user_data) return 1;
    if (ca->op_kind < cb->op_kind) return -1;
    if (ca->op_kind > cb->op_kind) return 1;
    return 0;
}

static inline void
cf_trace_wait(cf_trace* tr, uint32_t seq, cf_cqe_item* items, int count) {
    char line[256];
    int i, n;
    n = snprintf(line, sizeof(line), "WAIT %u count=%d\n", seq, count);
    CF_CHECK(n > 0 && (size_t)n < sizeof(line));
    cf_trace_append(tr, line, (size_t)n);
    if (count > 1) {
        qsort(items, (size_t)count, sizeof(cf_cqe_item), cf_cqe_cmp);
    }
    for (i = 0; i < count; i++) {
        n = snprintf(line, sizeof(line), "  CQE ud=%llu op=%s res=%s err=%s flags=0x%x\n",
                     (unsigned long long)items[i].cqe.user_data,
                     cf_op_kind_name(items[i].op_kind),
                     items[i].norm_res,
                     cf_err_name(items[i].cqe.err_code),
                     (unsigned)items[i].cqe.flags);
        CF_CHECK(n > 0 && (size_t)n < sizeof(line));
        cf_trace_append(tr, line, (size_t)n);
    }
}

/* ---- Open FD snapshot & teardown checks ---- */

static inline int
cf_count_open_fds(void) {
    DIR* d = opendir(CF_FD_DIR);
    struct dirent* e;
    int dfd;
    int count = 0;
    if (d == NULL) return -1;
    dfd = dirfd(d);
    while ((e = readdir(d)) != NULL) {
        char* end = NULL;
        long fd;
        if (strcmp(e->d_name, ".") == 0 || strcmp(e->d_name, "..") == 0) continue;
        fd = strtol(e->d_name, &end, 10);
        if (end != NULL && *end == '\0' && fd == (long)dfd) continue;
        count++;
    }
    (void)closedir(d);
    return count;
}

static inline void
cf_teardown_ring(rt_os_ring* ring, int baseline_fds) {
    int after_fds;
    CF_CHECK_EQ(rt_os_slots.open_count, 0u);
    rt_os_ring_destroy(ring);
    CF_CHECK_EQ(rt_os_slots.open_count, 0u);
    after_fds = cf_count_open_fds();
    CF_CHECK(after_fds >= 0);
    CF_CHECK_EQ(after_fds, baseline_fds);
}

/* ---- Temp directory helpers ---- */

static inline void
cf_mk_tmpdir(char* out, size_t out_sz, const char* prefix) {
    int n = snprintf(out, out_sz, "/tmp/%s_XXXXXX", prefix);
    CF_CHECK(n > 0 && (size_t)n < out_sz);
    CF_CHECK(mkdtemp(out) != NULL);
}

static inline void
cf_rm_rf(const char* path) {
    struct stat st;
    DIR* d;
    struct dirent* e;
    if (lstat(path, &st) != 0) return;
    if (!S_ISDIR(st.st_mode)) {
        (void)unlink(path);
        return;
    }
    d = opendir(path);
    if (d != NULL) {
        size_t plen = strlen(path);
        while ((e = readdir(d)) != NULL) {
            size_t nlen;
            char* sub;
            if (strcmp(e->d_name, ".") == 0 || strcmp(e->d_name, "..") == 0) continue;
            nlen = strlen(e->d_name);
            sub = (char*)malloc(plen + nlen + 2u);
            if (sub != NULL) {
                memcpy(sub, path, plen);
                sub[plen] = '/';
                memcpy(sub + plen + 1u, e->d_name, nlen + 1u);
                cf_rm_rf(sub);
                free(sub);
            }
        }
        (void)closedir(d);
    }
    (void)rmdir(path);
}

static inline uint32_t
cf_ref_crc32c_update(uint32_t crc, const uint8_t* p, size_t n) {
    uint32_t c = ~crc;
    size_t i;
    int k;
    for (i = 0u; i < n; i++) {
        c ^= p[i];
        for (k = 0; k < 8; k++) c = (c & 1u) ? (c >> 1) ^ 0x82F63B78u : (c >> 1);
    }
    return ~c;
}

#endif /* CAIMAN_RUNTIME_OS_CONFORM_H */
