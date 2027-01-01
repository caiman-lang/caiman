/* std/tensor_metal/mock_metal.c: Freestanding strict-C11 sanitized mock Metal + MPS GPU provider (B-2533).
 * Compiled as a shared library (libmock_metal.{so,dylib}) in test harnesses and loaded via CAIMAN_METAL_LIB
 * on both Linux and macOS, plus tested directly by `caiman bind test --sanitize`.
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
#include <unistd.h>

#define CM_GPU_PROVIDER_ABI_V1 1u
#define CM_METAL_EXT_ABI_V1 1u

#define CM_GPU_BACKEND_METAL 3
#define CM_GPU_VRAM_FLAG_PRIVATE (1u << 0u)

#define CM_GPU_STAT_LIVE_CTX 1
#define CM_GPU_STAT_LIVE_VRAM 2
#define CM_GPU_STAT_ZEROIZE_CALLS 3
#define CM_GPU_STAT_CLASSIFIED_VERIFIED_ZERO 4
#define CM_GPU_STAT_CLASSIFIED_DIRTY 5
#define CM_GPU_STAT_CTX_SET_CURRENT 6
#define CM_GPU_STAT_FENCES_COMPLETED 7

#define CM_MTL_STAT_BYTES_COPIED 100
#define CM_MTL_STAT_WAIT_STALLS 104
#define CM_MTL_STAT_PRIVATE_ALLOCS 105
#define CM_MTL_STAT_SHARED_WRAPS 106
#define CM_MTL_STAT_KERNELS_RUN 107

#define CM_MTL_OP_MATMUL 1
#define CM_MTL_OP_GEMM_INT8 2
#define CM_MTL_OP_SOFTMAX 3
#define CM_MTL_OP_LAYERNORM 4
#define CM_MTL_OP_CONV1D 5

#define CM_MTL_DTYPE_INT 0u
#define CM_MTL_DTYPE_UINT 1u
#define CM_MTL_DTYPE_FLOAT 2u
#define CM_MTL_DTYPE_BFLOAT 4u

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

typedef struct CmMetalKernelDesc {
    int32_t op_kind;
    uint8_t dtype_code;
    uint8_t dtype_bits;
    uint16_t flags; /* bit0=trans_a, bit1=trans_b */
    const void* a_ptr;
    const void* b_ptr;
    const void* c_ptr;
    void* out_ptr;
    int64_t m;
    int64_t n;
    int64_t k;
    int64_t c_in;
    int64_t c_out;
    int64_t l_in;
    int64_t l_out;
    int64_t stride;
    int64_t pad;
    int64_t outer;
    int64_t axis_dim;
    int64_t inner;
    double scalar_a; /* dequant_scale or eps */
} CmMetalKernelDesc;

typedef struct CmMetalExtV1 {
    uint32_t abi_version;
    void* (*pinned_alloc_ex)(void* ctx, size_t nbytes, int32_t force_unaligned);
    int32_t (*wrap_shared_nocopy)(void* ctx, void* host_ptr, size_t cap_bytes, size_t tensor_bytes);
    int32_t (*unwrap_shared_nocopy)(void* ctx, void* dev_ptr, size_t* out_cap_bytes);
    int32_t (*is_private_ptr)(void* ctx, const void* dev_ptr);
    int32_t (*enqueue_kernel)(void* ctx, void* stream, const CmMetalKernelDesc* desc);
    int32_t (*fence_arm_wakeup)(void* ctx, uint64_t fence, int wake_fd, int is_eventfd);
    int64_t (*inject_fault)(void* ctx, int32_t kind, int64_t val);
} CmMetalExtV1;

/* Probe types for `caiman bind generate|test --sanitize` */
typedef struct CmMetalBindHandle {
    int32_t device_id;
    int32_t unified_memory;
} CmMetalBindHandle;

_Static_assert(sizeof(CmGpuDeviceInfo) == 16, "CmGpuDeviceInfo size must be 16");
_Static_assert(sizeof(CmMetalBindHandle) == 8, "CmMetalBindHandle size must be 8");

#define MOCK_MTL_PAGE 16384u
#define MOCK_MTL_MAX_OPS 32

typedef struct MtlAllocRec {
    struct MtlAllocRec* next;
    void* user_ptr;
    void* base_ptr;
    size_t cap_bytes;
    uint32_t vram_flags;
    int is_shared_nocopy;
    int is_pinned;
} MtlAllocRec;

typedef struct MtlQueuedOp {
    int is_kernel;
    int basic_kind; /* 1=H2D, 2=D2H, 3=SCALE, 4=AXPY */
    void* dst;
    const void* src;
    size_t n;
    float scalar;
    CmMetalKernelDesc kdesc;
} MtlQueuedOp;

typedef struct MtlStream {
    pthread_mutex_t mu;
    MtlQueuedOp ops[MOCK_MTL_MAX_OPS];
    int n_ops;
} MtlStream;

typedef struct MtlFence {
    _Atomic int signaled; /* lock-free O(1) query for < 500 instruction closer */
    pthread_mutex_t mu;
    pthread_cond_t cv;
    int has_thread;
    int32_t delay_ms;
    int wake_fd;
    int wake_is_eventfd;
    pthread_t th;
    MtlQueuedOp ops[MOCK_MTL_MAX_OPS];
    int n_ops;
} MtlFence;

typedef struct MtlCtx {
    int32_t device_id;
    pthread_mutex_t mu;
    MtlAllocRec* allocs;
    _Atomic int32_t default_delay_ms;
    _Atomic int32_t next_delay_override_ms;
    _Atomic int32_t oom_countdown;
    _Atomic int32_t lost_countdown;
} MtlCtx;

static _Atomic int64_t g_live_ctx = 0;
static _Atomic int64_t g_live_vram = 0;
static _Atomic int64_t g_zeroize_calls = 0;
static _Atomic int64_t g_cls_verified_zero = 0;
static _Atomic int64_t g_cls_dirty = 0;
static _Atomic int64_t g_ctx_set_current = 0;
static _Atomic int64_t g_fences_completed = 0;
static _Atomic int64_t g_bytes_copied = 0;
static _Atomic int64_t g_wait_stalls = 0;
static _Atomic int64_t g_private_allocs = 0;
static _Atomic int64_t g_shared_wraps = 0;
static _Atomic int64_t g_kernels_run = 0;

/* IEEE-754 binary16 <-> binary32 software conversion */
static float mtl_f16_to_f32(uint16_t h) {
    uint32_t sign = ((uint32_t)(h & 0x8000u)) << 16u;
    uint32_t exp = (h >> 10u) & 0x1Fu;
    uint32_t mant = h & 0x03FFu;
    uint32_t bits = 0u;
    if (exp == 0u) {
        if (mant == 0u) {
            bits = sign;
        } else {
            exp = 1u;
            while ((mant & 0x0400u) == 0u) {
                mant <<= 1u;
                exp--;
            }
            mant &= 0x03FFu;
            bits = sign | ((exp + (127u - 15u)) << 23u) | (mant << 13u);
        }
    } else if (exp == 31u) {
        bits = sign | 0x7F800000u | (mant << 13u);
    } else {
        bits = sign | ((exp + (127u - 15u)) << 23u) | (mant << 13u);
    }
    float out = 0.0f;
    memcpy(&out, &bits, sizeof(out));
    return out;
}

static uint16_t mtl_f32_to_f16(float f) {
    uint32_t bits = 0u;
    memcpy(&bits, &f, sizeof(bits));
    uint32_t sign = (bits >> 16u) & 0x8000u;
    int32_t exp = (int32_t)((bits >> 23u) & 0xFFu) - 127 + 15;
    uint32_t mant = bits & 0x007FFFFFu;
    if (((bits >> 23u) & 0xFFu) == 0xFFu) {
        if (mant != 0u) return (uint16_t)(sign | 0x7E00u);
        return (uint16_t)(sign | 0x7C00u);
    }
    if (exp <= 0) {
        if (exp < -10) return (uint16_t)sign;
        mant = (mant | 0x00800000u) >> (uint32_t)(1 - exp);
        return (uint16_t)(sign | ((mant + 0x00001000u) >> 13u));
    }
    if (exp >= 31) {
        return (uint16_t)(sign | 0x7C00u);
    }
    uint32_t rounded = mant + 0x00001000u;
    if (rounded & 0x00800000u) {
        rounded = 0u;
        exp++;
        if (exp >= 31) return (uint16_t)(sign | 0x7C00u);
    }
    return (uint16_t)(sign | ((uint32_t)exp << 10u) | (rounded >> 13u));
}

static float mtl_read_elem(const void* base, size_t idx, uint8_t bits) {
    if (bits == 16u) {
        uint16_t h = 0u;
        memcpy(&h, (const uint8_t*)base + idx * 2u, 2u);
        return mtl_f16_to_f32(h);
    }
    float v = 0.0f;
    memcpy(&v, (const uint8_t*)base + idx * 4u, 4u);
    return v;
}

static void mtl_write_elem(void* base, size_t idx, uint8_t bits, float val) {
    if (bits == 16u) {
        uint16_t h = mtl_f32_to_f16(val);
        memcpy((uint8_t*)base + idx * 2u, &h, 2u);
        return;
    }
    memcpy((uint8_t*)base + idx * 4u, &val, 4u);
}

static void mtl_exec_kernel(const CmMetalKernelDesc* d) {
    if (!d || !d->out_ptr) return;
    uint8_t bits = d->dtype_bits;
    if (d->op_kind == CM_MTL_OP_MATMUL) {
        int ta = (d->flags & 1u) != 0u;
        int tb = (d->flags & 2u) != 0u;
        for (int64_t i = 0; i < d->m; i++) {
            for (int64_t j = 0; j < d->n; j++) {
                double sum = 0.0;
                for (int64_t p = 0; p < d->k; p++) {
                    size_t ai = ta ? (size_t)(p * d->m + i) : (size_t)(i * d->k + p);
                    size_t bi = tb ? (size_t)(j * d->k + p) : (size_t)(p * d->n + j);
                    float av = mtl_read_elem(d->a_ptr, ai, bits);
                    float bv = mtl_read_elem(d->b_ptr, bi, bits);
                    sum += (double)av * (double)bv;
                }
                mtl_write_elem(d->out_ptr, (size_t)(i * d->n + j), bits, (float)sum);
            }
        }
    } else if (d->op_kind == CM_MTL_OP_GEMM_INT8) {
        const int8_t* a = (const int8_t*)d->a_ptr;
        const int8_t* b = (const int8_t*)d->b_ptr;
        float scale = (float)d->scalar_a;
        for (int64_t i = 0; i < d->m; i++) {
            for (int64_t j = 0; j < d->n; j++) {
                int32_t acc = 0;
                for (int64_t p = 0; p < d->k; p++) {
                    acc += (int32_t)a[i * d->k + p] * (int32_t)b[p * d->n + j];
                }
                float out_v = (float)acc * scale;
                mtl_write_elem(d->out_ptr, (size_t)(i * d->n + j), 32u, out_v);
            }
        }
    } else if (d->op_kind == CM_MTL_OP_SOFTMAX) {
        for (int64_t o = 0; o < d->outer; o++) {
            for (int64_t in = 0; in < d->inner; in++) {
                float mx = -INFINITY;
                for (int64_t a = 0; a < d->axis_dim; a++) {
                    size_t idx = (size_t)((o * d->axis_dim + a) * d->inner + in);
                    float v = mtl_read_elem(d->out_ptr, idx, bits);
                    if (v > mx) mx = v;
                }
                double denom = 0.0;
                for (int64_t a = 0; a < d->axis_dim; a++) {
                    size_t idx = (size_t)((o * d->axis_dim + a) * d->inner + in);
                    float v = mtl_read_elem(d->out_ptr, idx, bits);
                    denom += exp((double)v - (double)mx);
                }
                for (int64_t a = 0; a < d->axis_dim; a++) {
                    size_t idx = (size_t)((o * d->axis_dim + a) * d->inner + in);
                    float v = mtl_read_elem(d->out_ptr, idx, bits);
                    double p = exp((double)v - (double)mx) / denom;
                    mtl_write_elem(d->out_ptr, idx, bits, (float)p);
                }
            }
        }
    } else if (d->op_kind == CM_MTL_OP_LAYERNORM) {
        double eps = d->scalar_a;
        for (int64_t o = 0; o < d->outer; o++) {
            double mean = 0.0;
            for (int64_t a = 0; a < d->axis_dim; a++) {
                size_t idx = (size_t)(o * d->axis_dim + a);
                mean += (double)mtl_read_elem(d->out_ptr, idx, bits);
            }
            mean /= (double)d->axis_dim;
            double var = 0.0;
            for (int64_t a = 0; a < d->axis_dim; a++) {
                size_t idx = (size_t)(o * d->axis_dim + a);
                double diff = (double)mtl_read_elem(d->out_ptr, idx, bits) - mean;
                var += diff * diff;
            }
            var /= (double)d->axis_dim;
            double inv_std = 1.0 / sqrt(var + eps);
            for (int64_t a = 0; a < d->axis_dim; a++) {
                size_t idx = (size_t)(o * d->axis_dim + a);
                double xv = (double)mtl_read_elem(d->out_ptr, idx, bits);
                double gv = (double)mtl_read_elem(d->a_ptr, (size_t)a, bits);
                double bv = (double)mtl_read_elem(d->b_ptr, (size_t)a, bits);
                double y = ((xv - mean) * inv_std) * gv + bv;
                mtl_write_elem(d->out_ptr, idx, bits, (float)y);
            }
        }
    } else if (d->op_kind == CM_MTL_OP_CONV1D) {
        int64_t batch = d->m;
        int64_t cin = d->c_in;
        int64_t cout = d->c_out;
        int64_t lin = d->l_in;
        int64_t lout = d->l_out;
        int64_t kw = d->k;
        int64_t stride = d->stride;
        int64_t pad = d->pad;
        for (int64_t b = 0; b < batch; b++) {
            for (int64_t co = 0; co < cout; co++) {
                double bias_v = (double)mtl_read_elem(d->c_ptr, (size_t)co, bits);
                for (int64_t ox = 0; ox < lout; ox++) {
                    double acc = bias_v;
                    for (int64_t ci = 0; ci < cin; ci++) {
                        for (int64_t ki = 0; ki < kw; ki++) {
                            int64_t ix = ox * stride - pad + ki;
                            if (ix >= 0 && ix < lin) {
                                size_t x_idx = (size_t)((b * cin + ci) * lin + ix);
                                size_t w_idx = (size_t)((co * cin + ci) * kw + ki);
                                acc += (double)mtl_read_elem(d->a_ptr, x_idx, bits) *
                                       (double)mtl_read_elem(d->b_ptr, w_idx, bits);
                            }
                        }
                    }
                    size_t out_idx = (size_t)((b * cout + co) * lout + ox);
                    mtl_write_elem(d->out_ptr, out_idx, bits, (float)acc);
                }
            }
        }
    }
    atomic_fetch_add_explicit(&g_kernels_run, 1, memory_order_relaxed);
}

static void mtl_exec_ops(const MtlQueuedOp* ops, int n_ops) {
    for (int i = 0; i < n_ops; i++) {
        const MtlQueuedOp* op = &ops[i];
        if (op->is_kernel) {
            mtl_exec_kernel(&op->kdesc);
        } else if (op->basic_kind == 1 || op->basic_kind == 2) {
            if (op->dst && op->src && op->n > 0u) {
                memcpy(op->dst, op->src, op->n);
                atomic_fetch_add_explicit(&g_bytes_copied, (int64_t)op->n, memory_order_relaxed);
            }
        } else if (op->basic_kind == 3) {
            float* p = (float*)op->dst;
            for (size_t k = 0u; k < op->n; k++) p[k] *= op->scalar;
        } else if (op->basic_kind == 4) {
            float* d = (float*)op->dst;
            const float* s = (const float*)op->src;
            for (size_t k = 0u; k < op->n; k++) d[k] += op->scalar * s[k];
        }
    }
}

static void mtl_signal_wake_fd(int fd, int is_eventfd) {
    if (fd < 0) return;
    if (is_eventfd) {
        uint64_t one = 1ULL;
        ssize_t r = write(fd, &one, sizeof(one));
        (void)r;
    } else {
        uint8_t b = 1u;
        ssize_t r = write(fd, &b, 1u);
        (void)r;
    }
}

static void* mtl_fence_worker(void* arg) {
    MtlFence* f = (MtlFence*)arg;
    if (f->delay_ms > 0) {
        struct timespec ts;
        ts.tv_sec = f->delay_ms / 1000;
        ts.tv_nsec = (long)(f->delay_ms % 1000) * 1000000L;
        nanosleep(&ts, NULL);
    }
    /* Execute queued GPU operations touching shared/VRAM slabs right before completion handler signals */
    mtl_exec_ops(f->ops, f->n_ops);

    pthread_mutex_lock(&f->mu);
    atomic_store_explicit(&f->signaled, 1, memory_order_release);
    int wfd = f->wake_fd;
    int wev = f->wake_is_eventfd;
    f->wake_fd = -1;
    f->wake_is_eventfd = 0;
    if (wfd >= 0) {
        mtl_signal_wake_fd(wfd, wev);
    }
    atomic_fetch_add_explicit(&g_fences_completed, 1, memory_order_relaxed);
    pthread_cond_broadcast(&f->cv);
    pthread_mutex_unlock(&f->mu);
    return NULL;
}

static size_t round_up_16k(size_t n) {
    size_t sz = n > 0u ? n : MOCK_MTL_PAGE;
    size_t rem = sz % MOCK_MTL_PAGE;
    return rem == 0u ? sz : (sz + (MOCK_MTL_PAGE - rem));
}

static int mtl_take_oom(MtlCtx* c) {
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

static int mtl_take_lost(MtlCtx* c) {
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

static void* mtl_ctx_create(int32_t device_id) {
    if (device_id < 0 || device_id > 16) return NULL;
    MtlCtx* c = (MtlCtx*)calloc(1u, sizeof(MtlCtx));
    if (!c) return NULL;
    c->device_id = device_id;
    pthread_mutex_init(&c->mu, NULL);
    atomic_init(&c->default_delay_ms, 0);
    atomic_init(&c->next_delay_override_ms, -1);
    atomic_init(&c->oom_countdown, 0);
    atomic_init(&c->lost_countdown, 0);
    atomic_fetch_add_explicit(&g_live_ctx, 1, memory_order_relaxed);
    return c;
}

static void mtl_ctx_destroy(void* ctx) {
    MtlCtx* c = (MtlCtx*)ctx;
    if (!c) return;
    pthread_mutex_lock(&c->mu);
    MtlAllocRec* cur = c->allocs;
    c->allocs = NULL;
    pthread_mutex_unlock(&c->mu);
    while (cur) {
        MtlAllocRec* nx = cur->next;
        free(cur);
        cur = nx;
    }
    pthread_mutex_destroy(&c->mu);
    free(c);
    atomic_fetch_sub_explicit(&g_live_ctx, 1, memory_order_relaxed);
}

static int32_t mtl_ctx_set_current(void* ctx) {
    (void)ctx;
    atomic_fetch_add_explicit(&g_ctx_set_current, 1, memory_order_relaxed);
    return 0;
}

static void* mtl_stream_create(void* ctx) {
    MtlCtx* c = (MtlCtx*)ctx;
    if (!c || mtl_take_oom(c)) return NULL;
    MtlStream* s = (MtlStream*)calloc(1u, sizeof(MtlStream));
    if (!s) return NULL;
    pthread_mutex_init(&s->mu, NULL);
    return s;
}

static void mtl_stream_destroy(void* ctx, void* stream) {
    (void)ctx;
    if (!stream) return;
    MtlStream* s = (MtlStream*)stream;
    pthread_mutex_destroy(&s->mu);
    free(s);
}

static void* mtl_vram_alloc(void* ctx, size_t nbytes, uint32_t flags) {
    MtlCtx* c = (MtlCtx*)ctx;
    if (!c || mtl_take_oom(c)) return NULL;
    size_t sz = round_up_16k(nbytes);
    void* p = NULL;
    if (posix_memalign(&p, MOCK_MTL_PAGE, sz) != 0 || !p) return NULL;
    memset(p, 0, sz);

    MtlAllocRec* rec = (MtlAllocRec*)calloc(1u, sizeof(MtlAllocRec));
    if (!rec) {
        free(p);
        return NULL;
    }
    rec->user_ptr = p;
    rec->base_ptr = p;
    rec->cap_bytes = sz;
    rec->vram_flags = flags;
    rec->is_shared_nocopy = 0;
    rec->is_pinned = 0;

    pthread_mutex_lock(&c->mu);
    rec->next = c->allocs;
    c->allocs = rec;
    pthread_mutex_unlock(&c->mu);

    if (flags & CM_GPU_VRAM_FLAG_PRIVATE) {
        atomic_fetch_add_explicit(&g_private_allocs, 1, memory_order_relaxed);
    }
    atomic_fetch_add_explicit(&g_live_vram, 1, memory_order_relaxed);
    return p;
}

static void mtl_vram_zeroize(void* ctx, void* ptr, size_t nbytes) {
    (void)ctx;
    if (!ptr || nbytes == 0u) return;
    volatile uint8_t* p = (volatile uint8_t*)ptr;
    for (size_t i = 0u; i < nbytes; i++) p[i] = 0u;
    atomic_fetch_add_explicit(&g_zeroize_calls, 1, memory_order_relaxed);
}

static void mtl_vram_free(void* ctx, void* ptr, size_t nbytes, uint32_t flags) {
    MtlCtx* c = (MtlCtx*)ctx;
    if (!ptr) return;
    if (flags & CM_GPU_VRAM_FLAG_PRIVATE) {
        const uint8_t* p = (const uint8_t*)ptr;
        int dirty = 0;
        for (size_t i = 0u; i < nbytes; i++) {
            if (p[i] != 0u) {
                dirty = 1;
                break;
            }
        }
        if (dirty) {
            atomic_fetch_add_explicit(&g_cls_dirty, 1, memory_order_relaxed);
        } else {
            atomic_fetch_add_explicit(&g_cls_verified_zero, 1, memory_order_relaxed);
        }
    }
    void* base_to_free = ptr;
    if (c) {
        pthread_mutex_lock(&c->mu);
        MtlAllocRec** pp = &c->allocs;
        while (*pp) {
            if ((*pp)->user_ptr == ptr) {
                MtlAllocRec* found = *pp;
                *pp = found->next;
                base_to_free = found->base_ptr;
                free(found);
                break;
            }
            pp = &(*pp)->next;
        }
        pthread_mutex_unlock(&c->mu);
    }
    free(base_to_free);
    atomic_fetch_sub_explicit(&g_live_vram, 1, memory_order_relaxed);
}

static void* mtl_pinned_alloc_ex(void* ctx, size_t nbytes, int32_t force_unaligned) {
    MtlCtx* c = (MtlCtx*)ctx;
    if (!c || mtl_take_oom(c)) return NULL;
    size_t aligned_sz = round_up_16k(nbytes + (force_unaligned ? 64u : 0u));
    void* base = NULL;
    if (posix_memalign(&base, MOCK_MTL_PAGE, aligned_sz) != 0 || !base) return NULL;
    memset(base, 0, aligned_sz);
    void* user = force_unaligned ? (void*)((uint8_t*)base + 64u) : base;

    MtlAllocRec* rec = (MtlAllocRec*)calloc(1u, sizeof(MtlAllocRec));
    if (!rec) {
        free(base);
        return NULL;
    }
    rec->user_ptr = user;
    rec->base_ptr = base;
    rec->cap_bytes = nbytes;
    rec->vram_flags = 0u;
    rec->is_shared_nocopy = 0;
    rec->is_pinned = 1;

    pthread_mutex_lock(&c->mu);
    rec->next = c->allocs;
    c->allocs = rec;
    pthread_mutex_unlock(&c->mu);
    return user;
}

static void* mtl_pinned_alloc(void* ctx, size_t nbytes) {
    return mtl_pinned_alloc_ex(ctx, nbytes, 0);
}

static void mtl_pinned_free(void* ctx, void* ptr, size_t nbytes) {
    (void)nbytes;
    MtlCtx* c = (MtlCtx*)ctx;
    if (!ptr) return;
    void* base_to_free = ptr;
    if (c) {
        pthread_mutex_lock(&c->mu);
        MtlAllocRec** pp = &c->allocs;
        while (*pp) {
            if ((*pp)->user_ptr == ptr) {
                MtlAllocRec* found = *pp;
                *pp = found->next;
                base_to_free = found->base_ptr;
                free(found);
                break;
            }
            pp = &(*pp)->next;
        }
        pthread_mutex_unlock(&c->mu);
    }
    free(base_to_free);
}

static int32_t mtl_wrap_shared_nocopy(void* ctx, void* host_ptr, size_t cap_bytes, size_t tensor_bytes) {
    MtlCtx* c = (MtlCtx*)ctx;
    if (!c || !host_ptr || tensor_bytes == 0u || tensor_bytes > cap_bytes) return -5;
    if (((uintptr_t)host_ptr & (MOCK_MTL_PAGE - 1u)) != 0u) return -7;
    if (mtl_take_oom(c)) return -3;

    pthread_mutex_lock(&c->mu);
    MtlAllocRec* rec = c->allocs;
    while (rec && rec->user_ptr != host_ptr) rec = rec->next;
    if (rec) {
        rec->is_shared_nocopy = 1;
        rec->is_pinned = 0;
        rec->cap_bytes = cap_bytes;
    } else {
        rec = (MtlAllocRec*)calloc(1u, sizeof(MtlAllocRec));
        if (!rec) {
            pthread_mutex_unlock(&c->mu);
            return -3;
        }
        rec->user_ptr = host_ptr;
        rec->base_ptr = host_ptr;
        rec->cap_bytes = cap_bytes;
        rec->is_shared_nocopy = 1;
        rec->next = c->allocs;
        c->allocs = rec;
    }
    pthread_mutex_unlock(&c->mu);

    /* RN-D5-6: zero-copy MTLResourceStorageModeShared promotion performs 0 byte copies */
    atomic_fetch_add_explicit(&g_shared_wraps, 1, memory_order_relaxed);
    atomic_fetch_add_explicit(&g_live_vram, 1, memory_order_relaxed);
    return 0;
}

static int32_t mtl_unwrap_shared_nocopy(void* ctx, void* dev_ptr, size_t* out_cap_bytes) {
    MtlCtx* c = (MtlCtx*)ctx;
    if (!c || !dev_ptr || !out_cap_bytes) return -13;
    int found = 0;
    pthread_mutex_lock(&c->mu);
    for (MtlAllocRec* rec = c->allocs; rec != NULL; rec = rec->next) {
        if (rec->user_ptr == dev_ptr && rec->is_shared_nocopy && !(rec->vram_flags & CM_GPU_VRAM_FLAG_PRIVATE)) {
            rec->is_shared_nocopy = 0;
            rec->is_pinned = 1;
            *out_cap_bytes = rec->cap_bytes;
            found = 1;
            break;
        }
    }
    pthread_mutex_unlock(&c->mu);
    if (!found) return -13;
    atomic_fetch_sub_explicit(&g_live_vram, 1, memory_order_relaxed);
    return 0;
}

static int32_t mtl_is_private_ptr(void* ctx, const void* dev_ptr) {
    MtlCtx* c = (MtlCtx*)ctx;
    if (!c || !dev_ptr) return 0;
    int priv = 0;
    pthread_mutex_lock(&c->mu);
    for (MtlAllocRec* rec = c->allocs; rec != NULL; rec = rec->next) {
        if (rec->user_ptr == dev_ptr) {
            priv = (rec->vram_flags & CM_GPU_VRAM_FLAG_PRIVATE) ? 1 : 0;
            break;
        }
    }
    pthread_mutex_unlock(&c->mu);
    return priv;
}

static int32_t mtl_push_basic(void* ctx, void* stream, int kind, void* dst, const void* src, size_t n, float scalar) {
    MtlCtx* c = (MtlCtx*)ctx;
    MtlStream* s = (MtlStream*)stream;
    if (!c || !s || mtl_take_lost(c)) return -1;
    pthread_mutex_lock(&s->mu);
    if (s->n_ops >= MOCK_MTL_MAX_OPS) {
        pthread_mutex_unlock(&s->mu);
        return -1;
    }
    MtlQueuedOp* op = &s->ops[s->n_ops++];
    memset(op, 0, sizeof(*op));
    op->is_kernel = 0;
    op->basic_kind = kind;
    op->dst = dst;
    op->src = src;
    op->n = n;
    op->scalar = scalar;
    pthread_mutex_unlock(&s->mu);
    return 0;
}

static int32_t mtl_enqueue_h2d(void* ctx, void* stream, void* dst_dev, const void* src_host, size_t nbytes) {
    return mtl_push_basic(ctx, stream, 1, dst_dev, src_host, nbytes, 0.0f);
}

static int32_t mtl_enqueue_d2h(void* ctx, void* stream, void* dst_host, const void* src_dev, size_t nbytes) {
    return mtl_push_basic(ctx, stream, 2, dst_host, src_dev, nbytes, 0.0f);
}

static int32_t mtl_enqueue_scale(void* ctx, void* stream, void* dev_ptr, size_t n_elems, float scale) {
    return mtl_push_basic(ctx, stream, 3, dev_ptr, NULL, n_elems, scale);
}

static int32_t mtl_enqueue_axpy(void* ctx, void* stream, void* dst_ptr, const void* ro_ptr, size_t n_elems, float alpha) {
    return mtl_push_basic(ctx, stream, 4, dst_ptr, ro_ptr, n_elems, alpha);
}

static int32_t mtl_enqueue_kernel(void* ctx, void* stream, const CmMetalKernelDesc* desc) {
    MtlCtx* c = (MtlCtx*)ctx;
    MtlStream* s = (MtlStream*)stream;
    if (!c || !s || !desc || mtl_take_lost(c)) return -4;
    pthread_mutex_lock(&s->mu);
    if (s->n_ops >= MOCK_MTL_MAX_OPS) {
        pthread_mutex_unlock(&s->mu);
        return -9;
    }
    MtlQueuedOp* op = &s->ops[s->n_ops++];
    memset(op, 0, sizeof(*op));
    op->is_kernel = 1;
    op->kdesc = *desc;
    pthread_mutex_unlock(&s->mu);
    return 0;
}

static uint64_t mtl_fence_record(void* ctx, void* stream, int32_t delay_ms) {
    MtlCtx* c = (MtlCtx*)ctx;
    MtlStream* s = (MtlStream*)stream;
    if (c && mtl_take_lost(c)) return 0ULL;

    MtlFence* f = (MtlFence*)calloc(1u, sizeof(MtlFence));
    if (!f) return 0ULL;
    atomic_init(&f->signaled, 0);
    pthread_mutex_init(&f->mu, NULL);
    pthread_cond_init(&f->cv, NULL);
    f->wake_fd = -1;
    f->wake_is_eventfd = 0;

    int32_t eff_delay = delay_ms;
    if (c) {
        int32_t ov = atomic_exchange_explicit(&c->next_delay_override_ms, -1, memory_order_acq_rel);
        if (ov >= 0) {
            eff_delay = ov;
        } else if (eff_delay <= 0) {
            eff_delay = atomic_load_explicit(&c->default_delay_ms, memory_order_relaxed);
        }
    }
    f->delay_ms = eff_delay;

    if (s) {
        pthread_mutex_lock(&s->mu);
        f->n_ops = s->n_ops;
        for (int i = 0; i < s->n_ops; i++) f->ops[i] = s->ops[i];
        s->n_ops = 0;
        pthread_mutex_unlock(&s->mu);
    }

    if (f->delay_ms > 0) {
        f->has_thread = 1;
        if (pthread_create(&f->th, NULL, mtl_fence_worker, f) != 0) {
            f->has_thread = 0;
            mtl_exec_ops(f->ops, f->n_ops);
            atomic_store_explicit(&f->signaled, 1, memory_order_release);
            atomic_fetch_add_explicit(&g_fences_completed, 1, memory_order_relaxed);
        }
    } else {
        mtl_exec_ops(f->ops, f->n_ops);
        atomic_store_explicit(&f->signaled, 1, memory_order_release);
        atomic_fetch_add_explicit(&g_fences_completed, 1, memory_order_relaxed);
    }
    return (uint64_t)(uintptr_t)f;
}

static int32_t mtl_fence_query(void* ctx, uint64_t fence) {
    (void)ctx;
    MtlFence* f = (MtlFence*)(uintptr_t)fence;
    if (!f) return 1;
    return atomic_load_explicit(&f->signaled, memory_order_acquire);
}

static int32_t mtl_fence_arm_wakeup(void* ctx, uint64_t fence, int wake_fd, int is_eventfd) {
    (void)ctx;
    MtlFence* f = (MtlFence*)(uintptr_t)fence;
    if (!f) return -1;
    if (wake_fd < 0) {
        pthread_mutex_lock(&f->mu);
        f->wake_fd = -1;
        f->wake_is_eventfd = 0;
        pthread_mutex_unlock(&f->mu);
        return 0;
    }
    if (atomic_load_explicit(&f->signaled, memory_order_acquire)) {
        mtl_signal_wake_fd(wake_fd, is_eventfd);
        return 1;
    }
    int already = 0;
    pthread_mutex_lock(&f->mu);
    if (atomic_load_explicit(&f->signaled, memory_order_acquire)) {
        already = 1;
    } else {
        f->wake_fd = wake_fd;
        f->wake_is_eventfd = is_eventfd;
    }
    pthread_mutex_unlock(&f->mu);
    if (already) {
        mtl_signal_wake_fd(wake_fd, is_eventfd);
        return 1;
    }
    return 0;
}

static int32_t mtl_fence_wait(void* ctx, uint64_t fence, int32_t timeout_ms) {
    (void)ctx;
    MtlFence* f = (MtlFence*)(uintptr_t)fence;
    if (!f) return 0;
    if (atomic_load_explicit(&f->signaled, memory_order_acquire)) return 0;
    pthread_mutex_lock(&f->mu);
    if (!atomic_load_explicit(&f->signaled, memory_order_acquire)) {
        if (timeout_ms <= 0) {
            pthread_mutex_unlock(&f->mu);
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
        while (!atomic_load_explicit(&f->signaled, memory_order_acquire)) {
            int rc = pthread_cond_timedwait(&f->cv, &f->mu, &abs_ts);
            if (rc == ETIMEDOUT) break;
        }
    }
    int sig = atomic_load_explicit(&f->signaled, memory_order_acquire);
    pthread_mutex_unlock(&f->mu);
    return sig ? 0 : -2;
}

static void mtl_fence_destroy(void* ctx, uint64_t fence) {
    (void)ctx;
    MtlFence* f = (MtlFence*)(uintptr_t)fence;
    if (!f) return;
    if (f->has_thread) {
        pthread_join(f->th, NULL);
        f->has_thread = 0;
    }
    pthread_cond_destroy(&f->cv);
    pthread_mutex_destroy(&f->mu);
    free(f);
}

static int64_t mtl_inject_fault(void* ctx, int32_t kind, int64_t val) {
    MtlCtx* c = (MtlCtx*)ctx;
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
    if (kind == 5) {
        atomic_store_explicit(&g_bytes_copied, 0, memory_order_relaxed);
        return 0;
    }
    return -1;
}

static int64_t mtl_stat_query(void* ctx, int32_t stat_id) {
    (void)ctx;
    switch (stat_id) {
        case CM_GPU_STAT_LIVE_CTX: return atomic_load_explicit(&g_live_ctx, memory_order_relaxed);
        case CM_GPU_STAT_LIVE_VRAM: return atomic_load_explicit(&g_live_vram, memory_order_relaxed);
        case CM_GPU_STAT_ZEROIZE_CALLS: return atomic_load_explicit(&g_zeroize_calls, memory_order_relaxed);
        case CM_GPU_STAT_CLASSIFIED_VERIFIED_ZERO: return atomic_load_explicit(&g_cls_verified_zero, memory_order_relaxed);
        case CM_GPU_STAT_CLASSIFIED_DIRTY: return atomic_load_explicit(&g_cls_dirty, memory_order_relaxed);
        case CM_GPU_STAT_CTX_SET_CURRENT: return atomic_load_explicit(&g_ctx_set_current, memory_order_relaxed);
        case CM_GPU_STAT_FENCES_COMPLETED: return atomic_load_explicit(&g_fences_completed, memory_order_relaxed);
        case CM_MTL_STAT_BYTES_COPIED: return atomic_load_explicit(&g_bytes_copied, memory_order_relaxed);
        case CM_MTL_STAT_WAIT_STALLS: return atomic_load_explicit(&g_wait_stalls, memory_order_relaxed);
        case CM_MTL_STAT_PRIVATE_ALLOCS: return atomic_load_explicit(&g_private_allocs, memory_order_relaxed);
        case CM_MTL_STAT_SHARED_WRAPS: return atomic_load_explicit(&g_shared_wraps, memory_order_relaxed);
        case CM_MTL_STAT_KERNELS_RUN: return atomic_load_explicit(&g_kernels_run, memory_order_relaxed);
        default: return -1;
    }
}

static const CmGpuProviderV1 g_mtl_provider_v1 = {
    CM_GPU_PROVIDER_ABI_V1,
    8, /* kDLMetal = 8 */
    mtl_ctx_create,
    mtl_ctx_destroy,
    mtl_ctx_set_current,
    mtl_stream_create,
    mtl_stream_destroy,
    mtl_vram_alloc,
    mtl_vram_zeroize,
    mtl_vram_free,
    mtl_pinned_alloc,
    mtl_pinned_free,
    mtl_enqueue_h2d,
    mtl_enqueue_d2h,
    mtl_enqueue_scale,
    mtl_enqueue_axpy,
    mtl_fence_record,
    mtl_fence_query,
    mtl_fence_wait,
    mtl_fence_destroy,
    mtl_stat_query
};

static const CmMetalExtV1 g_mtl_ext_v1 = {
    CM_METAL_EXT_ABI_V1,
    mtl_pinned_alloc_ex,
    mtl_wrap_shared_nocopy,
    mtl_unwrap_shared_nocopy,
    mtl_is_private_ptr,
    mtl_enqueue_kernel,
    mtl_fence_arm_wakeup,
    mtl_inject_fault
};

#ifndef CM_MOCK_EXPORT
#define CM_MOCK_EXPORT
#endif

CM_MOCK_EXPORT const CmGpuProviderV1* cm_gpu_provider_get_v1(void) {
    return &g_mtl_provider_v1;
}

CM_MOCK_EXPORT const CmMetalExtV1* cm_metal_ext_get_v1(void) {
    return &g_mtl_ext_v1;
}

/* `caiman bind test --sanitize` contract probe entrypoints */
CM_MOCK_EXPORT CmMetalBindHandle* cm_metal_bind_open(int32_t device_id) {
    if (device_id < 0) return NULL;
    CmMetalBindHandle* h = (CmMetalBindHandle*)calloc(1u, sizeof(CmMetalBindHandle));
    if (!h) return NULL;
    h->device_id = device_id;
    h->unified_memory = 1;
    return h;
}

CM_MOCK_EXPORT void cm_metal_bind_close(CmMetalBindHandle* h) {
    free(h);
}

CM_MOCK_EXPORT CmGpuDeviceInfo cm_metal_bind_device_info(CmMetalBindHandle* h) {
    CmGpuDeviceInfo info = { 8, 0, CM_GPU_BACKEND_METAL, 1 };
    if (h) info.device_id = h->device_id;
    return info;
}

CM_MOCK_EXPORT int32_t cm_metal_bind_wait_probe(int64_t ticket_id) {
    return ticket_id >= 0 ? 0 : -1;
}
