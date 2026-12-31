/* std/opt/cm_opt_highs.c: POSIX dlopen wrapper for HiGHS C API (MIT) + worker crash isolation (B-2390 Tier 2). */
#ifndef _POSIX_C_SOURCE
#define _POSIX_C_SOURCE 200809L
#endif
#ifdef __APPLE__
#ifndef _DARWIN_C_SOURCE
#define _DARWIN_C_SOURCE
#endif
#endif

#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <math.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <spawn.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum {
    OPT_HIGHS_OK = 0,
    OPT_HIGHS_MISSING = 1,
    OPT_HIGHS_NUMERICAL = 2,
    OPT_HIGHS_CRASHED = 3,
    OPT_HIGHS_TIMEOUT = 4,
    OPT_HIGHS_BUF_SMALL = 5
};

enum {
    CM_MSTAT_OPTIMAL = 0,
    CM_MSTAT_FEASIBLE = 1,
    CM_MSTAT_INFEASIBLE = 2,
    CM_MSTAT_UNBOUNDED = 3,
    CM_MSTAT_DEADLINE = 4,
    CM_MSTAT_ITER_LIMIT = 5,
    CM_MSTAT_NUMERICAL = 6
};

typedef struct {
    void* dl;
    char loaded_env[PATH_MAX];
    int has_env;
    void* (*create)(void);
    void (*destroy)(void*);
    int (*set_dbl)(void*, const char*, double);
    int (*set_bool)(void*, const char*, int);
    int (*pass_lp)(void*, int, int, int, int, int, double,
                   const double*, const double*, const double*,
                   const double*, const double*,
                   const int*, const int*, const double*);
    int (*pass_mip)(void*, int, int, int, int, int, double,
                    const double*, const double*, const double*,
                    const double*, const double*,
                    const int*, const int*, const double*, const int*);
    int (*run)(void*);
    int (*get_status)(void*);
    int (*get_solution)(void*, double*, double*, double*, double*);
    int (*get_dbl_info)(void*, const char*, double*);
} OptHighsApi;

static pthread_mutex_t g_highs_mu = PTHREAD_MUTEX_INITIALIZER;
static OptHighsApi g_highs_api;

static void cm_wr_be32(uint8_t* p, uint32_t v) {
    p[0] = (uint8_t)((v >> 24) & 0xFFu);
    p[1] = (uint8_t)((v >> 16) & 0xFFu);
    p[2] = (uint8_t)((v >> 8) & 0xFFu);
    p[3] = (uint8_t)(v & 0xFFu);
}

static uint32_t cm_rd_be32(const uint8_t* p) {
    return ((uint32_t)p[0] << 24) | ((uint32_t)p[1] << 16) | ((uint32_t)p[2] << 8) | (uint32_t)p[3];
}

static void cm_wr_be64(uint8_t* p, uint64_t v) {
    cm_wr_be32(p, (uint32_t)(v >> 32));
    cm_wr_be32(p + 4, (uint32_t)(v & 0xFFFFFFFFu));
}

static uint64_t cm_rd_be64(const uint8_t* p) {
    return ((uint64_t)cm_rd_be32(p) << 32) | (uint64_t)cm_rd_be32(p + 4);
}

static double cm_rd_f64_be(const uint8_t* p) {
    uint64_t u = cm_rd_be64(p);
    double d = 0.0;
    memcpy(&d, &u, sizeof d);
    return d;
}

static void cm_wr_f64_be(uint8_t* p, double d) {
    uint64_t u = 0;
    memcpy(&u, &d, sizeof u);
    cm_wr_be64(p, u);
}

static int file_readable(const char* path) {
    return path && path[0] != '\0' && access(path, R_OK) == 0;
}

static void* open_highs_dl(void) {
    const char* ov = getenv("CAIMAN_HIGHS_LIB");
    if (ov && ov[0] != '\0') {
        if (strchr(ov, '/') && !file_readable(ov)) return NULL;
        void* dl = dlopen(ov, RTLD_NOW | RTLD_LOCAL);
        if (!dl) (void)dlerror();
        return dl;
    }
#ifdef __APPLE__
    static const char* const paths[] = {
        "/opt/homebrew/lib/libhighs.dylib",
        "/usr/local/lib/libhighs.dylib",
        "libhighs.dylib"
    };
#else
    static const char* const paths[] = {
        "libhighs.so",
        "libhighs.so.1",
        "/usr/local/lib/libhighs.so",
        "/usr/lib/libhighs.so",
        "/usr/lib/x86_64-linux-gnu/libhighs.so",
        "/usr/lib/aarch64-linux-gnu/libhighs.so"
    };
#endif
    for (size_t i = 0; i < sizeof paths / sizeof paths[0]; i++) {
        if (strchr(paths[i], '/') && !file_readable(paths[i])) continue;
        void* dl = dlopen(paths[i], RTLD_NOW | RTLD_LOCAL);
        if (dl) return dl;
        (void)dlerror();
    }
    return NULL;
}

static void load_sym(void* dl, const char* name, void* out_fn) {
    void* s = dlsym(dl, name);
    if (s) memcpy(out_fn, &s, sizeof(void*));
}

static int ensure_highs_api(OptHighsApi* out) {
    pthread_mutex_lock(&g_highs_mu);
    const char* ov = getenv("CAIMAN_HIGHS_LIB");
    int has_ov = (ov && ov[0] != '\0');
    int same = g_highs_api.dl != NULL &&
               ((has_ov && g_highs_api.has_env && strcmp(ov, g_highs_api.loaded_env) == 0) ||
                (!has_ov && !g_highs_api.has_env));
    if (!same) {
        if (g_highs_api.dl) {
            dlclose(g_highs_api.dl);
        }
        memset(&g_highs_api, 0, sizeof g_highs_api);
        void* dl = open_highs_dl();
        if (dl) {
            g_highs_api.dl = dl;
            g_highs_api.has_env = has_ov;
            if (has_ov) {
                size_t n = strlen(ov);
                if (n >= sizeof g_highs_api.loaded_env) n = sizeof g_highs_api.loaded_env - 1;
                memcpy(g_highs_api.loaded_env, ov, n);
                g_highs_api.loaded_env[n] = '\0';
            }
            load_sym(dl, "Highs_create", &g_highs_api.create);
            load_sym(dl, "Highs_destroy", &g_highs_api.destroy);
            load_sym(dl, "Highs_setDoubleOptionValue", &g_highs_api.set_dbl);
            load_sym(dl, "Highs_setBoolOptionValue", &g_highs_api.set_bool);
            load_sym(dl, "Highs_passLp", &g_highs_api.pass_lp);
            load_sym(dl, "Highs_passMip", &g_highs_api.pass_mip);
            load_sym(dl, "Highs_run", &g_highs_api.run);
            load_sym(dl, "Highs_getModelStatus", &g_highs_api.get_status);
            load_sym(dl, "Highs_getSolution", &g_highs_api.get_solution);
            load_sym(dl, "Highs_getDoubleInfoValue", &g_highs_api.get_dbl_info);
        }
    }
    int ok = g_highs_api.dl && g_highs_api.create && g_highs_api.destroy &&
             g_highs_api.set_dbl && g_highs_api.pass_lp && g_highs_api.pass_mip &&
             g_highs_api.run && g_highs_api.get_status && g_highs_api.get_solution;
    if (ok) *out = g_highs_api;
    pthread_mutex_unlock(&g_highs_mu);
    return ok;
}

static int run_highs_inproc(
    const OptHighsApi* api,
    const uint8_t* req,
    size_t req_len,
    int64_t deadline_ms,
    uint8_t** out_payload,
    size_t* out_len
) {
    *out_payload = NULL;
    *out_len = 0;
    if (!req || req_len < 80u) return OPT_HIGHS_NUMERICAL;
    if (cm_rd_be64(req) != 1129140048ull) return OPT_HIGHS_NUMERICAL;

    int64_t mv = (int64_t)cm_rd_be64(req + 8);
    int64_t mc = (int64_t)cm_rd_be64(req + 16);
    int64_t nv = (int64_t)cm_rd_be64(req + 24);
    int64_t nc = (int64_t)cm_rd_be64(req + 32);
    int64_t sense = (int64_t)cm_rd_be64(req + 40);
    if (mv < 0 || mc < 0 || nv < 0 || nc < 0 || nv > mv || nc > mc) return OPT_HIGHS_NUMERICAL;
    if (mv > 100000 || mc > 100000) return OPT_HIGHS_NUMERICAL;
    uint64_t expected = 80ull + (uint64_t)mv * 32ull + (uint64_t)mc * 16ull + (uint64_t)mc * (uint64_t)mv * 8ull;
    if (expected != (uint64_t)req_len) return OPT_HIGHS_NUMERICAL;

    if (nv == 0 && nc == 0) {
        size_t rlen = 28u;
        uint8_t* resp = (uint8_t*)calloc(1, rlen);
        if (!resp) return OPT_HIGHS_NUMERICAL;
        cm_wr_be32(resp, CM_MSTAT_OPTIMAL);
        cm_wr_f64_be(resp + 4, 0.0);
        cm_wr_f64_be(resp + 12, 0.0);
        cm_wr_be32(resp + 20, 0u);
        cm_wr_be32(resp + 24, 0u);
        *out_payload = resp;
        *out_len = rlen;
        return OPT_HIGHS_OK;
    }

    size_t nvs = (size_t)(nv > 0 ? nv : 1);
    size_t ncs = (size_t)(nc > 0 ? nc : 1);
    double* col_lo = (double*)calloc(nvs, sizeof(double));
    double* col_hi = (double*)calloc(nvs, sizeof(double));
    double* col_cost = (double*)calloc(nvs, sizeof(double));
    int* integrality = (int*)calloc(nvs, sizeof(int));
    double* row_lo = (double*)calloc(ncs, sizeof(double));
    double* row_hi = (double*)calloc(ncs, sizeof(double));
    int* a_start = (int*)calloc((size_t)nv + 1u, sizeof(int));
    if (!col_lo || !col_hi || !col_cost || !integrality || !row_lo || !row_hi || !a_start) {
        free(col_lo); free(col_hi); free(col_cost); free(integrality);
        free(row_lo); free(row_hi); free(a_start);
        return OPT_HIGHS_NUMERICAL;
    }

    int has_int = 0;
    for (int64_t j = 0; j < nv; j++) {
        size_t off = 80u + (size_t)j * 32u;
        col_lo[j] = cm_rd_f64_be(req + off);
        col_hi[j] = cm_rd_f64_be(req + off + 8u);
        col_cost[j] = cm_rd_f64_be(req + off + 16u);
        integrality[j] = (cm_rd_be64(req + off + 24u) != 0) ? 1 : 0;
        if (integrality[j]) has_int = 1;
    }
    size_t con_base = 80u + (size_t)mv * 32u;
    for (int64_t i = 0; i < nc; i++) {
        size_t off = con_base + (size_t)i * 16u;
        row_lo[i] = cm_rd_f64_be(req + off);
        row_hi[i] = cm_rd_f64_be(req + off + 8u);
    }

    size_t mat_base = con_base + (size_t)mc * 16u;
    int nnz = 0;
    for (int64_t j = 0; j < nv; j++) {
        for (int64_t i = 0; i < nc; i++) {
            double a = cm_rd_f64_be(req + mat_base + ((size_t)i * (size_t)mv + (size_t)j) * 8u);
            if (fabs(a) > 0.0) nnz++;
        }
    }

    int* a_index = (int*)calloc((size_t)(nnz > 0 ? nnz : 1), sizeof(int));
    double* a_value = (double*)calloc((size_t)(nnz > 0 ? nnz : 1), sizeof(double));
    if (!a_index || !a_value) {
        free(col_lo); free(col_hi); free(col_cost); free(integrality);
        free(row_lo); free(row_hi); free(a_start); free(a_index); free(a_value);
        return OPT_HIGHS_NUMERICAL;
    }

    int cur_nz = 0;
    for (int64_t j = 0; j < nv; j++) {
        a_start[j] = cur_nz;
        for (int64_t i = 0; i < nc; i++) {
            double a = cm_rd_f64_be(req + mat_base + ((size_t)i * (size_t)mv + (size_t)j) * 8u);
            if (fabs(a) > 0.0) {
                a_index[cur_nz] = (int)i;
                a_value[cur_nz] = a;
                cur_nz++;
            }
        }
    }
    a_start[nv] = cur_nz;

    void* h = api->create();
    if (!h) {
        free(col_lo); free(col_hi); free(col_cost); free(integrality);
        free(row_lo); free(row_hi); free(a_start); free(a_index); free(a_value);
        return OPT_HIGHS_NUMERICAL;
    }
    if (api->set_bool) (void)api->set_bool(h, "output_flag", 0);
    if (deadline_ms > 0) (void)api->set_dbl(h, "time_limit", (double)deadline_ms / 1000.0);

    int hsense = (sense == 1) ? -1 : 1;
    int pass_rc = has_int
        ? api->pass_mip(h, (int)nv, (int)nc, nnz, 1, hsense, 0.0,
                        col_cost, col_lo, col_hi, row_lo, row_hi,
                        a_start, a_index, a_value, integrality)
        : api->pass_lp(h, (int)nv, (int)nc, nnz, 1, hsense, 0.0,
                       col_cost, col_lo, col_hi, row_lo, row_hi,
                       a_start, a_index, a_value);

    int mstat = CM_MSTAT_NUMERICAL;
    double obj = 0.0;
    uint32_t out_nv = 0;
    uint32_t out_nc = 0;
    double* col_val = NULL;
    double* row_dual = NULL;

    if (pass_rc >= 0 && api->run(h) >= 0) {
        int raw_st = api->get_status(h);
        if (raw_st == 7) mstat = CM_MSTAT_OPTIMAL;
        else if (raw_st == 8 || raw_st == 9) mstat = CM_MSTAT_INFEASIBLE;
        else if (raw_st == 10 || raw_st == 11) mstat = CM_MSTAT_UNBOUNDED;
        else if (raw_st == 13) mstat = CM_MSTAT_DEADLINE;
        else if (raw_st == 14) mstat = CM_MSTAT_ITER_LIMIT;
        else mstat = CM_MSTAT_NUMERICAL;

        if (mstat == CM_MSTAT_OPTIMAL || mstat == CM_MSTAT_FEASIBLE) {
            out_nv = (uint32_t)nv;
            out_nc = (uint32_t)nc;
            col_val = (double*)calloc(nvs, sizeof(double));
            row_dual = (double*)calloc(ncs, sizeof(double));
            if (col_val && row_dual && api->get_solution(h, col_val, NULL, NULL, row_dual) >= 0) {
                if (!api->get_dbl_info || api->get_dbl_info(h, "objective_function_value", &obj) != 0) {
                    obj = 0.0;
                    for (int64_t j = 0; j < nv; j++) obj += col_cost[j] * col_val[j];
                }
            } else {
                mstat = CM_MSTAT_NUMERICAL;
                out_nv = 0;
                out_nc = 0;
            }
        }
    }

    api->destroy(h);
    free(col_lo); free(col_hi); free(col_cost); free(integrality);
    free(row_lo); free(row_hi); free(a_start); free(a_index); free(a_value);

    size_t rlen = 28u + ((size_t)out_nv + (size_t)out_nc) * 8u;
    uint8_t* resp = (uint8_t*)calloc(1, rlen);
    if (!resp) {
        free(col_val); free(row_dual);
        return OPT_HIGHS_NUMERICAL;
    }
    cm_wr_be32(resp, (uint32_t)mstat);
    cm_wr_f64_be(resp + 4, obj);
    cm_wr_f64_be(resp + 12, 0.0);
    cm_wr_be32(resp + 20, out_nv);
    cm_wr_be32(resp + 24, out_nc);
    size_t off = 28u;
    for (uint32_t j = 0; j < out_nv; j++) {
        cm_wr_f64_be(resp + off, col_val[j]);
        off += 8u;
    }
    for (uint32_t i = 0; i < out_nc; i++) {
        cm_wr_f64_be(resp + off, has_int ? 0.0 : row_dual[i]);
        off += 8u;
    }
    free(col_val);
    free(row_dual);
    *out_payload = resp;
    *out_len = rlen;
    return OPT_HIGHS_OK;
}

static void cm_ignore_sigpipe(void) {
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = SIG_IGN;
    sigemptyset(&sa.sa_mask);
    sigaction(SIGPIPE, &sa, NULL);
}

static int cm_set_cloexec(int fd) {
    int fl = fcntl(fd, F_GETFD);
    if (fl < 0) return -1;
    return fcntl(fd, F_SETFD, fl | FD_CLOEXEC);
}

static int cm_fd_write_all(int fd, const uint8_t* buf, size_t n) {
    size_t off = 0;
    while (off < n) {
        ssize_t w = write(fd, buf + off, n - off);
        if (w < 0) {
            if (errno == EINTR) continue;
            return -1;
        }
        off += (size_t)w;
    }
    return 0;
}

static int cm_fd_read_all(int fd, uint8_t* buf, size_t n) {
    size_t off = 0;
    while (off < n) {
        ssize_t r = read(fd, buf + off, n - off);
        if (r < 0) {
            if (errno == EINTR) continue;
            return -1;
        }
        if (r == 0) return -1;
        off += (size_t)r;
    }
    return 0;
}

static uint64_t cm_now_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000ull + (uint64_t)ts.tv_nsec / 1000000ull;
}

static int run_highs_isolated(
    const OptHighsApi* api,
    const uint8_t* req,
    size_t req_len,
    int64_t deadline_ms,
    uint8_t** out_payload,
    size_t* out_len
) {
    *out_payload = NULL;
    *out_len = 0;
    cm_ignore_sigpipe();

    int req_pipe[2] = { -1, -1 };
    int resp_pipe[2] = { -1, -1 };
    if (pipe(req_pipe) != 0) return OPT_HIGHS_CRASHED;
    if (pipe(resp_pipe) != 0) {
        close(req_pipe[0]); close(req_pipe[1]);
        return OPT_HIGHS_CRASHED;
    }
    (void)cm_set_cloexec(req_pipe[0]);
    (void)cm_set_cloexec(req_pipe[1]);
    (void)cm_set_cloexec(resp_pipe[0]);
    (void)cm_set_cloexec(resp_pipe[1]);

    pid_t pid = -1;
    const char* wpath = getenv("CM_OPT_HIGHS_WORKER");
    if (!wpath || wpath[0] == '\0') wpath = getenv("CAIMAN_OPT_WORKER");
    if (wpath && wpath[0] != '\0') {
        posix_spawn_file_actions_t fa;
        if (posix_spawn_file_actions_init(&fa) != 0) {
            close(req_pipe[0]); close(req_pipe[1]);
            close(resp_pipe[0]); close(resp_pipe[1]);
            return OPT_HIGHS_CRASHED;
        }
        posix_spawn_file_actions_adddup2(&fa, req_pipe[0], STDIN_FILENO);
        posix_spawn_file_actions_adddup2(&fa, resp_pipe[1], STDOUT_FILENO);
        posix_spawn_file_actions_addclose(&fa, req_pipe[0]);
        posix_spawn_file_actions_addclose(&fa, req_pipe[1]);
        posix_spawn_file_actions_addclose(&fa, resp_pipe[0]);
        posix_spawn_file_actions_addclose(&fa, resp_pipe[1]);
        posix_spawnattr_t attr;
        if (posix_spawnattr_init(&attr) != 0) {
            posix_spawn_file_actions_destroy(&fa);
            close(req_pipe[0]); close(req_pipe[1]);
            close(resp_pipe[0]); close(resp_pipe[1]);
            return OPT_HIGHS_CRASHED;
        }
        sigset_t empty_mask;
        sigemptyset(&empty_mask);
        posix_spawnattr_setflags(&attr, POSIX_SPAWN_SETSIGMASK);
        posix_spawnattr_setsigmask(&attr, &empty_mask);
        char* argv_w[2] = { (char*)wpath, NULL };
        extern char** environ;
        int sp_rc = posix_spawn(&pid, wpath, &fa, &attr, argv_w, environ);
        posix_spawnattr_destroy(&attr);
        posix_spawn_file_actions_destroy(&fa);
        if (sp_rc != 0) {
            close(req_pipe[0]); close(req_pipe[1]);
            close(resp_pipe[0]); close(resp_pipe[1]);
            return OPT_HIGHS_CRASHED;
        }
    } else {
        pid = fork();
        if (pid < 0) {
            close(req_pipe[0]); close(req_pipe[1]);
            close(resp_pipe[0]); close(resp_pipe[1]);
            return OPT_HIGHS_CRASHED;
        }
        if (pid == 0) {
            sigset_t empty_mask;
            sigemptyset(&empty_mask);
            sigprocmask(SIG_SETMASK, &empty_mask, NULL);
            signal(SIGSEGV, SIG_DFL);
            signal(SIGABRT, SIG_DFL);
            signal(SIGBUS, SIG_DFL);
            signal(SIGFPE, SIG_DFL);
            close(req_pipe[1]);
            close(resp_pipe[0]);
            uint8_t hdr[16];
            int exit_rc = 1;
            if (cm_fd_read_all(req_pipe[0], hdr, sizeof hdr) == 0) {
                int64_t c_dl = (int64_t)cm_rd_be64(hdr);
                uint64_t rlen = cm_rd_be64(hdr + 8);
                if (rlen <= (uint64_t)(256u * 1024u * 1024u)) {
                    uint8_t* rbuf = rlen > 0 ? (uint8_t*)malloc((size_t)rlen) : NULL;
                    if (rlen == 0 || (rbuf && cm_fd_read_all(req_pipe[0], rbuf, (size_t)rlen) == 0)) {
                        uint8_t* pay = NULL;
                        size_t plen = 0;
                        int rc = run_highs_inproc(api, rbuf, (size_t)rlen, c_dl, &pay, &plen);
                        uint8_t rhdr[16];
                        cm_wr_be32(rhdr, 0x434D4F4Bu);
                        cm_wr_be32(rhdr + 4, (uint32_t)rc);
                        cm_wr_be64(rhdr + 8, (uint64_t)plen);
                        if (cm_fd_write_all(resp_pipe[1], rhdr, sizeof rhdr) == 0 &&
                            (plen == 0 || cm_fd_write_all(resp_pipe[1], pay, plen) == 0)) {
                            exit_rc = 0;
                        }
                        free(pay);
                    }
                    free(rbuf);
                }
            }
            close(req_pipe[0]);
            close(resp_pipe[1]);
            _exit(exit_rc);
        }
    }

    close(req_pipe[0]);
    close(resp_pipe[1]);

    uint8_t hdr[16];
    cm_wr_be64(hdr, (uint64_t)deadline_ms);
    cm_wr_be64(hdr + 8, (uint64_t)req_len);
    if (cm_fd_write_all(req_pipe[1], hdr, sizeof hdr) == 0 && req_len > 0) {
        (void)cm_fd_write_all(req_pipe[1], req, req_len);
    }
    close(req_pipe[1]);

    uint64_t dl = cm_now_ms() + (deadline_ms > 0 ? (uint64_t)deadline_ms : 1ull);
    size_t cap = 256u;
    size_t len = 0;
    uint8_t* buf = (uint8_t*)malloc(cap);
    int timed_out = 0;
    for (;;) {
        uint64_t now = cm_now_ms();
        if (now >= dl) {
            timed_out = 1;
            break;
        }
        int rem = (int)(dl - now);
        if (rem < 1) rem = 1;
        struct pollfd pfd;
        pfd.fd = resp_pipe[0];
        pfd.events = POLLIN;
        pfd.revents = 0;
        int prc = poll(&pfd, 1, rem);
        if (prc < 0) {
            if (errno == EINTR) continue;
            break;
        }
        if (prc == 0) {
            timed_out = 1;
            break;
        }
        if (len + 4096u > cap) {
            cap *= 2u;
            uint8_t* nb = (uint8_t*)realloc(buf, cap);
            if (!nb) { free(buf); buf = NULL; break; }
            buf = nb;
        }
        ssize_t r = read(resp_pipe[0], buf + len, cap - len);
        if (r < 0) {
            if (errno == EINTR) continue;
            break;
        }
        if (r == 0) break;
        len += (size_t)r;
    }
    close(resp_pipe[0]);

    int wst = 0;
    if (timed_out) {
        kill(pid, SIGKILL);
        while (waitpid(pid, &wst, 0) < 0 && errno == EINTR) {}
        free(buf);
        return OPT_HIGHS_TIMEOUT;
    }
    while (waitpid(pid, &wst, 0) < 0 && errno == EINTR) {}
    if (!buf || !WIFEXITED(wst) || WEXITSTATUS(wst) != 0 || len < 16u) {
        free(buf);
        return OPT_HIGHS_CRASHED;
    }
    if (cm_rd_be32(buf) != 0x434D4F4Bu) {
        free(buf);
        return OPT_HIGHS_CRASHED;
    }
    int32_t solver_rc = (int32_t)cm_rd_be32(buf + 4);
    uint64_t plen = cm_rd_be64(buf + 8);
    if (plen > len - 16u) {
        free(buf);
        return OPT_HIGHS_CRASHED;
    }
    if (solver_rc != OPT_HIGHS_OK) {
        free(buf);
        return solver_rc;
    }
    if (plen > 0) {
        uint8_t* pay = (uint8_t*)malloc((size_t)plen);
        if (!pay) { free(buf); return OPT_HIGHS_NUMERICAL; }
        memcpy(pay, buf + 16, (size_t)plen);
        *out_payload = pay;
        *out_len = (size_t)plen;
    }
    free(buf);
    return OPT_HIGHS_OK;
}

int32_t cm_opt_highs_solve(
    int64_t req_len,
    int64_t deadline_ms,
    int64_t isolated,
    uint8_t* buf,
    size_t cap
) {
    if (deadline_ms <= 0) return OPT_HIGHS_TIMEOUT;
    if (!buf || req_len <= 0 || (uint64_t)req_len > cap) return OPT_HIGHS_NUMERICAL;

    OptHighsApi api;
    if (!ensure_highs_api(&api)) {
        return OPT_HIGHS_MISSING;
    }

    uint8_t* req_copy = (uint8_t*)malloc((size_t)req_len);
    if (!req_copy) return OPT_HIGHS_NUMERICAL;
    memcpy(req_copy, buf, (size_t)req_len);

    uint8_t* resp = NULL;
    size_t resp_len = 0;
    int rc = isolated
        ? run_highs_isolated(&api, req_copy, (size_t)req_len, deadline_ms, &resp, &resp_len)
        : run_highs_inproc(&api, req_copy, (size_t)req_len, deadline_ms, &resp, &resp_len);
    free(req_copy);

    if (rc != OPT_HIGHS_OK) {
        free(resp);
        return rc;
    }
    if (4u + resp_len > cap) {
        if (cap >= 4u) cm_wr_be32(buf, (uint32_t)resp_len);
        free(resp);
        return OPT_HIGHS_BUF_SMALL;
    }
    cm_wr_be32(buf, (uint32_t)resp_len);
    if (resp_len > 0 && resp) memcpy(buf + 4, resp, resp_len);
    free(resp);
    return OPT_HIGHS_OK;
}
