#ifndef _POSIX_C_SOURCE
#define _POSIX_C_SOURCE 200809L
#endif
#include "ortools_lp_shim.h"
#include <errno.h>
#include <signal.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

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
int main(void) {
    sigset_t empty_mask;
    sigemptyset(&empty_mask);
    sigprocmask(SIG_SETMASK, &empty_mask, NULL);
    signal(SIGSEGV, SIG_DFL);
    signal(SIGABRT, SIG_DFL);
    signal(SIGBUS, SIG_DFL);
    signal(SIGFPE, SIG_DFL);
    cm_worker_init();
    return cm_worker_handle_fd(STDIN_FILENO, STDOUT_FILENO);
}
