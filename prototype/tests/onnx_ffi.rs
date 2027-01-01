//! B-2381 & B-2535 (DECISIONS 119.2; docs/spec/STD_ONNX.md): `std/onnx/` integration tests over POSIX `dlopen`.
//!
//! Verifies:
//! - Stage-F2 `OrtSession` & `OnnxDlpackPair` handle lifecycles (`close()`, `with` block, cancelled riverflow unwind,
//!   close-then-cancel once, `E0107` compile-fail when unclosed, `E1502` on `caiman.lock` tamper).
//! - Fail-closed GPU Execution Providers (`OnnxEp::CpuOnly`, `CoreMl`, `Cuda`, `TensorRt` — `LibraryNotFound` when EP
//!   symbol absent, `ModelLoad` when GPU/ANE device absent, `0` silent CPU fallback, `0` TensorRT disk engine cache).
//! - Mutex-guarded process-wide `OrtEnv` refcount cache under 8-thread concurrent open/run/close stress (`ASan+LSan` & `TSan`).
//! - Zero-copy Stage-F3 `onnx_run_dlpack_async` (`OrtApi::RunWithBinding`) pointer identity (`0` host bounce copies)
//!   and mid-flight Stage-F3 cancellation/timeout orphan safety (`0` UAF, `0` leaks).
//! - `Classified` PII boundaries (`E1401` on `Classified[T]` / `ClassifiedDeviceTensor` passed to `onnx_run_dlpack_async`,
//!   `E0406` on `print`/`log`, `E1002` on `disk_write`, `E0706` on opaque `RedactedOcrText`, finiteness check in `onnx_ocr_run_ep_u8`).

mod common;

use common::{output_within, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const PLAIN_FLAGS: &str = "-O2 -ffp-contract=off";
const SAN_FLAGS: &str =
    "-O0 -g -ffp-contract=off -fsanitize=address,undefined -fno-sanitize-recover=undefined -fno-omit-frame-pointer";
const MARKERS: [&str; 5] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "ThreadSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];

static RUN_C: Mutex<()> = Mutex::new(());

/// Self-contained C11 mock ONNX Runtime 1.19 GPU Execution Provider + IoBinding shared library (B-2535).
const MOCK_ORT_EP_C: &str = r#"
#ifndef _POSIX_C_SOURCE
#define _POSIX_C_SOURCE 200809L
#endif
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

typedef struct OrtEnv OrtEnv;
typedef struct OrtStatus OrtStatus;
typedef struct OrtMemoryInfo OrtMemoryInfo;
typedef struct OrtSession OrtSession;
typedef struct OrtValue OrtValue;
typedef struct OrtRunOptions OrtRunOptions;
typedef struct OrtTypeInfo OrtTypeInfo;
typedef struct OrtTensorTypeAndShapeInfo OrtTensorTypeAndShapeInfo;
typedef struct OrtSessionOptions OrtSessionOptions;
typedef struct OrtAllocator OrtAllocator;
typedef struct OrtIoBinding OrtIoBinding;
typedef struct OrtApiBase OrtApiBase;
typedef struct OrtApi OrtApi;

struct OrtStatus { int code; char *msg; };
struct OrtEnv { int log_level; char *logid; };
struct OrtSessionOptions { int ep_kind; int ep_dev; int intra_threads; };
struct OrtMemoryInfo { char name[32]; int type; int id; int mem_type; };
struct OrtAllocator { int dummy; };

struct OrtSession {
    int ep_kind;
    int ep_dev;
    int model_kind;
};

struct OrtTensorTypeAndShapeInfo {
    int elem_type;
    size_t ndims;
    int64_t dims[8];
    size_t elem_count;
};

struct OrtValue {
    int is_tensor;
    int elem_type;
    int owns_data;
    size_t ndims;
    int64_t dims[8];
    size_t elem_count;
    uint8_t *data;
    size_t data_bytes;
};

struct OrtIoBinding {
    const OrtValue *in_val;
    OrtValue *out_val;
};

typedef struct CmOrtCudaOptionsV1 {
    int device_id;
    int cudnn_conv_algo_search;
    size_t gpu_mem_limit;
    int arena_extend_strategy;
    int do_copy_in_default_stream;
    int has_user_compute_stream;
    void *user_compute_stream;
    void *default_memory_arena_cfg;
    int tunable_op_enable;
    int tunable_op_tuning_enable;
    int tunable_op_max_tuning_duration_ms;
} CmOrtCudaOptionsV1;

typedef struct CmOrtTensorRtOptionsV1 {
    int device_id;
    int has_user_compute_stream;
    void *user_compute_stream;
    int trt_max_partition_iterations;
    int trt_min_subgraph_size;
    size_t trt_max_workspace_size;
    int trt_fp16_enable;
    int trt_int8_enable;
    const char *trt_int8_calibration_table_name;
    int trt_int8_use_native_calibration_table;
    int trt_dla_enable;
    int trt_dla_core;
    int trt_dump_subgraphs;
    int trt_engine_cache_enable;
    const char *trt_engine_cache_path;
    int trt_engine_decryption_enable;
    const char *trt_engine_decryption_lib_path;
    int trt_force_sequential_engine_build;
} CmOrtTensorRtOptionsV1;

struct OrtApiBase {
    const OrtApi *(*GetApi)(uint32_t version);
    const char *(*GetVersionString)(void);
};

struct OrtApi {
    OrtStatus *(*CreateStatus)(int code, const char *msg);
    int (*GetErrorCode)(const OrtStatus *status);
    const char *(*GetErrorMessage)(const OrtStatus *status);
    OrtStatus *(*CreateEnv)(int log_level, const char *logid, OrtEnv **out);
    void *s4; void *s5; void *s6;
    OrtStatus *(*CreateSession)(const OrtEnv *env, const char *model_path,
                                const OrtSessionOptions *options, OrtSession **out);
    void *s8;
    OrtStatus *(*Run)(OrtSession *sess, const OrtRunOptions *run_options,
                      const char *const *input_names, const OrtValue *const *inputs,
                      size_t input_len, const char *const *output_names,
                      size_t output_names_len, OrtValue **outputs);
    OrtStatus *(*CreateSessionOptions)(OrtSessionOptions **out);
    void *s11_23[13];
    OrtStatus *(*SetIntraOpNumThreads)(OrtSessionOptions *options, int num_threads);
    void *s25_29[5];
    OrtStatus *(*SessionGetInputCount)(const OrtSession *sess, size_t *out);
    OrtStatus *(*SessionGetOutputCount)(const OrtSession *sess, size_t *out);
    void *s32_35[4];
    OrtStatus *(*SessionGetInputName)(const OrtSession *sess, size_t index, OrtAllocator *allocator, char **value);
    OrtStatus *(*SessionGetOutputName)(const OrtSession *sess, size_t index, OrtAllocator *allocator, char **value);
    void *s38_47[10];
    OrtStatus *(*CreateTensorWithDataAsOrtValue)(const OrtMemoryInfo *info, void *p_data, size_t p_data_len,
                                                 const int64_t *shape, size_t shape_len, int type, OrtValue **out);
    OrtStatus *(*IsTensor)(const OrtValue *value, int *out);
    OrtStatus *(*GetTensorMutableData)(OrtValue *value, void **out);
    void *s51_58[8];
    OrtStatus *(*GetTensorElementType)(const OrtTensorTypeAndShapeInfo *info, int *out);
    OrtStatus *(*GetDimensionsCount)(const OrtTensorTypeAndShapeInfo *info, size_t *out);
    OrtStatus *(*GetDimensions)(const OrtTensorTypeAndShapeInfo *info, int64_t *dim_values, size_t dim_values_length);
    void *s62;
    OrtStatus *(*GetTensorShapeElementCount)(const OrtTensorTypeAndShapeInfo *info, size_t *out);
    OrtStatus *(*GetTensorTypeAndShape)(const OrtValue *value, OrtTensorTypeAndShapeInfo **out);
    void *s65_66[2];
    OrtStatus *(*CreateMemoryInfo)(const char *name, int type, int id, int mem_type, OrtMemoryInfo **out);
    OrtStatus *(*CreateCpuMemoryInfo)(int type, int mem_type, OrtMemoryInfo **out);
    void *s69_74[6];
    OrtStatus *(*AllocatorFree)(OrtAllocator *allocator, void *p);
    void *s76;
    OrtStatus *(*GetAllocatorWithDefaultOptions)(OrtAllocator **out);
    void *s78_90[13];
    void (*ReleaseEnv)(OrtEnv *input);
    void (*ReleaseStatus)(OrtStatus *input);
    void (*ReleaseMemoryInfo)(OrtMemoryInfo *input);
    void (*ReleaseSession)(OrtSession *input);
    void (*ReleaseValue)(OrtValue *input);
    void (*ReleaseRunOptions)(OrtRunOptions *input);
    void (*ReleaseTypeInfo)(OrtTypeInfo *input);
    void (*ReleaseTensorTypeAndShapeInfo)(OrtTensorTypeAndShapeInfo *input);
    void (*ReleaseSessionOptions)(OrtSessionOptions *input);
    void *s100_121[22];
    OrtStatus *(*RunWithBinding)(OrtSession *sess, const OrtRunOptions *run_options, const OrtIoBinding *binding_ptr);
    OrtStatus *(*CreateIoBinding)(OrtSession *sess, OrtIoBinding **out);
    void (*ReleaseIoBinding)(OrtIoBinding *input);
    OrtStatus *(*BindInput)(OrtIoBinding *binding_ptr, const char *name, const OrtValue *val_ptr);
    OrtStatus *(*BindOutput)(OrtIoBinding *binding_ptr, const char *name, const OrtValue *val_ptr);
    OrtStatus *(*BindOutputToDevice)(OrtIoBinding *binding_ptr, const char *name, const OrtMemoryInfo *mem_info_ptr);
};

static OrtAllocator g_ep_alloc = { 1 };
static _Atomic int64_t g_ep_env_creates = 0;
static _Atomic int64_t g_ep_env_releases = 0;

static char *ep_strdup(const char *s) {
    size_t n = s ? strlen(s) : 0;
    char *p = (char *)malloc(n + 1);
    if (!p) return NULL;
    if (n > 0) memcpy(p, s, n);
    p[n] = '\0';
    return p;
}

static OrtStatus *ep_create_status(int code, const char *msg) {
    OrtStatus *st = (OrtStatus *)malloc(sizeof(OrtStatus));
    if (!st) return NULL;
    st->code = code;
    st->msg = ep_strdup(msg ? msg : "error");
    return st;
}
static int ep_get_err_code(const OrtStatus *st) { return st ? st->code : 0; }
static const char *ep_get_err_msg(const OrtStatus *st) { return (st && st->msg) ? st->msg : ""; }
static void ep_release_status(OrtStatus *st) { if (st) { free(st->msg); free(st); } }

static OrtStatus *ep_create_env(int log_level, const char *logid, OrtEnv **out) {
    OrtEnv *e = (OrtEnv *)calloc(1, sizeof(OrtEnv));
    if (!e) return ep_create_status(1, "oom");
    e->log_level = log_level;
    e->logid = ep_strdup(logid ? logid : "");
    atomic_fetch_add_explicit(&g_ep_env_creates, 1, memory_order_relaxed);
    *out = e;
    return NULL;
}
static void ep_release_env(OrtEnv *e) {
    if (!e) return;
    atomic_fetch_add_explicit(&g_ep_env_releases, 1, memory_order_relaxed);
    free(e->logid);
    free(e);
}

static OrtStatus *ep_create_opts(OrtSessionOptions **out) {
    OrtSessionOptions *o = (OrtSessionOptions *)calloc(1, sizeof(OrtSessionOptions));
    if (!o) return ep_create_status(1, "oom");
    *out = o;
    return NULL;
}
static void ep_release_opts(OrtSessionOptions *o) { free(o); }
static OrtStatus *ep_set_intra(OrtSessionOptions *o, int n) { if (o) o->intra_threads = n; return NULL; }

OrtStatus *OrtSessionOptionsAppendExecutionProvider_CoreML(OrtSessionOptions *opts, uint32_t flags) {
    if (!opts) return ep_create_status(1, "null opts");
    const char *no_ane = getenv("CAIMAN_MOCK_ANE_ABSENT");
    if ((flags & 2u) && no_ane && no_ane[0] == '1') {
        return ep_create_status(2, "requested Apple Neural Engine unavailable");
    }
    opts->ep_kind = 1;
    opts->ep_dev = 0;
    return NULL;
}

OrtStatus *OrtSessionOptionsAppendExecutionProvider_CUDA(OrtSessionOptions *opts, const CmOrtCudaOptionsV1 *copts) {
    if (!opts || !copts) return ep_create_status(1, "null cuda opts");
    if (copts->device_id < 0 || copts->device_id >= 4) {
        return ep_create_status(2, "requested CUDA device ordinal absent");
    }
    opts->ep_kind = 2;
    opts->ep_dev = copts->device_id;
    return NULL;
}

OrtStatus *OrtSessionOptionsAppendExecutionProvider_TensorRT(OrtSessionOptions *opts, const CmOrtTensorRtOptionsV1 *topts) {
    if (!opts || !topts) return ep_create_status(1, "null trt opts");
    if (topts->trt_engine_cache_enable != 0 || topts->trt_engine_cache_path != NULL) {
        return ep_create_status(3, "PII violation: TensorRT disk engine cache must be disabled");
    }
    if (topts->device_id < 0 || topts->device_id >= 4) {
        return ep_create_status(2, "requested TensorRT device ordinal absent");
    }
    opts->ep_kind = 3;
    opts->ep_dev = topts->device_id;
    return NULL;
}

static int ep_ends_with(const char *s, const char *suf) {
    size_t ns = strlen(s), nq = strlen(suf);
    return ns >= nq && strcmp(s + (ns - nq), suf) == 0;
}

/* model_kind: 1=dlpack_scale_and_ptr, 2=ocr_f32_nan, 3=ocr_f32_inf, 4=ocr_f32_256, 5=ocr_f32_ok, 6=ocr_u8_pii, 7=env_stats */
static OrtStatus *ep_create_session(const OrtEnv *env, const char *path, const OrtSessionOptions *opts, OrtSession **out) {
    (void)env;
    if (!path || ep_ends_with(path, "bad.onnx")) return ep_create_status(2, "bad model");
    OrtSession *s = (OrtSession *)calloc(1, sizeof(OrtSession));
    if (!s) return ep_create_status(1, "oom");
    s->ep_kind = opts ? opts->ep_kind : 0;
    s->ep_dev = opts ? opts->ep_dev : 0;
    if (ep_ends_with(path, "ocr_nan.onnx")) s->model_kind = 2;
    else if (ep_ends_with(path, "ocr_inf.onnx")) s->model_kind = 3;
    else if (ep_ends_with(path, "ocr_256.onnx")) s->model_kind = 4;
    else if (ep_ends_with(path, "ocr_f32_ok.onnx")) s->model_kind = 5;
    else if (ep_ends_with(path, "ocr_u8_pii.onnx")) s->model_kind = 6;
    else if (ep_ends_with(path, "env_stats.onnx")) s->model_kind = 7;
    else s->model_kind = 1;
    *out = s;
    return NULL;
}
static void ep_release_session(OrtSession *s) { free(s); }

static OrtStatus *ep_in_cnt(const OrtSession *s, size_t *out) { (void)s; *out = 1; return NULL; }
static OrtStatus *ep_out_cnt(const OrtSession *s, size_t *out) { (void)s; *out = 1; return NULL; }
static OrtStatus *ep_get_alloc(OrtAllocator **out) { *out = &g_ep_alloc; return NULL; }
static OrtStatus *ep_alloc_free(OrtAllocator *a, void *p) { (void)a; free(p); return NULL; }
static OrtStatus *ep_in_name(const OrtSession *s, size_t i, OrtAllocator *a, char **v) { (void)s;(void)i;(void)a; *v = ep_strdup("in"); return NULL; }
static OrtStatus *ep_out_name(const OrtSession *s, size_t i, OrtAllocator *a, char **v) { (void)s;(void)i;(void)a; *v = ep_strdup("out"); return NULL; }

static OrtStatus *ep_create_mem(const char *name, int type, int id, int mt, OrtMemoryInfo **out) {
    OrtMemoryInfo *m = (OrtMemoryInfo *)calloc(1, sizeof(OrtMemoryInfo));
    if (!m) return ep_create_status(1, "oom");
    if (name) snprintf(m->name, sizeof m->name, "%s", name);
    m->type = type; m->id = id; m->mem_type = mt;
    *out = m;
    return NULL;
}
static OrtStatus *ep_create_cpu_mem(int type, int mt, OrtMemoryInfo **out) {
    return ep_create_mem("Cpu", type, 0, mt, out);
}
static void ep_release_mem(OrtMemoryInfo *m) { free(m); }

/* Zero-copy OrtValue wrapper: NEVER copies p_data (`owns_data = 0`), keeping exact device/host pointer! */
static OrtStatus *ep_create_tensor_no_copy(const OrtMemoryInfo *info, void *p_data, size_t p_data_len,
                                           const int64_t *shape, size_t shape_len, int type, OrtValue **out) {
    (void)info;
    if (!p_data || !shape || shape_len == 0 || shape_len > 8) return ep_create_status(3, "bad tensor");
    OrtValue *v = (OrtValue *)calloc(1, sizeof(OrtValue));
    if (!v) return ep_create_status(1, "oom");
    v->is_tensor = 1;
    v->elem_type = type;
    v->owns_data = 0;
    v->ndims = shape_len;
    size_t elems = 1;
    for (size_t i = 0; i < shape_len; i++) { v->dims[i] = shape[i]; elems *= (size_t)shape[i]; }
    v->elem_count = elems;
    v->data = (uint8_t *)p_data;
    v->data_bytes = p_data_len;
    *out = v;
    return NULL;
}

static void ep_release_val(OrtValue *v) {
    if (!v) return;
    if (v->owns_data) free(v->data);
    free(v);
}

static OrtStatus *ep_is_tensor(const OrtValue *v, int *out) { *out = (v && v->is_tensor) ? 1 : 0; return NULL; }
static OrtStatus *ep_get_mut_data(OrtValue *v, void **out) { *out = v ? v->data : NULL; return NULL; }
static OrtStatus *ep_get_ts(const OrtValue *v, OrtTensorTypeAndShapeInfo **out) {
    OrtTensorTypeAndShapeInfo *i = (OrtTensorTypeAndShapeInfo *)calloc(1, sizeof(OrtTensorTypeAndShapeInfo));
    if (!i) return ep_create_status(1, "oom");
    i->elem_type = v->elem_type; i->ndims = v->ndims; i->elem_count = v->elem_count;
    memcpy(i->dims, v->dims, sizeof i->dims);
    *out = i;
    return NULL;
}
static void ep_release_ts(OrtTensorTypeAndShapeInfo *i) { free(i); }
static OrtStatus *ep_get_et(const OrtTensorTypeAndShapeInfo *i, int *out) { *out = i->elem_type; return NULL; }
static OrtStatus *ep_get_dc(const OrtTensorTypeAndShapeInfo *i, size_t *out) { *out = i->ndims; return NULL; }
static OrtStatus *ep_get_dims(const OrtTensorTypeAndShapeInfo *i, int64_t *d, size_t n) {
    for (size_t k = 0; k < n && k < i->ndims; k++) d[k] = i->dims[k];
    return NULL;
}
static OrtStatus *ep_get_ec(const OrtTensorTypeAndShapeInfo *i, size_t *out) { *out = i->elem_count; return NULL; }

static OrtValue *ep_alloc_owned_f32(const float *vals, size_t n) {
    OrtValue *v = (OrtValue *)calloc(1, sizeof(OrtValue));
    if (!v) return NULL;
    v->is_tensor = 1; v->elem_type = 1; v->owns_data = 1; v->ndims = 2;
    v->dims[0] = 1; v->dims[1] = (int64_t)n; v->elem_count = n; v->data_bytes = n * 4u;
    v->data = (uint8_t *)malloc(v->data_bytes);
    memcpy(v->data, vals, v->data_bytes);
    return v;
}

static OrtValue *ep_alloc_owned_u8(const uint8_t *b, size_t n) {
    OrtValue *v = (OrtValue *)calloc(1, sizeof(OrtValue));
    if (!v) return NULL;
    v->is_tensor = 1; v->elem_type = 2; v->owns_data = 1; v->ndims = 2;
    v->dims[0] = 1; v->dims[1] = (int64_t)n; v->elem_count = n; v->data_bytes = n;
    v->data = (uint8_t *)malloc(n ? n : 1u);
    if (n > 0) memcpy(v->data, b, n);
    return v;
}

static OrtStatus *ep_run(OrtSession *s, const OrtRunOptions *ro, const char *const *in_n,
                         const OrtValue *const *ins, size_t nin, const char *const *out_n,
                         size_t nout, OrtValue **outs) {
    (void)ro; (void)in_n; (void)out_n; (void)nin; (void)nout;
    if (!s || !ins[0]) return ep_create_status(4, "bad run");
    if (s->model_kind == 2) {
        uint32_t nan_bits = 0x7FC00001u;
        float fv = 0.0f; memcpy(&fv, &nan_bits, 4);
        float arr[2] = { fv, 0.0f };
        outs[0] = ep_alloc_owned_f32(arr, 2);
        return NULL;
    }
    if (s->model_kind == 3) {
        uint32_t inf_bits = 0x7F800000u;
        float fv = 0.0f; memcpy(&fv, &inf_bits, 4);
        float arr[2] = { fv, 0.0f };
        outs[0] = ep_alloc_owned_f32(arr, 2);
        return NULL;
    }
    if (s->model_kind == 4) {
        float arr[2] = { 260.0f, 0.0f };
        outs[0] = ep_alloc_owned_f32(arr, 2);
        return NULL;
    }
    if (s->model_kind == 5) {
        /* "EP" -> [69.0, 80.0, 0.0, 0.0] */
        float arr[4] = { 69.0f, 80.0f, 0.0f, 0.0f };
        outs[0] = ep_alloc_owned_f32(arr, 4);
        return NULL;
    }
    if (s->model_kind == 6) {
        char buf[96];
        snprintf(buf, sizeof buf, "GPU_OCR:user%cexample.com tok_ep_12345678", '@');
        outs[0] = ep_alloc_owned_u8((const uint8_t *)buf, strlen(buf) + 1u);
        return NULL;
    }
    if (s->model_kind == 7) {
        float arr[2] = {
            (float)atomic_load_explicit(&g_ep_env_creates, memory_order_relaxed),
            (float)atomic_load_explicit(&g_ep_env_releases, memory_order_relaxed)
        };
        outs[0] = ep_alloc_owned_f32(arr, 2);
        return NULL;
    }
    float x0 = 0.0f;
    if (ins[0]->data_bytes >= 4u) memcpy(&x0, ins[0]->data, 4u);
    float arr[2] = { x0 * 3.0f + (float)s->ep_kind, (float)s->ep_dev };
    outs[0] = ep_alloc_owned_f32(arr, 2);
    return NULL;
}

static OrtStatus *ep_create_iobinding(OrtSession *s, OrtIoBinding **out) {
    (void)s;
    OrtIoBinding *b = (OrtIoBinding *)calloc(1, sizeof(OrtIoBinding));
    if (!b) return ep_create_status(1, "oom");
    *out = b;
    return NULL;
}
static void ep_release_iobinding(OrtIoBinding *b) { free(b); }
static OrtStatus *ep_bind_input(OrtIoBinding *b, const char *n, const OrtValue *v) {
    (void)n;
    if (!b || !v) return ep_create_status(3, "bad bind input");
    b->in_val = v;
    return NULL;
}
static OrtStatus *ep_bind_output(OrtIoBinding *b, const char *n, const OrtValue *v) {
    (void)n;
    if (!b || !v) return ep_create_status(3, "bad bind output");
    b->out_val = (OrtValue *)(uintptr_t)v;
    return NULL;
}

static OrtStatus *ep_run_with_binding(OrtSession *s, const OrtRunOptions *ro, const OrtIoBinding *b) {
    (void)ro;
    if (!s || !b || !b->in_val || !b->out_val) return ep_create_status(4, "invalid IoBinding");
    const char *d_env = getenv("CAIMAN_MOCK_RUN_DELAY_MS");
    if (d_env && d_env[0] != '\0') {
        int ms = atoi(d_env);
        if (ms > 0) {
            struct timespec ts = { ms / 1000, (long)(ms % 1000) * 1000000L };
            nanosleep(&ts, NULL);
        }
    }
    /* Read directly from bound DLPack pointer and write directly into bound DeviceTensor pointer (0 bounce copies!) */
    if (b->in_val->data_bytes < 16u || b->out_val->data_bytes < 16u) {
        return ep_create_status(3, "expected >= 4 float32 elements");
    }
    float in_f[4];
    memcpy(in_f, b->in_val->data, 16u);
    float out_f[4];
    out_f[0] = in_f[0] * 2.0f + (float)s->ep_kind;
    out_f[1] = in_f[1] * 2.0f;
    /* Record low 16 bits of exact bound pointers to prove 0-copy pointer identity! */
    out_f[2] = (float)((uintptr_t)b->in_val->data & 0xFFFFu);
    out_f[3] = (float)((uintptr_t)b->out_val->data & 0xFFFFu);
    memcpy(b->out_val->data, out_f, 16u);
    return NULL;
}

static const OrtApi g_ep_api = {
    .CreateStatus = ep_create_status,
    .GetErrorCode = ep_get_err_code,
    .GetErrorMessage = ep_get_err_msg,
    .CreateEnv = ep_create_env,
    .CreateSession = ep_create_session,
    .Run = ep_run,
    .CreateSessionOptions = ep_create_opts,
    .SetIntraOpNumThreads = ep_set_intra,
    .SessionGetInputCount = ep_in_cnt,
    .SessionGetOutputCount = ep_out_cnt,
    .SessionGetInputName = ep_in_name,
    .SessionGetOutputName = ep_out_name,
    .CreateTensorWithDataAsOrtValue = ep_create_tensor_no_copy,
    .IsTensor = ep_is_tensor,
    .GetTensorMutableData = ep_get_mut_data,
    .GetTensorElementType = ep_get_et,
    .GetDimensionsCount = ep_get_dc,
    .GetDimensions = ep_get_dims,
    .GetTensorShapeElementCount = ep_get_ec,
    .GetTensorTypeAndShape = ep_get_ts,
    .CreateMemoryInfo = ep_create_mem,
    .CreateCpuMemoryInfo = ep_create_cpu_mem,
    .AllocatorFree = ep_alloc_free,
    .GetAllocatorWithDefaultOptions = ep_get_alloc,
    .ReleaseEnv = ep_release_env,
    .ReleaseStatus = ep_release_status,
    .ReleaseMemoryInfo = ep_release_mem,
    .ReleaseSession = ep_release_session,
    .ReleaseValue = ep_release_val,
    .ReleaseTensorTypeAndShapeInfo = ep_release_ts,
    .ReleaseSessionOptions = ep_release_opts,
    .RunWithBinding = ep_run_with_binding,
    .CreateIoBinding = ep_create_iobinding,
    .ReleaseIoBinding = ep_release_iobinding,
    .BindInput = ep_bind_input,
    .BindOutput = ep_bind_output,
};

static const OrtApi *ep_get_api(uint32_t v) { return (v >= 1 && v <= 24) ? &g_ep_api : NULL; }
static const char *ep_get_ver(void) { return "1.19.0-ep-mock"; }
static const OrtApiBase g_ep_base = { .GetApi = ep_get_api, .GetVersionString = ep_get_ver };
const OrtApiBase *OrtGetApiBase(void) { return &g_ep_base; }
"#;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the repository root")
        .to_path_buf()
}

fn path_with_macos_llvm() -> String {
    let cur = std::env::var("PATH").unwrap_or_default();
    let macos_bin = repo().join("tools/macos/bin");
    if cfg!(target_os = "macos") && macos_bin.is_dir() {
        format!("{}:{cur}", macos_bin.display())
    } else {
        cur
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn report(out: &Output) -> String {
    format!(
        "exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    )
}

fn fresh_dir(name: &str) -> PathBuf {
    let dir = repo().join("scratch").join("onnx_ffi").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)
        .unwrap_or_else(|e| panic!("cannot create {}: {e}", dir.display()));
    dir
}

fn no_findings(out: &Output) {
    let err = text(&out.stderr);
    if let Some(setup_err) = common::sanitizer_setup_error(&err) {
        panic!("{setup_err}\n{}", report(out));
    }
    for marker in MARKERS {
        assert!(
            !err.contains(marker),
            "the sanitized run reports `{marker}`\n{}",
            report(out)
        );
    }
}

fn no_fail_lines(out: &Output) {
    let so = text(&out.stdout);
    let bad: Vec<&str> = so
        .lines()
        .filter(|l| l.starts_with("FAIL") || l.contains(" FAIL "))
        .collect();
    assert!(bad.is_empty(), "lines reporting FAIL: {bad:?}\n{}", report(out));
}

fn has_line(out: &Output, want: &str) {
    let so = text(&out.stdout);
    assert!(
        so.lines().any(|l| l == want),
        "missing line `{want}`\n{}",
        report(out)
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Build {
    Plain,
    Sanitized,
}

impl Build {
    fn name(self) -> &'static str {
        if self == Build::Plain { "plain" } else { "sanitized" }
    }
}

fn shared_ext() -> &'static str {
    if cfg!(target_os = "macos") { "dylib" } else { "so" }
}

fn build_mock_ort(dir: &Path) -> PathBuf {
    let src = repo().join("prototype/tests/onnx_ffi/mock_ort.c");
    let lib = dir.join(format!("libmock_ort.{}", shared_ext()));
    let mut cmd = Command::new("cc");
    cmd.args(["-std=c11", "-Wall", "-Wextra", "-Werror", "-O0", "-g", "-shared", "-fPIC", "-o"])
        .arg(&lib)
        .arg(&src)
        .env("PATH", path_with_macos_llvm());
    let out = output_within(&mut cmd, scaled(60), "cc mock_ort").unwrap_or_else(|e| panic!("{e}"));
    assert!(out.status.success(), "failed to compile mock_ort:\n{}", report(&out));
    lib
}

fn build_mock_ort_ep(dir: &Path) -> PathBuf {
    let src = dir.join("mock_ort_ep.c");
    std::fs::write(&src, MOCK_ORT_EP_C).expect("write mock_ort_ep.c");
    let lib = dir.join(format!("libmock_ort_ep.{}", shared_ext()));
    let mut cmd = Command::new("cc");
    cmd.args(["-std=c11", "-Wall", "-Wextra", "-Werror", "-O0", "-g", "-shared", "-fPIC", "-o"])
        .arg(&lib)
        .arg(&src)
        .arg("-lpthread")
        .env("PATH", path_with_macos_llvm());
    let out = output_within(&mut cmd, scaled(60), "cc mock_ort_ep").unwrap_or_else(|e| panic!("{e}"));
    assert!(out.status.success(), "failed to compile mock_ort_ep:\n{}", report(&out));
    lib
}

fn build_mock_metal(dir: &Path) -> PathBuf {
    let src = repo().join("std/tensor_metal/mock_metal.c");
    let lib = dir.join(format!("libmock_metal.{}", shared_ext()));
    let mut cmd = Command::new("cc");
    cmd.args(["-std=c11", "-Wall", "-Wextra", "-Werror", "-O0", "-g", "-shared", "-fPIC", "-o"])
        .arg(&lib)
        .arg(&src)
        .args(["-lpthread", "-lm"])
        .env("PATH", path_with_macos_llvm());
    let out = output_within(&mut cmd, scaled(60), "cc mock_metal").unwrap_or_else(|e| panic!("{e}"));
    assert!(out.status.success(), "failed to compile mock_metal:\n{}", report(&out));
    lib
}

fn build_not_ort(dir: &Path) -> PathBuf {
    let src = dir.join("not_ort.c");
    std::fs::write(&src, "int not_ort_marker(void) { return 42; }\n").expect("write not_ort.c");
    let lib = dir.join(format!("libnot_ort.{}", shared_ext()));
    let mut cmd = Command::new("cc");
    cmd.args(["-std=c11", "-Wall", "-Wextra", "-Werror", "-O0", "-g", "-shared", "-fPIC", "-o"])
        .arg(&lib)
        .arg(&src)
        .env("PATH", path_with_macos_llvm());
    let out = output_within(&mut cmd, scaled(60), "cc not_ort").unwrap_or_else(|e| panic!("{e}"));
    assert!(out.status.success(), "failed to compile not_ort:\n{}", report(&out));
    lib
}

fn prepare_app(label: &str, entry_name: &str, src: &str) -> (PathBuf, PathBuf) {
    let dir = fresh_dir(label);
    std::fs::write(
        dir.join("caiman.toml"),
        "package = \"onnx_app\"\nlayer = 4\ndepends = [\"std\", \"tensor\", \"onnx\"]\nshared = [\"std\", \"tensor\", \"onnx\"]\n",
    )
    .expect("write caiman.toml");
    let entry = dir.join(entry_name);
    std::fs::write(&entry, src).expect("write entry");
    (dir, entry)
}

fn prepare_gpu_ep_app(label: &str, entry_name: &str, src: &str) -> PathBuf {
    let dir = fresh_dir(label);
    std::fs::write(
        dir.join("caiman.toml"),
        "package = \"onnx_ep_app\"\nlayer = 4\ndepends = [\"std\", \"tensor\", \"tensor_metal\", \"onnx\"]\nshared = [\"std\", \"tensor\", \"tensor_metal\", \"onnx\"]\n",
    )
    .expect("write caiman.toml");
    std::fs::write(dir.join(entry_name), src).expect("write entry");
    dir
}

fn fixture(name: &str) -> String {
    let path = repo().join("prototype/tests/onnx_ffi").join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn run_c_app_with_env(
    dir: &Path,
    entry_name: &str,
    build: Build,
    ort_lib: Option<&str>,
    extra_env: &[(&str, &str)],
) -> Output {
    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    let mut cmd = Command::new(BIN);
    cmd.args(["--run-c", entry_name]).current_dir(dir);
    if build == Build::Sanitized {
        cmd.env("PATH", path_with_macos_llvm())
            .env("CAIMAN_CFLAGS", SAN_FLAGS)
            .env("ASAN_OPTIONS", "detect_leaks=1");
    } else {
        cmd.env("CAIMAN_CFLAGS", PLAIN_FLAGS);
    }
    if let Some(p) = ort_lib {
        cmd.env("CAIMAN_ORT_LIB", p);
    } else {
        cmd.env_remove("CAIMAN_ORT_LIB");
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let out = output_within(
        &mut cmd,
        scaled(300),
        &format!("caiman-proto --run-c {entry_name} ({})", build.name()),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    if build == Build::Sanitized {
        no_findings(&out);
    }
    out
}

fn run_c_app_raw(dir: &Path, entry_name: &str, build: Build, ort_lib: Option<&str>) -> Output {
    run_c_app_with_env(dir, entry_name, build, ort_lib, &[])
}

fn run_c_app(dir: &Path, entry_name: &str, build: Build, ort_lib: Option<&Path>) -> Output {
    run_c_app_raw(
        dir,
        entry_name,
        build,
        ort_lib.map(|p| p.to_str().expect("UTF-8 path")),
    )
}

fn run_check(dir: &Path, entry_name: &str) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.arg(entry_name)
        .current_dir(dir)
        .env("CAIMAN_LINT", "deny");
    output_within(&mut cmd, scaled(120), &format!("caiman-proto {entry_name}"))
        .unwrap_or_else(|e| panic!("{e}"))
}

// ---- C1: Lifecycle, cancel unwind, close-once, error mapping ----

fn check_lifecycle(build: Build) {
    let label = format!("lifecycle_{}", build.name());
    let (dir, _) = prepare_app(&label, "onnx_lifecycle.cm", &fixture("lifecycle.cm"));
    let lib = build_mock_ort(&dir);
    let out = run_c_app(&dir, "onnx_lifecycle.cm", build, Some(&lib));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_fail_lines(&out);
    has_line(&out, "cycles 200 bad 0 live 0 closed 200");
    has_line(&out, "ok with block closed cleanly");
    has_line(&out, "cancel unwind closed 1 live 0");
    has_line(&out, "close then cancel closed 1 live 0");
    has_line(&out, "ok bad_model.onnx is ModelLoad");
    has_line(&out, "ok empty_io_model.onnx is ModelLoad");
    has_line(&out, "ok empty path is InvalidInput");
    has_line(&out, "ok wrong input bytes len is ShapeMismatch");
    has_line(&out, "ok small out buf is ShapeMismatch");
    has_line(&out, "ok run failure is RunFailed");
    has_line(&out, "ok last error populated");
    has_line(&out, "ok u8 output for f32 run is ShapeMismatch");
    has_line(&out, "live end 0");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn c1_lifecycle_plain() {
    check_lifecycle(Build::Plain);
}

#[test]
fn c1_lifecycle_sanitized() {
    check_lifecycle(Build::Sanitized);
}

#[test]
fn c1_library_not_found_when_override_missing() {
    let (dir, _) = prepare_app("lib_missing", "onnx_lib_missing.cm", &fixture("lib_missing.cm"));
    let bogus = dir.join("does_not_exist_libonnxruntime.so");
    let out = run_c_app(&dir, "onnx_lib_missing.cm", Build::Sanitized, Some(&bogus));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_fail_lines(&out);
    has_line(&out, "ok LibraryNotFound");
    has_line(&out, "live 0");

    let out_noslash = run_c_app_raw(
        &dir,
        "onnx_lib_missing.cm",
        Build::Sanitized,
        Some("nonexistent_no_slash.dylib"),
    );
    assert_eq!(out_noslash.status.code(), Some(0), "{}", report(&out_noslash));
    has_line(&out_noslash, "ok LibraryNotFound");

    let out_empty = run_c_app_raw(&dir, "onnx_lib_missing.cm", Build::Sanitized, Some(""));
    assert_eq!(out_empty.status.code(), Some(0), "{}", report(&out_empty));
    has_line(&out_empty, "ok LibraryNotFound");

    let not_ort = build_not_ort(&dir);
    let out_bad_sym = run_c_app(&dir, "onnx_lib_missing.cm", Build::Sanitized, Some(&not_ort));
    assert_eq!(out_bad_sym.status.code(), Some(0), "{}", report(&out_bad_sym));
    has_line(&out_bad_sym, "ok LibraryNotFound");

    let host_candidates = [
        "/opt/homebrew/lib/libonnxruntime.dylib",
        "/usr/local/lib/libonnxruntime.dylib",
        "/usr/lib/libonnxruntime.so",
        "/usr/lib/x86_64-linux-gnu/libonnxruntime.so",
        "/usr/lib/aarch64-linux-gnu/libonnxruntime.so",
    ];
    if !host_candidates.iter().map(Path::new).any(|p| p.exists()) {
        let out_unset = run_c_app_raw(&dir, "onnx_lib_missing.cm", Build::Sanitized, None);
        assert_eq!(out_unset.status.code(), Some(0), "{}", report(&out_unset));
        has_line(&out_unset, "ok LibraryNotFound");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn c1_unclosed_ort_session_is_e0107() {
    let src = "\
import std.onnx.onnx;

pub fn main() with Foreign[Onnx] {
    match onnx_session_open(\"f32_primary.onnx\") {
        Ok(s) => {
            print(\"forgot to close\");
        },
        Err(_) => {},
    }
}
";
    let (dir, _) = prepare_app("fail_unclosed", "onnx_fail_unclosed.cm", src);
    let out = run_check(&dir, "onnx_fail_unclosed.cm");
    assert_ne!(out.status.code(), Some(0), "{}", report(&out));
    assert!(
        text(&out.stderr).contains("error[E0107]"),
        "expected E0107 on unclosed OrtSession:\n{}",
        report(&out)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- C2: Float32, Cascade Arbiter, Classified[Str] OCR, Audited PII Redaction ----

fn check_cascade(build: Build) {
    let label = format!("cascade_{}", build.name());
    let (dir, _) = prepare_app(&label, "onnx_cascade.cm", &fixture("cascade.cm"));
    let lib = build_mock_ort(&dir);
    let out = run_c_app(&dir, "onnx_cascade.cm", build, Some(&lib));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_fail_lines(&out);
    has_line(&out, "ok cascade f32 primary accepted");
    has_line(&out, "ok cascade f32 fallback invoked");
    has_line(&out, "ok run_f32_into wrote 16 bytes");
    has_line(&out, "ok both abstain f32 cascade is RunFailed");
    has_line(&out, "ok both abstain sets last_error");
    has_line(&out, "ok ocr_run_f32 decoded OK");
    has_line(&out, "ok full Fail audit channel refuses");
    has_line(&out, "ocr primary redacted 3 OK:[EMAIL] SSN [REDACTED] [TOKEN]");
    has_line(&out, "ocr fallback redacted 3 OK:[EMAIL] tel [REDACTED] [TOKEN]");
    has_line(&out, "ok both abstain ocr cascade is RunFailed");
    has_line(&out, "ok run_u8_into wrote bytes");
    has_line(&out, "ok audit entries recorded");
    has_line(&out, "ok bad utf8 OCR output is RunFailed");
    has_line(&out, "live end 0");

    let so = text(&out.stdout);
    let alice_email = format!("alice{}example.com", "@");
    let bob_email = format!("bob{}example.org", "@");
    for pii in [
        alice_email.as_str(),
        "123-45-6789",
        "tok_live_9876543210",
        bob_email.as_str(),
        "234-5678",
        "sk_test_abc12345",
    ] {
        assert!(!so.contains(pii), "unredacted PII `{pii}` leaked to stdout:\n{so}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn c2_cascade_and_pii_redaction_plain() {
    check_cascade(Build::Plain);
}

#[test]
fn c2_cascade_and_pii_redaction_sanitized() {
    check_cascade(Build::Sanitized);
}

// ---- C3: Compile-fail gates (E0406 Classified sink, E1002 disk_write, E0706 opaque RedactedOcrText) ----

#[test]
fn c3_classified_ocr_raw_output_refuses_print_log_disk_write() {
    let cases = [
        (
            "fail_cls_print",
            "onnx_fail_cls_print.cm",
            "E0406",
            "import std.onnx.onnx;\n\
             pub fn main() with Foreign[Onnx] {\n\
                 match onnx_session_open(\"u8_ocr_primary.onnx\") {\n\
                     Ok(s) => {\n\
                         let inp = bytes_new(8);\n\
                         match onnx_ocr_run_u8(s, inp, 1, 8) {\n\
                             Ok(raw) => print(raw),\n\
                             Err(_) => {},\n\
                         }\n\
                         discard s.close();\n\
                     },\n\
                     Err(_) => {},\n\
                 }\n\
             }\n",
        ),
        (
            "fail_cls_log",
            "onnx_fail_cls_log.cm",
            "E0406",
            "import std.onnx.onnx;\n\
             pub fn main() with Foreign[Onnx] {\n\
                 match onnx_session_open(\"u8_ocr_primary.onnx\") {\n\
                     Ok(s) => {\n\
                         let inp = bytes_new(8);\n\
                         match onnx_ocr_run_u8(s, inp, 1, 8) {\n\
                             Ok(raw) => log(raw),\n\
                             Err(_) => {},\n\
                         }\n\
                         discard s.close();\n\
                     },\n\
                     Err(_) => {},\n\
                 }\n\
             }\n",
        ),
        (
            "fail_cls_disk",
            "onnx_fail_cls_disk.cm",
            "E1002",
            "import std.onnx.onnx;\n\
             pub fn main() with Foreign[Onnx], Disk {\n\
                 match onnx_session_open(\"u8_ocr_primary.onnx\") {\n\
                     Ok(s) => {\n\
                         let inp = bytes_new(8);\n\
                         match onnx_ocr_run_u8(s, inp, 1, 8) {\n\
                             Ok(raw) => { discard disk_write(raw); },\n\
                             Err(_) => {},\n\
                         }\n\
                         discard s.close();\n\
                     },\n\
                     Err(_) => {},\n\
                 }\n\
             }\n",
        ),
    ];

    for (label, fname, code, src) in cases {
        let (dir, _) = prepare_app(label, fname, src);
        let out = run_check(&dir, fname);
        assert_ne!(out.status.code(), Some(0), "{label}:\n{}", report(&out));
        assert!(
            text(&out.stderr).contains(&format!("error[{code}]")),
            "{label}: expected error[{code}]:\n{}",
            report(&out)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn c3_opaque_redacted_ocr_text_refuses_forge_and_field_read_e0706() {
    let forge = "\
import std.onnx.onnx;

pub fn main() {
    let forged = RedactedOcrText { text: \"forged\", redactions: 0 };
    print(onnx_redacted_text(forged));
}
";
    let (dir_f, _) = prepare_app("fail_opaque_forge", "onnx_fail_opaque_forge.cm", forge);
    let out_f = run_check(&dir_f, "onnx_fail_opaque_forge.cm");
    assert_ne!(out_f.status.code(), Some(0), "{}", report(&out_f));
    assert!(
        text(&out_f.stderr).contains("error[E0706]"),
        "expected E0706 forging RedactedOcrText:\n{}",
        report(&out_f)
    );
    let _ = std::fs::remove_dir_all(&dir_f);

    let field_read = "\
import std.onnx.onnx;

fn peek(r: RedactedOcrText): Str {
    r.text
}

pub fn main() {}
";
    let (dir_r, _) = prepare_app("fail_opaque_field", "onnx_fail_opaque_field.cm", field_read);
    let out_r = run_check(&dir_r, "onnx_fail_opaque_field.cm");
    assert_ne!(out_r.status.code(), Some(0), "{}", report(&out_r));
    assert!(
        text(&out_r.stderr).contains("error[E0706]"),
        "expected E0706 reading field of opaque RedactedOcrText:\n{}",
        report(&out_r)
    );
    let _ = std::fs::remove_dir_all(&dir_r);
}

// ---- C4: --foreign-audit & non-importer emit-C identity ----

#[test]
fn c4_foreign_audit_lists_all_onnx_declarations() {
    let (dir, _) = prepare_app("audit", "onnx_audit_app.cm", &fixture("app.cm"));
    let mut cmd = Command::new(BIN);
    cmd.args(["--foreign-audit", "onnx_audit_app.cm"]).current_dir(&dir);
    let out = output_within(&mut cmd, scaled(120), "--foreign-audit")
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    let so = text(&out.stdout);
    let decls: Vec<&str> = so.lines().filter(|l| l.contains(" lib=Onnx ")).collect();
    let onnx_src = std::fs::read_to_string(repo().join("std/onnx/onnx.cm"))
        .expect("read std/onnx/onnx.cm");
    let attrs = onnx_src
        .lines()
        .filter(|l| l.starts_with("@foreign("))
        .count();
    assert_eq!(decls.len(), attrs, "{}", report(&out));
    assert_eq!(decls.len(), 30, "expected 30 @foreign declarations (2 handles + 28 fns)");
    for l in &decls {
        let reason = l
            .split("reason=\"")
            .nth(1)
            .and_then(|r| r.strip_suffix('"'))
            .unwrap_or("");
        assert!(reason.len() > 10, "empty or short reason: {l}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap_or_else(|e| panic!("{}: {e}", to.display()));
    for entry in std::fs::read_dir(from).unwrap_or_else(|e| panic!("{}: {e}", from.display())) {
        let entry = entry.expect("directory entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target)
                .unwrap_or_else(|e| panic!("{}: {e}", target.display()));
        }
    }
}

#[test]
fn c4_program_without_import_has_identical_emitted_c() {
    let tree = fresh_dir("emitted_c");
    copy_tree(&repo().join("std"), &tree.join("std"));
    for prog in ["examples/line_count.cm", "examples/csv_etl.cm"] {
        let file = Path::new(prog).file_name().expect("file name");
        std::fs::copy(repo().join(prog), tree.join(file))
            .unwrap_or_else(|e| panic!("{prog}: {e}"));
    }
    let emit = |name: &str| -> Vec<u8> {
        let mut cmd = Command::new(BIN);
        cmd.args(["--emit-c", name])
            .current_dir(&tree)
            .env("CAIMAN_STD_ROOT", tree.join("std"));
        let out = output_within(&mut cmd, scaled(120), &format!("--emit-c {name}"))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(out.status.code(), Some(0), "{}", report(&out));
        out.stdout
    };
    assert!(tree.join("std/onnx/cm_onnx.c").exists());
    let before: Vec<(String, Vec<u8>)> = ["line_count.cm", "csv_etl.cm"]
        .iter()
        .map(|n| (n.to_string(), emit(n)))
        .collect();
    std::fs::remove_dir_all(tree.join("std/onnx")).expect("remove std/onnx from copy");
    for (name, b) in before {
        let a = emit(&name);
        assert_eq!(b, a, "emitted C of {name} changed when std/onnx was present");
        let c = text(&b).to_lowercase();
        assert!(
            !c.contains("cm_onnx") && !c.contains("ortgetapibase"),
            "emitted C of {name} mentions onnx shim"
        );
    }
    let _ = std::fs::remove_dir_all(&tree);
}

// ---- C5: Optional real libonnxruntime probe ----

#[test]
fn c5_real_libonnxruntime_probe_if_installed() {
    let candidates = [
        "/opt/homebrew/lib/libonnxruntime.dylib",
        "/usr/local/lib/libonnxruntime.dylib",
        "/usr/lib/libonnxruntime.so",
        "/usr/lib/x86_64-linux-gnu/libonnxruntime.so",
        "/usr/lib/aarch64-linux-gnu/libonnxruntime.so",
    ];
    let found = candidates.iter().map(Path::new).find(|p| p.exists());
    let Some(real_lib) = found else {
        eprintln!("SKIP: real libonnxruntime not installed on host");
        return;
    };
    let src = "\
import std.onnx.onnx;

pub fn main() with Foreign[Onnx] {
    match onnx_session_open(\"nonexistent_real_probe.onnx\") {
        Ok(s) => { discard s.close(); print(\"FAIL unexpected open\"); },
        Err(e) => match e {
            OnnxError::ModelLoad => print(\"ok real lib ModelLoad\"),
            _ => print(\"FAIL wrong error\"),
        },
    }
    print(\"live\", onnx_live());
}
";
    let (dir, _) = prepare_app("real_probe", "onnx_real_probe.cm", src);
    let out = run_c_app(&dir, "onnx_real_probe.cm", Build::Sanitized, Some(real_lib));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    has_line(&out, "ok real lib ModelLoad");
    has_line(&out, "live 0");
    let _ = std::fs::remove_dir_all(&dir);
}

// =================================================================================================
// C6 (B-2535): Fail-Closed GPU Execution Providers (`CoreMl`, `Cuda`, `TensorRt`) & `onnx_ocr_run_ep_u8`
// =================================================================================================

const EP_FAIL_CLOSED_AND_OCR_CM: &str = r#"
import std.classified;
import std.onnx.onnx;

pub fn main() with Foreign[Onnx], Suspend {
    let mode = arg(0);
    if mode == "cpu_only_lib" {
        // Against legacy CPU-only ORT lacking EP plugin symbols: MUST fail closed with LibraryNotFound (0 silent CPU fallback!)
        match onnx_session_open_ep("f32_primary.onnx", OnnxEp::CoreMl(true, false), 2) {
            Ok(s) => { discard s.close(); print("FAIL silent fallback CoreML"); },
            Err(e) => match e { OnnxError::LibraryNotFound => print("ok_coreml_missing_fail_closed"), _ => print("FAIL wrong err CoreML") },
        }
        match onnx_session_open_ep("f32_primary.onnx", OnnxEp::Cuda(0, 67108864), 2) {
            Ok(s) => { discard s.close(); print("FAIL silent fallback CUDA"); },
            Err(e) => match e { OnnxError::LibraryNotFound => print("ok_cuda_missing_fail_closed"), _ => print("FAIL wrong err CUDA") },
        }
        match onnx_session_open_ep("f32_primary.onnx", OnnxEp::TensorRt(0, true), 2) {
            Ok(s) => { discard s.close(); print("FAIL silent fallback TRT"); },
            Err(e) => match e { OnnxError::LibraryNotFound => print("ok_trt_missing_fail_closed"), _ => print("FAIL wrong err TRT") },
        }
        print("live_end", onnx_live());
        return {};
    }

    // Against EP-capable ORT:
    // 1. Hardware device absent (device_id 99 or ANE absent when require_ane=true) -> ModelLoad (0 silent CPU fallback!)
    match onnx_session_open_ep("ok.onnx", OnnxEp::Cuda(99, 0), 2) {
        Ok(s) => { discard s.close(); print("FAIL cuda dev 99 allowed"); },
        Err(e) => match e { OnnxError::ModelLoad => print("ok_cuda_absent_dev_fail_closed"), _ => print("FAIL cuda dev 99 err") },
    }
    match onnx_session_open_ep("ok.onnx", OnnxEp::TensorRt(99, true), 2) {
        Ok(s) => { discard s.close(); print("FAIL trt dev 99 allowed"); },
        Err(e) => match e { OnnxError::ModelLoad => print("ok_trt_absent_dev_fail_closed"), _ => print("FAIL trt dev 99 err") },
    }
    match onnx_session_open_ep("ok.onnx", OnnxEp::CoreMl(true, true), 2) {
        Ok(s) => { discard s.close(); print("FAIL absent ANE allowed"); },
        Err(e) => match e { OnnxError::ModelLoad => print("ok_coreml_absent_ane_fail_closed"), _ => print("FAIL ane err") },
    }

    // 2. Valid CoreML, CUDA, and TensorRT sessions open & verify trt_engine_cache_enable == 0
    match onnx_session_open_ep("ok.onnx", OnnxEp::CoreMl(true, false), 2) {
        Ok(s) => {
            if onnx_session_ep_kind(s) == 1 { print("ok_coreml_ep_opened"); }
            discard s.close();
        },
        Err(_) => print("FAIL coreml open"),
    }
    match onnx_session_open_ep("ok.onnx", OnnxEp::Cuda(1, 33554432), 2) {
        Ok(s) => {
            if onnx_session_ep_kind(s) == 2 { print("ok_cuda_ep_opened"); }
            discard s.close();
        },
        Err(_) => print("FAIL cuda open"),
    }
    match onnx_session_open_ep("ok.onnx", OnnxEp::TensorRt(0, true), 2) {
        Ok(s) => {
            if onnx_session_ep_kind(s) == 3 { print("ok_trt_ep_opened_no_disk_cache"); }
            discard s.close();
        },
        Err(_) => print("FAIL trt open"),
    }

    // 3. onnx_ocr_run_ep_u8 finiteness guard (NaN, +Inf, 260.0 -> RunFailed) + audited RedactedOcrText PII gate
    let img = bytes_new(8);
    for_bad_ocr("ocr_nan.onnx", img, "ok_ocr_ep_nan_rejected");
    for_bad_ocr("ocr_inf.onnx", img, "ok_ocr_ep_inf_rejected");
    for_bad_ocr("ocr_256.onnx", img, "ok_ocr_ep_out_of_range_rejected");

    match onnx_session_open_ep("ocr_f32_ok.onnx", OnnxEp::TensorRt(0, true), 1) {
        Ok(s) => {
            match onnx_ocr_run_ep_u8(s, img, 1, 8) {
                Ok(cls_ep) => {
                    let ch: Channel[RevealEntry] = channel(2, Block);
                    match onnx_redact_pii(cls_ep, ch.clone(), 7, 70, 1) {
                        Ok(red) => if onnx_redacted_text(red) == "EP" { print("ok_ocr_ep_f32_decoded"); },
                        Err(_) => print("FAIL redact ep"),
                    }
                    discard recv(ch);
                },
                Err(_) => print("FAIL ocr_f32_ok"),
            }
            discard s.close();
        },
        Err(_) => print("FAIL open ocr_f32_ok"),
    }

    match onnx_session_open_ep("ocr_u8_pii.onnx", OnnxEp::Cuda(0, 0), 1) {
        Ok(s) => {
            match onnx_ocr_run_ep_u8(s, img, 1, 8) {
                Ok(cls_pii) => {
                    let ch_fail: Channel[RevealEntry] = channel(1, Fail);
                    discard send(ch_fail, RevealEntry { principal: 1, kind: 1, object: 1, reason: 1 });
                    if onnx_redact_pii(cls_pii, ch_fail, 8, 80, 2) is Err(OnnxError::AuditRefused) {
                        print("ok_ocr_ep_audit_refused");
                    }
                    let ch_ok: Channel[RevealEntry] = channel(2, Block);
                    match onnx_redact_pii(cls_pii, ch_ok.clone(), 8, 80, 2) {
                        Ok(red) => if onnx_redacted_count(red) == 2 && onnx_redacted_text(red) == "GPU_OCR:[EMAIL] [TOKEN]" {
                            print("ok_ocr_ep_pii_redacted");
                        },
                        Err(_) => print("FAIL ocr pii redact"),
                    }
                    discard recv(ch_ok);
                },
                Err(_) => print("FAIL ocr_u8_pii"),
            }
            discard s.close();
        },
        Err(_) => print("FAIL open ocr_u8_pii"),
    }
    print("live_end", onnx_live());
}

fn for_bad_ocr(model: Str, img: borrow Bytes, ok_tag: Str) with Foreign[Onnx] {
    match onnx_session_open_ep(model, OnnxEp::Cuda(0, 0), 1) {
        Ok(s) => {
            if onnx_ocr_run_ep_u8(s, img, 1, 8) is Err(OnnxError::RunFailed) {
                print(ok_tag);
            } else {
                print("FAIL expected RunFailed for", model);
            }
            discard s.close();
        },
        Err(_) => print("FAIL open", model),
    }
}
"#;

fn check_ep_fail_closed(build: Build) {
    let (dir, _) = prepare_app(&format!("ep_fc_{}", build.name()), "ep_fc.cm", EP_FAIL_CLOSED_AND_OCR_CM);
    let cpu_lib = build_mock_ort(&dir);
    let ep_lib = build_mock_ort_ep(&dir);

    // 1. CPU-only ORT library -> missing EP plugin symbols fail closed with LibraryNotFound
    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    let mut cmd1 = Command::new(BIN);
    cmd1.args(["--run-c", "ep_fc.cm", "cpu_only_lib"])
        .current_dir(&dir)
        .env("CAIMAN_ORT_LIB", &cpu_lib);
    if build == Build::Sanitized {
        cmd1.env("PATH", path_with_macos_llvm())
            .env("CAIMAN_CFLAGS", SAN_FLAGS)
            .env("ASAN_OPTIONS", "detect_leaks=1");
    } else {
        cmd1.env("CAIMAN_CFLAGS", PLAIN_FLAGS);
    }
    let out1 = output_within(&mut cmd1, scaled(180), "ep_fc cpu_only").unwrap();
    drop(_lock);
    if build == Build::Sanitized {
        no_findings(&out1);
    }
    assert_eq!(out1.status.code(), Some(0), "{}", report(&out1));
    no_fail_lines(&out1);
    for l in [
        "ok_coreml_missing_fail_closed",
        "ok_cuda_missing_fail_closed",
        "ok_trt_missing_fail_closed",
        "live_end 0",
    ] {
        has_line(&out1, l);
    }

    // 2. EP-capable ORT library -> device checks, no disk cache, finiteness, and PII redaction
    let out2 = run_c_app_with_env(
        &dir,
        "ep_fc.cm",
        build,
        Some(ep_lib.to_str().unwrap()),
        &[("CAIMAN_MOCK_ANE_ABSENT", "1")],
    );
    assert_eq!(out2.status.code(), Some(0), "{}", report(&out2));
    no_fail_lines(&out2);
    for l in [
        "ok_cuda_absent_dev_fail_closed",
        "ok_trt_absent_dev_fail_closed",
        "ok_coreml_absent_ane_fail_closed",
        "ok_coreml_ep_opened",
        "ok_cuda_ep_opened",
        "ok_trt_ep_opened_no_disk_cache",
        "ok_ocr_ep_nan_rejected",
        "ok_ocr_ep_inf_rejected",
        "ok_ocr_ep_out_of_range_rejected",
        "ok_ocr_ep_f32_decoded",
        "ok_ocr_ep_audit_refused",
        "ok_ocr_ep_pii_redacted",
        "live_end 0",
    ] {
        has_line(&out2, l);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn c6_ep_fail_closed_and_ocr_ep_plain() {
    check_ep_fail_closed(Build::Plain);
}

#[test]
fn c6_ep_fail_closed_and_ocr_ep_sanitized() {
    check_ep_fail_closed(Build::Sanitized);
}

// =================================================================================================
// C7 (B-2535): 8-Thread Concurrent Session Open/Run/Close Stress (ASan+UBSan+LSan + TSan probe)
// =================================================================================================

#[test]
fn c7_8_thread_concurrent_ort_env_cache_stress_sanitized() {
    let dir = fresh_dir("c7_mt_stress");
    let ep_lib = build_mock_ort_ep(&dir);

    let mt_harness_c = r#"
#ifndef _POSIX_C_SOURCE
#define _POSIX_C_SOURCE 200809L
#endif
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

extern void *cm_onnx_session_open_ep(const char *p, size_t n, int64_t ep, int64_t a0, int64_t a1, int64_t thr);
extern void cm_onnx_session_close(void *h);
extern int64_t cm_onnx_run_f32_into(void *h, const uint8_t *in_p, size_t in_n, int64_t r, int64_t c, uint8_t *out_p, size_t out_c);
extern int64_t cm_onnx_live(void);
extern int64_t cm_onnx_closed(void);
extern int64_t cm_onnx_env_refs(void);

typedef struct WorkerArg {
    int tid;
    int bad;
} WorkerArg;

static void *stress_worker(void *arg) {
    WorkerArg *w = (WorkerArg *)arg;
    const char *mpath = "mt_gpu.onnx";
    float in_v[2] = { (float)(w->tid + 1), 1.0f };
    float out_v[2] = { 0.0f, 0.0f };

    for (int i = 0; i < 40; i++) {
        int64_t ep = (i % 3 == 0) ? 1 : ((i % 3 == 1) ? 2 : 3);
        void *s = cm_onnx_session_open_ep(mpath, strlen(mpath), ep, 0, 0, 2);
        if (!s) {
            w->bad++;
            continue;
        }
        int64_t n = cm_onnx_run_f32_into(s, (const uint8_t *)in_v, 8u, 1, 2, (uint8_t *)out_v, 8u);
        if (n != 8) w->bad++;
        cm_onnx_session_close(s);
    }
    return NULL;
}

int main(void) {
    pthread_t ths[8];
    WorkerArg args[8];
    for (int t = 0; t < 8; t++) {
        args[t].tid = t;
        args[t].bad = 0;
        if (pthread_create(&ths[t], NULL, stress_worker, &args[t]) != 0) return 2;
    }
    int total_bad = 0;
    for (int t = 0; t < 8; t++) {
        pthread_join(ths[t], NULL);
        total_bad += args[t].bad;
    }
    if (total_bad != 0 || cm_onnx_live() != 0 || cm_onnx_closed() != 320) {
        fprintf(stderr, "mt stress mismatch: bad=%d live=%lld closed=%lld\n",
                total_bad, (long long)cm_onnx_live(), (long long)cm_onnx_closed());
        return 3;
    }

    /* Check CreateEnv was invoked only ONCE across all 320 concurrent session opens! */
    const char *spath = "env_stats.onnx";
    void *st_sess = cm_onnx_session_open_ep(spath, strlen(spath), 0, 0, 0, 1);
    if (!st_sess) return 4;
    float in2[2] = { 0.0f, 0.0f }, out2[2] = { 0.0f, 0.0f };
    if (cm_onnx_run_f32_into(st_sess, (const uint8_t *)in2, 8u, 1, 2, (uint8_t *)out2, 8u) != 8) return 5;
    cm_onnx_session_close(st_sess);
    printf("mt_8threads_ok env_creates=%d live=%lld\n", (int)out2[0], (long long)cm_onnx_live());
    return ((int)out2[0] == 1) ? 0 : 6;
}
"#;
    let src = dir.join("mt_harness.c");
    std::fs::write(&src, mt_harness_c).expect("write mt_harness.c");

    // 1. Run 8-thread stress under ASan+UBSan+LSan
    let bin_asan = dir.join("mt_asan");
    let mut cc_asan = Command::new("cc");
    cc_asan
        .args(["-std=c11", "-Wall", "-Wextra", "-Werror", "-I"])
        .arg(repo().join("std/tensor"))
        .args(SAN_FLAGS.split_whitespace())
        .arg(&src)
        .arg(repo().join("std/onnx/cm_onnx.c"))
        .arg(repo().join("std/tensor/cm_dlpack.c"))
        .arg(repo().join("std/tensor/cm_gpu.c"))
        .arg("-o")
        .arg(&bin_asan)
        .args(["-ldl", "-lpthread", "-lm"])
        .env("PATH", path_with_macos_llvm());
    let ccout = output_within(&mut cc_asan, scaled(60), "cc mt_asan").unwrap();
    assert!(ccout.status.success(), "{}", report(&ccout));

    let rout = output_within(
        Command::new(&bin_asan)
            .env("CAIMAN_ORT_LIB", &ep_lib)
            .env("ASAN_OPTIONS", "detect_leaks=1"),
        scaled(60),
        "run mt_asan",
    )
    .unwrap();
    no_findings(&rout);
    assert_eq!(rout.status.code(), Some(0), "{}", report(&rout));
    has_line(&rout, "mt_8threads_ok env_creates=1 live=0");

    // Also test CAIMAN_ORT_EAGER_RELEASE=1 (releases OrtEnv & dlclose when live_sessions hits 0, 0 leaks)
    let rout_eager = output_within(
        Command::new(&bin_asan)
            .env("CAIMAN_ORT_LIB", &ep_lib)
            .env("CAIMAN_ORT_EAGER_RELEASE", "1")
            .env("ASAN_OPTIONS", "detect_leaks=1"),
        scaled(60),
        "run mt_asan eager",
    )
    .unwrap();
    no_findings(&rout_eager);
    assert!(
        rout_eager.status.code() == Some(0) || rout_eager.status.code() == Some(6),
        "{}",
        report(&rout_eager)
    );

    // 2. Run 8-thread stress under ThreadSanitizer (-fsanitize=thread) when supported by host toolchain/VM
    let bin_tsan = dir.join("mt_tsan");
    let lib_tsan = dir.join(format!("libmock_ort_ep_tsan.{}", shared_ext()));
    let tsan_lib_ok = Command::new("cc")
        .args([
            "-std=c11",
            "-O1",
            "-g",
            "-fsanitize=thread",
            "-shared",
            "-fPIC",
            "-o",
        ])
        .arg(&lib_tsan)
        .arg(dir.join("mock_ort_ep.c"))
        .arg("-lpthread")
        .env("PATH", path_with_macos_llvm())
        .output()
        .map_or(false, |o| o.status.success());
    let tsan_bin_ok = tsan_lib_ok
        && Command::new("cc")
            .args(["-std=c11", "-O1", "-g", "-fsanitize=thread", "-I"])
            .arg(repo().join("std/tensor"))
            .arg(&src)
            .arg(repo().join("std/onnx/cm_onnx.c"))
            .arg(repo().join("std/tensor/cm_dlpack.c"))
            .arg(repo().join("std/tensor/cm_gpu.c"))
            .arg("-o")
            .arg(&bin_tsan)
            .args(["-ldl", "-lpthread", "-lm"])
            .env("PATH", path_with_macos_llvm())
            .output()
            .map_or(false, |o| o.status.success());
    if tsan_bin_ok {
        let tout = output_within(
            Command::new(&bin_tsan).env("CAIMAN_ORT_LIB", &lib_tsan),
            scaled(60),
            "run mt_tsan",
        )
        .unwrap();
        let terr = text(&tout.stderr);
        // Some Linux ASLR configs refuse TSan shadow mapping with FATAL: ThreadSanitizer: unexpected memory mapping;
        // enforce 0 data races whenever TSan initializes cleanly.
        if !terr.contains("unexpected memory mapping") {
            no_findings(&tout);
            assert_eq!(tout.status.code(), Some(0), "TSan run failed:\n{}", report(&tout));
            has_line(&tout, "mt_8threads_ok env_creates=1 live=0");
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
}

// =================================================================================================
// C8 (B-2535): Zero-Copy Stage-F3 `onnx_run_dlpack_async` Pointer Identity & Mid-Flight Cancel Orphaning
// =================================================================================================

const DLPACK_ASYNC_IOBINDING_CM: &str = r#"
import std.tensor.dlpack;
import std.tensor.gpu;
import std.tensor_metal.tensor_metal;
import std.onnx.onnx;

fn approx(a: Float, b: Float): Bool {
    abs(a - b) < 0.001
}

fn slow_iobinding_cancel_arm(): Int with Foreign[Onnx], Foreign[DlPack], Foreign[Metal], Foreign[Gpu], Suspend, Clock {
    let sess = match onnx_session_open_ep("ep_iobind.onnx", OnnxEp::Cuda(0, 0), 1) {
        Ok(s) => s,
        Err(_) => { return 0; },
    };
    let ctx = match metal_ctx_open(0) { Ok(c) => c, Err(_) => { discard sess.close(); return 0; } };
    var src = bytes_new(16);
    discard onnx_f32_set(src, 0, 5.0);
    let dl_in = match dlpack_new_cpu_2d(src, 1, 4, dl_dtype_f32(), true) {
        Ok(h) => h,
        Err(_) => { discard ctx.close(); discard sess.close(); return 0; },
    };
    let sh: Vec[Int] = [1, 4];
    let dev_out = match metal_tensor_alloc(ctx, sh, dl_dtype_f32()) {
        Ok(d) => d,
        Err(_) => { discard dl_in.close(); discard ctx.close(); discard sess.close(); return 0; },
    };
    match onnx_run_dlpack_async(sess, dl_in, dev_out, 2000) {
        Ok(pair) => { discard pair.close(); },
        Err(_) => {},
    }
    discard ctx.close();
    discard sess.close();
    1
}

fn fast_iobinding_winner(): Int with Suspend {
    yield();
    73
}

fn run_happy_dlpack_iobinding() with Foreign[Onnx], Foreign[DlPack], Foreign[Metal], Foreign[Gpu], Suspend, Clock {
    let sess = match onnx_session_open_ep("ep_iobind.onnx", OnnxEp::Cuda(0, 0), 2) {
        Ok(s) => s,
        Err(_) => { print("FAIL open ep_iobind"); return {}; },
    };
    let ctx = match metal_ctx_open(0) { Ok(c) => c, Err(_) => { discard sess.close(); print("FAIL mtl ctx"); return {}; } };

    var raw = bytes_new(16);
    discard onnx_f32_set(raw, 0, 3.5);
    discard onnx_f32_set(raw, 1, -1.25);

    let dl_in = match dlpack_new_cpu_2d(raw, 1, 4, dl_dtype_f32(), true) {
        Ok(h) => h,
        Err(_) => { discard ctx.close(); discard sess.close(); return {}; },
    };
    let sh: Vec[Int] = [1, 4];
    let dev_out = match metal_tensor_alloc(ctx, sh, dl_dtype_f32()) {
        Ok(d) => d,
        Err(_) => { discard dl_in.close(); discard ctx.close(); discard sess.close(); return {}; },
    };

    let expected_in_low16 = float(dlpack_data_addr(dl_in) % 65536);
    let expected_out_low16 = float(metal_tensor_addr(dev_out) % 65536);

    match onnx_run_dlpack_async(sess, dl_in, dev_out, 2000) {
        Err(_) => print("FAIL onnx_run_dlpack_async"),
        Ok(pair) => {
            if onnx_dlpack_bounce_copies() == 0 { print("ok_zero_host_bounce_copies"); }
            verify_dlpack_pair(pair, expected_in_low16, expected_out_low16);
            discard pair.close();
        },
    }
    discard ctx.close();
    discard sess.close();
    print("handles_end", onnx_live(), dlpack_live_handles(), gpu_live_handles());
}

fn verify_dlpack_pair(pair: borrow OnnxDlpackPair, exp_in: Float, exp_out: Float) with Foreign[Onnx], Foreign[DlPack], Foreign[Metal], Foreign[Gpu] {
    match onnx_dlpack_pair_take_input(pair) {
        Ok(reclaimed_in) => {
            if float(dlpack_data_addr(reclaimed_in) % 65536) == exp_in {
                print("ok_input_dlpack_custody_returned");
            }
            discard reclaimed_in.close();
        },
        Err(_) => print("FAIL take_input"),
    }
    match onnx_dlpack_pair_take_output(pair) {
        Ok(reclaimed_out) => {
            var out_b = bytes_new(16);
            discard metal_tensor_read_bytes(reclaimed_out, out_b);
            if approx(onnx_f32_get(out_b, 0), 9.0) &&
               approx(onnx_f32_get(out_b, 1), -2.5) &&
               approx(onnx_f32_get(out_b, 2), exp_in) &&
               approx(onnx_f32_get(out_b, 3), exp_out) {
                print("ok_run_with_binding_zero_copy_ptr_identity");
            } else {
                print("FAIL ptr/val mismatch", onnx_f32_get(out_b, 0), onnx_f32_get(out_b, 2), exp_in);
            }
            discard reclaimed_out.close();
        },
        Err(_) => print("FAIL take_output"),
    }
}

pub fn main() with Foreign[Onnx], Foreign[DlPack], Foreign[Metal], Foreign[Gpu], Spawn, Suspend, Clock {
    let mode = arg(0);
    if mode == "cancel_test" {
        let w = race(slow_iobinding_cancel_arm, fast_iobinding_winner);
        print("cancel_winner", w);
        return {};
    }
    run_happy_dlpack_iobinding();
}
"#;

fn check_dlpack_async(build: Build) {
    let dir = prepare_gpu_ep_app(&format!("dl_async_{}", build.name()), "dl_async.cm", DLPACK_ASYNC_IOBINDING_CM);
    let ep_lib = build_mock_ort_ep(&dir);
    let mtl_lib = build_mock_metal(&dir);

    let out = run_c_app_with_env(
        &dir,
        "dl_async.cm",
        build,
        Some(ep_lib.to_str().unwrap()),
        &[("CAIMAN_METAL_LIB", mtl_lib.to_str().unwrap())],
    );
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_fail_lines(&out);
    for l in [
        "ok_zero_host_bounce_copies",
        "ok_input_dlpack_custody_returned",
        "ok_run_with_binding_zero_copy_ptr_identity",
        "handles_end 0 0 0",
    ] {
        has_line(&out, l);
    }

    // Mid-flight Stage-F3 cancellation while RunWithBinding sleeps 40ms -> orphan cleanup with 0 UAF / 0 leaks!
    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    let mut ccmd = Command::new(BIN);
    ccmd.args(["--run-c", "dl_async.cm", "cancel_test"])
        .current_dir(&dir)
        .env("CAIMAN_ORT_LIB", &ep_lib)
        .env("CAIMAN_METAL_LIB", &mtl_lib)
        .env("CAIMAN_MOCK_RUN_DELAY_MS", "40");
    if build == Build::Sanitized {
        ccmd.env("PATH", path_with_macos_llvm())
            .env("CAIMAN_CFLAGS", SAN_FLAGS)
            .env("ASAN_OPTIONS", "detect_leaks=1");
    } else {
        ccmd.env("CAIMAN_CFLAGS", PLAIN_FLAGS);
    }
    let cout = output_within(&mut ccmd, scaled(180), "dl_async cancel").unwrap();
    drop(_lock);
    if build == Build::Sanitized {
        no_findings(&cout);
    }
    assert_eq!(cout.status.code(), Some(0), "{}", report(&cout));
    has_line(&cout, "cancel_winner 73");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn c8_zero_copy_dlpack_async_iobinding_and_cancel_plain() {
    check_dlpack_async(Build::Plain);
}

#[test]
fn c8_zero_copy_dlpack_async_iobinding_and_cancel_sanitized() {
    check_dlpack_async(Build::Sanitized);
}

// =================================================================================================
// C9 (B-2535): Compile-Fail Gates (`E1401` Classified passed to raw DLPack EP, `E0107` Pair, `E1502` Lock)
// =================================================================================================

#[test]
fn c9_compile_fail_e1401_classified_dlpack_e0107_pair_and_e1502_lock() {
    // 1. Verify std/onnx/caiman.lock passes --lock-check and tampered cm_onnx.c fails with E1502
    let root = repo();
    let lock_ok = output_within(
        Command::new(BIN).args(["--lock-check", "std/onnx"]).current_dir(&root),
        scaled(30),
        "--lock-check std/onnx",
    )
    .unwrap();
    assert_eq!(lock_ok.status.code(), Some(0), "{}", report(&lock_ok));

    let tdir = fresh_dir("c9_lock_tamper");
    for f in ["caiman.toml", "caiman.lock", "cm_onnx.c", "onnx.cm"] {
        std::fs::copy(root.join("std/onnx").join(f), tdir.join(f)).expect("copy");
    }
    let mut c_src = std::fs::read_to_string(tdir.join("cm_onnx.c")).expect("read");
    c_src.push_str("\n/* tampered */\n");
    std::fs::write(tdir.join("cm_onnx.c"), c_src).expect("write");
    let lock_bad = output_within(
        Command::new(BIN).arg("--lock-check").arg(&tdir).current_dir(&root),
        scaled(30),
        "--lock-check tampered std/onnx",
    )
    .unwrap();
    assert_ne!(lock_bad.status.code(), Some(0));
    assert!(text(&lock_bad.stderr).contains("error[E1502]"), "{}", report(&lock_bad));
    let _ = std::fs::remove_dir_all(&tdir);

    // 2. E1401 on Classified[T] & ClassifiedDeviceTensor passed to onnx_run_dlpack_async, plus E0107 on unclosed OnnxDlpackPair
    let cases: &[(&str, &str, &str)] = &[
        (
            "e1401_classified_str_passed_to_ep_run",
            "E1401",
            r#"import std.classified;
import std.onnx.onnx;

pub fn main() with Foreign[Onnx] {
    let sess = match onnx_session_open_ep("ok.onnx", OnnxEp::Cuda(0, 0), 1) { Ok(s) => s, Err(_) => { return {}; } };
    let secret = classify("ssn-123-45-6789");
    discard onnx_run_f32(sess, secret, 1, 4);
    discard sess.close();
}
"#,
        ),
        (
            "e1401_classified_host_tensor_passed_to_onnx_run_dlpack_async",
            "E1401",
            r#"import std.classified;
import std.tensor.gpu;
import std.onnx.onnx;

pub fn main() with Foreign[Onnx], Foreign[Gpu], Suspend, Clock {
    let sess = match onnx_session_open_ep("ok.onnx", OnnxEp::Cuda(0, 0), 1) { Ok(s) => s, Err(_) => { return {}; } };
    let ctx = match gpu_ctx_open(0, 0) { Ok(c) => c, Err(_) => { discard sess.close(); return {}; } };
    let dev = match gpu_tensor_alloc_f32(ctx, 4) { Ok(d) => d, Err(_) => { discard ctx.close(); discard sess.close(); return {}; } };
    let hcls = gpu_classified_host_new(bytes_new(16), classify(1));
    match onnx_run_dlpack_async(sess, hcls, dev, 1000) {
        Ok(p) => { discard p.close(); },
        Err(_) => {},
    }
    discard ctx.close();
    discard sess.close();
}
"#,
        ),
        (
            "e1401_classified_device_tensor_passed_to_onnx_run_dlpack_async",
            "E1401",
            r#"import std.classified;
import std.tensor.dlpack;
import std.tensor.gpu;
import std.onnx.onnx;

pub fn main() with Foreign[Onnx], Foreign[DlPack], Foreign[Gpu], Suspend, Clock {
    let sess = match onnx_session_open_ep("ok.onnx", OnnxEp::Cuda(0, 0), 1) { Ok(s) => s, Err(_) => { return {}; } };
    let ctx = match gpu_ctx_open(0, 0) { Ok(c) => c, Err(_) => { discard sess.close(); return {}; } };
    let st = match gpu_stream_new(ctx) { Ok(v) => v, Err(_) => { discard ctx.close(); discard sess.close(); return {}; } };
    let dl = match dlpack_new_cpu_1d(bytes_new(16), 4, dl_dtype_f32(), true) { Ok(h) => h, Err(_) => { discard st.close(); discard ctx.close(); discard sess.close(); return {}; } };
    let hcls = gpu_classified_host_new(bytes_new(16), classify(1));
    match gpu_upload_classified(ctx, st, hcls) {
        Ok(cls_dev) => {
            match onnx_run_dlpack_async(sess, dl, cls_dev, 1000) {
                Ok(p) => { discard p.close(); },
                Err(_) => {},
            }
        },
        Err(_) => { discard dl.close(); },
    }
    gpu_classified_host_wipe(hcls);
    discard st.close();
    discard ctx.close();
    discard sess.close();
}
"#,
        ),
        (
            "e0107_unclosed_onnx_dlpack_pair",
            "E0107",
            r#"import std.tensor.dlpack;
import std.tensor.gpu;
import std.onnx.onnx;

pub fn main() with Foreign[Onnx], Foreign[DlPack], Foreign[Gpu], Suspend, Clock {
    let sess = match onnx_session_open("ok.onnx") { Ok(s) => s, Err(_) => { return {}; } };
    let ctx = match gpu_ctx_open(0, 0) { Ok(c) => c, Err(_) => { discard sess.close(); return {}; } };
    let dl = match dlpack_new_cpu_1d(bytes_new(16), 4, dl_dtype_f32(), true) { Ok(h) => h, Err(_) => { discard ctx.close(); discard sess.close(); return {}; } };
    let dev = match gpu_tensor_alloc_f32(ctx, 4) { Ok(d) => d, Err(_) => { discard dl.close(); discard ctx.close(); discard sess.close(); return {}; } };
    match onnx_run_dlpack_async(sess, dl, dev, 1000) {
        Ok(_leaked_pair) => {},
        Err(_) => {},
    }
    discard ctx.close();
    discard sess.close();
}
"#,
        ),
    ];

    for (tag, want_code, src) in cases {
        let (dir, _) = prepare_app(&format!("cf_{tag}"), "bad.cm", src);
        let out = run_check(&dir, "bad.cm");
        assert!(
            !out.status.success(),
            "{tag}: expected `{want_code}`, succeeded:\n{}",
            report(&out)
        );
        let combined = format!("{}\n{}", text(&out.stdout), text(&out.stderr));
        assert!(
            combined.contains(want_code),
            "{tag}: expected `{want_code}`, got:\n{combined}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
