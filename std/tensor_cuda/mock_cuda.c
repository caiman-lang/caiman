/* std/tensor_cuda/mock_cuda.c: Freestanding strict-C11 sanitized mock CUDA Driver + cuBLASLt shared library (B-2534).
 * Exports standard CUDA Driver API + cuBLASLt symbols alongside CmGpuProviderV1 / CmCudaExtV1 so Tier-1 CI hosts
 * validate stream-ordered cuMemAllocAsync, 0-alloc pre-allocated workspace GEMM, PTX module loading, out-of-order
 * cuEvent completions, and mid-flight DMA cancellation under ASan+UBSan+LSan with 0 NVIDIA SDK dependency.
 */
#ifndef _POSIX_C_SOURCE
#define _POSIX_C_SOURCE 200809L
#endif
#ifdef __APPLE__
#ifndef _DARWIN_C_SOURCE
#define _DARWIN_C_SOURCE
#endif
#endif

#include <errno.h>
#include <math.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#define CM_GPU_PROVIDER_ABI_V1 1u
#define CM_CUDA_EXT_ABI_V1 1u
#define CM_GPU_BACKEND_CUDA 1
#define CM_GPU_VRAM_FLAG_PRIVATE (1u << 0u)

#define CUDA_SUCCESS 0
#define CUDA_ERROR_INVALID_VALUE 1
#define CUDA_ERROR_OUT_OF_MEMORY 2
#define CUDA_ERROR_INVALID_IMAGE 200
#define CUDA_ERROR_ECC_UNCORRECTABLE 214
#define CUDA_ERROR_NOT_READY 600

#define CUBLAS_STATUS_SUCCESS 0
#define CUBLAS_STATUS_ALLOC_FAILED 3
#define CUBLAS_STATUS_INVALID_VALUE 7
#define CUBLAS_STATUS_EXECUTION_FAILED 13

#define CM_CUDA_MODE_FP32_PEDANTIC 0
#define CM_CUDA_MODE_TF32_FAST 1
#define CM_CUDA_MODE_FP16_ACCUM_FP32 2
#define CM_CUDA_MODE_BF16_ACCUM_FP32 3
#define CM_CUDA_MODE_INT8_ACCUM_INT32 4

#define CM_CUDA_OP_H2D 1
#define CM_CUDA_OP_D2H 2
#define CM_CUDA_OP_SCALE 3
#define CM_CUDA_OP_AXPY 4
#define CM_CUDA_OP_MEMSET_ZERO 5
#define CM_CUDA_OP_GEMM 10
#define CM_CUDA_OP_SOFTMAX 11
#define CM_CUDA_OP_LAYERNORM 12
#define CM_CUDA_OP_CONV1D 13

#define CM_GPU_STAT_LIVE_CTX 1
#define CM_GPU_STAT_LIVE_VRAM 2
#define CM_GPU_STAT_ZEROIZE_CALLS 3
#define CM_GPU_STAT_CLASSIFIED_VERIFIED_ZERO 4
#define CM_GPU_STAT_CLASSIFIED_DIRTY 5
#define CM_GPU_STAT_CTX_SET_CURRENT 6
#define CM_GPU_STAT_FENCES_COMPLETED 7

#define CM_CUDA_STAT_VRAM_ALLOCS 200
#define CM_CUDA_STAT_GEMM_WS_ALLOCS 201
#define CM_CUDA_STAT_STREAM_WS_BYTES 202
#define CM_CUDA_STAT_FAST_QUERIES 203
#define CM_CUDA_STAT_WATCHER_WAKEUPS 204
#define CM_CUDA_STAT_PTX_MODULES_LOADED 205
#define CM_CUDA_STAT_ASYNC_POOL_ALLOCS 206
#define CM_CUDA_STAT_DMA_OPS_COMPLETED 207

#define CM_CUDA_DEFAULT_WS_BYTES (8u * 1024u * 1024u)
#define CM_CUDA_MAX_WS_BYTES (32u * 1024u * 1024u)
#define CM_CUDA_MIN_REQ_WS_BYTES (64u * 1024u)
#define MOCK_CUDA_MAX_OPS 64

typedef struct CmGpuDeviceInfo {
    int32_t device_type;
    int32_t device_id;
    int32_t backend_id;
    int32_t supports_private_vram;
} CmGpuDeviceInfo;

typedef struct CmGpuProviderV1 {
    uint32_t abi_version;
    int32_t device_type;
    void* (*ctx_create)(int32_t device_id);
    void (*ctx_destroy)(void* ctx);
    int32_t (*ctx_set_current)(void* ctx);
    void* (*stream_create)(void* ctx);
    void (*stream_destroy)(void* ctx, void* stream);
    void* (*vram_alloc)(void* ctx, size_t nbytes, uint32_t flags);
    void (*vram_zeroize)(void* ctx, void* ptr, size_t nbytes);
    void (*vram_free)(void* ctx, void* ptr, size_t nbytes, uint32_t flags);
    void* (*pinned_alloc)(void* ctx, size_t nbytes);
    void (*pinned_free)(void* ctx, void* ptr, size_t nbytes);
    int32_t (*enqueue_h2d)(void* ctx, void* stream, void* dst_dev, const void* src_host, size_t nbytes);
    int32_t (*enqueue_d2h)(void* ctx, void* stream, void* dst_host, const void* src_dev, size_t nbytes);
    int32_t (*enqueue_scale_f32)(void* ctx, void* stream, void* dev_ptr, size_t n_elems, float scale);
    int32_t (*enqueue_axpy_f32)(void* ctx, void* stream, void* dst_ptr, const void* ro_ptr, size_t n_elems, float alpha);
    uint64_t (*fence_record)(void* ctx, void* stream, int32_t delay_ms);
    int32_t (*fence_query)(void* ctx, uint64_t fence);
    int32_t (*fence_wait)(void* ctx, uint64_t fence, int32_t timeout_ms);
    void (*fence_destroy)(void* ctx, uint64_t fence);
    int64_t (*stat_query)(void* ctx, int32_t stat_id);
} CmGpuProviderV1;

typedef struct CmCudaGemmDesc {
    int32_t compute_mode;
    uint8_t a_bits;
    uint8_t out_bits;
    uint8_t a_code;
    uint8_t out_code;
    const void* a_ptr;
    const void* b_ptr;
    const void* bias_ptr;
    void* out_ptr;
    int64_t m;
    int64_t n;
    int64_t k;
} CmCudaGemmDesc;

typedef struct CmCudaPtxOpDesc {
    int32_t op_kind;
    uint8_t dtype_code;
    uint8_t dtype_bits;
    uint16_t pad0;
    const void* a_ptr;
    const void* b_ptr;
    const void* c_ptr;
    void* out_ptr;
    int64_t batch;
    int64_t c_in;
    int64_t c_out;
    int64_t l_in;
    int64_t l_out;
    int64_t kw;
    int64_t stride;
    int64_t pad;
    int64_t outer;
    int64_t axis_dim;
    int64_t inner;
    double eps;
} CmCudaPtxOpDesc;

typedef struct CmCudaExtV1 {
    uint32_t abi_version;
    void* (*stream_create_ws)(void* ctx, size_t ws_bytes);
    size_t (*stream_ws_bytes)(void* stream);
    void* (*stream_ws_ptr)(void* stream);
    void* (*mem_alloc_async)(void* ctx, void* stream, size_t nbytes, uint32_t flags);
    int32_t (*mem_free_async)(void* ctx, void* stream, void* dptr, size_t nbytes, uint32_t flags);
    int32_t (*module_load_ptx)(void* ctx, const char* ptx_src, void** out_mod);
    int32_t (*cublaslt_gemm)(void* ctx, void* stream, const CmCudaGemmDesc* desc, void* ws_ptr, size_t ws_bytes);
    int32_t (*launch_ptx_op)(void* ctx, void* stream, void* mod, const CmCudaPtxOpDesc* desc);
    int64_t (*inject_fault)(void* ctx, int32_t kind, int64_t val);
} CmCudaExtV1;

typedef struct CmCudaBindHandle {
    int32_t device_id;
    int32_t compute_cap;
} CmCudaBindHandle;

_Static_assert(sizeof(CmGpuDeviceInfo) == 16, "CmGpuDeviceInfo size must be 16");
_Static_assert(sizeof(CmCudaBindHandle) == 8, "CmCudaBindHandle size must be 8");

typedef struct MockCuOp {
    int kind;
    void* dst;
    const void* src;
    size_t n;
    float scalar;
    CmCudaGemmDesc gemm;
    CmCudaPtxOpDesc ptx;
} MockCuOp;

typedef struct MockCuStream {
    pthread_mutex_t mu;
    void* ws_ptr;
    size_t ws_bytes;
    MockCuOp ops[MOCK_CUDA_MAX_OPS];
    int n_ops;
} MockCuStream;

typedef struct MockCuEvent {
    _Atomic int signaled; /* lock-free O(1) cuEventQuery */
    pthread_mutex_t mu;
    pthread_cond_t cv;
    int has_thread;
    int32_t delay_ms;
    pthread_t th;
    MockCuOp ops[MOCK_CUDA_MAX_OPS];
    int n_ops;
} MockCuEvent;

typedef struct MockCuModule {
    struct MockCuModule* next;
    size_t ptx_len;
} MockCuModule;

typedef struct MockCuCtx {
    int32_t device_id;
    void* lt_handle;
    pthread_mutex_t mu;
    MockCuModule* mods;
    _Atomic int32_t default_delay_ms;
    _Atomic int32_t next_delay_override_ms;
    _Atomic int32_t oom_countdown;
    _Atomic int32_t lost_countdown;
    _Atomic size_t last_stream_ws_bytes;
    _Atomic size_t next_ws_override;
} MockCuCtx;

static _Atomic int64_t g_live_ctx = 0;
static _Atomic int64_t g_live_vram = 0;
static _Atomic int64_t g_zeroize_calls = 0;
static _Atomic int64_t g_cls_verified_zero = 0;
static _Atomic int64_t g_cls_dirty = 0;
static _Atomic int64_t g_ctx_set_current = 0;
static _Atomic int64_t g_fences_completed = 0;
static _Atomic int64_t g_vram_allocs = 0;
static _Atomic int64_t g_gemm_ws_allocs = 0;
static _Atomic int64_t g_ptx_modules_loaded = 0;
static _Atomic int64_t g_async_pool_allocs = 0;
static _Atomic int64_t g_dma_ops_completed = 0;

/* ---- Half / BFloat16 / TF32 Conversions ---- */

static float cu_f16_to_f32(uint16_t h) {
    uint32_t sign = ((uint32_t)(h & 0x8000u)) << 16u;
    uint32_t exp = (h >> 10u) & 0x1Fu;
    uint32_t mant = h & 0x03FFu;
    uint32_t bits = 0u;
    if (exp == 0u) {
        if (mant == 0u) bits = sign;
        else {
            exp = 1u;
            while ((mant & 0x0400u) == 0u) { mant <<= 1u; exp--; }
            mant &= 0x03FFu;
            bits = sign | ((exp + 112u) << 23u) | (mant << 13u);
        }
    } else if (exp == 31u) {
        bits = sign | 0x7F800000u | (mant << 13u);
    } else {
        bits = sign | ((exp + 112u) << 23u) | (mant << 13u);
    }
    float out = 0.0f;
    memcpy(&out, &bits, sizeof(out));
    return out;
}

static uint16_t cu_f32_to_f16(float f) {
    uint32_t bits = 0u;
    memcpy(&bits, &f, sizeof(bits));
    uint32_t sign = (bits >> 16u) & 0x8000u;
    int32_t exp = (int32_t)((bits >> 23u) & 0xFFu) - 127 + 15;
    uint32_t mant = bits & 0x007FFFFFu;
    if (((bits >> 23u) & 0xFFu) == 0xFFu) return (uint16_t)(sign | (mant ? 0x7E00u : 0x7C00u));
    if (exp <= 0) {
        if (exp < -10) return (uint16_t)sign;
        mant = (mant | 0x00800000u) >> (uint32_t)(1 - exp);
        return (uint16_t)(sign | ((mant + 0x00001000u) >> 13u));
    }
    if (exp >= 31) return (uint16_t)(sign | 0x7C00u);
    uint32_t rounded = mant + 0x00001000u;
    if (rounded & 0x00800000u) { rounded = 0u; exp++; }
    return (exp >= 31) ? (uint16_t)(sign | 0x7C00u) : (uint16_t)(sign | ((uint32_t)exp << 10u) | (rounded >> 13u));
}

static float cu_bf16_to_f32(uint16_t b) {
    uint32_t bits = ((uint32_t)b) << 16u;
    float out = 0.0f;
    memcpy(&out, &bits, sizeof(out));
    return out;
}

static uint16_t cu_f32_to_bf16(float f) {
    uint32_t bits = 0u;
    memcpy(&bits, &f, sizeof(bits));
    if (((bits >> 23u) & 0xFFu) == 0xFFu && (bits & 0x7FFFFFu) != 0u) {
        return (uint16_t)((bits >> 16u) | 0x0040u);
    }
    uint32_t lsb = (bits >> 16u) & 1u;
    bits += 0x7FFFu + lsb;
    return (uint16_t)(bits >> 16u);
}

static float cu_round_tf32(float f) {
    uint32_t bits = 0u;
    memcpy(&bits, &f, sizeof(bits));
    if (((bits >> 23u) & 0xFFu) != 0xFFu) {
        uint32_t lsb = (bits >> 13u) & 1u;
        bits = (bits + 0x0FFFu + lsb) & 0xFFFFE000u;
    }
    float out = 0.0f;
    memcpy(&out, &bits, sizeof(out));
    return out;
}

static float cu_read_val(const void* base, size_t idx, uint8_t code, uint8_t bits) {
    if (code == 4u && bits == 16u) {
        uint16_t b = 0u;
        memcpy(&b, (const uint8_t*)base + idx * 2u, 2u);
        return cu_bf16_to_f32(b);
    }
    if (code == 2u && bits == 16u) {
        uint16_t h = 0u;
        memcpy(&h, (const uint8_t*)base + idx * 2u, 2u);
        return cu_f16_to_f32(h);
    }
    float v = 0.0f;
    memcpy(&v, (const uint8_t*)base + idx * 4u, 4u);
    return v;
}

static void cu_write_val(void* base, size_t idx, uint8_t code, uint8_t bits, float val) {
    if (code == 4u && bits == 16u) {
        uint16_t b = cu_f32_to_bf16(val);
        memcpy((uint8_t*)base + idx * 2u, &b, 2u);
        return;
    }
    if (code == 2u && bits == 16u) {
        uint16_t h = cu_f32_to_f16(val);
        memcpy((uint8_t*)base + idx * 2u, &h, 2u);
        return;
    }
    memcpy((uint8_t*)base + idx * 4u, &val, 4u);
}

static void cu_exec_gemm(const CmCudaGemmDesc* g) {
    if (!g || !g->a_ptr || !g->b_ptr || !g->out_ptr) return;
    if (g->compute_mode == CM_CUDA_MODE_INT8_ACCUM_INT32) {
        const int8_t* a = (const int8_t*)g->a_ptr;
        const int8_t* b = (const int8_t*)g->b_ptr;
        const int32_t* bias_i32 = (const int32_t*)g->bias_ptr;
        for (int64_t i = 0; i < g->m; i++) {
            for (int64_t j = 0; j < g->n; j++) {
                int32_t acc = 0;
                for (int64_t p = 0; p < g->k; p++) {
                    acc += (int32_t)a[i * g->k + p] * (int32_t)b[p * g->n + j];
                }
                if (g->out_code == 0u && g->out_bits == 32u) {
                    if (bias_i32) acc += bias_i32[j];
                    memcpy((uint8_t*)g->out_ptr + (size_t)(i * g->n + j) * 4u, &acc, 4u);
                } else {
                    float fv = (float)acc;
                    if (g->bias_ptr) fv += cu_read_val(g->bias_ptr, (size_t)j, 2u, 32u);
                    cu_write_val(g->out_ptr, (size_t)(i * g->n + j), g->out_code, g->out_bits, fv);
                }
            }
        }
        return;
    }

    for (int64_t i = 0; i < g->m; i++) {
        for (int64_t j = 0; j < g->n; j++) {
            float acc = 0.0f;
            for (int64_t p = 0; p < g->k; p++) {
                float av = cu_read_val(g->a_ptr, (size_t)(i * g->k + p), g->a_code, g->a_bits);
                float bv = cu_read_val(g->b_ptr, (size_t)(p * g->n + j), g->a_code, g->a_bits);
                if (g->compute_mode == CM_CUDA_MODE_TF32_FAST) {
                    av = cu_round_tf32(av);
                    bv = cu_round_tf32(bv);
                }
                acc += av * bv;
            }
            if (g->bias_ptr) {
                acc += cu_read_val(g->bias_ptr, (size_t)j, g->out_code, g->out_bits);
            }
            cu_write_val(g->out_ptr, (size_t)(i * g->n + j), g->out_code, g->out_bits, acc);
        }
    }
}

static void cu_exec_ptx(const CmCudaPtxOpDesc* d) {
    if (!d || !d->out_ptr) return;
    uint8_t code = d->dtype_code;
    uint8_t bits = d->dtype_bits;
    if (d->op_kind == CM_CUDA_OP_SOFTMAX) {
        for (int64_t o = 0; o < d->outer; o++) {
            for (int64_t in = 0; in < d->inner; in++) {
                float mx = -INFINITY;
                for (int64_t a = 0; a < d->axis_dim; a++) {
                    size_t idx = (size_t)((o * d->axis_dim + a) * d->inner + in);
                    float v = cu_read_val(d->out_ptr, idx, code, bits);
                    if (v > mx) mx = v;
                }
                double den = 0.0;
                for (int64_t a = 0; a < d->axis_dim; a++) {
                    size_t idx = (size_t)((o * d->axis_dim + a) * d->inner + in);
                    den += exp((double)cu_read_val(d->out_ptr, idx, code, bits) - (double)mx);
                }
                for (int64_t a = 0; a < d->axis_dim; a++) {
                    size_t idx = (size_t)((o * d->axis_dim + a) * d->inner + in);
                    double p = exp((double)cu_read_val(d->out_ptr, idx, code, bits) - (double)mx) / den;
                    cu_write_val(d->out_ptr, idx, code, bits, (float)p);
                }
            }
        }
    } else if (d->op_kind == CM_CUDA_OP_LAYERNORM) {
        for (int64_t o = 0; o < d->outer; o++) {
            double mean = 0.0;
            for (int64_t a = 0; a < d->axis_dim; a++) {
                mean += (double)cu_read_val(d->out_ptr, (size_t)(o * d->axis_dim + a), code, bits);
            }
            mean /= (double)d->axis_dim;
            double var = 0.0;
            for (int64_t a = 0; a < d->axis_dim; a++) {
                double df = (double)cu_read_val(d->out_ptr, (size_t)(o * d->axis_dim + a), code, bits) - mean;
                var += df * df;
            }
            double inv = 1.0 / sqrt(var / (double)d->axis_dim + d->eps);
            for (int64_t a = 0; a < d->axis_dim; a++) {
                size_t idx = (size_t)(o * d->axis_dim + a);
                double xv = (double)cu_read_val(d->out_ptr, idx, code, bits);
                double gv = (double)cu_read_val(d->a_ptr, (size_t)a, code, bits);
                double bv = (double)cu_read_val(d->b_ptr, (size_t)a, code, bits);
                cu_write_val(d->out_ptr, idx, code, bits, (float)(((xv - mean) * inv) * gv + bv));
            }
        }
    } else if (d->op_kind == CM_CUDA_OP_CONV1D) {
        for (int64_t b = 0; b < d->batch; b++) {
            for (int64_t co = 0; co < d->c_out; co++) {
                double bv = (double)cu_read_val(d->c_ptr, (size_t)co, code, bits);
                for (int64_t ox = 0; ox < d->l_out; ox++) {
                    double acc = bv;
                    for (int64_t ci = 0; ci < d->c_in; ci++) {
                        for (int64_t ki = 0; ki < d->kw; ki++) {
                            int64_t ix = ox * d->stride - d->pad + ki;
                            if (ix >= 0 && ix < d->l_in) {
                                size_t x_idx = (size_t)((b * d->c_in + ci) * d->l_in + ix);
                                size_t w_idx = (size_t)((co * d->c_in + ci) * d->kw + ki);
                                acc += (double)cu_read_val(d->a_ptr, x_idx, code, bits) *
                                       (double)cu_read_val(d->b_ptr, w_idx, code, bits);
                            }
                        }
                    }
                    size_t o_idx = (size_t)((b * d->c_out + co) * d->l_out + ox);
                    cu_write_val(d->out_ptr, o_idx, code, bits, (float)acc);
                }
            }
        }
    }
}

static void cu_exec_ops(const MockCuOp* ops, int n_ops) {
    for (int i = 0; i < n_ops; i++) {
        const MockCuOp* op = &ops[i];
        if (op->kind == CM_CUDA_OP_H2D || op->kind == CM_CUDA_OP_D2H) {
            /* Empirical DMA touch under ASan right before cuEvent signals:
               if pinned or VRAM slab was freed early on cancel, ASan immediately catches UAF here! */
            if (op->dst && op->src && op->n > 0u) {
                memcpy(op->dst, op->src, op->n);
                atomic_fetch_add_explicit(&g_dma_ops_completed, 1, memory_order_relaxed);
            }
        } else if (op->kind == CM_CUDA_OP_SCALE) {
            float* p = (float*)op->dst;
            for (size_t k = 0u; k < op->n; k++) p[k] *= op->scalar;
        } else if (op->kind == CM_CUDA_OP_AXPY) {
            float* d = (float*)op->dst;
            const float* s = (const float*)op->src;
            for (size_t k = 0u; k < op->n; k++) d[k] += op->scalar * s[k];
        } else if (op->kind == CM_CUDA_OP_MEMSET_ZERO) {
            if (op->dst && op->n > 0u) {
                volatile uint8_t* p = (volatile uint8_t*)op->dst;
                for (size_t k = 0u; k < op->n; k++) p[k] = 0u;
            }
        } else if (op->kind == CM_CUDA_OP_GEMM) {
            cu_exec_gemm(&op->gemm);
        } else if (op->kind >= CM_CUDA_OP_SOFTMAX && op->kind <= CM_CUDA_OP_CONV1D) {
            cu_exec_ptx(&op->ptx);
        }
    }
}

static void* cu_event_worker(void* arg) {
    MockCuEvent* ev = (MockCuEvent*)arg;
    if (ev->delay_ms > 0) {
        struct timespec ts;
        ts.tv_sec = ev->delay_ms / 1000;
        ts.tv_nsec = (long)(ev->delay_ms % 1000) * 1000000L;
        nanosleep(&ts, NULL);
    }
    cu_exec_ops(ev->ops, ev->n_ops);

    pthread_mutex_lock(&ev->mu);
    atomic_store_explicit(&ev->signaled, 1, memory_order_release);
    atomic_fetch_add_explicit(&g_fences_completed, 1, memory_order_relaxed);
    pthread_cond_broadcast(&ev->cv);
    pthread_mutex_unlock(&ev->mu);
    return NULL;
}

static int cu_take_oom(MockCuCtx* c) {
    if (!c) return 0;
    int32_t cur = atomic_load_explicit(&c->oom_countdown, memory_order_relaxed);
    while (cur > 0) {
        if (atomic_compare_exchange_weak_explicit(
                &c->oom_countdown, &cur, cur - 1, memory_order_acq_rel, memory_order_relaxed)) {
            return 1;
        }
    }
    return 0;
}

static int cu_take_lost(MockCuCtx* c) {
    if (!c) return 0;
    int32_t cur = atomic_load_explicit(&c->lost_countdown, memory_order_relaxed);
    while (cur > 0) {
        if (atomic_compare_exchange_weak_explicit(
                &c->lost_countdown, &cur, cur - 1, memory_order_acq_rel, memory_order_relaxed)) {
            return 1;
        }
    }
    return 0;
}

#ifndef CM_MOCK_EXPORT
#define CM_MOCK_EXPORT
#endif

/* ---- Standard CUDA Driver + cuBLASLt Exported C Symbols ---- */

CM_MOCK_EXPORT int cuInit(unsigned int flags) {
    (void)flags;
    return CUDA_SUCCESS;
}

CM_MOCK_EXPORT int cuDeviceGet(int* device, int ordinal) {
    if (!device || ordinal < 0 || ordinal > 15) return CUDA_ERROR_INVALID_VALUE;
    *device = ordinal;
    return CUDA_SUCCESS;
}

CM_MOCK_EXPORT int cublasLtCreate(void** lightHandle) {
    if (!lightHandle) return CUBLAS_STATUS_INVALID_VALUE;
    void* h = calloc(1u, 16u);
    if (!h) return CUBLAS_STATUS_ALLOC_FAILED;
    *lightHandle = h;
    return CUBLAS_STATUS_SUCCESS;
}

CM_MOCK_EXPORT int cublasLtDestroy(void* lightHandle) {
    free(lightHandle);
    return CUBLAS_STATUS_SUCCESS;
}

/* ---- Provider V1 + Extended CUDA Entrypoints ---- */

static void* cu_stream_create_ws(void* ctx, size_t ws_bytes) {
    MockCuCtx* c = (MockCuCtx*)ctx;
    if (!c || ws_bytes == 0u || ws_bytes > CM_CUDA_MAX_WS_BYTES || cu_take_oom(c)) return NULL;
    MockCuStream* s = (MockCuStream*)calloc(1u, sizeof(MockCuStream));
    if (!s) return NULL;
    void* wp = NULL;
    if (posix_memalign(&wp, 256u, ws_bytes) != 0 || !wp) {
        free(s);
        return NULL;
    }
    memset(wp, 0, ws_bytes < 4096u ? ws_bytes : 4096u);
    pthread_mutex_init(&s->mu, NULL);
    s->ws_ptr = wp;
    s->ws_bytes = ws_bytes;
    atomic_store_explicit(&c->last_stream_ws_bytes, ws_bytes, memory_order_relaxed);
    return s;
}

static void* cu_prov_ctx_create(int32_t device_id) {
    int dev = -1;
    if (cuInit(0u) != CUDA_SUCCESS || cuDeviceGet(&dev, device_id) != CUDA_SUCCESS) return NULL;
    MockCuCtx* c = (MockCuCtx*)calloc(1u, sizeof(MockCuCtx));
    if (!c) return NULL;
    if (cublasLtCreate(&c->lt_handle) != CUBLAS_STATUS_SUCCESS) {
        free(c);
        return NULL;
    }
    c->device_id = dev;
    pthread_mutex_init(&c->mu, NULL);
    atomic_init(&c->default_delay_ms, 0);
    atomic_init(&c->next_delay_override_ms, -1);
    atomic_init(&c->oom_countdown, 0);
    atomic_init(&c->lost_countdown, 0);
    atomic_init(&c->last_stream_ws_bytes, 0u);
    atomic_init(&c->next_ws_override, 0u);
    atomic_fetch_add_explicit(&g_live_ctx, 1, memory_order_relaxed);
    return c;
}

static void cu_prov_ctx_destroy(void* ctx) {
    MockCuCtx* c = (MockCuCtx*)ctx;
    if (!c) return;
    pthread_mutex_lock(&c->mu);
    MockCuModule* m = c->mods;
    c->mods = NULL;
    pthread_mutex_unlock(&c->mu);
    while (m) {
        MockCuModule* nx = m->next;
        free(m);
        m = nx;
    }
    if (c->lt_handle) (void)cublasLtDestroy(c->lt_handle);
    pthread_mutex_destroy(&c->mu);
    free(c);
    atomic_fetch_sub_explicit(&g_live_ctx, 1, memory_order_relaxed);
}

static int32_t cu_prov_ctx_set_current(void* ctx) {
    if (!ctx) return -1;
    atomic_fetch_add_explicit(&g_ctx_set_current, 1, memory_order_relaxed);
    return 0;
}

static void* cu_prov_stream_create(void* ctx) {
    MockCuCtx* c = (MockCuCtx*)ctx;
    size_t ws = CM_CUDA_DEFAULT_WS_BYTES;
    if (c) {
        size_t ov = atomic_exchange_explicit(&c->next_ws_override, 0u, memory_order_acq_rel);
        if (ov > 0u) ws = ov;
    }
    return cu_stream_create_ws(ctx, ws);
}

static void cu_prov_stream_destroy(void* ctx, void* stream) {
    (void)ctx;
    if (!stream) return;
    MockCuStream* s = (MockCuStream*)stream;
    free(s->ws_ptr);
    s->ws_ptr = NULL;
    pthread_mutex_destroy(&s->mu);
    free(s);
}

static size_t cu_stream_ws_bytes(void* stream) {
    MockCuStream* s = (MockCuStream*)stream;
    return s ? s->ws_bytes : 0u;
}

static void* cu_stream_ws_ptr(void* stream) {
    MockCuStream* s = (MockCuStream*)stream;
    return s ? s->ws_ptr : NULL;
}

static void* cu_prov_vram_alloc(void* ctx, size_t nbytes, uint32_t flags) {
    (void)flags;
    MockCuCtx* c = (MockCuCtx*)ctx;
    if (!c || cu_take_oom(c)) return NULL;
    size_t sz = nbytes > 0u ? nbytes : 256u;
    void* p = NULL;
    if (posix_memalign(&p, 256u, sz) != 0 || !p) return NULL;
    memset(p, 0, sz);
    atomic_fetch_add_explicit(&g_vram_allocs, 1, memory_order_relaxed);
    atomic_fetch_add_explicit(&g_live_vram, 1, memory_order_relaxed);
    return p;
}

static void* cu_mem_alloc_async(void* ctx, void* stream, size_t nbytes, uint32_t flags) {
    if (!stream) return NULL;
    void* p = cu_prov_vram_alloc(ctx, nbytes, flags);
    if (p) {
        atomic_fetch_add_explicit(&g_async_pool_allocs, 1, memory_order_relaxed);
    }
    return p;
}

static void cu_prov_vram_zeroize(void* ctx, void* ptr, size_t nbytes) {
    (void)ctx;
    if (!ptr || nbytes == 0u) return;
    volatile uint8_t* p = (volatile uint8_t*)ptr;
    for (size_t i = 0u; i < nbytes; i++) p[i] = 0u;
    atomic_fetch_add_explicit(&g_zeroize_calls, 1, memory_order_relaxed);
}

static void cu_prov_vram_free(void* ctx, void* ptr, size_t nbytes, uint32_t flags) {
    (void)ctx;
    if (!ptr) return;
    if (flags & CM_GPU_VRAM_FLAG_PRIVATE) {
        const uint8_t* p = (const uint8_t*)ptr;
        int dirty = 0;
        for (size_t i = 0u; i < nbytes; i++) {
            if (p[i] != 0u) { dirty = 1; break; }
        }
        if (dirty) atomic_fetch_add_explicit(&g_cls_dirty, 1, memory_order_relaxed);
        else atomic_fetch_add_explicit(&g_cls_verified_zero, 1, memory_order_relaxed);
    }
    free(ptr);
    atomic_fetch_sub_explicit(&g_live_vram, 1, memory_order_relaxed);
}

static int32_t cu_mem_free_async(void* ctx, void* stream, void* dptr, size_t nbytes, uint32_t flags) {
    (void)stream;
    cu_prov_vram_free(ctx, dptr, nbytes, flags);
    return 0;
}

static void* cu_prov_pinned_alloc(void* ctx, size_t nbytes) {
    MockCuCtx* c = (MockCuCtx*)ctx;
    if (!c || cu_take_oom(c)) return NULL;
    size_t sz = nbytes > 0u ? nbytes : 256u;
    void* p = NULL;
    if (posix_memalign(&p, 256u, sz) != 0 || !p) return NULL;
    memset(p, 0, sz);
    return p;
}

static void cu_prov_pinned_free(void* ctx, void* ptr, size_t nbytes) {
    (void)ctx;
    (void)nbytes;
    free(ptr);
}

static int32_t cu_push_op(MockCuCtx* c, MockCuStream* s, const MockCuOp* in_op) {
    if (!c || !s || cu_take_lost(c)) return -4;
    pthread_mutex_lock(&s->mu);
    if (s->n_ops >= MOCK_CUDA_MAX_OPS) {
        pthread_mutex_unlock(&s->mu);
        return -9;
    }
    s->ops[s->n_ops++] = *in_op;
    pthread_mutex_unlock(&s->mu);
    return 0;
}

static int32_t cu_prov_h2d(void* ctx, void* stream, void* dst_dev, const void* src_host, size_t nbytes) {
    MockCuOp op;
    memset(&op, 0, sizeof(op));
    op.kind = CM_CUDA_OP_H2D;
    op.dst = dst_dev;
    op.src = src_host;
    op.n = nbytes;
    return cu_push_op((MockCuCtx*)ctx, (MockCuStream*)stream, &op);
}

static int32_t cu_prov_d2h(void* ctx, void* stream, void* dst_host, const void* src_dev, size_t nbytes) {
    MockCuOp op;
    memset(&op, 0, sizeof(op));
    op.kind = CM_CUDA_OP_D2H;
    op.dst = dst_host;
    op.src = src_dev;
    op.n = nbytes;
    return cu_push_op((MockCuCtx*)ctx, (MockCuStream*)stream, &op);
}

static int32_t cu_prov_scale(void* ctx, void* stream, void* dev_ptr, size_t n_elems, float scale) {
    MockCuOp op;
    memset(&op, 0, sizeof(op));
    op.kind = CM_CUDA_OP_SCALE;
    op.dst = dev_ptr;
    op.n = n_elems;
    op.scalar = scale;
    return cu_push_op((MockCuCtx*)ctx, (MockCuStream*)stream, &op);
}

static int32_t cu_prov_axpy(void* ctx, void* stream, void* dst_ptr, const void* ro_ptr, size_t n_elems, float alpha) {
    MockCuOp op;
    memset(&op, 0, sizeof(op));
    op.kind = CM_CUDA_OP_AXPY;
    op.dst = dst_ptr;
    op.src = ro_ptr;
    op.n = n_elems;
    op.scalar = alpha;
    return cu_push_op((MockCuCtx*)ctx, (MockCuStream*)stream, &op);
}

static int32_t cu_module_load_ptx(void* ctx, const char* ptx_src, void** out_mod) {
    MockCuCtx* c = (MockCuCtx*)ctx;
    if (!c || !ptx_src || !out_mod) return CUDA_ERROR_INVALID_VALUE;
    if (strstr(ptx_src, ".version") == NULL || strstr(ptx_src, ".entry") == NULL) {
        return CUDA_ERROR_INVALID_IMAGE;
    }
    MockCuModule* m = (MockCuModule*)calloc(1u, sizeof(MockCuModule));
    if (!m) return CUDA_ERROR_OUT_OF_MEMORY;
    m->ptx_len = strlen(ptx_src);
    pthread_mutex_lock(&c->mu);
    m->next = c->mods;
    c->mods = m;
    pthread_mutex_unlock(&c->mu);
    *out_mod = m;
    atomic_fetch_add_explicit(&g_ptx_modules_loaded, 1, memory_order_relaxed);
    return CUDA_SUCCESS;
}

static int32_t cu_cublaslt_gemm(
    void* ctx,
    void* stream,
    const CmCudaGemmDesc* desc,
    void* ws_ptr,
    size_t ws_bytes
) {
    MockCuCtx* c = (MockCuCtx*)ctx;
    MockCuStream* s = (MockCuStream*)stream;
    if (!c || !s || !desc) return -13;
    /* Strictly require pre-allocated stream workspace (0 hidden per-call VRAM allocations!) */
    if (!ws_ptr || ws_ptr != s->ws_ptr || ws_bytes > s->ws_bytes || ws_bytes < CM_CUDA_MIN_REQ_WS_BYTES) {
        atomic_fetch_add_explicit(&g_gemm_ws_allocs, 1, memory_order_relaxed);
        return -3;
    }
    /* Touch first cache line of pre-allocated stream workspace under ASan to prove valid live workspace slab */
    memset(ws_ptr, 0xA5, 64u);

    MockCuOp op;
    memset(&op, 0, sizeof(op));
    op.kind = CM_CUDA_OP_GEMM;
    op.gemm = *desc;
    return cu_push_op(c, s, &op);
}

static int32_t cu_launch_ptx_op(void* ctx, void* stream, void* mod, const CmCudaPtxOpDesc* desc) {
    MockCuCtx* c = (MockCuCtx*)ctx;
    MockCuStream* s = (MockCuStream*)stream;
    if (!c || !s || !mod || !desc) return -13;
    MockCuOp op;
    memset(&op, 0, sizeof(op));
    op.kind = desc->op_kind;
    op.ptx = *desc;
    return cu_push_op(c, s, &op);
}

static uint64_t cu_prov_fence_record(void* ctx, void* stream, int32_t delay_ms) {
    MockCuCtx* c = (MockCuCtx*)ctx;
    MockCuStream* s = (MockCuStream*)stream;
    if (c && cu_take_lost(c)) return 0ULL;

    MockCuEvent* ev = (MockCuEvent*)calloc(1u, sizeof(MockCuEvent));
    if (!ev) return 0ULL;
    atomic_init(&ev->signaled, 0);
    pthread_mutex_init(&ev->mu, NULL);
    pthread_cond_init(&ev->cv, NULL);

    int32_t eff_delay = delay_ms;
    if (c) {
        int32_t ov = atomic_exchange_explicit(&c->next_delay_override_ms, -1, memory_order_acq_rel);
        if (ov >= 0) eff_delay = ov;
        else if (eff_delay <= 0) eff_delay = atomic_load_explicit(&c->default_delay_ms, memory_order_relaxed);
    }
    ev->delay_ms = eff_delay;

    if (s) {
        pthread_mutex_lock(&s->mu);
        ev->n_ops = s->n_ops;
        for (int i = 0; i < s->n_ops; i++) ev->ops[i] = s->ops[i];
        s->n_ops = 0;
        pthread_mutex_unlock(&s->mu);
    }

    if (ev->delay_ms > 0) {
        ev->has_thread = 1;
        if (pthread_create(&ev->th, NULL, cu_event_worker, ev) != 0) {
            ev->has_thread = 0;
            cu_exec_ops(ev->ops, ev->n_ops);
            atomic_store_explicit(&ev->signaled, 1, memory_order_release);
            atomic_fetch_add_explicit(&g_fences_completed, 1, memory_order_relaxed);
        }
    } else {
        cu_exec_ops(ev->ops, ev->n_ops);
        atomic_store_explicit(&ev->signaled, 1, memory_order_release);
        atomic_fetch_add_explicit(&g_fences_completed, 1, memory_order_relaxed);
    }
    return (uint64_t)(uintptr_t)ev;
}

static int32_t cu_prov_fence_query(void* ctx, uint64_t fence) {
    (void)ctx;
    MockCuEvent* ev = (MockCuEvent*)(uintptr_t)fence;
    if (!ev) return 1;
    return atomic_load_explicit(&ev->signaled, memory_order_acquire);
}

static int32_t cu_prov_fence_wait(void* ctx, uint64_t fence, int32_t timeout_ms) {
    (void)ctx;
    MockCuEvent* ev = (MockCuEvent*)(uintptr_t)fence;
    if (!ev) return 0;
    if (atomic_load_explicit(&ev->signaled, memory_order_acquire)) return 0;
    pthread_mutex_lock(&ev->mu);
    if (!atomic_load_explicit(&ev->signaled, memory_order_acquire)) {
        if (timeout_ms <= 0) {
            pthread_mutex_unlock(&ev->mu);
            return -2;
        }
        struct timespec abs_ts;
        clock_gettime(CLOCK_REALTIME, &abs_ts);
        int64_t add_ns = (int64_t)timeout_ms * 1000000LL;
        abs_ts.tv_sec += add_ns / 1000000000LL;
        abs_ts.tv_nsec += (long)(add_ns % 1000000000LL);
        if (abs_ts.tv_nsec >= 1000000000L) {
            abs_ts.tv_sec += 1;
            abs_ts.tv_nsec -= 1000000000L;
        }
        while (!atomic_load_explicit(&ev->signaled, memory_order_acquire)) {
            int rc = pthread_cond_timedwait(&ev->cv, &ev->mu, &abs_ts);
            if (rc == ETIMEDOUT) break;
        }
    }
    int sig = atomic_load_explicit(&ev->signaled, memory_order_acquire);
    pthread_mutex_unlock(&ev->mu);
    return sig ? 0 : -2;
}

static void cu_prov_fence_destroy(void* ctx, uint64_t fence) {
    (void)ctx;
    MockCuEvent* ev = (MockCuEvent*)(uintptr_t)fence;
    if (!ev) return;
    if (ev->has_thread) {
        pthread_join(ev->th, NULL);
        ev->has_thread = 0;
    }
    pthread_cond_destroy(&ev->cv);
    pthread_mutex_destroy(&ev->mu);
    free(ev);
}

static int64_t cu_inject_fault(void* ctx, int32_t kind, int64_t val) {
    MockCuCtx* c = (MockCuCtx*)ctx;
    if (!c) return -1;
    if (kind == 1) {
        atomic_store_explicit(&c->default_delay_ms, (int32_t)val, memory_order_relaxed);
        return 0;
    }
    if (kind == 2) {
        atomic_store_explicit(&c->oom_countdown, (int32_t)val, memory_order_relaxed);
        return 0;
    }
    if (kind == 3) {
        atomic_store_explicit(&c->lost_countdown, (int32_t)val, memory_order_relaxed);
        return 0;
    }
    if (kind == 4) {
        atomic_store_explicit(&c->next_delay_override_ms, (int32_t)val, memory_order_relaxed);
        return 0;
    }
    if (kind == 6) {
        if (val <= 0 || (uint64_t)val > CM_CUDA_MAX_WS_BYTES) return -13;
        atomic_store_explicit(&c->next_ws_override, (size_t)val, memory_order_release);
        return 0;
    }
    return -1;
}

static int64_t cu_prov_stat(void* ctx, int32_t stat_id) {
    MockCuCtx* c = (MockCuCtx*)ctx;
    switch (stat_id) {
        case CM_GPU_STAT_LIVE_CTX: return atomic_load_explicit(&g_live_ctx, memory_order_relaxed);
        case CM_GPU_STAT_LIVE_VRAM: return atomic_load_explicit(&g_live_vram, memory_order_relaxed);
        case CM_GPU_STAT_ZEROIZE_CALLS: return atomic_load_explicit(&g_zeroize_calls, memory_order_relaxed);
        case CM_GPU_STAT_CLASSIFIED_VERIFIED_ZERO: return atomic_load_explicit(&g_cls_verified_zero, memory_order_relaxed);
        case CM_GPU_STAT_CLASSIFIED_DIRTY: return atomic_load_explicit(&g_cls_dirty, memory_order_relaxed);
        case CM_GPU_STAT_CTX_SET_CURRENT: return atomic_load_explicit(&g_ctx_set_current, memory_order_relaxed);
        case CM_GPU_STAT_FENCES_COMPLETED: return atomic_load_explicit(&g_fences_completed, memory_order_relaxed);
        case CM_CUDA_STAT_VRAM_ALLOCS: return atomic_load_explicit(&g_vram_allocs, memory_order_relaxed);
        case CM_CUDA_STAT_GEMM_WS_ALLOCS: return atomic_load_explicit(&g_gemm_ws_allocs, memory_order_relaxed);
        case CM_CUDA_STAT_STREAM_WS_BYTES:
            return c ? (int64_t)atomic_load_explicit(&c->last_stream_ws_bytes, memory_order_relaxed) : 0;
        case CM_CUDA_STAT_PTX_MODULES_LOADED: return atomic_load_explicit(&g_ptx_modules_loaded, memory_order_relaxed);
        case CM_CUDA_STAT_ASYNC_POOL_ALLOCS: return atomic_load_explicit(&g_async_pool_allocs, memory_order_relaxed);
        case CM_CUDA_STAT_DMA_OPS_COMPLETED: return atomic_load_explicit(&g_dma_ops_completed, memory_order_relaxed);
        default: return -1;
    }
}

static const CmGpuProviderV1 g_cuda_provider_v1 = {
    CM_GPU_PROVIDER_ABI_V1,
    2, /* kDLCUDA = 2 */
    cu_prov_ctx_create,
    cu_prov_ctx_destroy,
    cu_prov_ctx_set_current,
    cu_prov_stream_create,
    cu_prov_stream_destroy,
    cu_prov_vram_alloc,
    cu_prov_vram_zeroize,
    cu_prov_vram_free,
    cu_prov_pinned_alloc,
    cu_prov_pinned_free,
    cu_prov_h2d,
    cu_prov_d2h,
    cu_prov_scale,
    cu_prov_axpy,
    cu_prov_fence_record,
    cu_prov_fence_query,
    cu_prov_fence_wait,
    cu_prov_fence_destroy,
    cu_prov_stat
};

static const CmCudaExtV1 g_cuda_ext_v1 = {
    CM_CUDA_EXT_ABI_V1,
    cu_stream_create_ws,
    cu_stream_ws_bytes,
    cu_stream_ws_ptr,
    cu_mem_alloc_async,
    cu_mem_free_async,
    cu_module_load_ptx,
    cu_cublaslt_gemm,
    cu_launch_ptx_op,
    cu_inject_fault
};

CM_MOCK_EXPORT const CmGpuProviderV1* cm_gpu_provider_get_v1(void) {
    return &g_cuda_provider_v1;
}

CM_MOCK_EXPORT const CmCudaExtV1* cm_cuda_ext_get_v1(void) {
    return &g_cuda_ext_v1;
}

/* `caiman bind test --sanitize` contract probe entrypoints */
CM_MOCK_EXPORT CmCudaBindHandle* cm_cuda_bind_open(int32_t device_id) {
    if (device_id < 0) return NULL;
    CmCudaBindHandle* h = (CmCudaBindHandle*)calloc(1u, sizeof(CmCudaBindHandle));
    if (!h) return NULL;
    h->device_id = device_id;
    h->compute_cap = 80;
    return h;
}

CM_MOCK_EXPORT void cm_cuda_bind_close(CmCudaBindHandle* h) {
    free(h);
}

CM_MOCK_EXPORT CmGpuDeviceInfo cm_cuda_bind_device_info(CmCudaBindHandle* h) {
    CmGpuDeviceInfo info = { 2, 0, CM_GPU_BACKEND_CUDA, 1 };
    if (h) info.device_id = h->device_id;
    return info;
}

CM_MOCK_EXPORT int32_t cm_cuda_bind_wait_probe(int64_t ticket_id) {
    return ticket_id >= 0 ? 0 : -1;
}
