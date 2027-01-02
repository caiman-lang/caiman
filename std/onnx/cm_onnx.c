/* B-2381 / B-2441 / B-2535 (DECISIONS 119.2; docs/spec/STD_ONNX.md): POSIX dlopen shim for ONNX Runtime C API
   (OrtApiBase / OrtApi). Mutex-guarded shared OrtEnv + dlopen refcount cache with process-exit cleanup (0 LSan leaks),
   fail-closed GPU Execution Providers (CoreML, CUDA, TensorRT; 0 silent CPU fallback), zero per-call malloc/free in
   *_into paths, and zero-copy Stage-F3 RunWithBinding over DlTensorHandle + DeviceTensor handles. */

#ifndef _POSIX_C_SOURCE
#define _POSIX_C_SOURCE 200809L
#endif
#ifdef __APPLE__
#ifndef _DARWIN_C_SOURCE
#define _DARWIN_C_SOURCE
#endif
#endif

#include <dlfcn.h>
#include <limits.h>
#ifdef __APPLE__
#include <mach-o/dyld.h>
#include <mach-o/loader.h>
#include <mach-o/nlist.h>
#endif
#include <pthread.h>
#include <stdatomic.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define CM_ONNX_MAX_BYTES (64u * 1024u * 1024u)
#define CM_ONNX_MAX_DIMS 16
#define CM_ONNX_MAX_DLPACK_JOBS 128

#define CM_OX_OK 0
#define CM_OX_ERR_LIB (-1)
#define CM_OX_ERR_MODEL (-2)
#define CM_OX_ERR_SHAPE (-3)
#define CM_OX_ERR_RUN (-4)
#define CM_OX_ERR_INPUT (-5)

#define CM_OX_EP_CPU 0
#define CM_OX_EP_COREML 1
#define CM_OX_EP_CUDA 2
#define CM_OX_EP_TENSORRT 3

#define CM_ORT_TYPE_FLOAT 1
#define CM_ORT_TYPE_UINT8 2
#define CM_ORT_TYPE_INT8 3
#define CM_ORT_TYPE_FLOAT16 10

#define CM_ORT_LOG_ERROR 3
#define CM_ORT_ALLOC_DEVICE 1
#define CM_ORT_MEM_DEFAULT 0

#define CM_GPU_VRAM_FLAG_PRIVATE (1u << 0u)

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

/* Binary-compatible ONNX Runtime 1.x OrtApiBase / OrtApi vtable prefix (slots 0..138).
   Note: legacy 101-slot mocks ("1.17.0-mock") are never dereferenced past slot 100. */
struct OrtApiBase {
    const OrtApi *(*GetApi)(uint32_t version);
    const char *(*GetVersionString)(void);
};

struct OrtApi {
    OrtStatus *(*CreateStatus)(int code, const char *msg);                          /* 0 */
    int (*GetErrorCode)(const OrtStatus *status);                                   /* 1 */
    const char *(*GetErrorMessage)(const OrtStatus *status);                        /* 2 */
    OrtStatus *(*CreateEnv)(int log_level, const char *logid, OrtEnv **out);        /* 3 */
    void *CreateEnvWithCustomLogger;                                                /* 4 */
    void *EnableTelemetryEvents;                                                    /* 5 */
    void *DisableTelemetryEvents;                                                   /* 6 */
    OrtStatus *(*CreateSession)(const OrtEnv *env, const char *model_path,
                                const OrtSessionOptions *options, OrtSession **out);/* 7 */
    void *CreateSessionFromArray;                                                   /* 8 */
    OrtStatus *(*Run)(OrtSession *sess, const OrtRunOptions *run_options,
                      const char *const *input_names, const OrtValue *const *inputs,
                      size_t input_len, const char *const *output_names,
                      size_t output_names_len, OrtValue **outputs);                 /* 9 */
    OrtStatus *(*CreateSessionOptions)(OrtSessionOptions **out);                    /* 10 */
    void *SetOptimizedModelFilePath;                                                /* 11 */
    void *CloneSessionOptions;                                                      /* 12 */
    void *SetSessionExecutionMode;                                                  /* 13 */
    void *EnableProfiling;                                                          /* 14 */
    void *DisableProfiling;                                                         /* 15 */
    void *EnableMemPattern;                                                         /* 16 */
    void *DisableMemPattern;                                                        /* 17 */
    void *EnableCpuMemArena;                                                        /* 18 */
    void *DisableCpuMemArena;                                                       /* 19 */
    void *SetSessionLogId;                                                          /* 20 */
    void *SetSessionLogVerbosityLevel;                                              /* 21 */
    void *SetSessionLogSeverityLevel;                                               /* 22 */
    void *SetSessionGraphOptimizationLevel;                                         /* 23 */
    OrtStatus *(*SetIntraOpNumThreads)(OrtSessionOptions *options, int num_threads);/* 24 */
    void *SetInterOpNumThreads;                                                     /* 25 */
    void *CreateCustomOpDomain;                                                     /* 26 */
    void *CustomOpDomain_Add;                                                       /* 27 */
    void *AddCustomOpDomain;                                                        /* 28 */
    void *RegisterCustomOpsLibrary;                                                 /* 29 */
    OrtStatus *(*SessionGetInputCount)(const OrtSession *sess, size_t *out);        /* 30 */
    OrtStatus *(*SessionGetOutputCount)(const OrtSession *sess, size_t *out);       /* 31 */
    void *SessionGetOverridableInitializerCount;                                    /* 32 */
    void *SessionGetInputTypeInfo;                                                  /* 33 */
    void *SessionGetOutputTypeInfo;                                                 /* 34 */
    void *SessionGetOverridableInitializerTypeInfo;                                 /* 35 */
    OrtStatus *(*SessionGetInputName)(const OrtSession *sess, size_t index,
                                      OrtAllocator *allocator, char **value);       /* 36 */
    OrtStatus *(*SessionGetOutputName)(const OrtSession *sess, size_t index,
                                       OrtAllocator *allocator, char **value);      /* 37 */
    void *SessionGetOverridableInitializerName;                                     /* 38 */
    void *CreateRunOptions;                                                         /* 39 */
    void *RunOptionsSetRunLogVerbosityLevel;                                        /* 40 */
    void *RunOptionsSetRunLogSeverityLevel;                                         /* 41 */
    void *RunOptionsSetRunTag;                                                      /* 42 */
    void *RunOptionsGetRunLogVerbosityLevel;                                        /* 43 */
    void *RunOptionsGetRunLogSeverityLevel;                                         /* 44 */
    void *RunOptionsGetRunTag;                                                      /* 45 */
    void *RunOptionsSetTerminate;                                                   /* 46 */
    void *RunOptionsUnsetTerminate;                                                 /* 47 */
    void *CreateTensorAsOrtValue;                                                   /* 48 */
    OrtStatus *(*CreateTensorWithDataAsOrtValue)(const OrtMemoryInfo *info,
                                                 void *p_data, size_t p_data_len,
                                                 const int64_t *shape,
                                                 size_t shape_len, int type,
                                                 OrtValue **out);                   /* 49 */
    OrtStatus *(*IsTensor)(const OrtValue *value, int *out);                        /* 50 */
    OrtStatus *(*GetTensorMutableData)(OrtValue *value, void **out);                /* 51 */
    void *FillStringTensor;                                                         /* 52 */
    void *GetStringTensorDataLength;                                                /* 53 */
    void *GetStringTensorContent;                                                   /* 54 */
    void *CastTypeInfoToTensorInfo;                                                 /* 55 */
    void *GetOnnxTypeFromTypeInfo;                                                  /* 56 */
    void *CreateTensorTypeAndShapeInfo;                                             /* 57 */
    void *SetTensorElementType;                                                     /* 58 */
    void *SetDimensions;                                                            /* 59 */
    OrtStatus *(*GetTensorElementType)(const OrtTensorTypeAndShapeInfo *info,
                                       int *out);                                   /* 60 */
    OrtStatus *(*GetDimensionsCount)(const OrtTensorTypeAndShapeInfo *info,
                                     size_t *out);                                  /* 61 */
    OrtStatus *(*GetDimensions)(const OrtTensorTypeAndShapeInfo *info,
                                int64_t *dim_values, size_t dim_values_length);     /* 62 */
    void *GetSymbolicDimensions;                                                    /* 63 */
    OrtStatus *(*GetTensorShapeElementCount)(const OrtTensorTypeAndShapeInfo *info,
                                             size_t *out);                          /* 64 */
    OrtStatus *(*GetTensorTypeAndShape)(const OrtValue *value,
                                        OrtTensorTypeAndShapeInfo **out);           /* 65 */
    void *GetTypeInfo;                                                              /* 66 */
    void *GetValueType;                                                             /* 67 */
    OrtStatus *(*CreateMemoryInfo)(const char *name, int type, int id,
                                   int mem_type, OrtMemoryInfo **out);              /* 68 */
    OrtStatus *(*CreateCpuMemoryInfo)(int type, int mem_type, OrtMemoryInfo **out); /* 69 */
    void *CompareMemoryInfo;                                                        /* 70 */
    void *MemoryInfoGetName;                                                        /* 71 */
    void *MemoryInfoGetId;                                                          /* 72 */
    void *MemoryInfoGetMemType;                                                     /* 73 */
    void *MemoryInfoGetType;                                                        /* 74 */
    void *AllocatorAlloc;                                                           /* 75 */
    OrtStatus *(*AllocatorFree)(OrtAllocator *allocator, void *p);                  /* 76 */
    void *AllocatorGetInfo;                                                         /* 77 */
    OrtStatus *(*GetAllocatorWithDefaultOptions)(OrtAllocator **out);               /* 78 */
    void *AddFreeDimensionOverride;                                                 /* 79 */
    void *GetValue;                                                                 /* 80 */
    void *GetValueCount;                                                            /* 81 */
    void *CreateValue;                                                              /* 82 */
    void *CreateOpaqueValue;                                                        /* 83 */
    void *GetOpaqueValue;                                                           /* 84 */
    void *KernelInfoGetAttribute_float;                                             /* 85 */
    void *KernelInfoGetAttribute_int64;                                             /* 86 */
    void *KernelInfoGetAttribute_string;                                            /* 87 */
    void *KernelContext_GetInputCount;                                              /* 88 */
    void *KernelContext_GetOutputCount;                                             /* 89 */
    void *KernelContext_GetInput;                                                   /* 90 */
    void *KernelContext_GetOutput;                                                  /* 91 */
    void (*ReleaseEnv)(OrtEnv *input);                                              /* 92 */
    void (*ReleaseStatus)(OrtStatus *input);                                        /* 93 */
    void (*ReleaseMemoryInfo)(OrtMemoryInfo *input);                                /* 94 */
    void (*ReleaseSession)(OrtSession *input);                                      /* 95 */
    void (*ReleaseValue)(OrtValue *input);                                          /* 96 */
    void (*ReleaseRunOptions)(OrtRunOptions *input);                                /* 97 */
    void (*ReleaseTypeInfo)(OrtTypeInfo *input);                                    /* 98 */
    void (*ReleaseTensorTypeAndShapeInfo)(OrtTensorTypeAndShapeInfo *input);        /* 99 */
    void (*ReleaseSessionOptions)(OrtSessionOptions *input);                        /* 100 */
    void *slots_101_to_132[32];                                                     /* 101..132 */
    OrtStatus *(*RunWithBinding)(OrtSession *sess, const OrtRunOptions *run_options,
                                 const OrtIoBinding *binding_ptr);                  /* 133 */
    OrtStatus *(*CreateIoBinding)(OrtSession *sess, OrtIoBinding **out);            /* 134 */
    void (*ReleaseIoBinding)(OrtIoBinding *input);                                  /* 135 */
    OrtStatus *(*BindInput)(OrtIoBinding *binding_ptr, const char *name,
                            const OrtValue *val_ptr);                               /* 136 */
    OrtStatus *(*BindOutput)(OrtIoBinding *binding_ptr, const char *name,
                             const OrtValue *val_ptr);                              /* 137 */
    OrtStatus *(*BindOutputToDevice)(OrtIoBinding *binding_ptr, const char *name,
                                     const OrtMemoryInfo *mem_info_ptr);            /* 138 */
};

_Static_assert(offsetof(OrtApi, CreateTensorWithDataAsOrtValue) == 49u * sizeof(void *), "OrtApi slot 49 mismatch");
_Static_assert(offsetof(OrtApi, GetAllocatorWithDefaultOptions) == 78u * sizeof(void *), "OrtApi slot 78 mismatch");
_Static_assert(offsetof(OrtApi, ReleaseSessionOptions) == 100u * sizeof(void *), "OrtApi slot 100 mismatch");
_Static_assert(offsetof(OrtApi, RunWithBinding) == 133u * sizeof(void *), "OrtApi slot 133 mismatch");

/* Execution Provider C ABI function signatures resolved via dlsym */
typedef OrtStatus *(*ort_append_coreml_fn)(OrtSessionOptions *options, uint32_t coreml_flags);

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

typedef OrtStatus *(*ort_append_cuda_v1_fn)(OrtSessionOptions *options, const CmOrtCudaOptionsV1 *cuda_opts);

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
    int trt_engine_cache_enable; /* strictly 0: disk engine cache banned for Classified safety */
    const char *trt_engine_cache_path;
    int trt_engine_decryption_enable;
    const char *trt_engine_decryption_lib_path;
    int trt_force_sequential_engine_build;
} CmOrtTensorRtOptionsV1;

typedef OrtStatus *(*ort_append_trt_v1_fn)(OrtSessionOptions *options, const CmOrtTensorRtOptionsV1 *trt_opts);

/* ---- Cross-TU DLPack & GPU Buffer Layouts (std/tensor/cm_dlpack.c & cm_gpu.c) ---- */

typedef void (*cm_tensor_buf_free_fn)(void *ctx, void *data, size_t nbytes);

typedef struct cm_tensor_buf {
    _Atomic int refcnt;
    void *data;
    size_t nbytes;
    int32_t device_type;
    int32_t device_id;
    void *sync_event;
    uint32_t flags;
    cm_tensor_buf_free_fn ext_free;
    void *ext_ctx;
} cm_tensor_buf;

typedef struct cm_dlpack_dtype {
    uint8_t code;
    uint8_t bits;
    uint16_t lanes;
} cm_dlpack_dtype;

typedef struct cm_dlpack_handle {
    cm_tensor_buf *buf;
    int32_t version_major;
    int32_t ndim;
    int64_t shape[CM_ONNX_MAX_DIMS];
    int64_t strides[CM_ONNX_MAX_DIMS];
    int has_strides;
    cm_dlpack_dtype dtype;
    uint64_t byte_offset;
    uint64_t dl_flags;
    size_t n_elems;
    size_t byte_span;
    _Atomic int exported_once;
} cm_dlpack_handle;

typedef struct cm_gpu_buf_inner {
    _Atomic int refcnt;
    void *ctx;
    void *dev_ptr;
    size_t nbytes;
    size_t n_elems;
    uint32_t vram_flags;
    int zeroize;
    uint64_t dep_fence;
} cm_gpu_buf_inner;

typedef struct cm_gpu_op {
    int kind;
    int slot_a;
    int slot_b;
    float scalar;
} cm_gpu_op;

typedef struct cm_gpu_batch_inner {
    void *ctx;
    void *stream;
    cm_gpu_buf_inner *rw_slots[16];
    int n_rw;
    cm_gpu_buf_inner *ro_slots[16];
    int n_ro;
    void *pin_slots[16];
    int n_pin;
    cm_gpu_op ops[32];
    int n_ops;
    uint64_t fence;
    int32_t delay_ms;
    int submitted;
} cm_gpu_batch_inner;

typedef struct { cm_gpu_buf_inner *inner; } cm_gpu_tensor_shell;
typedef struct { cm_gpu_batch_inner *inner; } cm_gpu_batch_shell;

_Static_assert(sizeof(cm_dlpack_dtype) == 4, "DLDataType size 4");
_Static_assert(sizeof(cm_gpu_tensor_shell) == sizeof(void *), "DeviceTensor shell size");

/* Weak fallback definitions for std/tensor symbols so standalone CPU-only compilations
   linking cm_onnx.c alone still resolve unused generated unwind/dispatch references,
   while strong definitions in cm_dlpack.c and cm_gpu.c override them whenever linked. */
__attribute__((weak)) void cm_dlpack_close(void *p) { (void)p; }
__attribute__((weak)) void cm_dlpack_capsule_close(void *p) { (void)p; }
__attribute__((weak)) void cm_gpu_ctx_close(void *p) { (void)p; }
__attribute__((weak)) void cm_gpu_stream_close(void *p) { (void)p; }
__attribute__((weak)) void cm_gpu_tensor_close(void *p) { (void)p; }
__attribute__((weak)) void cm_gpu_ro_close(void *p) { (void)p; }
__attribute__((weak)) void cm_gpu_pinned_close(void *p) { (void)p; }
__attribute__((weak)) void cm_gpu_ticket_close(void *p) { (void)p; }
__attribute__((weak)) void cm_gpu_batch_close(void *p) { (void)p; }
__attribute__((weak)) void cm_gpu_classified_tensor_close(void *p) { (void)p; }
__attribute__((weak)) void *cm_gpu_batch_take_dev(void *batch_p, int64_t slot) {
    (void)batch_p;
    (void)slot;
    return NULL;
}
__attribute__((weak)) void *cm_dlpack_from_tensor_buf(
    cm_tensor_buf *buf,
    int32_t ndim,
    const int64_t *shape,
    uint8_t dtype_code,
    uint8_t dtype_bits,
    uint16_t dtype_lanes,
    uint64_t byte_offset,
    uint64_t dl_flags
) {
    (void)buf;
    (void)ndim;
    (void)shape;
    (void)dtype_code;
    (void)dtype_bits;
    (void)dtype_lanes;
    (void)byte_offset;
    (void)dl_flags;
    return NULL;
}
__attribute__((weak)) int32_t cm_dlpack_extract_buf(
    void *dl_handle,
    cm_tensor_buf **out_buf,
    int64_t *out_nelems,
    uint8_t *out_code,
    uint8_t *out_bits,
    int32_t *out_dev_type,
    int32_t *out_dev_id,
    void **out_sync_event,
    uint64_t *out_byte_offset
) {
    (void)dl_handle;
    (void)out_buf;
    (void)out_nelems;
    (void)out_code;
    (void)out_bits;
    (void)out_dev_type;
    (void)out_dev_id;
    (void)out_sync_event;
    (void)out_byte_offset;
    return CM_OX_ERR_LIB;
}

static void *cm_ox_dlpack_from_tbuf(
    cm_tensor_buf *buf,
    int32_t ndim,
    const int64_t *shape,
    uint8_t dtype_code,
    uint8_t dtype_bits,
    uint16_t dtype_lanes,
    uint64_t byte_offset,
    uint64_t dl_flags
) {
    return cm_dlpack_from_tensor_buf(buf, ndim, shape, dtype_code, dtype_bits, dtype_lanes, byte_offset, dl_flags);
}

static int32_t cm_ox_dlpack_extract(
    void *dl_handle,
    cm_tensor_buf **out_buf,
    int64_t *out_nelems,
    uint8_t *out_code,
    uint8_t *out_bits,
    int32_t *out_dev_type,
    int32_t *out_dev_id,
    void **out_sync_event,
    uint64_t *out_byte_offset
) {
    return cm_dlpack_extract_buf(dl_handle, out_buf, out_nelems, out_code, out_bits, out_dev_type, out_dev_id, out_sync_event, out_byte_offset);
}

static void cm_ox_tbuf_release(cm_tensor_buf *b) {
    if (!b) return;
    if (atomic_fetch_sub_explicit(&b->refcnt, 1, memory_order_acq_rel) == 1) {
        if ((b->flags & ((1u << 3u) | (1u << 1u))) && b->device_type == 1 && !(b->flags & (1u << 4u))) {
            volatile uint8_t *p = (volatile uint8_t *)b->data;
            for (size_t i = 0u; i < b->nbytes; i++) p[i] = 0u;
        }
        if (b->flags & (1u << 2u)) {
            if (b->ext_free) b->ext_free(b->ext_ctx, b->data, b->nbytes);
        } else if (b->data && !(b->flags & (1u << 4u))) {
            free(b->data);
        }
        b->data = NULL;
        free(b);
    }
}

static void *cm_ox_wrap_gpu_dev_shell(cm_gpu_buf_inner *b) {
    cm_gpu_batch_inner tmp_bi;
    memset(&tmp_bi, 0, sizeof(tmp_bi));
    tmp_bi.n_rw = 1;
    tmp_bi.rw_slots[0] = b;
    cm_gpu_batch_shell tmp_sh = { &tmp_bi };
    return cm_gpu_batch_take_dev(&tmp_sh, 0);
}

static void cm_ox_retire_gpu_buf_inner(cm_gpu_buf_inner *b) {
    if (!b) return;
    void *sh = cm_ox_wrap_gpu_dev_shell(b);
    if (sh) {
        cm_gpu_tensor_close(sh);
    }
}

/* ---- Shared OrtEnv Singleton & Session Structures ---- */

typedef struct {
    void *dl;
    const OrtApi *api;
    OrtEnv *env;
    char key[PATH_MAX];
    char loaded_path[PATH_MAX];
    int has_iobinding;
    int64_t refs;
} cm_onnx_rt;

typedef struct {
    _Atomic int refcnt;
    pthread_mutex_t sess_mu;
    cm_onnx_rt *rt;
    const OrtApi *api;
    OrtSessionOptions *opts;
    OrtSession *sess;
    OrtMemoryInfo *mem_info;
    OrtAllocator *alloc;
    char *in_name;
    char *out_name;
    uint8_t *out_buf;
    size_t out_len;
    size_t out_cap;
    int32_t ep_kind;
    int32_t ep_device_id;
    int last_out_elem_type;
    char last_err[512];
} cm_onnx_sess;

enum {
    OX_JOB_FREE = 0,
    OX_JOB_SUBMITTED = 1,
    OX_JOB_RUNNING = 2,
    OX_JOB_DONE = 3,
    OX_JOB_ORPHANED = 4
};

typedef struct {
    uint64_t gen_id;
    int state;
    int32_t run_rc;
    cm_onnx_sess *sess;
    cm_tensor_buf *in_tbuf;
    int32_t in_ndim;
    int64_t in_shape[CM_ONNX_MAX_DIMS];
    uint8_t in_code;
    uint8_t in_bits;
    uint16_t in_lanes;
    uint64_t in_byte_off;
    uint64_t in_dl_flags;
    size_t in_byte_span;
    int32_t in_dev_type;
    int32_t in_dev_id;
    cm_gpu_buf_inner *out_gpu_inner;
} cm_onnx_dlpack_job;

typedef struct {
    uint64_t job_id;
    int claimed_from_job;
    cm_tensor_buf *in_tbuf;
    int32_t in_ndim;
    int64_t in_shape[CM_ONNX_MAX_DIMS];
    uint8_t in_code;
    uint8_t in_bits;
    uint16_t in_lanes;
    uint64_t in_byte_off;
    uint64_t in_dl_flags;
    cm_gpu_buf_inner *out_gpu_inner;
} cm_onnx_dlpack_pair;

static pthread_mutex_t cm_onnx_mu = PTHREAD_MUTEX_INITIALIZER;
static cm_onnx_rt *cm_onnx_cached_rt = NULL;
static _Atomic size_t cm_onnx_live_sessions = 0u;
static int64_t cm_onnx_live_cnt = 0;
static int64_t cm_onnx_closed_cnt = 0;
static _Atomic int64_t cm_onnx_dlpack_bounces = 0;

static pthread_mutex_t cm_onnx_job_mu = PTHREAD_MUTEX_INITIALIZER;
static cm_onnx_dlpack_job cm_onnx_jobs[CM_ONNX_MAX_DLPACK_JOBS];
static uint64_t cm_onnx_job_gen = 1ULL;
static _Atomic int64_t cm_onnx_live_pairs = 0;

static _Thread_local int64_t cm_onnx_open_rc = 0;
static _Thread_local char cm_onnx_open_err[512] = "";
static _Thread_local int64_t cm_onnx_pair_rc = 0;

static void copy_err_msg(char *dst, size_t cap, const char *src) {
    if (!dst || cap == 0) return;
    if (!src) {
        dst[0] = '\0';
        return;
    }
    size_t n = strlen(src);
    if (n >= cap) n = cap - 1;
    if (n > 0) memcpy(dst, src, n);
    dst[n] = '\0';
}

static char *dup_cstr(const char *s) {
    if (!s) return NULL;
    size_t n = strlen(s);
    char *out = (char *)malloc(n + 1);
    if (!out) return NULL;
    if (n > 0) memcpy(out, s, n);
    out[n] = '\0';
    return out;
}

static int record_ort_status(const OrtApi *api, OrtStatus *st, char *buf, size_t cap) {
    if (!st) return 0;
    const char *msg = (api && api->GetErrorMessage) ? api->GetErrorMessage(st) : "onnxruntime error";
    copy_err_msg(buf, cap, msg ? msg : "onnxruntime error");
    if (api && api->ReleaseStatus) api->ReleaseStatus(st);
    return 1;
}

static int api_has_required(const OrtApi *api) {
    return api && api->GetErrorMessage && api->CreateEnv && api->CreateSession &&
           api->Run && api->CreateSessionOptions && api->SessionGetInputCount &&
           api->SessionGetOutputCount && api->SessionGetInputName &&
           api->SessionGetOutputName && api->CreateTensorWithDataAsOrtValue &&
           api->IsTensor && api->GetTensorMutableData &&
           api->GetTensorElementType && api->GetDimensionsCount &&
           api->GetDimensions && api->GetTensorShapeElementCount &&
           api->GetTensorTypeAndShape && api->CreateCpuMemoryInfo &&
           api->AllocatorFree && api->GetAllocatorWithDefaultOptions &&
           api->ReleaseEnv && api->ReleaseStatus && api->ReleaseMemoryInfo &&
           api->ReleaseSession && api->ReleaseValue &&
           api->ReleaseTensorTypeAndShapeInfo && api->ReleaseSessionOptions;
}

__attribute__((unused)) static int file_readable(const char *path) {
    return path && path[0] != '\0' && access(path, R_OK) == 0;
}

__attribute__((unused)) static int find_in_dir_list(const char *dirs, const char *name, char *out, size_t cap) {
    if (!dirs || !dirs[0] || !name || !name[0]) return 0;
    size_t nlen = strlen(name);
    const char *p = dirs;
    while (*p) {
        const char *colon = strchr(p, ':');
        size_t dlen = colon ? (size_t)(colon - p) : strlen(p);
        if (dlen > 0 && dlen + 1 + nlen + 1 <= cap) {
            memcpy(out, p, dlen);
            out[dlen] = '/';
            memcpy(out + dlen + 1, name, nlen);
            out[dlen + 1 + nlen] = '\0';
            if (access(out, R_OK) == 0) return 1;
        }
        if (!colon) break;
        p = colon + 1;
    }
    return 0;
}

static void *try_dlopen_path(const char *path, char *loaded_path, size_t loaded_cap) {
    void *dl = dlopen(path, RTLD_NOW | RTLD_LOCAL);
    if (!dl) {
        const char *err = dlerror();
        copy_err_msg(cm_onnx_open_err, sizeof cm_onnx_open_err,
                     err ? err : "failed to load ONNX Runtime library");
        (void)dlerror();
        return NULL;
    }
    if (loaded_path && loaded_cap > 0) {
        copy_err_msg(loaded_path, loaded_cap, path);
    }
    return dl;
}

#ifdef __APPLE__
static int macho_image_has_export(const char *path, const char *sym) {
    char real_buf[PATH_MAX];
    const char *want = realpath(path, real_buf) ? real_buf : path;
    uint32_t cnt = _dyld_image_count();
    for (uint32_t i = cnt; i > 0; i--) {
        const char *iname = _dyld_get_image_name(i - 1);
        if (!iname || (strcmp(iname, want) != 0 && strcmp(iname, path) != 0)) continue;
        const struct mach_header_64 *mh = (const struct mach_header_64 *)_dyld_get_image_header(i - 1);
        if (!mh || mh->magic != MH_MAGIC_64) return 1;
        intptr_t slide = _dyld_get_image_vmaddr_slide(i - 1);
        const uint8_t *cmdp = (const uint8_t *)(mh + 1);
        const struct segment_command_64 *linkedit = NULL;
        const struct symtab_command *symtab = NULL;
        for (uint32_t c = 0; c < mh->ncmds; c++) {
            const struct load_command *lc = (const struct load_command *)cmdp;
            if (lc->cmd == LC_SEGMENT_64) {
                const struct segment_command_64 *seg = (const struct segment_command_64 *)cmdp;
                if (strcmp(seg->segname, "__LINKEDIT") == 0) linkedit = seg;
            } else if (lc->cmd == LC_SYMTAB) {
                symtab = (const struct symtab_command *)cmdp;
            } else if (lc->cmd == LC_REEXPORT_DYLIB) {
                return 1;
            }
            cmdp += lc->cmdsize;
        }
        if (!linkedit || !symtab || symtab->nsyms == 0) return 1;
        uintptr_t base = (uintptr_t)linkedit->vmaddr + (uintptr_t)slide - (uintptr_t)linkedit->fileoff;
        const struct nlist_64 *syms = (const struct nlist_64 *)(base + symtab->symoff);
        const char *strs = (const char *)(base + symtab->stroff);
        for (uint32_t s = 0; s < symtab->nsyms; s++) {
            if ((syms[s].n_type & N_EXT) && (syms[s].n_type & N_TYPE) != N_UNDF &&
                syms[s].n_un.n_strx < symtab->strsize) {
                const char *sname = strs + syms[s].n_un.n_strx;
                if (sname[0] == '_' && strcmp(sname + 1, sym) == 0) return 1;
            }
        }
        return 0;
    }
    return 1;
}
#endif

static void *safe_ort_dlsym(cm_onnx_rt *rt, const char *sym) {
    if (!rt || !rt->dl || !sym) return NULL;
#ifdef __APPLE__
    if (rt->loaded_path[0] != '\0' && !macho_image_has_export(rt->loaded_path, sym)) {
        return NULL;
    }
#endif
    void *fn = dlsym(rt->dl, sym);
    if (!fn) (void)dlerror();
    return fn;
}

static void *open_ort_dl(char *loaded_path, size_t loaded_cap) {
    char resolved[PATH_MAX];
    const char *override = getenv("CAIMAN_ORT_LIB");
    if (override != NULL) {
        if (override[0] == '\0') {
            copy_err_msg(cm_onnx_open_err, sizeof cm_onnx_open_err, "CAIMAN_ORT_LIB is empty");
            return NULL;
        }
        if (strchr(override, '/')) {
            if (!file_readable(override)) {
                copy_err_msg(cm_onnx_open_err, sizeof cm_onnx_open_err, "CAIMAN_ORT_LIB path not readable");
                return NULL;
            }
            return try_dlopen_path(override, loaded_path, loaded_cap);
        }
#ifdef __APPLE__
        if (file_readable(override)) return try_dlopen_path(override, loaded_path, loaded_cap);
        if (find_in_dir_list(getenv("DYLD_LIBRARY_PATH"), override, resolved, sizeof resolved)) {
            return try_dlopen_path(resolved, loaded_path, loaded_cap);
        }
        if (find_in_dir_list(getenv("DYLD_FALLBACK_LIBRARY_PATH"), override, resolved, sizeof resolved)) {
            return try_dlopen_path(resolved, loaded_path, loaded_cap);
        }
        if (find_in_dir_list("/opt/homebrew/lib:/usr/local/lib", override, resolved, sizeof resolved)) {
            return try_dlopen_path(resolved, loaded_path, loaded_cap);
        }
        copy_err_msg(cm_onnx_open_err, sizeof cm_onnx_open_err, "CAIMAN_ORT_LIB library name not found");
        return NULL;
#else
        return try_dlopen_path(override, loaded_path, loaded_cap);
#endif
    }
#ifdef __APPLE__
    static const char *const apple_paths[] = {
        "/opt/homebrew/lib/libonnxruntime.dylib",
        "/usr/local/lib/libonnxruntime.dylib",
    };
    for (size_t i = 0; i < sizeof apple_paths / sizeof apple_paths[0]; i++) {
        if (file_readable(apple_paths[i])) {
            void *dl = try_dlopen_path(apple_paths[i], loaded_path, loaded_cap);
            if (dl) return dl;
        }
    }
    if (find_in_dir_list(getenv("DYLD_LIBRARY_PATH"), "libonnxruntime.dylib", resolved, sizeof resolved)) {
        void *dl = try_dlopen_path(resolved, loaded_path, loaded_cap);
        if (dl) return dl;
    }
    if (find_in_dir_list(getenv("DYLD_FALLBACK_LIBRARY_PATH"), "libonnxruntime.dylib", resolved, sizeof resolved)) {
        void *dl = try_dlopen_path(resolved, loaded_path, loaded_cap);
        if (dl) return dl;
    }
    if (file_readable("libonnxruntime.dylib")) {
        void *dl = try_dlopen_path("libonnxruntime.dylib", loaded_path, loaded_cap);
        if (dl) return dl;
    }
#else
    static const char *const unix_paths[] = {
        "libonnxruntime.so",
        "libonnxruntime.so.1",
        "/usr/local/lib/libonnxruntime.so",
        "/usr/lib/libonnxruntime.so",
        "/usr/lib/x86_64-linux-gnu/libonnxruntime.so",
        "/usr/lib/aarch64-linux-gnu/libonnxruntime.so",
    };
    for (size_t i = 0; i < sizeof unix_paths / sizeof unix_paths[0]; i++) {
        if (strchr(unix_paths[i], '/') && !file_readable(unix_paths[i])) continue;
        void *dl = try_dlopen_path(unix_paths[i], loaded_path, loaded_cap);
        if (dl) return dl;
    }
#endif
    (void)resolved;
    copy_err_msg(cm_onnx_open_err, sizeof cm_onnx_open_err,
                 "libonnxruntime not found in CAIMAN_ORT_LIB or standard paths");
    return NULL;
}

static void cm_onnx_rt_release_locked(cm_onnx_rt *rt) {
    if (!rt) return;
    rt->refs--;
    if (rt->refs <= 0) {
        if (rt->env && rt->api && rt->api->ReleaseEnv) rt->api->ReleaseEnv(rt->env);
        if (rt->dl) dlclose(rt->dl);
        free(rt);
    }
}

static void __attribute__((destructor)) cm_onnx_atexit_cleanup(void) {
    pthread_mutex_lock(&cm_onnx_mu);
    cm_onnx_rt *rt = cm_onnx_cached_rt;
    cm_onnx_cached_rt = NULL;
    if (rt) cm_onnx_rt_release_locked(rt);
    pthread_mutex_unlock(&cm_onnx_mu);
}

static cm_onnx_rt *acquire_ort_rt_locked(void) {
    const char *override = getenv("CAIMAN_ORT_LIB");
    const char *req_key = override ? override : "__CAIMAN_ORT_DEFAULT__";
    if (cm_onnx_cached_rt && strcmp(cm_onnx_cached_rt->key, req_key) == 0) {
        cm_onnx_cached_rt->refs++;
        return cm_onnx_cached_rt;
    }
    if (cm_onnx_cached_rt) {
        cm_onnx_rt *old = cm_onnx_cached_rt;
        cm_onnx_cached_rt = NULL;
        cm_onnx_rt_release_locked(old);
    }

    char loaded_path[PATH_MAX];
    loaded_path[0] = '\0';
    void *dl = open_ort_dl(loaded_path, sizeof loaded_path);
    if (!dl) {
        cm_onnx_open_rc = CM_OX_ERR_LIB;
        return NULL;
    }

#ifdef __APPLE__
    if (loaded_path[0] != '\0' && !macho_image_has_export(loaded_path, "OrtGetApiBase")) {
        copy_err_msg(cm_onnx_open_err, sizeof cm_onnx_open_err, "OrtGetApiBase symbol not found");
        dlclose(dl);
        cm_onnx_open_rc = CM_OX_ERR_LIB;
        return NULL;
    }
#endif

    typedef const OrtApiBase *(*ort_get_api_base_fn)(void);
    ort_get_api_base_fn get_base = NULL;
    void *sym = dlsym(dl, "OrtGetApiBase");
    if (sym) memcpy(&get_base, &sym, sizeof get_base);
    if (!get_base) {
        const char *err = dlerror();
        copy_err_msg(cm_onnx_open_err, sizeof cm_onnx_open_err,
                     err ? err : "OrtGetApiBase symbol not found");
        (void)dlerror();
        dlclose(dl);
        cm_onnx_open_rc = CM_OX_ERR_LIB;
        return NULL;
    }

    const OrtApiBase *base = get_base();
    const OrtApi *api = NULL;
    if (base && base->GetApi) {
        api = base->GetApi(14);
        if (!api) api = base->GetApi(1);
    }
    if (!api_has_required(api)) {
        copy_err_msg(cm_onnx_open_err, sizeof cm_onnx_open_err,
                     "ONNX Runtime OrtApi vtable unavailable or incomplete");
        dlclose(dl);
        cm_onnx_open_rc = CM_OX_ERR_LIB;
        return NULL;
    }

    int has_iob = 0;
    const char *ver_str = (base && base->GetVersionString) ? base->GetVersionString() : "";
    if (!ver_str || strcmp(ver_str, "1.17.0-mock") != 0) {
        if (api->CreateMemoryInfo && api->RunWithBinding && api->CreateIoBinding &&
            api->ReleaseIoBinding && api->BindInput && api->BindOutput) {
            has_iob = 1;
        }
    }

    cm_onnx_rt *rt = (cm_onnx_rt *)calloc(1, sizeof(cm_onnx_rt));
    if (!rt) {
        dlclose(dl);
        cm_onnx_open_rc = CM_OX_ERR_MODEL;
        copy_err_msg(cm_onnx_open_err, sizeof cm_onnx_open_err, "out of memory");
        return NULL;
    }
    OrtStatus *st = api->CreateEnv(CM_ORT_LOG_ERROR, "caiman_onnx", &rt->env);
    if (record_ort_status(api, st, cm_onnx_open_err, sizeof cm_onnx_open_err)) {
        free(rt);
        dlclose(dl);
        cm_onnx_open_rc = CM_OX_ERR_MODEL;
        return NULL;
    }
    rt->dl = dl;
    rt->api = api;
    rt->has_iobinding = has_iob;
    copy_err_msg(rt->key, sizeof rt->key, req_key);
    copy_err_msg(rt->loaded_path, sizeof rt->loaded_path, loaded_path);

    const char *eager = getenv("CAIMAN_ORT_EAGER_RELEASE");
    if (eager && eager[0] == '1') {
        rt->refs = 1;
        cm_onnx_cached_rt = rt;
    } else {
        rt->refs = 2;
        cm_onnx_cached_rt = rt;
    }
    return rt;
}

static void cm_onnx_sess_release(cm_onnx_sess *s) {
    if (!s) return;
    if (atomic_fetch_sub_explicit(&s->refcnt, 1, memory_order_acq_rel) != 1) return;
    const OrtApi *api = s->api;
    free(s->out_buf);
    free(s->in_name);
    free(s->out_name);
    if (s->mem_info) api->ReleaseMemoryInfo(s->mem_info);
    if (s->sess) api->ReleaseSession(s->sess);
    if (s->opts) api->ReleaseSessionOptions(s->opts);
    pthread_mutex_destroy(&s->sess_mu);

    pthread_mutex_lock(&cm_onnx_mu);
    const char *eager = getenv("CAIMAN_ORT_EAGER_RELEASE");
    if (eager && eager[0] == '1' && s->rt == cm_onnx_cached_rt && s->rt->refs <= 1) {
        cm_onnx_cached_rt = NULL;
    }
    cm_onnx_rt_release_locked(s->rt);
    pthread_mutex_unlock(&cm_onnx_mu);
    free(s);
}

/* Fail-closed hardware Execution Provider registration (0 silent CPU fallback). */
static int configure_session_ep_locked(
    cm_onnx_rt *rt,
    OrtSessionOptions *opts,
    int64_t ep_kind,
    int64_t ep_arg0,
    int64_t ep_arg1
) {
    const OrtApi *api = rt->api;
    if (ep_kind == CM_OX_EP_CPU) {
        return CM_OX_OK;
    }
    if (ep_kind == CM_OX_EP_COREML) {
        void *sym = safe_ort_dlsym(rt, "OrtSessionOptionsAppendExecutionProvider_CoreML");
        if (!sym) {
            copy_err_msg(cm_onnx_open_err, sizeof cm_onnx_open_err,
                         "CoreML execution provider plugin not present in ONNX Runtime library");
            return CM_OX_ERR_LIB;
        }
        ort_append_coreml_fn fn = NULL;
        memcpy(&fn, &sym, sizeof fn);
        uint32_t flags = (ep_arg0 != 0 ? 4u : 0u) | (ep_arg1 != 0 ? 2u : 0u);
        OrtStatus *st = fn(opts, flags);
        if (record_ort_status(api, st, cm_onnx_open_err, sizeof cm_onnx_open_err)) {
            return CM_OX_ERR_MODEL;
        }
        return CM_OX_OK;
    }
    if (ep_kind == CM_OX_EP_CUDA) {
        if (ep_arg0 < 0 || ep_arg0 > INT_MAX || ep_arg1 < 0) {
            copy_err_msg(cm_onnx_open_err, sizeof cm_onnx_open_err, "invalid CUDA EP device_id or vram_limit_bytes");
            return CM_OX_ERR_INPUT;
        }
        void *sym = safe_ort_dlsym(rt, "OrtSessionOptionsAppendExecutionProvider_CUDA");
        if (!sym) sym = safe_ort_dlsym(rt, "SessionOptionsAppendExecutionProvider_CUDA_V2");
        if (!sym) {
            copy_err_msg(cm_onnx_open_err, sizeof cm_onnx_open_err,
                         "CUDA execution provider plugin not present in ONNX Runtime library");
            return CM_OX_ERR_LIB;
        }
        ort_append_cuda_v1_fn fn = NULL;
        memcpy(&fn, &sym, sizeof fn);
        CmOrtCudaOptionsV1 copts;
        memset(&copts, 0, sizeof copts);
        copts.device_id = (int)ep_arg0;
        copts.gpu_mem_limit = (ep_arg1 > 0) ? (size_t)ep_arg1 : SIZE_MAX;
        OrtStatus *st = fn(opts, &copts);
        if (record_ort_status(api, st, cm_onnx_open_err, sizeof cm_onnx_open_err)) {
            return CM_OX_ERR_MODEL;
        }
        return CM_OX_OK;
    }
    if (ep_kind == CM_OX_EP_TENSORRT) {
        if (ep_arg0 < 0 || ep_arg0 > INT_MAX) {
            copy_err_msg(cm_onnx_open_err, sizeof cm_onnx_open_err, "invalid TensorRT EP device_id");
            return CM_OX_ERR_INPUT;
        }
        void *sym = safe_ort_dlsym(rt, "OrtSessionOptionsAppendExecutionProvider_TensorRT");
        if (!sym) sym = safe_ort_dlsym(rt, "SessionOptionsAppendExecutionProvider_TensorRT_V2");
        if (!sym) {
            copy_err_msg(cm_onnx_open_err, sizeof cm_onnx_open_err,
                         "TensorRT execution provider plugin not present in ONNX Runtime library");
            return CM_OX_ERR_LIB;
        }
        ort_append_trt_v1_fn fn = NULL;
        memcpy(&fn, &sym, sizeof fn);
        CmOrtTensorRtOptionsV1 topts;
        memset(&topts, 0, sizeof topts);
        topts.device_id = (int)ep_arg0;
        topts.trt_fp16_enable = (ep_arg1 != 0) ? 1 : 0;
        topts.trt_engine_cache_enable = 0; /* strictly disabled: never serialize plans to disk */
        topts.trt_engine_cache_path = NULL;
        OrtStatus *st = fn(opts, &topts);
        if (record_ort_status(api, st, cm_onnx_open_err, sizeof cm_onnx_open_err)) {
            return CM_OX_ERR_MODEL;
        }
        return CM_OX_OK;
    }
    copy_err_msg(cm_onnx_open_err, sizeof cm_onnx_open_err, "unknown OnnxEp kind");
    return CM_OX_ERR_INPUT;
}

void *cm_onnx_session_open_ep(
    const char *path,
    size_t n,
    int64_t ep_kind,
    int64_t ep_arg0,
    int64_t ep_arg1,
    int64_t intra_threads
) {
    cm_onnx_open_rc = CM_OX_OK;
    cm_onnx_open_err[0] = '\0';
    if (!path || n == 0 || n > (size_t)INT_MAX - 1 || memchr(path, 0, n) || intra_threads < 0 || intra_threads > 4096) {
        cm_onnx_open_rc = CM_OX_ERR_INPUT;
        copy_err_msg(cm_onnx_open_err, sizeof cm_onnx_open_err, "invalid model path or intra_threads");
        return NULL;
    }
    if (ep_kind < CM_OX_EP_CPU || ep_kind > CM_OX_EP_TENSORRT) {
        cm_onnx_open_rc = CM_OX_ERR_INPUT;
        copy_err_msg(cm_onnx_open_err, sizeof cm_onnx_open_err, "invalid execution provider");
        return NULL;
    }

    pthread_mutex_lock(&cm_onnx_mu);
    cm_onnx_rt *rt = acquire_ort_rt_locked();
    if (!rt) {
        pthread_mutex_unlock(&cm_onnx_mu);
        return NULL;
    }
    const OrtApi *api = rt->api;

    char *cpath = (char *)malloc(n + 1);
    cm_onnx_sess *s = (cm_onnx_sess *)calloc(1, sizeof(cm_onnx_sess));
    if (!cpath || !s) {
        free(cpath);
        free(s);
        cm_onnx_rt_release_locked(rt);
        cm_onnx_open_rc = CM_OX_ERR_MODEL;
        copy_err_msg(cm_onnx_open_err, sizeof cm_onnx_open_err, "out of memory");
        pthread_mutex_unlock(&cm_onnx_mu);
        return NULL;
    }
    memcpy(cpath, path, n);
    cpath[n] = '\0';
    atomic_init(&s->refcnt, 1);
    pthread_mutex_init(&s->sess_mu, NULL);
    s->rt = rt;
    s->api = api;
    s->ep_kind = (int32_t)ep_kind;
    s->ep_device_id = (ep_kind == CM_OX_EP_CUDA || ep_kind == CM_OX_EP_TENSORRT) ? (int32_t)ep_arg0 : 0;

    int fail_rc = CM_OX_ERR_MODEL;
    OrtStatus *st = api->CreateSessionOptions(&s->opts);
    if (record_ort_status(api, st, cm_onnx_open_err, sizeof cm_onnx_open_err)) goto fail;

    if (intra_threads > 0 && api->SetIntraOpNumThreads) {
        st = api->SetIntraOpNumThreads(s->opts, (int)intra_threads);
        if (record_ort_status(api, st, cm_onnx_open_err, sizeof cm_onnx_open_err)) goto fail;
    }

    int eprc = configure_session_ep_locked(rt, s->opts, ep_kind, ep_arg0, ep_arg1);
    if (eprc != CM_OX_OK) {
        fail_rc = eprc;
        goto fail;
    }

    st = api->CreateSession(rt->env, cpath, s->opts, &s->sess);
    if (record_ort_status(api, st, cm_onnx_open_err, sizeof cm_onnx_open_err)) goto fail;

    size_t nin = 0, nout = 0;
    st = api->SessionGetInputCount(s->sess, &nin);
    if (record_ort_status(api, st, cm_onnx_open_err, sizeof cm_onnx_open_err)) goto fail;
    st = api->SessionGetOutputCount(s->sess, &nout);
    if (record_ort_status(api, st, cm_onnx_open_err, sizeof cm_onnx_open_err)) goto fail;
    if (nin == 0 || nout == 0) {
        copy_err_msg(cm_onnx_open_err, sizeof cm_onnx_open_err,
                     "model must expose at least one input and one output");
        goto fail;
    }

    st = api->GetAllocatorWithDefaultOptions(&s->alloc);
    if (record_ort_status(api, st, cm_onnx_open_err, sizeof cm_onnx_open_err)) goto fail;

    char *ort_in = NULL;
    char *ort_out = NULL;
    st = api->SessionGetInputName(s->sess, 0, s->alloc, &ort_in);
    if (record_ort_status(api, st, cm_onnx_open_err, sizeof cm_onnx_open_err)) goto fail;
    s->in_name = dup_cstr(ort_in);
    OrtStatus *fst = api->AllocatorFree(s->alloc, ort_in);
    if (fst) api->ReleaseStatus(fst);

    st = api->SessionGetOutputName(s->sess, 0, s->alloc, &ort_out);
    if (record_ort_status(api, st, cm_onnx_open_err, sizeof cm_onnx_open_err)) goto fail;
    s->out_name = dup_cstr(ort_out);
    fst = api->AllocatorFree(s->alloc, ort_out);
    if (fst) api->ReleaseStatus(fst);

    if (!s->in_name || !s->out_name) {
        copy_err_msg(cm_onnx_open_err, sizeof cm_onnx_open_err, "failed to copy tensor names");
        goto fail;
    }

    st = api->CreateCpuMemoryInfo(CM_ORT_ALLOC_DEVICE, CM_ORT_MEM_DEFAULT, &s->mem_info);
    if (record_ort_status(api, st, cm_onnx_open_err, sizeof cm_onnx_open_err)) goto fail;

    free(cpath);
    cm_onnx_live_cnt++;
    atomic_fetch_add_explicit(&cm_onnx_live_sessions, 1u, memory_order_relaxed);
    pthread_mutex_unlock(&cm_onnx_mu);
    return s;

fail:
    free(cpath);
    free(s->in_name);
    free(s->out_name);
    if (s->mem_info) api->ReleaseMemoryInfo(s->mem_info);
    if (s->sess) api->ReleaseSession(s->sess);
    if (s->opts) api->ReleaseSessionOptions(s->opts);
    pthread_mutex_destroy(&s->sess_mu);
    if (rt == cm_onnx_cached_rt) {
        const char *eager = getenv("CAIMAN_ORT_EAGER_RELEASE");
        if (eager && eager[0] == '1' && rt->refs <= 1) cm_onnx_cached_rt = NULL;
    }
    cm_onnx_rt_release_locked(rt);
    free(s);
    cm_onnx_open_rc = fail_rc;
    pthread_mutex_unlock(&cm_onnx_mu);
    return NULL;
}

void *cm_onnx_session_open(const char *path, size_t n) {
    return cm_onnx_session_open_ep(path, n, CM_OX_EP_CPU, 0, 0, 0);
}

int64_t cm_onnx_open_status(void) {
    return cm_onnx_open_rc;
}

int64_t cm_onnx_session_ep_kind(void *h) {
    cm_onnx_sess *s = (cm_onnx_sess *)h;
    return s ? (int64_t)s->ep_kind : -1;
}

void cm_onnx_session_close(void *h) {
    if (!h) return;
    cm_onnx_sess *s = (cm_onnx_sess *)h;
    pthread_mutex_lock(&cm_onnx_mu);
    cm_onnx_live_cnt--;
    cm_onnx_closed_cnt++;
    atomic_fetch_sub_explicit(&cm_onnx_live_sessions, 1u, memory_order_relaxed);
    pthread_mutex_unlock(&cm_onnx_mu);
    cm_onnx_sess_release(s);
}

int64_t cm_onnx_live(void) {
    pthread_mutex_lock(&cm_onnx_mu);
    int64_t v = cm_onnx_live_cnt;
    pthread_mutex_unlock(&cm_onnx_mu);
    return v;
}

int64_t cm_onnx_closed(void) {
    pthread_mutex_lock(&cm_onnx_mu);
    int64_t v = cm_onnx_closed_cnt;
    pthread_mutex_unlock(&cm_onnx_mu);
    return v;
}

int64_t cm_onnx_env_refs(void) {
    pthread_mutex_lock(&cm_onnx_mu);
    int64_t v = cm_onnx_cached_rt ? cm_onnx_cached_rt->refs : 0;
    pthread_mutex_unlock(&cm_onnx_mu);
    return v;
}

int64_t cm_onnx_dlpack_bounce_copies(void) {
    return atomic_load_explicit(&cm_onnx_dlpack_bounces, memory_order_relaxed);
}

/* ---- Zero-Copy Stage-F3 RunWithBinding over DlTensorHandle & DeviceTensor ---- */

static int cm_ox_dl_to_ort_type(uint8_t code, uint8_t bits) {
    if (code == 2u && bits == 32u) return CM_ORT_TYPE_FLOAT;
    if (code == 1u && bits == 8u) return CM_ORT_TYPE_UINT8;
    if (code == 0u && bits == 8u) return CM_ORT_TYPE_INT8;
    if (code == 2u && bits == 16u) return CM_ORT_TYPE_FLOAT16;
    return 0;
}

static void cm_ox_cleanup_job_resources(
    cm_onnx_sess *sess,
    cm_tensor_buf *in_tbuf,
    cm_gpu_buf_inner *out_gpu_inner
) {
    if (in_tbuf) cm_ox_tbuf_release(in_tbuf);
    if (out_gpu_inner) cm_ox_retire_gpu_buf_inner(out_gpu_inner);
    if (sess) cm_onnx_sess_release(sess);
}

void cm_onnx_dlpack_pair_close(void *p) {
    if (!p) return;
    cm_onnx_dlpack_pair *pair = (cm_onnx_dlpack_pair *)p;
    if (pair->job_id != 0ULL && !pair->claimed_from_job) {
        uint64_t jid = pair->job_id;
        int idx = (int)(jid & 0x7Fu);
        cm_onnx_sess *rel_sess = NULL;
        cm_tensor_buf *rel_in = NULL;
        cm_gpu_buf_inner *rel_out = NULL;

        pthread_mutex_lock(&cm_onnx_job_mu);
        if (idx >= 0 && idx < CM_ONNX_MAX_DLPACK_JOBS && cm_onnx_jobs[idx].gen_id == jid) {
            if (cm_onnx_jobs[idx].state == OX_JOB_RUNNING) {
                /* F3 worker is mid-RunWithBinding: orphan slot so worker frees buffers only AFTER RunWithBinding returns! */
                cm_onnx_jobs[idx].state = OX_JOB_ORPHANED;
            } else if (cm_onnx_jobs[idx].state == OX_JOB_SUBMITTED || cm_onnx_jobs[idx].state == OX_JOB_DONE) {
                rel_sess = cm_onnx_jobs[idx].sess;
                rel_in = cm_onnx_jobs[idx].in_tbuf;
                rel_out = cm_onnx_jobs[idx].out_gpu_inner;
                memset(&cm_onnx_jobs[idx], 0, sizeof(cm_onnx_jobs[idx]));
                cm_onnx_jobs[idx].state = OX_JOB_FREE;
            }
        }
        pthread_mutex_unlock(&cm_onnx_job_mu);

        cm_ox_cleanup_job_resources(rel_sess, rel_in, rel_out);
        pair->job_id = 0ULL;
    }
    if (pair->in_tbuf) {
        cm_ox_tbuf_release(pair->in_tbuf);
        pair->in_tbuf = NULL;
    }
    if (pair->out_gpu_inner) {
        cm_ox_retire_gpu_buf_inner(pair->out_gpu_inner);
        pair->out_gpu_inner = NULL;
    }
    free(pair);
    atomic_fetch_sub_explicit(&cm_onnx_live_pairs, 1, memory_order_relaxed);
}

int64_t cm_onnx_pair_status(void) {
    return cm_onnx_pair_rc;
}

void *cm_onnx_dlpack_submit_detach(void *sess_p, void *dl_in_p, void *dev_out_p) {
    cm_onnx_pair_rc = CM_OX_OK;
    cm_onnx_sess *s = (cm_onnx_sess *)sess_p;
    cm_dlpack_handle *dlh = (cm_dlpack_handle *)dl_in_p;
    cm_gpu_tensor_shell *dsh = (cm_gpu_tensor_shell *)dev_out_p;
    if (!s || !s->sess || !s->rt || !dlh || !dlh->buf || !dsh || !dsh->inner || !dsh->inner->dev_ptr) {
        cm_onnx_pair_rc = CM_OX_ERR_INPUT;
        return NULL;
    }
    if (!s->rt->has_iobinding) {
        pthread_mutex_lock(&s->sess_mu);
        copy_err_msg(s->last_err, sizeof s->last_err, "ONNX Runtime library lacks OrtIoBinding / RunWithBinding");
        pthread_mutex_unlock(&s->sess_mu);
        cm_onnx_pair_rc = CM_OX_ERR_LIB;
        return NULL;
    }
    if ((dsh->inner->vram_flags & CM_GPU_VRAM_FLAG_PRIVATE) || dsh->inner->zeroize) {
        cm_onnx_pair_rc = CM_OX_ERR_INPUT;
        return NULL;
    }

    cm_tensor_buf *tbuf = NULL;
    int64_t in_nelems = 0;
    uint8_t in_code = 0u, in_bits = 0u;
    int32_t in_dev_type = 0, in_dev_id = 0;
    uint64_t in_byte_off = 0ULL;
    if (cm_ox_dlpack_extract(dl_in_p, &tbuf, &in_nelems, &in_code, &in_bits,
                             &in_dev_type, &in_dev_id, NULL, &in_byte_off) != 0 || !tbuf) {
        cm_onnx_pair_rc = CM_OX_ERR_SHAPE;
        return NULL;
    }
    int ort_type = cm_ox_dl_to_ort_type(in_code, in_bits);
    if (ort_type == 0 || dlh->ndim <= 0 || dlh->ndim > CM_ONNX_MAX_DIMS || dlh->byte_span == 0u) {
        cm_onnx_pair_rc = CM_OX_ERR_SHAPE;
        return NULL;
    }
    if (dsh->inner->nbytes == 0u) {
        cm_onnx_pair_rc = CM_OX_ERR_SHAPE;
        return NULL;
    }

    cm_onnx_dlpack_pair *pair = (cm_onnx_dlpack_pair *)calloc(1u, sizeof(cm_onnx_dlpack_pair));
    if (!pair) {
        cm_onnx_pair_rc = CM_OX_ERR_RUN;
        return NULL;
    }

    uint64_t jid = 0ULL;
    pthread_mutex_lock(&cm_onnx_job_mu);
    for (int i = 0; i < CM_ONNX_MAX_DLPACK_JOBS; i++) {
        if (cm_onnx_jobs[i].state == OX_JOB_FREE) {
            uint64_t gen = cm_onnx_job_gen++;
            jid = (gen << 7u) | (uint64_t)i;
            cm_onnx_dlpack_job *j = &cm_onnx_jobs[i];
            memset(j, 0, sizeof(*j));
            j->gen_id = jid;
            j->state = OX_JOB_SUBMITTED;
            j->run_rc = CM_OX_ERR_RUN;
            atomic_fetch_add_explicit(&s->refcnt, 1, memory_order_relaxed);
            j->sess = s;
            j->in_tbuf = dlh->buf;
            j->in_ndim = dlh->ndim;
            for (int32_t d = 0; d < dlh->ndim; d++) j->in_shape[d] = dlh->shape[d];
            j->in_code = dlh->dtype.code;
            j->in_bits = dlh->dtype.bits;
            j->in_lanes = dlh->dtype.lanes;
            j->in_byte_off = dlh->byte_offset;
            j->in_dl_flags = dlh->dl_flags;
            j->in_byte_span = dlh->byte_span;
            j->in_dev_type = in_dev_type;
            j->in_dev_id = in_dev_id;
            j->out_gpu_inner = dsh->inner;

            /* Shell-detach DlTensorHandle and DeviceTensor so Stage-F3 worker holds exclusive custody */
            dlh->buf = NULL;
            dsh->inner = NULL;
            break;
        }
    }
    pthread_mutex_unlock(&cm_onnx_job_mu);

    if (jid == 0ULL) {
        free(pair);
        cm_onnx_pair_rc = CM_OX_ERR_RUN;
        return NULL;
    }

    pair->job_id = jid;
    pair->claimed_from_job = 0;
    atomic_fetch_add_explicit(&cm_onnx_live_pairs, 1, memory_order_relaxed);
    return pair;
}

int64_t cm_onnx_dlpack_pair_job_id(void *pair_p) {
    cm_onnx_dlpack_pair *pair = (cm_onnx_dlpack_pair *)pair_p;
    if (!pair || pair->job_id == 0ULL || pair->claimed_from_job) return -1;
    return (int64_t)pair->job_id;
}

/* Stage F3 OS worker entrypoint: binds zero-copy DlTensorHandle + DeviceTensor pointers into OrtIoBinding
   and executes RunWithBinding without touching Caiman rt_blocks or performing any host bounce copies. */
int64_t cm_onnx_f3_run_dlpack(int64_t job_id) {
    if (job_id <= 0) return CM_OX_ERR_INPUT;
    uint64_t jid = (uint64_t)job_id;
    int idx = (int)(jid & 0x7Fu);
    if (idx < 0 || idx >= CM_ONNX_MAX_DLPACK_JOBS) return CM_OX_ERR_INPUT;

    cm_onnx_sess *s = NULL;
    void *in_data_ptr = NULL;
    size_t in_byte_span = 0u;
    int32_t in_ndim = 0;
    int64_t in_shape[CM_ONNX_MAX_DIMS];
    uint8_t in_code = 0u, in_bits = 0u;
    int32_t in_dev_type = 1, in_dev_id = 0;
    void *out_data_ptr = NULL;
    size_t out_nbytes = 0u;
    size_t out_nelems = 0u;

    pthread_mutex_lock(&cm_onnx_job_mu);
    if (cm_onnx_jobs[idx].gen_id != jid || cm_onnx_jobs[idx].state != OX_JOB_SUBMITTED) {
        pthread_mutex_unlock(&cm_onnx_job_mu);
        return CM_OX_ERR_RUN;
    }
    cm_onnx_jobs[idx].state = OX_JOB_RUNNING;
    s = cm_onnx_jobs[idx].sess;
    in_data_ptr = (uint8_t *)cm_onnx_jobs[idx].in_tbuf->data + cm_onnx_jobs[idx].in_byte_off;
    in_byte_span = cm_onnx_jobs[idx].in_byte_span;
    in_ndim = cm_onnx_jobs[idx].in_ndim;
    for (int32_t d = 0; d < in_ndim; d++) in_shape[d] = cm_onnx_jobs[idx].in_shape[d];
    in_code = cm_onnx_jobs[idx].in_code;
    in_bits = cm_onnx_jobs[idx].in_bits;
    in_dev_type = cm_onnx_jobs[idx].in_dev_type;
    in_dev_id = cm_onnx_jobs[idx].in_dev_id;
    out_data_ptr = cm_onnx_jobs[idx].out_gpu_inner->dev_ptr;
    out_nbytes = cm_onnx_jobs[idx].out_gpu_inner->nbytes;
    out_nelems = cm_onnx_jobs[idx].out_gpu_inner->n_elems;
    pthread_mutex_unlock(&cm_onnx_job_mu);

    const OrtApi *api = s->api;
    int ort_type = cm_ox_dl_to_ort_type(in_code, in_bits);
    size_t elem_b = (size_t)(in_bits / 8u);
    int64_t out_shape[2] = { 1, (int64_t)(elem_b > 0u ? (out_nbytes / elem_b) : out_nelems) };
    int32_t out_ndim = 2;
    if (in_ndim == 2 && (uint64_t)in_shape[0] * (uint64_t)in_shape[1] * elem_b == out_nbytes) {
        out_shape[0] = in_shape[0];
        out_shape[1] = in_shape[1];
    }

    const char *in_mem_name = (in_dev_type == 2) ? "Cuda" : ((in_dev_type == 8) ? "CoreML" : "Cpu");
    const char *out_mem_name = (s->ep_kind == CM_OX_EP_CUDA || s->ep_kind == CM_OX_EP_TENSORRT)
        ? "Cuda"
        : ((s->ep_kind == CM_OX_EP_COREML) ? "CoreML" : "Cpu");

    OrtMemoryInfo *in_mem = NULL;
    OrtMemoryInfo *out_mem = NULL;
    OrtValue *in_val = NULL;
    OrtValue *out_val = NULL;
    OrtIoBinding *binding = NULL;
    char ort_err_buf[512];
    ort_err_buf[0] = '\0';
    int32_t rc = CM_OX_OK;

    OrtStatus *st = api->CreateMemoryInfo(in_mem_name, CM_ORT_ALLOC_DEVICE, in_dev_id, CM_ORT_MEM_DEFAULT, &in_mem);
    if (record_ort_status(api, st, ort_err_buf, sizeof ort_err_buf)) { rc = CM_OX_ERR_RUN; goto done; }

    st = api->CreateMemoryInfo(out_mem_name, CM_ORT_ALLOC_DEVICE, s->ep_device_id, CM_ORT_MEM_DEFAULT, &out_mem);
    if (record_ort_status(api, st, ort_err_buf, sizeof ort_err_buf)) { rc = CM_OX_ERR_RUN; goto done; }

    st = api->CreateTensorWithDataAsOrtValue(
        in_mem, in_data_ptr, in_byte_span, in_shape, (size_t)in_ndim, ort_type, &in_val);
    if (record_ort_status(api, st, ort_err_buf, sizeof ort_err_buf)) { rc = CM_OX_ERR_SHAPE; goto done; }

    st = api->CreateTensorWithDataAsOrtValue(
        out_mem, out_data_ptr, out_nbytes, out_shape, (size_t)out_ndim, ort_type, &out_val);
    if (record_ort_status(api, st, ort_err_buf, sizeof ort_err_buf)) { rc = CM_OX_ERR_SHAPE; goto done; }

    st = api->CreateIoBinding(s->sess, &binding);
    if (record_ort_status(api, st, ort_err_buf, sizeof ort_err_buf)) { rc = CM_OX_ERR_RUN; goto done; }

    st = api->BindInput(binding, s->in_name, in_val);
    if (record_ort_status(api, st, ort_err_buf, sizeof ort_err_buf)) { rc = CM_OX_ERR_SHAPE; goto done; }

    st = api->BindOutput(binding, s->out_name, out_val);
    if (record_ort_status(api, st, ort_err_buf, sizeof ort_err_buf)) { rc = CM_OX_ERR_SHAPE; goto done; }

    st = api->RunWithBinding(s->sess, NULL, binding);
    if (record_ort_status(api, st, ort_err_buf, sizeof ort_err_buf)) { rc = CM_OX_ERR_RUN; goto done; }

done:
    if (binding) api->ReleaseIoBinding(binding);
    if (out_val) api->ReleaseValue(out_val);
    if (in_val) api->ReleaseValue(in_val);
    if (out_mem) api->ReleaseMemoryInfo(out_mem);
    if (in_mem) api->ReleaseMemoryInfo(in_mem);

    if (rc != CM_OX_OK && ort_err_buf[0] != '\0') {
        pthread_mutex_lock(&s->sess_mu);
        copy_err_msg(s->last_err, sizeof s->last_err, ort_err_buf);
        pthread_mutex_unlock(&s->sess_mu);
    }

    cm_onnx_sess *orphan_sess = NULL;
    cm_tensor_buf *orphan_in = NULL;
    cm_gpu_buf_inner *orphan_out = NULL;

    pthread_mutex_lock(&cm_onnx_job_mu);
    if (cm_onnx_jobs[idx].gen_id == jid) {
        if (cm_onnx_jobs[idx].state == OX_JOB_ORPHANED) {
            orphan_sess = cm_onnx_jobs[idx].sess;
            orphan_in = cm_onnx_jobs[idx].in_tbuf;
            orphan_out = cm_onnx_jobs[idx].out_gpu_inner;
            memset(&cm_onnx_jobs[idx], 0, sizeof(cm_onnx_jobs[idx]));
            cm_onnx_jobs[idx].state = OX_JOB_FREE;
        } else {
            cm_onnx_jobs[idx].run_rc = rc;
            cm_onnx_jobs[idx].state = OX_JOB_DONE;
        }
    }
    pthread_mutex_unlock(&cm_onnx_job_mu);

    if (orphan_sess || orphan_in || orphan_out) {
        cm_ox_cleanup_job_resources(orphan_sess, orphan_in, orphan_out);
    }
    return (int64_t)rc;
}

int64_t cm_onnx_dlpack_pair_finalize(void *pair_p) {
    cm_onnx_dlpack_pair *pair = (cm_onnx_dlpack_pair *)pair_p;
    if (!pair || pair->job_id == 0ULL || pair->claimed_from_job) return CM_OX_ERR_INPUT;
    uint64_t jid = pair->job_id;
    int idx = (int)(jid & 0x7Fu);
    cm_onnx_sess *rel_sess = NULL;
    int32_t rc = CM_OX_ERR_RUN;

    pthread_mutex_lock(&cm_onnx_job_mu);
    if (idx >= 0 && idx < CM_ONNX_MAX_DLPACK_JOBS &&
        cm_onnx_jobs[idx].gen_id == jid && cm_onnx_jobs[idx].state == OX_JOB_DONE) {
        cm_onnx_dlpack_job *j = &cm_onnx_jobs[idx];
        rc = j->run_rc;
        rel_sess = j->sess;
        pair->in_tbuf = j->in_tbuf;
        pair->in_ndim = j->in_ndim;
        for (int32_t d = 0; d < j->in_ndim; d++) pair->in_shape[d] = j->in_shape[d];
        pair->in_code = j->in_code;
        pair->in_bits = j->in_bits;
        pair->in_lanes = j->in_lanes;
        pair->in_byte_off = j->in_byte_off;
        pair->in_dl_flags = j->in_dl_flags;
        pair->out_gpu_inner = j->out_gpu_inner;
        pair->claimed_from_job = 1;
        pair->job_id = 0ULL;
        memset(j, 0, sizeof(*j));
        j->state = OX_JOB_FREE;
    }
    pthread_mutex_unlock(&cm_onnx_job_mu);

    if (rel_sess) cm_onnx_sess_release(rel_sess);
    return (int64_t)rc;
}

void *cm_onnx_dlpack_pair_take_input(void *pair_p) {
    cm_onnx_pair_rc = CM_OX_OK;
    cm_onnx_dlpack_pair *pair = (cm_onnx_dlpack_pair *)pair_p;
    if (!pair || !pair->claimed_from_job || !pair->in_tbuf) {
        cm_onnx_pair_rc = CM_OX_ERR_INPUT;
        return NULL;
    }
    void *h = cm_ox_dlpack_from_tbuf(
        pair->in_tbuf,
        pair->in_ndim,
        pair->in_shape,
        pair->in_code,
        pair->in_bits,
        pair->in_lanes,
        pair->in_byte_off,
        pair->in_dl_flags
    );
    if (!h) {
        cm_onnx_pair_rc = CM_OX_ERR_SHAPE;
        return NULL;
    }
    cm_ox_tbuf_release(pair->in_tbuf);
    pair->in_tbuf = NULL;
    return h;
}

void *cm_onnx_dlpack_pair_take_output(void *pair_p) {
    cm_onnx_pair_rc = CM_OX_OK;
    cm_onnx_dlpack_pair *pair = (cm_onnx_dlpack_pair *)pair_p;
    if (!pair || !pair->claimed_from_job || !pair->out_gpu_inner) {
        cm_onnx_pair_rc = CM_OX_ERR_INPUT;
        return NULL;
    }
    void *dsh = cm_ox_wrap_gpu_dev_shell(pair->out_gpu_inner);
    if (!dsh) {
        cm_onnx_pair_rc = CM_OX_ERR_RUN;
        return NULL;
    }
    pair->out_gpu_inner = NULL;
    return dsh;
}

/* ---- Standard Synchronous & *_into Tensor Execution (Thread-Safe per Session) ---- */

static int64_t run_tensor_common(cm_onnx_sess *s, const uint8_t *in_p, size_t in_n,
                                 int64_t rows, int64_t cols, int elem_type,
                                 int allow_any_out_type,
                                 int direct_mode, uint8_t *direct_out, size_t direct_cap) {
    if (!s || !s->sess || !s->api) return CM_OX_ERR_INPUT;
    pthread_mutex_lock(&s->sess_mu);
    s->last_err[0] = '\0';
    if (rows <= 0 || cols <= 0) {
        copy_err_msg(s->last_err, sizeof s->last_err, "tensor dimensions must be positive");
        pthread_mutex_unlock(&s->sess_mu);
        return CM_OX_ERR_INPUT;
    }
    size_t in_elem_size = (elem_type == CM_ORT_TYPE_FLOAT) ? 4u : 1u;
    if (rows > INT64_MAX / cols) {
        copy_err_msg(s->last_err, sizeof s->last_err, "tensor element count overflow");
        pthread_mutex_unlock(&s->sess_mu);
        return CM_OX_ERR_INPUT;
    }
    int64_t elems = rows * cols;
    if ((uint64_t)elems > (uint64_t)CM_ONNX_MAX_BYTES / in_elem_size) {
        copy_err_msg(s->last_err, sizeof s->last_err, "input tensor exceeds byte limit");
        pthread_mutex_unlock(&s->sess_mu);
        return CM_OX_ERR_INPUT;
    }
    size_t expected = (size_t)elems * in_elem_size;
    if (in_n != expected) {
        snprintf(s->last_err, sizeof s->last_err,
                 "input byte length %zu does not match [%lld, %lld] (%zu bytes)",
                 in_n, (long long)rows, (long long)cols, expected);
        pthread_mutex_unlock(&s->sess_mu);
        return CM_OX_ERR_SHAPE;
    }
    uint8_t dummy_byte = 0;
    void *in_data = (expected > 0 && in_p != NULL) ? (void *)(uintptr_t)in_p : (void *)&dummy_byte;
    if (expected > 0 && in_p == NULL) {
        copy_err_msg(s->last_err, sizeof s->last_err, "null input tensor buffer");
        pthread_mutex_unlock(&s->sess_mu);
        return CM_OX_ERR_INPUT;
    }

    const OrtApi *api = s->api;
    int64_t shape[2] = { rows, cols };
    OrtValue *in_val = NULL;
    OrtValue *out_val = NULL;
    OrtTensorTypeAndShapeInfo *info = NULL;
    int64_t rc = CM_OX_ERR_RUN;

    OrtStatus *st = api->CreateTensorWithDataAsOrtValue(
        s->mem_info, in_data, expected, shape, 2, elem_type, &in_val);
    if (record_ort_status(api, st, s->last_err, sizeof s->last_err)) {
        rc = CM_OX_ERR_SHAPE;
        goto cleanup;
    }

    const char *in_names[1] = { s->in_name };
    const char *out_names[1] = { s->out_name };
    const OrtValue *inputs[1] = { in_val };
    st = api->Run(s->sess, NULL, in_names, inputs, 1, out_names, 1, &out_val);
    if (record_ort_status(api, st, s->last_err, sizeof s->last_err)) {
        rc = CM_OX_ERR_RUN;
        goto cleanup;
    }
    if (!out_val) {
        copy_err_msg(s->last_err, sizeof s->last_err, "Run produced NULL output OrtValue");
        rc = CM_OX_ERR_RUN;
        goto cleanup;
    }

    int is_tensor = 0;
    st = api->IsTensor(out_val, &is_tensor);
    if (record_ort_status(api, st, s->last_err, sizeof s->last_err) || !is_tensor) {
        if (!s->last_err[0]) copy_err_msg(s->last_err, sizeof s->last_err, "output OrtValue is not a tensor");
        rc = CM_OX_ERR_SHAPE;
        goto cleanup;
    }

    st = api->GetTensorTypeAndShape(out_val, &info);
    if (record_ort_status(api, st, s->last_err, sizeof s->last_err)) {
        rc = CM_OX_ERR_SHAPE;
        goto cleanup;
    }

    int out_type = 0;
    st = api->GetTensorElementType(info, &out_type);
    if (record_ort_status(api, st, s->last_err, sizeof s->last_err)) {
        rc = CM_OX_ERR_SHAPE;
        goto cleanup;
    }
    if (allow_any_out_type) {
        if (out_type != CM_ORT_TYPE_UINT8 && out_type != CM_ORT_TYPE_FLOAT) {
            rc = CM_OX_ERR_SHAPE;
            goto cleanup;
        }
    } else if (out_type != elem_type) {
        snprintf(s->last_err, sizeof s->last_err,
                 "output tensor element type %d does not match expected %d",
                 out_type, elem_type);
        rc = CM_OX_ERR_SHAPE;
        goto cleanup;
    }
    s->last_out_elem_type = out_type;
    size_t out_elem_size = (out_type == CM_ORT_TYPE_FLOAT) ? 4u : 1u;

    size_t ndims = 0;
    st = api->GetDimensionsCount(info, &ndims);
    if (record_ort_status(api, st, s->last_err, sizeof s->last_err)) {
        rc = CM_OX_ERR_SHAPE;
        goto cleanup;
    }
    if (ndims > 0 && ndims <= 8) {
        int64_t dims[8];
        st = api->GetDimensions(info, dims, ndims);
        if (record_ort_status(api, st, s->last_err, sizeof s->last_err)) {
            rc = CM_OX_ERR_SHAPE;
            goto cleanup;
        }
        for (size_t i = 0; i < ndims; i++) {
            if (dims[i] < 0) {
                copy_err_msg(s->last_err, sizeof s->last_err, "negative output dimension");
                rc = CM_OX_ERR_SHAPE;
                goto cleanup;
            }
        }
    }

    size_t out_elems = 0;
    st = api->GetTensorShapeElementCount(info, &out_elems);
    if (record_ort_status(api, st, s->last_err, sizeof s->last_err)) {
        rc = CM_OX_ERR_SHAPE;
        goto cleanup;
    }
    if (out_elems > (size_t)CM_ONNX_MAX_BYTES / out_elem_size) {
        copy_err_msg(s->last_err, sizeof s->last_err, "output tensor exceeds byte limit");
        rc = CM_OX_ERR_SHAPE;
        goto cleanup;
    }
    size_t out_bytes = out_elems * out_elem_size;

    void *out_data = NULL;
    st = api->GetTensorMutableData(out_val, &out_data);
    if (record_ort_status(api, st, s->last_err, sizeof s->last_err)) {
        rc = CM_OX_ERR_RUN;
        goto cleanup;
    }
    if (out_bytes > 0 && !out_data) {
        copy_err_msg(s->last_err, sizeof s->last_err, "GetTensorMutableData returned NULL");
        rc = CM_OX_ERR_RUN;
        goto cleanup;
    }

    if (direct_mode) {
        if (out_bytes > direct_cap || (out_bytes > 0 && direct_out == NULL)) {
            copy_err_msg(s->last_err, sizeof s->last_err, "output buffer too small");
            rc = CM_OX_ERR_SHAPE;
            goto cleanup;
        }
        if (out_bytes > 0) memcpy(direct_out, out_data, out_bytes);
        rc = (int64_t)out_bytes;
    } else {
        if (out_bytes > s->out_cap) {
            uint8_t *nb = (uint8_t *)realloc(s->out_buf, out_bytes);
            if (!nb) {
                copy_err_msg(s->last_err, sizeof s->last_err, "out of memory caching output tensor");
                rc = CM_OX_ERR_RUN;
                goto cleanup;
            }
            s->out_buf = nb;
            s->out_cap = out_bytes;
        }
        if (out_bytes > 0) memcpy(s->out_buf, out_data, out_bytes);
        s->out_len = out_bytes;
        rc = (int64_t)out_bytes;
    }

cleanup:
    if (info) api->ReleaseTensorTypeAndShapeInfo(info);
    if (out_val) api->ReleaseValue(out_val);
    if (in_val) api->ReleaseValue(in_val);
    pthread_mutex_unlock(&s->sess_mu);
    return rc;
}

int64_t cm_onnx_run_f32(void *h, const uint8_t *in_p, size_t in_n, int64_t rows, int64_t cols) {
    return run_tensor_common((cm_onnx_sess *)h, in_p, in_n, rows, cols, CM_ORT_TYPE_FLOAT, 0, 0, NULL, 0);
}

int64_t cm_onnx_run_u8(void *h, const uint8_t *in_p, size_t in_n, int64_t rows, int64_t cols) {
    return run_tensor_common((cm_onnx_sess *)h, in_p, in_n, rows, cols, CM_ORT_TYPE_UINT8, 0, 0, NULL, 0);
}

int64_t cm_onnx_run_ocr_ep_u8(void *h, const uint8_t *in_p, size_t in_n, int64_t rows, int64_t cols) {
    return run_tensor_common((cm_onnx_sess *)h, in_p, in_n, rows, cols, CM_ORT_TYPE_UINT8, 1, 0, NULL, 0);
}

int64_t cm_onnx_last_out_type(void *h) {
    cm_onnx_sess *s = (cm_onnx_sess *)h;
    if (!s) return 0;
    pthread_mutex_lock(&s->sess_mu);
    int t = s->last_out_elem_type;
    pthread_mutex_unlock(&s->sess_mu);
    return (int64_t)t;
}

int64_t cm_onnx_copy_out(void *h, uint8_t *dst, size_t cap) {
    cm_onnx_sess *s = (cm_onnx_sess *)h;
    if (!s) return CM_OX_ERR_INPUT;
    pthread_mutex_lock(&s->sess_mu);
    if ((s->out_len > 0 && !dst) || cap < s->out_len) {
        int64_t err = (s->out_len > 0 && !dst) ? CM_OX_ERR_INPUT : CM_OX_ERR_SHAPE;
        pthread_mutex_unlock(&s->sess_mu);
        return err;
    }
    size_t len = s->out_len;
    if (len > 0) memcpy(dst, s->out_buf, len);
    pthread_mutex_unlock(&s->sess_mu);
    return (int64_t)len;
}

int64_t cm_onnx_run_f32_into(void *h, const uint8_t *in_p, size_t in_n,
                             int64_t rows, int64_t cols, uint8_t *out_p, size_t out_cap) {
    return run_tensor_common((cm_onnx_sess *)h, in_p, in_n, rows, cols, CM_ORT_TYPE_FLOAT, 0, 1, out_p, out_cap);
}

int64_t cm_onnx_run_u8_into(void *h, const uint8_t *in_p, size_t in_n,
                            int64_t rows, int64_t cols, uint8_t *out_p, size_t out_cap) {
    return run_tensor_common((cm_onnx_sess *)h, in_p, in_n, rows, cols, CM_ORT_TYPE_UINT8, 0, 1, out_p, out_cap);
}

int64_t cm_onnx_last_err_len(void *h) {
    if (h) {
        cm_onnx_sess *s = (cm_onnx_sess *)h;
        pthread_mutex_lock(&s->sess_mu);
        int64_t n = (int64_t)strlen(s->last_err);
        pthread_mutex_unlock(&s->sess_mu);
        return n;
    }
    return (int64_t)strlen(cm_onnx_open_err);
}

int64_t cm_onnx_last_err_copy(void *h, uint8_t *buf, size_t cap) {
    if (cap > 0 && !buf) return 0;
    if (h) {
        cm_onnx_sess *s = (cm_onnx_sess *)h;
        pthread_mutex_lock(&s->sess_mu);
        size_t n = strlen(s->last_err);
        if (n > cap) n = cap;
        if (n > 0) memcpy(buf, s->last_err, n);
        pthread_mutex_unlock(&s->sess_mu);
        return (int64_t)n;
    }
    size_t n = strlen(cm_onnx_open_err);
    if (n > cap) n = cap;
    if (n > 0) memcpy(buf, cm_onnx_open_err, n);
    return (int64_t)n;
}

void cm_onnx_set_err(void *h, const char *msg, size_t n) {
    cm_onnx_sess *s = (cm_onnx_sess *)h;
    if (!s) return;
    pthread_mutex_lock(&s->sess_mu);
    if (n >= sizeof s->last_err) n = sizeof s->last_err - 1;
    if (n > 0 && msg) memcpy(s->last_err, msg, n);
    s->last_err[n] = '\0';
    pthread_mutex_unlock(&s->sess_mu);
}

int64_t cm_onnx_f32_set(uint8_t *buf, size_t n, int64_t idx, double val) {
    if (!buf || idx < 0 || (uint64_t)idx > (SIZE_MAX - 4u) / 4u) return 0;
    size_t off = (size_t)idx * 4u;
    if (off + 4u > n) return 0;
    float f = (float)val;
    memcpy(buf + off, &f, 4u);
    return 1;
}

double cm_onnx_f32_get(const uint8_t *buf, size_t n, int64_t idx) {
    if (!buf || idx < 0 || (uint64_t)idx > (SIZE_MAX - 4u) / 4u) return 0.0;
    size_t off = (size_t)idx * 4u;
    if (off + 4u > n) return 0.0;
    float f = 0.0f;
    memcpy(&f, buf + off, 4u);
    return (double)f;
}
