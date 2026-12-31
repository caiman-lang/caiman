/* std/opt/cm_opt_ortools.c: POSIX dlopen wrapper for OR-Tools proto3 C shim (Apache-2.0) + worker crash isolation (B-2390 Tier 2). */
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
    OPT_OR_OK = 0,
    OPT_OR_MISSING = 1,
    OPT_OR_NUMERICAL = 2,
    OPT_OR_CRASHED = 3,
    OPT_OR_TIMEOUT = 4,
    OPT_OR_BUF_SMALL = 5
};

typedef int (*ortools_solve_proto3_fn)(const uint8_t* req, size_t req_len, uint8_t** resp_out, size_t* resp_len_out);
typedef void (*ortools_free_proto3_fn)(uint8_t* resp);

typedef struct {
    void* dl;
    char loaded_env[PATH_MAX];
    int has_env;
    ortools_solve_proto3_fn solve_proto3;
    ortools_free_proto3_fn free_proto3;
} OptOrtoolsApi;

static pthread_mutex_t g_or_mu = PTHREAD_MUTEX_INITIALIZER;
static OptOrtoolsApi g_or_api;

static void cm_or_wr_be32(uint8_t* p, uint32_t v) {
    p[0] = (uint8_t)((v >> 24) & 0xFFu);
    p[1] = (uint8_t)((v >> 16) & 0xFFu);
    p[2] = (uint8_t)((v >> 8) & 0xFFu);
    p[3] = (uint8_t)(v & 0xFFu);
}

static uint32_t cm_or_rd_be32(const uint8_t* p) {
    return ((uint32_t)p[0] << 24) | ((uint32_t)p[1] << 16) | ((uint32_t)p[2] << 8) | (uint32_t)p[3];
}

static void cm_or_wr_be64(uint8_t* p, uint64_t v) {
    cm_or_wr_be32(p, (uint32_t)(v >> 32));
    cm_or_wr_be32(p + 4, (uint32_t)(v & 0xFFFFFFFFu));
}

static uint64_t cm_or_rd_be64(const uint8_t* p) {
    return ((uint64_t)cm_or_rd_be32(p) << 32) | (uint64_t)cm_or_rd_be32(p + 4);
}

static int or_file_readable(const char* path) {
    return path && path[0] != '\0' && access(path, R_OK) == 0;
}

static void* open_ortools_dl(void) {
    const char* ov = getenv("CAIMAN_ORTOOLS_LIB");
    if (ov && ov[0] != '\0') {
        if (strchr(ov, '/') && !or_file_readable(ov)) return NULL;
        void* dl = dlopen(ov, RTLD_NOW | RTLD_LOCAL);
        if (!dl) (void)dlerror();
        return dl;
    }
#ifdef __APPLE__
    static const char* const paths[] = {
        "/opt/homebrew/lib/libortools.dylib",
        "/usr/local/lib/libortools.dylib",
        "libortools.dylib"
    };
#else
    static const char* const paths[] = {
        "libortools.so",
        "libortools.so.9",
        "/usr/local/lib/libortools.so",
        "/usr/lib/libortools.so",
        "/usr/lib/x86_64-linux-gnu/libortools.so",
        "/usr/lib/aarch64-linux-gnu/libortools.so"
    };
#endif
    for (size_t i = 0; i < sizeof paths / sizeof paths[0]; i++) {
        if (strchr(paths[i], '/') && !or_file_readable(paths[i])) continue;
        void* dl = dlopen(paths[i], RTLD_NOW | RTLD_LOCAL);
        if (dl) return dl;
        (void)dlerror();
    }
    return NULL;
}

static int ensure_ortools_api(OptOrtoolsApi* out) {
    pthread_mutex_lock(&g_or_mu);
    const char* ov = getenv("CAIMAN_ORTOOLS_LIB");
    int has_ov = (ov && ov[0] != '\0');
    int same = g_or_api.dl != NULL &&
               ((has_ov && g_or_api.has_env && strcmp(ov, g_or_api.loaded_env) == 0) ||
                (!has_ov && !g_or_api.has_env));
    if (!same) {
        if (g_or_api.dl) dlclose(g_or_api.dl);
        memset(&g_or_api, 0, sizeof g_or_api);
        void* dl = open_ortools_dl();
        if (dl) {
            g_or_api.dl = dl;
            g_or_api.has_env = has_ov;
            if (has_ov) {
                size_t n = strlen(ov);
                if (n >= sizeof g_or_api.loaded_env) n = sizeof g_or_api.loaded_env - 1;
                memcpy(g_or_api.loaded_env, ov, n);
                g_or_api.loaded_env[n] = '\0';
            }
            void* s1 = dlsym(dl, "ortools_solve_proto3");
            void* s2 = dlsym(dl, "ortools_free_proto3");
            if (s1) memcpy(&g_or_api.solve_proto3, &s1, sizeof g_or_api.solve_proto3);
            if (s2) memcpy(&g_or_api.free_proto3, &s2, sizeof g_or_api.free_proto3);
        }
    }
    int ok = g_or_api.dl && g_or_api.solve_proto3 && g_or_api.free_proto3;
    if (ok) *out = g_or_api;
    pthread_mutex_unlock(&g_or_mu);
    return ok;
}

static void cm_or_ignore_sigpipe(void) {
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = SIG_IGN;
    sigemptyset(&sa.sa_mask);
    sigaction(SIGPIPE, &sa, NULL);
}

static int cm_or_set_cloexec(int fd) {
    int fl = fcntl(fd, F_GETFD);
    if (fl < 0) return -1;
    return fcntl(fd, F_SETFD, fl | FD_CLOEXEC);
}

static int cm_or_write_all(int fd, const uint8_t* buf, size_t n) {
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

static int cm_or_read_all(int fd, uint8_t* buf, size_t n) {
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

static uint64_t cm_or_now_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000ull + (uint64_t)ts.tv_nsec / 1000000ull;
}

static int run_ortools_isolated(
    const OptOrtoolsApi* api,
    const uint8_t* req,
    size_t req_len,
    int64_t deadline_ms,
    uint8_t** out_payload,
    size_t* out_len
) {
    *out_payload = NULL;
    *out_len = 0;
    cm_or_ignore_sigpipe();

    int req_pipe[2] = { -1, -1 };
    int resp_pipe[2] = { -1, -1 };
    if (pipe(req_pipe) != 0) return OPT_OR_CRASHED;
    if (pipe(resp_pipe) != 0) {
        close(req_pipe[0]); close(req_pipe[1]);
        return OPT_OR_CRASHED;
    }
    (void)cm_or_set_cloexec(req_pipe[0]);
    (void)cm_or_set_cloexec(req_pipe[1]);
    (void)cm_or_set_cloexec(resp_pipe[0]);
    (void)cm_or_set_cloexec(resp_pipe[1]);

    pid_t pid = -1;
    const char* wpath = getenv("CM_OPT_ORTOOLS_WORKER");
    if (!wpath || wpath[0] == '\0') wpath = getenv("CAIMAN_OPT_WORKER");
    if (wpath && wpath[0] != '\0') {
        posix_spawn_file_actions_t fa;
        if (posix_spawn_file_actions_init(&fa) != 0) {
            close(req_pipe[0]); close(req_pipe[1]);
            close(resp_pipe[0]); close(resp_pipe[1]);
            return OPT_OR_CRASHED;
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
            return OPT_OR_CRASHED;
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
            return OPT_OR_CRASHED;
        }
    } else {
        pid = fork();
        if (pid < 0) {
            close(req_pipe[0]); close(req_pipe[1]);
            close(resp_pipe[0]); close(resp_pipe[1]);
            return OPT_OR_CRASHED;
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
            uint8_t hdr[8];
            int exit_rc = 1;
            if (cm_or_read_all(req_pipe[0], hdr, sizeof hdr) == 0) {
                uint64_t rlen = cm_or_rd_be64(hdr);
                if (rlen <= (uint64_t)(256u * 1024u * 1024u)) {
                    uint8_t* rbuf = rlen > 0 ? (uint8_t*)malloc((size_t)rlen) : NULL;
                    if (rlen == 0 || (rbuf && cm_or_read_all(req_pipe[0], rbuf, (size_t)rlen) == 0)) {
                        uint8_t* pay = NULL;
                        size_t plen = 0;
                        int rc = api->solve_proto3(rbuf, (size_t)rlen, &pay, &plen) == 0
                            ? OPT_OR_OK : OPT_OR_NUMERICAL;
                        uint8_t rhdr[16];
                        cm_or_wr_be32(rhdr, 0x434D4F4Bu);
                        cm_or_wr_be32(rhdr + 4, (uint32_t)rc);
                        cm_or_wr_be64(rhdr + 8, (uint64_t)plen);
                        if (cm_or_write_all(resp_pipe[1], rhdr, sizeof rhdr) == 0 &&
                            (plen == 0 || cm_or_write_all(resp_pipe[1], pay, plen) == 0)) {
                            exit_rc = 0;
                        }
                        if (pay) api->free_proto3(pay);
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

    uint8_t hdr[8];
    cm_or_wr_be64(hdr, (uint64_t)req_len);
    if (cm_or_write_all(req_pipe[1], hdr, sizeof hdr) == 0 && req_len > 0) {
        (void)cm_or_write_all(req_pipe[1], req, req_len);
    }
    close(req_pipe[1]);

    uint64_t dl = cm_or_now_ms() + (deadline_ms > 0 ? (uint64_t)deadline_ms : 1ull);
    size_t cap = 256u;
    size_t len = 0;
    uint8_t* buf = (uint8_t*)malloc(cap);
    int timed_out = 0;
    for (;;) {
        uint64_t now = cm_or_now_ms();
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
        return OPT_OR_TIMEOUT;
    }
    while (waitpid(pid, &wst, 0) < 0 && errno == EINTR) {}
    if (!buf || !WIFEXITED(wst) || WEXITSTATUS(wst) != 0 || len < 16u) {
        free(buf);
        return OPT_OR_CRASHED;
    }
    if (cm_or_rd_be32(buf) != 0x434D4F4Bu) {
        free(buf);
        return OPT_OR_CRASHED;
    }
    int32_t solver_rc = (int32_t)cm_or_rd_be32(buf + 4);
    uint64_t plen = cm_or_rd_be64(buf + 8);
    if (plen > len - 16u) {
        free(buf);
        return OPT_OR_CRASHED;
    }
    if (solver_rc != OPT_OR_OK) {
        free(buf);
        return solver_rc;
    }
    if (plen > 0) {
        uint8_t* pay = (uint8_t*)malloc((size_t)plen);
        if (!pay) { free(buf); return OPT_OR_NUMERICAL; }
        memcpy(pay, buf + 16, (size_t)plen);
        *out_payload = pay;
        *out_len = (size_t)plen;
    }
    free(buf);
    return OPT_OR_OK;
}

int32_t cm_opt_ortools_solve(
    int64_t req_len,
    int64_t deadline_ms,
    int64_t isolated,
    uint8_t* buf,
    size_t cap
) {
    if (deadline_ms <= 0) return OPT_OR_TIMEOUT;
    if (!buf || req_len <= 0 || (uint64_t)req_len > cap) return OPT_OR_NUMERICAL;

    OptOrtoolsApi api;
    if (!ensure_ortools_api(&api)) {
        return OPT_OR_MISSING;
    }

    uint8_t* req_copy = (uint8_t*)malloc((size_t)req_len);
    if (!req_copy) return OPT_OR_NUMERICAL;
    memcpy(req_copy, buf, (size_t)req_len);

    uint8_t* resp = NULL;
    size_t resp_len = 0;
    int rc = OPT_OR_OK;
    if (isolated) {
        rc = run_ortools_isolated(&api, req_copy, (size_t)req_len, deadline_ms, &resp, &resp_len);
    } else {
        if (api.solve_proto3(req_copy, (size_t)req_len, &resp, &resp_len) != 0) {
            if (resp) api.free_proto3(resp);
            resp = NULL;
            rc = OPT_OR_NUMERICAL;
        }
    }
    free(req_copy);

    if (rc != OPT_OR_OK) {
        if (!isolated && resp) api.free_proto3(resp);
        else free(resp);
        return rc;
    }
    if (4u + resp_len > cap) {
        if (cap >= 4u) cm_or_wr_be32(buf, (uint32_t)resp_len);
        if (!isolated && resp) api.free_proto3(resp);
        else free(resp);
        return OPT_OR_BUF_SMALL;
    }
    cm_or_wr_be32(buf, (uint32_t)resp_len);
    if (resp_len > 0 && resp) memcpy(buf + 4, resp, resp_len);
    if (!isolated && resp) api.free_proto3(resp);
    else free(resp);
    return OPT_OR_OK;
}
