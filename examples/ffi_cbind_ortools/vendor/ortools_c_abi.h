#ifndef CM_ORTOOLS_C_ABI_H
#define CM_ORTOOLS_C_ABI_H

#include <dlfcn.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

/* OR-Tools MPModelRequest::SolverType & MPSolverResponseStatus (Apache-2.0, linear_solver.proto) */
enum {
    CM_ORTOOLS_SOLVER_GLOP = 2,
    CM_ORTOOLS_SOLVER_PDLP = 8,
    CM_ORTOOLS_SOLVER_CPSAT = 12,
    CM_ORTOOLS_STATUS_OPTIMAL = 0,
    CM_ORTOOLS_STATUS_FEASIBLE = 1,
    CM_ORTOOLS_STATUS_INFEASIBLE = 2,
    CM_ORTOOLS_STATUS_UNBOUNDED = 3,
    CM_ORTOOLS_STATUS_ABNORMAL = 4,
    CM_ORTOOLS_STATUS_MODEL_INVALID = 5,
    CM_ORTOOLS_STATUS_NOT_SOLVED = 6
};

typedef int (*cm_ortools_solve_proto3_fn)(
    const uint8_t* req, size_t req_len, uint8_t** resp_out, size_t* resp_len_out
);
typedef void (*cm_ortools_free_proto3_fn)(uint8_t* resp);

static inline int32_t cm_ortools_contract_probe(
    int64_t req_len,
    int64_t deadline_ms,
    int64_t isolated,
    uint8_t* buf,
    size_t cap
) {
    (void)isolated;
    if (!buf || cap < 8u || req_len <= 0 || (uint64_t)req_len > cap || deadline_ms <= 0) {
        return 2;
    }
    const char* path = getenv("CAIMAN_ORTOOLS_LIB");
    if (!path || path[0] == '\0') path = "libortools.so";
    void* dl = dlopen(path, RTLD_NOW | RTLD_LOCAL);
    if (!dl) {
        (void)dlerror();
        return 1; /* SolverMissing */
    }
    cm_ortools_solve_proto3_fn solve_fn = NULL;
    cm_ortools_free_proto3_fn free_fn = NULL;
    void* s1 = dlsym(dl, "ortools_solve_proto3");
    void* s2 = dlsym(dl, "ortools_free_proto3");
    if (s1) memcpy(&solve_fn, &s1, sizeof solve_fn);
    if (s2) memcpy(&free_fn, &s2, sizeof free_fn);
    if (!solve_fn || !free_fn) {
        dlclose(dl);
        return 1;
    }
    uint8_t* resp = NULL;
    size_t resp_len = 0;
    int rc = solve_fn(buf, (size_t)req_len, &resp, &resp_len);
    if (rc != 0) {
        if (resp) free_fn(resp);
        dlclose(dl);
        return 2;
    }
    if (4u + resp_len > cap) {
        if (cap >= 4u) {
            uint32_t need = (uint32_t)resp_len;
            buf[0] = (uint8_t)((need >> 24) & 0xFFu);
            buf[1] = (uint8_t)((need >> 16) & 0xFFu);
            buf[2] = (uint8_t)((need >> 8) & 0xFFu);
            buf[3] = (uint8_t)(need & 0xFFu);
        }
        free_fn(resp);
        dlclose(dl);
        return 5;
    }
    uint32_t r32 = (uint32_t)resp_len;
    buf[0] = (uint8_t)((r32 >> 24) & 0xFFu);
    buf[1] = (uint8_t)((r32 >> 16) & 0xFFu);
    buf[2] = (uint8_t)((r32 >> 8) & 0xFFu);
    buf[3] = (uint8_t)(r32 & 0xFFu);
    if (resp_len > 0 && resp) memcpy(buf + 4, resp, resp_len);
    free_fn(resp);
    dlclose(dl);
    return 0;
}

#endif /* CM_ORTOOLS_C_ABI_H */
