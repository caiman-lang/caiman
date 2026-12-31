#ifndef CM_HIGHS_C_ABI_H
#define CM_HIGHS_C_ABI_H

#include <dlfcn.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

/* HiGHS C API constants (MIT, pinned against HiGHS 1.x highs_c_api.h) */
enum {
    CM_HIGHS_MATRIX_COLWISE = 1,
    CM_HIGHS_MATRIX_ROWWISE = 2,
    CM_HIGHS_SENSE_MINIMIZE = 1,
    CM_HIGHS_SENSE_MAXIMIZE = -1,
    CM_HIGHS_VARTYPE_CONTINUOUS = 0,
    CM_HIGHS_VARTYPE_INTEGER = 1,
    CM_HIGHS_MODEL_OPTIMAL = 7,
    CM_HIGHS_MODEL_INFEASIBLE = 8,
    CM_HIGHS_MODEL_UNBOUNDED_OR_INFEASIBLE = 9,
    CM_HIGHS_MODEL_UNBOUNDED = 10,
    CM_HIGHS_MODEL_TIME_LIMIT = 13,
    CM_HIGHS_MODEL_ITER_LIMIT = 14
};

typedef struct {
    void* (*create)(void);
    void (*destroy)(void*);
    int (*set_double_option)(void*, const char*, double);
    int (*pass_lp)(void*, int, int, int, int, int, double,
                   const double*, const double*, const double*,
                   const double*, const double*,
                   const int*, const int*, const double*);
    int (*pass_mip)(void*, int, int, int, int, int, double,
                    const double*, const double*, const double*,
                    const double*, const double*,
                    const int*, const int*, const double*, const int*);
    int (*run)(void*);
    int (*get_model_status)(void*);
    int (*get_solution)(void*, double*, double*, double*, double*);
} CmHighsApi;

static inline int32_t cm_highs_contract_probe(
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
    const char* path = getenv("CAIMAN_HIGHS_LIB");
    if (!path || path[0] == '\0') path = "libhighs.so";
    void* dl = dlopen(path, RTLD_NOW | RTLD_LOCAL);
    if (!dl) {
        (void)dlerror();
        return 1; /* SolverMissing */
    }
    dlclose(dl);
    return 0;
}

#endif /* CM_HIGHS_C_ABI_H */
