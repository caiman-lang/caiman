#ifndef _POSIX_C_SOURCE
#define _POSIX_C_SOURCE 200809L
#endif
#ifdef __APPLE__
#ifndef _DARWIN_C_SOURCE
#define _DARWIN_C_SOURCE
#endif
#endif
#include <stdint.h>
#include <stddef.h>
#include <stdbool.h>
#include "vendor/ortools_c_abi.h"
#include <stdlib.h>
#include <string.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <spawn.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>


/* ABI layout verification against target C header */

static inline void cm_wr_be32(uint8_t* p, uint32_t v) {
    p[0] = (uint8_t)((v >> 24) & 0xFFu);
    p[1] = (uint8_t)((v >> 16) & 0xFFu);
    p[2] = (uint8_t)((v >> 8) & 0xFFu);
    p[3] = (uint8_t)(v & 0xFFu);
}

static inline uint32_t cm_rd_be32(const uint8_t* p) {
    return ((uint32_t)p[0] << 24) | ((uint32_t)p[1] << 16) | ((uint32_t)p[2] << 8) | (uint32_t)p[3];
}

static inline void cm_wr_be64(uint8_t* p, uint64_t v) {
    cm_wr_be32(p, (uint32_t)(v >> 32));
    cm_wr_be32(p + 4, (uint32_t)(v & 0xFFFFFFFFu));
}

static inline uint64_t cm_rd_be64(const uint8_t* p) {
    return ((uint64_t)cm_rd_be32(p) << 32) | (uint64_t)cm_rd_be32(p + 4);
}

static inline uint64_t cm_f64_to_u64(double d) {
    uint64_t u = 0;
    memcpy(&u, &d, sizeof u);
    return u;
}

static inline double cm_u64_to_f64(uint64_t u) {
    double d = 0.0;
    memcpy(&d, &u, sizeof d);
    return d;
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

static void cm_worker_init(void) {
    /* Hook for hoisted dlopen/dlsym resolution prior to fork() */
}

static int cm_worker_handle_fd(int in_fd, int out_fd) {
    uint8_t hdr[12];
    if (cm_fd_read_all(in_fd, hdr, sizeof hdr) != 0) return 1;
    uint32_t op_id = cm_rd_be32(hdr);
    uint64_t req_len = cm_rd_be64(hdr + 4);
    if (req_len > (uint64_t)(256u * 1024u * 1024u)) return 1;
    uint8_t* req = NULL;
    if (req_len > 0) {
        req = (uint8_t*)malloc((size_t)req_len);
        if (!req) return 1;
        if (cm_fd_read_all(in_fd, req, (size_t)req_len) != 0) {
            free(req);
            return 1;
        }
    }

    size_t r_off = 0;
    int32_t c_status = 0;
    size_t resp_cap = 64;
    size_t resp_len = 0;
    uint8_t* resp = (uint8_t*)malloc(resp_cap);
    if (!resp) {
        free(req);
        return 1;
    }

    switch (op_id) {
    case 0u: {
        if (r_off + 8 > req_len) { free(req); free(resp); return 1; }
        uint64_t raw_0 = cm_rd_be64(req + r_off); r_off += 8;
        int64_t arg_0 = (int64_t)raw_0;
        if (r_off + 8 > req_len) { free(req); free(resp); return 1; }
        uint64_t raw_1 = cm_rd_be64(req + r_off); r_off += 8;
        int64_t arg_1 = (int64_t)raw_1;
        if (r_off + 8 > req_len) { free(req); free(resp); return 1; }
        uint64_t raw_2 = cm_rd_be64(req + r_off); r_off += 8;
        int64_t arg_2 = (int64_t)raw_2;
        if (r_off + 8 > req_len) { free(req); free(resp); return 1; }
        uint64_t n_3 = cm_rd_be64(req + r_off); r_off += 8;
        if (n_3 > req_len - r_off) { free(req); free(resp); return 1; }
        uint8_t empty_3 = 0;
        uint8_t* arg_3 = (n_3 > 0) ? (uint8_t*)malloc((size_t)n_3) : &empty_3;
        if (!arg_3) { free(req); free(resp); return 1; }
        if (n_3 > 0) memcpy(arg_3, req + r_off, (size_t)n_3);
        r_off += (size_t)n_3;
        c_status = (int32_t)(cm_ortools_contract_probe(arg_0, arg_1, arg_2, arg_3, (size_t)n_3));
        if (resp_len + 8 + (size_t)n_3 > resp_cap) { resp_cap = resp_len + 8 + (size_t)n_3 + 64; resp = (uint8_t*)realloc(resp, resp_cap); }
        cm_wr_be64(resp + resp_len, n_3); resp_len += 8;
        if (n_3 > 0) { memcpy(resp + resp_len, arg_3, (size_t)n_3); resp_len += (size_t)n_3; free(arg_3); }
        break;
    }
    default:
        free(req);
        free(resp);
        return 1;
    }

    free(req);
    uint8_t rhdr[16];
    cm_wr_be32(rhdr, 0x434D4F4Bu);
    cm_wr_be32(rhdr + 4, (uint32_t)c_status);
    cm_wr_be64(rhdr + 8, (uint64_t)resp_len);
    int wr_rc = cm_fd_write_all(out_fd, rhdr, sizeof rhdr);
    if (wr_rc == 0 && resp_len > 0) {
        wr_rc = cm_fd_write_all(out_fd, resp, resp_len);
    }
    free(resp);
    return wr_rc == 0 ? 0 : 1;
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

static uint64_t cm_now_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000ull + (uint64_t)ts.tv_nsec / 1000000ull;
}

/* Returns: 0 = Ok, 2 = ForeignCrashed, 3 = ForeignTimeout */
static int32_t cm_run_isolated(
    uint32_t op_id,
    const uint8_t* req,
    size_t req_len,
    uint64_t timeout_ms,
    int32_t* out_c_status,
    uint8_t** out_payload,
    size_t* out_payload_len
) {
    *out_c_status = 0;
    *out_payload = NULL;
    *out_payload_len = 0;
    cm_ignore_sigpipe();
    cm_worker_init();

    int req_pipe[2] = {-1, -1};
    int resp_pipe[2] = {-1, -1};
    if (pipe(req_pipe) != 0) return 2;
    if (pipe(resp_pipe) != 0) {
        close(req_pipe[0]);
        close(req_pipe[1]);
        return 2;
    }
    (void)cm_set_cloexec(req_pipe[0]);
    (void)cm_set_cloexec(req_pipe[1]);
    (void)cm_set_cloexec(resp_pipe[0]);
    (void)cm_set_cloexec(resp_pipe[1]);

    pid_t pid = -1;
    const char* wpath = getenv("CM_ORTOOLS_LP_WORKER");
    if (!wpath || wpath[0] == '\0') wpath = getenv("CM_BIND_WORKER");
    if (wpath && wpath[0] != '\0') {
        posix_spawn_file_actions_t fa;
        if (posix_spawn_file_actions_init(&fa) != 0) {
            close(req_pipe[0]); close(req_pipe[1]);
            close(resp_pipe[0]); close(resp_pipe[1]);
            return 2;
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
            return 2;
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
            return 2;
        }
    } else {
        pid = fork();
        if (pid < 0) {
            close(req_pipe[0]); close(req_pipe[1]);
            close(resp_pipe[0]); close(resp_pipe[1]);
            return 2;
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
            int rc = cm_worker_handle_fd(req_pipe[0], resp_pipe[1]);
            close(req_pipe[0]);
            close(resp_pipe[1]);
            _exit(rc);
        }
    }

    close(req_pipe[0]);
    close(resp_pipe[1]);

    uint8_t hdr[12];
    cm_wr_be32(hdr, op_id);
    cm_wr_be64(hdr + 4, (uint64_t)req_len);
    if (cm_fd_write_all(req_pipe[1], hdr, sizeof hdr) == 0 && req_len > 0) {
        (void)cm_fd_write_all(req_pipe[1], req, req_len);
    }
    close(req_pipe[1]);

    uint64_t deadline = cm_now_ms() + (timeout_ms > 0 ? timeout_ms : 1ull);
    size_t cap = 256;
    size_t len = 0;
    uint8_t* buf = (uint8_t*)malloc(cap);
    int timed_out = 0;
    for (;;) {
        uint64_t now = cm_now_ms();
        if (now >= deadline) {
            timed_out = 1;
            break;
        }
        int rem = (int)(deadline - now);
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
        if (len + 4096 > cap) {
            cap *= 2;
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
        return 3;
    }
    while (waitpid(pid, &wst, 0) < 0 && errno == EINTR) {}
    if (!buf || !WIFEXITED(wst) || WEXITSTATUS(wst) != 0 || len < 16) {
        free(buf);
        return 2;
    }
    uint32_t magic = cm_rd_be32(buf);
    if (magic != 0x434D4F4Bu) {
        free(buf);
        return 2;
    }
    int32_t c_status = (int32_t)cm_rd_be32(buf + 4);
    uint64_t plen = cm_rd_be64(buf + 8);
    if (16u + plen > len) {
        free(buf);
        return 2;
    }
    *out_c_status = c_status;
    if (plen > 0) {
        uint8_t* pay = (uint8_t*)malloc((size_t)plen);
        if (!pay) { free(buf); return 2; }
        memcpy(pay, buf + 16, (size_t)plen);
        *out_payload = pay;
        *out_payload_len = (size_t)plen;
    }
    free(buf);
    return 0;
}

int32_t cm_shim_ortools_lp_ortools_solve_abi(int64_t in_len, int64_t deadline_ms, int64_t isolated, uint8_t* buf, size_t buf_n) {
    size_t req_cap = 64;
    size_t req_len = 0;
    uint8_t* req = (uint8_t*)malloc(req_cap);
    if (!req) {
        return 1;
    }
    if (req_len + 8 > req_cap) { req_cap = req_len + 64; req = (uint8_t*)realloc(req, req_cap); }
    cm_wr_be64(req + req_len, (uint64_t)(int64_t)in_len); req_len += 8;
    if (req_len + 8 > req_cap) { req_cap = req_len + 64; req = (uint8_t*)realloc(req, req_cap); }
    cm_wr_be64(req + req_len, (uint64_t)(int64_t)deadline_ms); req_len += 8;
    if (req_len + 8 > req_cap) { req_cap = req_len + 64; req = (uint8_t*)realloc(req, req_cap); }
    cm_wr_be64(req + req_len, (uint64_t)(int64_t)isolated); req_len += 8;
    size_t use_buf = buf ? buf_n : 0u;
    if (req_len + 8 + use_buf > req_cap) { req_cap = req_len + 8 + use_buf + 64; req = (uint8_t*)realloc(req, req_cap); }
    cm_wr_be64(req + req_len, (uint64_t)use_buf); req_len += 8;
    if (use_buf > 0) { memcpy(req + req_len, buf, use_buf); req_len += use_buf; }
    int32_t c_status = 0;
    uint8_t* pay = NULL;
    size_t pay_len = 0;
    int32_t iso = cm_run_isolated(0u, req, req_len, 5000ull, &c_status, &pay, &pay_len);
    free(req);
    if (iso != 0) { free(pay); return iso; }
    size_t p_off = 0;
    if (p_off + 8 <= pay_len) {
        uint64_t on = cm_rd_be64(pay + p_off); p_off += 8;
        size_t cp = (size_t)on < buf_n ? (size_t)on : buf_n;
        if (buf && cp > 0 && p_off + cp <= pay_len) memcpy(buf, pay + p_off, cp);
        p_off += (size_t)on;
    }
    free(pay);
    return c_status;
}

