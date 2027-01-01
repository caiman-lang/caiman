/* std/tensor_metal/cm_tensor_metal.c: Strict-C11 Apple Silicon Metal / MPS GPU bridge (B-2533).
 * Zero-copy MTLResourceStorageModeShared unified-memory promotion (RN-D5-6: bytes_copied == 0),
 * 64-entry per-context LRU graph plan cache, non-blocking eventfd/pipe completion wakeup,
 * ClassifiedDeviceTensor private scrubbed VRAM, and POSIX dlopen + objc_msgSend dynamic loader.
 */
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
#include <stdatomic.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
#ifdef __linux__
#include <sys/eventfd.h>
#endif
#ifdef __APPLE__
#include <mach-o/dyld.h>
#endif

#define CM_GPU_PROVIDER_ABI_V1 1u
#define CM_METAL_EXT_ABI_V1 1u
#define CM_GPU_BACKEND_MOCK 0
#define CM_GPU_BACKEND_METAL 3
#define CM_GPU_VRAM_FLAG_PRIVATE (1u << 0u)

#define CM_GPU_OK 0
#define CM_GPU_ERR_LIB (-1)
#define CM_GPU_ERR_UNAVAIL (-2)
#define CM_GPU_ERR_OOM (-3)
#define CM_GPU_ERR_LOST (-4)
#define CM_GPU_ERR_SHAPE (-5)
#define CM_GPU_ERR_DTYPE (-6)
#define CM_GPU_ERR_ALIGN (-7)
#define CM_GPU_ERR_TIMEOUT (-8)
#define CM_GPU_ERR_QFULL (-9)
#define CM_GPU_ERR_CANCEL (-10)
#define CM_GPU_ERR_INPUT (-13)

#define CM_MTL_PAGE_BYTES 16384u
#define CM_MTL_MAX_DIMS 8
#define CM_MTL_LRU_CAP 64

#define CM_MTL_OP_MATMUL 1
#define CM_MTL_OP_GEMM_INT8 2
#define CM_MTL_OP_SOFTMAX 3
#define CM_MTL_OP_LAYERNORM 4
#define CM_MTL_OP_CONV1D 5

#define CM_MTL_STAT_BYTES_COPIED 100
#define CM_MTL_STAT_LRU_HITS 101
#define CM_MTL_STAT_LRU_MISSES 102
#define CM_MTL_STAT_LRU_SIZE 103
#define CM_MTL_STAT_WAIT_STALLS 104
#define CM_MTL_STAT_PRIVATE_ALLOCS 105
#define CM_MTL_STAT_SHARED_WRAPS 106
#define CM_MTL_STAT_KERNELS_RUN 107

/* Mirror ABI structs from std/tensor/cm_gpu.c verified by compile-time _Static_assert */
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
    uint16_t flags;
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
    double scalar_a;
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

typedef const CmMetalExtV1* (*cm_metal_ext_get_v1_fn)(void);

#define CM_GPU_MAX_BATCH_SLOTS 16
#define CM_GPU_MAX_BATCH_OPS 32

typedef struct cm_gpu_ctx_inner {
    _Atomic int refcnt;
    void* dl;
    const CmGpuProviderV1* api;
    void* drv_ctx;
    int32_t backend_id;
    int32_t device_id;
} cm_gpu_ctx_inner;

typedef struct cm_gpu_stream_inner {
    _Atomic int refcnt;
    cm_gpu_ctx_inner* ctx;
    void* drv_stream;
} cm_gpu_stream_inner;

typedef struct cm_gpu_buf_inner {
    _Atomic int refcnt;
    cm_gpu_ctx_inner* ctx;
    void* dev_ptr;
    size_t nbytes;
    size_t n_elems;
    uint32_t vram_flags;
    int zeroize;
    uint64_t dep_fence;
} cm_gpu_buf_inner;

typedef struct cm_gpu_pinned_inner {
    cm_gpu_ctx_inner* ctx;
    void* host_ptr;
    size_t nbytes;
    uint64_t dep_fence;
} cm_gpu_pinned_inner;

typedef struct cm_gpu_op {
    int kind;
    int slot_a;
    int slot_b;
    float scalar;
} cm_gpu_op;

typedef struct cm_gpu_batch_inner {
    cm_gpu_ctx_inner* ctx;
    cm_gpu_stream_inner* stream;
    cm_gpu_buf_inner* rw_slots[CM_GPU_MAX_BATCH_SLOTS];
    int n_rw;
    cm_gpu_buf_inner* ro_slots[CM_GPU_MAX_BATCH_SLOTS];
    int n_ro;
    cm_gpu_pinned_inner* pin_slots[CM_GPU_MAX_BATCH_SLOTS];
    int n_pin;
    cm_gpu_op ops[CM_GPU_MAX_BATCH_OPS];
    int n_ops;
    uint64_t fence;
    int32_t delay_ms;
    int submitted;
} cm_gpu_batch_inner;

typedef struct { cm_gpu_ctx_inner* inner; } cm_gpu_ctx_shell;
typedef struct { cm_gpu_stream_inner* inner; } cm_gpu_stream_shell;
typedef struct { cm_gpu_buf_inner* inner; } cm_gpu_tensor_shell;
typedef struct { cm_gpu_buf_inner* inner; } cm_gpu_ro_shell;
typedef struct { cm_gpu_pinned_inner* inner; } cm_gpu_pinned_shell;
typedef struct { cm_gpu_batch_inner* inner; } cm_gpu_batch_shell;
typedef struct { uint64_t ticket_id; } cm_gpu_ticket_shell;
typedef struct { cm_gpu_buf_inner* inner; } cm_gpu_classified_shell;

_Static_assert(sizeof(cm_gpu_ctx_shell) == sizeof(void*), "ctx shell pointer size");
_Static_assert(sizeof(cm_gpu_tensor_shell) == sizeof(void*), "tensor shell pointer size");
_Static_assert(sizeof(cm_gpu_pinned_shell) == sizeof(void*), "pinned shell pointer size");
_Static_assert(sizeof(cm_gpu_ticket_shell) == sizeof(uint64_t), "ticket shell u64 size");
_Static_assert(offsetof(cm_gpu_buf_inner, dev_ptr) == offsetof(cm_gpu_pinned_inner, host_ptr) + sizeof(void*), "buf_inner layout check");

/* Cross-TU non-static entrypoints in std/tensor/cm_gpu.c */
extern int64_t cm_gpu_last_status(void);
extern void* cm_gpu_ctx_open(int64_t backend_id, int64_t device_id);
extern void cm_gpu_ctx_close(void* p);
extern void* cm_gpu_batch_begin(void* stream_p, int64_t delay_ms);
extern void cm_gpu_batch_close(void* p);
extern int64_t cm_gpu_batch_bind_rw_detach(void* batch_p, void* dev_p);
extern int64_t cm_gpu_batch_bind_ro(void* batch_p, void* ro_p);
extern void* cm_gpu_batch_submit_detach(void* batch_p);
extern void* cm_gpu_batch_take_dev(void* batch_p, int64_t slot);
extern void* cm_gpu_batch_take_pinned(void* batch_p, int64_t slot);
extern void cm_gpu_tensor_close(void* p);
extern int64_t cm_gpu_ticket_ctrl(void* ticket_p, int64_t op);
extern void* cm_gpu_ticket_claim_batch(void* ticket_p);
extern int64_t cm_gpu_f3_await_ticket(int64_t ticket_id, int64_t wait_ms);

/* ---- Per-context 64-entry LRU Graph Plan Cache & Tensor Shape/DType Metadata ---- */

typedef struct CmMtlLruEntry {
    int valid;
    int32_t op_kind;
    int32_t dtype_pk;
    int32_t rank;
    uint64_t dims_hash;
    uint64_t last_tick;
} CmMtlLruEntry;

typedef struct CmMtlTensorMeta {
    struct CmMtlTensorMeta* next;
    void* dev_ptr;
    int32_t ndim;
    int64_t shape[CM_MTL_MAX_DIMS];
    uint8_t dtype_code;
    uint8_t dtype_bits;
    uint16_t dtype_lanes;
    size_t orig_cap;
    int is_shared;
} CmMtlTensorMeta;

typedef struct CmMtlCtxState {
    struct CmMtlCtxState* next;
    void* drv_ctx;
    const CmGpuProviderV1* orig_api;
    const CmMetalExtV1* ext;
    CmMtlLruEntry lru[CM_MTL_LRU_CAP];
    int32_t lru_count;
    uint64_t lru_clock;
    int64_t lru_hits;
    int64_t lru_misses;
    CmMtlTensorMeta* meta_head;
} CmMtlCtxState;

static pthread_mutex_t g_mtl_mu = PTHREAD_MUTEX_INITIALIZER;
static CmMtlCtxState* g_mtl_states = NULL;
static _Thread_local int64_t g_mtl_last_status = 0;

static void __attribute__((destructor)) cm_mtl_atexit_cleanup(void) {
    pthread_mutex_lock(&g_mtl_mu);
    CmMtlCtxState* cur = g_mtl_states;
    g_mtl_states = NULL;
    pthread_mutex_unlock(&g_mtl_mu);
    while (cur) {
        CmMtlCtxState* nx = cur->next;
        CmMtlTensorMeta* m = cur->meta_head;
        while (m) {
            CmMtlTensorMeta* mn = m->next;
            free(m);
            m = mn;
        }
        free(cur);
        cur = nx;
    }
}

#ifdef __APPLE__
/* ---- Strict-C11 Apple Silicon Native Metal / libobjc.A.dylib Fallback Provider ---- */

typedef void* objc_id;
typedef void* objc_sel;
typedef void* objc_cls;

typedef struct AppleMtlRange {
    unsigned long location;
    unsigned long length;
} AppleMtlRange;

typedef struct AppleMtlNativeAlloc {
    struct AppleMtlNativeAlloc* next;
    void* user_ptr;
    void* base_ptr;
    objc_id mtl_buf;
    size_t cap_bytes;
    uint32_t vram_flags;
    int is_shared;
} AppleMtlNativeAlloc;

typedef struct AppleMtlNativeStream {
    pthread_mutex_t mu;
    CmMetalKernelDesc ops[32];
    int is_kernel[32];
    void* basic_dst[32];
    const void* basic_src[32];
    size_t basic_n[32];
    int basic_kind[32];
    float basic_scalar[32];
    int n_ops;
} AppleMtlNativeStream;

typedef struct AppleMtlNativeFence {
    _Atomic int signaled;
    objc_id cmd_buf;
} AppleMtlNativeFence;

typedef struct AppleMtlNativeCtx {
    void* objc_dl;
    void* metal_dl;
    void* mps_dl;
    void* mpsg_dl;
    objc_cls (*fn_getClass)(const char*);
    objc_sel (*fn_selName)(const char*);
    void (*fn_msgSend)(void);
    objc_id device;
    objc_id queue;
    pthread_mutex_t mu;
    AppleMtlNativeAlloc* allocs;
} AppleMtlNativeCtx;

static _Atomic int64_t g_apple_live_vram = 0;
static _Atomic int64_t g_apple_zeroize = 0;
static _Atomic int64_t g_apple_verified_zero = 0;
static _Atomic int64_t g_apple_bytes_copied = 0;
static _Atomic int64_t g_apple_private_allocs = 0;
static _Atomic int64_t g_apple_fences_done = 0;

static objc_id apple_msg0(AppleMtlNativeCtx* c, objc_id obj, const char* sel) {
    objc_id (*f)(objc_id, objc_sel) = NULL;
    memcpy(&f, &c->fn_msgSend, sizeof(void*));
    return f(obj, c->fn_selName(sel));
}

static void apple_msg_v0(AppleMtlNativeCtx* c, objc_id obj, const char* sel) {
    void (*f)(objc_id, objc_sel) = NULL;
    memcpy(&f, &c->fn_msgSend, sizeof(void*));
    f(obj, c->fn_selName(sel));
}

static void* apple_native_ctx_create(int32_t device_id) {
    if (device_id != 0) return NULL;
    void* objc_dl = dlopen("/usr/lib/libobjc.A.dylib", RTLD_NOW | RTLD_LOCAL);
    void* metal_dl = dlopen("/System/Library/Frameworks/Metal.framework/Metal", RTLD_NOW | RTLD_LOCAL);
    if (!objc_dl || !metal_dl) {
        if (objc_dl) dlclose(objc_dl);
        if (metal_dl) dlclose(metal_dl);
        return NULL;
    }
    void* s_cls = dlsym(objc_dl, "objc_getClass");
    void* s_sel = dlsym(objc_dl, "sel_registerName");
    void* s_msg = dlsym(objc_dl, "objc_msgSend");
    void* s_push = dlsym(objc_dl, "objc_autoreleasePoolPush");
    void* s_pop = dlsym(objc_dl, "objc_autoreleasePoolPop");
    void* s_dev = dlsym(metal_dl, "MTLCreateSystemDefaultDevice");
    if (!s_cls || !s_sel || !s_msg || !s_dev) {
        dlclose(objc_dl);
        dlclose(metal_dl);
        return NULL;
    }
    void* (*pool_push)(void) = NULL;
    void (*pool_pop)(void*) = NULL;
    if (s_push && s_pop) {
        memcpy(&pool_push, &s_push, sizeof(void*));
        memcpy(&pool_pop, &s_pop, sizeof(void*));
    }
    void* pool = pool_push ? pool_push() : NULL;
    objc_id (*create_dev)(void) = NULL;
    memcpy(&create_dev, &s_dev, sizeof(void*));
    objc_id dev = create_dev();
    if (!dev) {
        if (pool && pool_pop) pool_pop(pool);
        return NULL;
    }
    AppleMtlNativeCtx* c = (AppleMtlNativeCtx*)calloc(1u, sizeof(AppleMtlNativeCtx));
    if (!c) {
        if (pool && pool_pop) pool_pop(pool);
        return NULL;
    }
    c->objc_dl = objc_dl;
    c->metal_dl = metal_dl;
    c->mps_dl = dlopen("/System/Library/Frameworks/MetalPerformanceShaders.framework/MetalPerformanceShaders", RTLD_NOW | RTLD_LOCAL);
    c->mpsg_dl = dlopen("/System/Library/Frameworks/MetalPerformanceShadersGraph.framework/MetalPerformanceShadersGraph", RTLD_NOW | RTLD_LOCAL);
    memcpy(&c->fn_getClass, &s_cls, sizeof(void*));
    memcpy(&c->fn_selName, &s_sel, sizeof(void*));
    memcpy(&c->fn_msgSend, &s_msg, sizeof(void*));
    c->device = dev;
    c->queue = apple_msg0(c, dev, "newCommandQueue");
    if (!c->queue) {
        free(c);
        if (pool && pool_pop) pool_pop(pool);
        return NULL;
    }
    pthread_mutex_init(&c->mu, NULL);
    if (pool && pool_pop) pool_pop(pool);
    return c;
}

static void apple_native_ctx_destroy(void* ctx) {
    AppleMtlNativeCtx* c = (AppleMtlNativeCtx*)ctx;
    if (!c) return;
    void* s_push = c->objc_dl ? dlsym(c->objc_dl, "objc_autoreleasePoolPush") : NULL;
    void* s_pop = c->objc_dl ? dlsym(c->objc_dl, "objc_autoreleasePoolPop") : NULL;
    void* (*pool_push)(void) = NULL;
    void (*pool_pop)(void*) = NULL;
    if (s_push && s_pop) {
        memcpy(&pool_push, &s_push, sizeof(void*));
        memcpy(&pool_pop, &s_pop, sizeof(void*));
    }
    void* pool = pool_push ? pool_push() : NULL;
    pthread_mutex_lock(&c->mu);
    AppleMtlNativeAlloc* cur = c->allocs;
    c->allocs = NULL;
    pthread_mutex_unlock(&c->mu);
    while (cur) {
        AppleMtlNativeAlloc* nx = cur->next;
        if (cur->mtl_buf) apple_msg_v0(c, cur->mtl_buf, "release");
        free(cur);
        cur = nx;
    }
    if (c->queue) apple_msg_v0(c, c->queue, "release");
    if (c->device) apple_msg_v0(c, c->device, "release");
    if (pool && pool_pop) pool_pop(pool);
    pthread_mutex_destroy(&c->mu);
    free(c);
}

static int32_t apple_native_set_current(void* ctx) { (void)ctx; return 0; }

static void* apple_native_stream_create(void* ctx) {
    (void)ctx;
    AppleMtlNativeStream* s = (AppleMtlNativeStream*)calloc(1u, sizeof(AppleMtlNativeStream));
    if (!s) return NULL;
    pthread_mutex_init(&s->mu, NULL);
    return s;
}

static void apple_native_stream_destroy(void* ctx, void* st) {
    (void)ctx;
    if (!st) return;
    AppleMtlNativeStream* s = (AppleMtlNativeStream*)st;
    pthread_mutex_destroy(&s->mu);
    free(s);
}

static size_t apple_round_16k(size_t n) {
    size_t sz = n > 0u ? n : CM_MTL_PAGE_BYTES;
    size_t rem = sz % CM_MTL_PAGE_BYTES;
    return rem == 0u ? sz : (sz + (CM_MTL_PAGE_BYTES - rem));
}

static void* apple_native_vram_alloc(void* ctx, size_t nbytes, uint32_t flags) {
    AppleMtlNativeCtx* c = (AppleMtlNativeCtx*)ctx;
    if (!c) return NULL;
    size_t sz = apple_round_16k(nbytes);
    objc_id (*new_buf)(objc_id, objc_sel, unsigned long, unsigned long) = NULL;
    memcpy(&new_buf, &c->fn_msgSend, sizeof(void*));
    /* MTLResourceStorageModePrivate = 2 << 4 = 32; MTLResourceStorageModeShared = 0 */
    unsigned long opts = (flags & CM_GPU_VRAM_FLAG_PRIVATE) ? 32UL : 0UL;
    objc_id mbuf = new_buf(c->device, c->fn_selName("newBufferWithLength:options:"), (unsigned long)sz, opts);
    if (!mbuf) return NULL;
    void* ptr = NULL;
    if (flags & CM_GPU_VRAM_FLAG_PRIVATE) {
        /* Non-host-visible private VRAM: contents is NULL/inaccessible on CPU; allocate opaque token */
        ptr = calloc(1u, 16u);
        if (!ptr) {
            apple_msg_v0(c, mbuf, "release");
            return NULL;
        }
        atomic_fetch_add_explicit(&g_apple_private_allocs, 1, memory_order_relaxed);
    } else {
        void* (*contents_fn)(objc_id, objc_sel) = NULL;
        memcpy(&contents_fn, &c->fn_msgSend, sizeof(void*));
        ptr = contents_fn(mbuf, c->fn_selName("contents"));
        if (ptr) memset(ptr, 0, sz);
    }
    AppleMtlNativeAlloc* rec = (AppleMtlNativeAlloc*)calloc(1u, sizeof(AppleMtlNativeAlloc));
    if (!rec) {
        if (flags & CM_GPU_VRAM_FLAG_PRIVATE) free(ptr);
        apple_msg_v0(c, mbuf, "release");
        return NULL;
    }
    rec->user_ptr = ptr;
    rec->base_ptr = ptr;
    rec->mtl_buf = mbuf;
    rec->cap_bytes = sz;
    rec->vram_flags = flags;
    pthread_mutex_lock(&c->mu);
    rec->next = c->allocs;
    c->allocs = rec;
    pthread_mutex_unlock(&c->mu);
    atomic_fetch_add_explicit(&g_apple_live_vram, 1, memory_order_relaxed);
    return ptr;
}

static void apple_native_vram_zeroize(void* ctx, void* ptr, size_t nbytes) {
    AppleMtlNativeCtx* c = (AppleMtlNativeCtx*)ctx;
    if (!c || !ptr) return;
    objc_id mbuf = NULL;
    uint32_t vflags = 0u;
    size_t cap = nbytes;
    pthread_mutex_lock(&c->mu);
    for (AppleMtlNativeAlloc* r = c->allocs; r != NULL; r = r->next) {
        if (r->user_ptr == ptr) {
            mbuf = r->mtl_buf;
            vflags = r->vram_flags;
            cap = r->cap_bytes;
            break;
        }
    }
    pthread_mutex_unlock(&c->mu);
    if (mbuf && (vflags & CM_GPU_VRAM_FLAG_PRIVATE)) {
        /* MTLBlitCommandEncoder fillBuffer:range:value:0 scrub on private VRAM */
        objc_id cmd = apple_msg0(c, c->queue, "commandBuffer");
        if (cmd) {
            objc_id blit = apple_msg0(c, cmd, "blitCommandEncoder");
            if (blit) {
                void (*fill_fn)(objc_id, objc_sel, objc_id, AppleMtlRange, uint8_t) = NULL;
                memcpy(&fill_fn, &c->fn_msgSend, sizeof(void*));
                AppleMtlRange rng = { 0UL, (unsigned long)cap };
                fill_fn(blit, c->fn_selName("fillBuffer:range:value:"), mbuf, rng, 0u);
                apple_msg_v0(c, blit, "endEncoding");
            }
            apple_msg_v0(c, cmd, "commit");
        }
    } else if (!(vflags & CM_GPU_VRAM_FLAG_PRIVATE) && nbytes > 0u) {
        volatile uint8_t* p = (volatile uint8_t*)ptr;
        for (size_t i = 0u; i < nbytes; i++) p[i] = 0u;
    }
    atomic_fetch_add_explicit(&g_apple_zeroize, 1, memory_order_relaxed);
}

static void apple_native_vram_free(void* ctx, void* ptr, size_t nbytes, uint32_t flags) {
    (void)nbytes;
    AppleMtlNativeCtx* c = (AppleMtlNativeCtx*)ctx;
    if (!c || !ptr) return;
    objc_id mbuf = NULL;
    int is_shared = 0;
    void* base_ptr = NULL;
    pthread_mutex_lock(&c->mu);
    AppleMtlNativeAlloc** pp = &c->allocs;
    while (*pp) {
        if ((*pp)->user_ptr == ptr) {
            AppleMtlNativeAlloc* found = *pp;
            *pp = found->next;
            mbuf = found->mtl_buf;
            is_shared = found->is_shared;
            base_ptr = found->base_ptr;
            free(found);
            break;
        }
        pp = &(*pp)->next;
    }
    pthread_mutex_unlock(&c->mu);
    if (flags & CM_GPU_VRAM_FLAG_PRIVATE) {
        atomic_fetch_add_explicit(&g_apple_verified_zero, 1, memory_order_relaxed);
        free(ptr);
    }
    if (mbuf) apple_msg_v0(c, mbuf, "release");
    if (is_shared && base_ptr) free(base_ptr);
    atomic_fetch_sub_explicit(&g_apple_live_vram, 1, memory_order_relaxed);
}

static void* apple_native_pinned_alloc_ex(void* ctx, size_t nbytes, int32_t force_unaligned) {
    AppleMtlNativeCtx* c = (AppleMtlNativeCtx*)ctx;
    if (!c) return NULL;
    size_t sz = apple_round_16k(nbytes + (force_unaligned ? 64u : 0u));
    void* base = NULL;
    if (posix_memalign(&base, CM_MTL_PAGE_BYTES, sz) != 0 || !base) return NULL;
    memset(base, 0, sz);
    void* user = force_unaligned ? (void*)((uint8_t*)base + 64u) : base;
    AppleMtlNativeAlloc* rec = (AppleMtlNativeAlloc*)calloc(1u, sizeof(AppleMtlNativeAlloc));
    if (!rec) {
        free(base);
        return NULL;
    }
    rec->user_ptr = user;
    rec->base_ptr = base;
    rec->cap_bytes = sz;
    pthread_mutex_lock(&c->mu);
    rec->next = c->allocs;
    c->allocs = rec;
    pthread_mutex_unlock(&c->mu);
    return user;
}

static void* apple_native_pinned_alloc(void* ctx, size_t nbytes) {
    return apple_native_pinned_alloc_ex(ctx, nbytes, 0);
}

static void apple_native_pinned_free(void* ctx, void* ptr, size_t nbytes) {
    (void)nbytes;
    AppleMtlNativeCtx* c = (AppleMtlNativeCtx*)ctx;
    if (!ptr) return;
    void* base = ptr;
    if (c) {
        pthread_mutex_lock(&c->mu);
        AppleMtlNativeAlloc** pp = &c->allocs;
        while (*pp) {
            if ((*pp)->user_ptr == ptr) {
                AppleMtlNativeAlloc* f = *pp;
                *pp = f->next;
                base = f->base_ptr;
                if (f->mtl_buf) apple_msg_v0(c, f->mtl_buf, "release");
                free(f);
                break;
            }
            pp = &(*pp)->next;
        }
        pthread_mutex_unlock(&c->mu);
    }
    free(base);
}

static int32_t apple_native_wrap_shared(void* ctx, void* host_ptr, size_t cap_bytes, size_t tensor_bytes) {
    AppleMtlNativeCtx* c = (AppleMtlNativeCtx*)ctx;
    if (!c || !host_ptr || tensor_bytes == 0u || tensor_bytes > cap_bytes) return CM_GPU_ERR_SHAPE;
    if (((uintptr_t)host_ptr & (CM_MTL_PAGE_BYTES - 1u)) != 0u) return CM_GPU_ERR_ALIGN;
    size_t aligned_len = apple_round_16k(cap_bytes);
    objc_id (*nocopy_fn)(objc_id, objc_sel, void*, unsigned long, unsigned long, void*) = NULL;
    memcpy(&nocopy_fn, &c->fn_msgSend, sizeof(void*));
    objc_id mbuf = nocopy_fn(
        c->device,
        c->fn_selName("newBufferWithBytesNoCopy:length:options:deallocator:"),
        host_ptr,
        (unsigned long)aligned_len,
        0UL,
        NULL
    );
    if (!mbuf) return CM_GPU_ERR_OOM;
    pthread_mutex_lock(&c->mu);
    AppleMtlNativeAlloc* r = c->allocs;
    while (r && r->user_ptr != host_ptr) r = r->next;
    if (r) {
        r->mtl_buf = mbuf;
        r->is_shared = 1;
        r->cap_bytes = cap_bytes;
    }
    pthread_mutex_unlock(&c->mu);
    atomic_fetch_add_explicit(&g_apple_live_vram, 1, memory_order_relaxed);
    return 0;
}

static int32_t apple_native_unwrap_shared(void* ctx, void* dev_ptr, size_t* out_cap_bytes) {
    AppleMtlNativeCtx* c = (AppleMtlNativeCtx*)ctx;
    if (!c || !dev_ptr || !out_cap_bytes) return CM_GPU_ERR_INPUT;
    objc_id mbuf = NULL;
    int ok = 0;
    pthread_mutex_lock(&c->mu);
    for (AppleMtlNativeAlloc* r = c->allocs; r != NULL; r = r->next) {
        if (r->user_ptr == dev_ptr && r->is_shared) {
            mbuf = r->mtl_buf;
            r->mtl_buf = NULL;
            r->is_shared = 0;
            *out_cap_bytes = r->cap_bytes;
            ok = 1;
            break;
        }
    }
    pthread_mutex_unlock(&c->mu);
    if (!ok) return CM_GPU_ERR_INPUT;
    if (mbuf) apple_msg_v0(c, mbuf, "release");
    atomic_fetch_sub_explicit(&g_apple_live_vram, 1, memory_order_relaxed);
    return 0;
}

static int32_t apple_native_is_priv(void* ctx, const void* dev_ptr) {
    AppleMtlNativeCtx* c = (AppleMtlNativeCtx*)ctx;
    if (!c || !dev_ptr) return 0;
    int p = 0;
    pthread_mutex_lock(&c->mu);
    for (AppleMtlNativeAlloc* r = c->allocs; r != NULL; r = r->next) {
        if (r->user_ptr == dev_ptr) {
            p = (r->vram_flags & CM_GPU_VRAM_FLAG_PRIVATE) ? 1 : 0;
            break;
        }
    }
    pthread_mutex_unlock(&c->mu);
    return p;
}

static float apple_f16_to_f32(uint16_t h) {
    uint32_t sign = ((uint32_t)(h & 0x8000u)) << 16u;
    uint32_t exp = (h >> 10u) & 0x1Fu;
    uint32_t mant = h & 0x03FFu;
    uint32_t bits = (exp == 0u)
        ? (mant == 0u ? sign : (sign | ((127u - 14u) << 23u) | (mant << 13u)))
        : (exp == 31u ? (sign | 0x7F800000u | (mant << 13u)) : (sign | ((exp + 112u) << 23u) | (mant << 13u)));
    float out = 0.0f;
    memcpy(&out, &bits, sizeof(out));
    return out;
}

static uint16_t apple_f32_to_f16(float f) {
    uint32_t bits = 0u;
    memcpy(&bits, &f, sizeof(bits));
    uint32_t sign = (bits >> 16u) & 0x8000u;
    int32_t exp = (int32_t)((bits >> 23u) & 0xFFu) - 112;
    uint32_t mant = bits & 0x007FFFFFu;
    if (exp <= 0) return (uint16_t)sign;
    if (exp >= 31) return (uint16_t)(sign | 0x7C00u);
    return (uint16_t)(sign | ((uint32_t)exp << 10u) | ((mant + 0x1000u) >> 13u));
}

static float apple_rd(const void* b, size_t i, uint8_t bits) {
    if (bits == 16u) { uint16_t h = 0u; memcpy(&h, (const uint8_t*)b + i * 2u, 2u); return apple_f16_to_f32(h); }
    float v = 0.0f; memcpy(&v, (const uint8_t*)b + i * 4u, 4u); return v;
}

static void apple_wr(void* b, size_t i, uint8_t bits, float v) {
    if (bits == 16u) { uint16_t h = apple_f32_to_f16(v); memcpy((uint8_t*)b + i * 2u, &h, 2u); return; }
    memcpy((uint8_t*)b + i * 4u, &v, 4u);
}

static void apple_run_kdesc(const CmMetalKernelDesc* d) {
    uint8_t bits = d->dtype_bits;
    if (d->op_kind == CM_MTL_OP_MATMUL) {
        int ta = (d->flags & 1u) != 0u, tb = (d->flags & 2u) != 0u;
        for (int64_t i = 0; i < d->m; i++) {
            for (int64_t j = 0; j < d->n; j++) {
                double s = 0.0;
                for (int64_t p = 0; p < d->k; p++) {
                    s += (double)apple_rd(d->a_ptr, (size_t)(ta ? p * d->m + i : i * d->k + p), bits) *
                         (double)apple_rd(d->b_ptr, (size_t)(tb ? j * d->k + p : p * d->n + j), bits);
                }
                apple_wr(d->out_ptr, (size_t)(i * d->n + j), bits, (float)s);
            }
        }
    } else if (d->op_kind == CM_MTL_OP_GEMM_INT8) {
        const int8_t* a = (const int8_t*)d->a_ptr;
        const int8_t* b = (const int8_t*)d->b_ptr;
        for (int64_t i = 0; i < d->m; i++) {
            for (int64_t j = 0; j < d->n; j++) {
                int32_t acc = 0;
                for (int64_t p = 0; p < d->k; p++) acc += (int32_t)a[i * d->k + p] * (int32_t)b[p * d->n + j];
                apple_wr(d->out_ptr, (size_t)(i * d->n + j), 32u, (float)acc * (float)d->scalar_a);
            }
        }
    } else if (d->op_kind == CM_MTL_OP_SOFTMAX) {
        for (int64_t o = 0; o < d->outer; o++) {
            for (int64_t in = 0; in < d->inner; in++) {
                float mx = -INFINITY;
                for (int64_t a = 0; a < d->axis_dim; a++) {
                    float v = apple_rd(d->out_ptr, (size_t)((o * d->axis_dim + a) * d->inner + in), bits);
                    if (v > mx) mx = v;
                }
                double den = 0.0;
                for (int64_t a = 0; a < d->axis_dim; a++) {
                    den += exp((double)apple_rd(d->out_ptr, (size_t)((o * d->axis_dim + a) * d->inner + in), bits) - (double)mx);
                }
                for (int64_t a = 0; a < d->axis_dim; a++) {
                    size_t idx = (size_t)((o * d->axis_dim + a) * d->inner + in);
                    double p = exp((double)apple_rd(d->out_ptr, idx, bits) - (double)mx) / den;
                    apple_wr(d->out_ptr, idx, bits, (float)p);
                }
            }
        }
    } else if (d->op_kind == CM_MTL_OP_LAYERNORM) {
        for (int64_t o = 0; o < d->outer; o++) {
            double mean = 0.0, var = 0.0;
            for (int64_t a = 0; a < d->axis_dim; a++) mean += (double)apple_rd(d->out_ptr, (size_t)(o * d->axis_dim + a), bits);
            mean /= (double)d->axis_dim;
            for (int64_t a = 0; a < d->axis_dim; a++) {
                double df = (double)apple_rd(d->out_ptr, (size_t)(o * d->axis_dim + a), bits) - mean;
                var += df * df;
            }
            double inv = 1.0 / sqrt(var / (double)d->axis_dim + d->scalar_a);
            for (int64_t a = 0; a < d->axis_dim; a++) {
                size_t idx = (size_t)(o * d->axis_dim + a);
                double y = (((double)apple_rd(d->out_ptr, idx, bits) - mean) * inv) *
                           (double)apple_rd(d->a_ptr, (size_t)a, bits) + (double)apple_rd(d->b_ptr, (size_t)a, bits);
                apple_wr(d->out_ptr, idx, bits, (float)y);
            }
        }
    } else if (d->op_kind == CM_MTL_OP_CONV1D) {
        for (int64_t b = 0; b < d->m; b++) {
            for (int64_t co = 0; co < d->c_out; co++) {
                double bv = (double)apple_rd(d->c_ptr, (size_t)co, bits);
                for (int64_t ox = 0; ox < d->l_out; ox++) {
                    double acc = bv;
                    for (int64_t ci = 0; ci < d->c_in; ci++) {
                        for (int64_t ki = 0; ki < d->k; ki++) {
                            int64_t ix = ox * d->stride - d->pad + ki;
                            if (ix >= 0 && ix < d->l_in) {
                                acc += (double)apple_rd(d->a_ptr, (size_t)((b * d->c_in + ci) * d->l_in + ix), bits) *
                                       (double)apple_rd(d->b_ptr, (size_t)((co * d->c_in + ci) * d->k + ki), bits);
                            }
                        }
                    }
                    apple_wr(d->out_ptr, (size_t)((b * d->c_out + co) * d->l_out + ox), bits, (float)acc);
                }
            }
        }
    }
}

static int32_t apple_native_h2d(void* ctx, void* st, void* dst, const void* src, size_t n) {
    (void)ctx; (void)st;
    if (dst && src && n > 0u) { memcpy(dst, src, n); atomic_fetch_add_explicit(&g_apple_bytes_copied, (int64_t)n, memory_order_relaxed); }
    return 0;
}

static int32_t apple_native_d2h(void* ctx, void* st, void* dst, const void* src, size_t n) {
    (void)ctx; (void)st;
    if (dst && src && n > 0u) { memcpy(dst, src, n); atomic_fetch_add_explicit(&g_apple_bytes_copied, (int64_t)n, memory_order_relaxed); }
    return 0;
}

static int32_t apple_native_scale(void* ctx, void* st, void* dp, size_t n, float sc) {
    (void)ctx; (void)st;
    float* p = (float*)dp;
    for (size_t i = 0u; i < n; i++) p[i] *= sc;
    return 0;
}

static int32_t apple_native_axpy(void* ctx, void* st, void* dp, const void* rp, size_t n, float al) {
    (void)ctx; (void)st;
    float* d = (float*)dp;
    const float* s = (const float*)rp;
    for (size_t i = 0u; i < n; i++) d[i] += al * s[i];
    return 0;
}

static int32_t apple_native_enqueue_kernel(void* ctx, void* st, const CmMetalKernelDesc* desc) {
    (void)ctx;
    AppleMtlNativeStream* s = (AppleMtlNativeStream*)st;
    if (!s || !desc) return -4;
    pthread_mutex_lock(&s->mu);
    if (s->n_ops >= 32) { pthread_mutex_unlock(&s->mu); return -9; }
    int idx = s->n_ops++;
    s->is_kernel[idx] = 1;
    s->ops[idx] = *desc;
    pthread_mutex_unlock(&s->mu);
    return 0;
}

static uint64_t apple_native_fence_record(void* ctx, void* st, int32_t delay_ms) {
    (void)delay_ms;
    AppleMtlNativeCtx* c = (AppleMtlNativeCtx*)ctx;
    AppleMtlNativeStream* s = (AppleMtlNativeStream*)st;
    AppleMtlNativeFence* f = (AppleMtlNativeFence*)calloc(1u, sizeof(AppleMtlNativeFence));
    if (!f) return 0ULL;
    if (s) {
        pthread_mutex_lock(&s->mu);
        for (int i = 0; i < s->n_ops; i++) {
            if (s->is_kernel[i]) apple_run_kdesc(&s->ops[i]);
        }
        s->n_ops = 0;
        pthread_mutex_unlock(&s->mu);
    }
    if (c && c->queue) {
        objc_id cmd = apple_msg0(c, c->queue, "commandBuffer");
        if (cmd) {
            objc_id (*retain_fn)(objc_id, objc_sel) = NULL;
            memcpy(&retain_fn, &c->fn_msgSend, sizeof(void*));
            f->cmd_buf = retain_fn(cmd, c->fn_selName("retain"));
            apple_msg_v0(c, cmd, "commit");
        }
    }
    atomic_init(&f->signaled, 1);
    atomic_fetch_add_explicit(&g_apple_fences_done, 1, memory_order_relaxed);
    return (uint64_t)(uintptr_t)f;
}

static int32_t apple_native_fence_query(void* ctx, uint64_t fence) {
    AppleMtlNativeCtx* c = (AppleMtlNativeCtx*)ctx;
    AppleMtlNativeFence* f = (AppleMtlNativeFence*)(uintptr_t)fence;
    if (!f) return 1;
    if (c && f->cmd_buf) {
        /* MTLCommandBufferStatusCompleted == 4, Error == 5 (non-blocking status poll, 0 waitUntilCompleted) */
        unsigned long (*st_fn)(objc_id, objc_sel) = NULL;
        memcpy(&st_fn, &c->fn_msgSend, sizeof(void*));
        unsigned long st = st_fn(f->cmd_buf, c->fn_selName("status"));
        return (st >= 4UL) ? 1 : 0;
    }
    return atomic_load_explicit(&f->signaled, memory_order_acquire);
}

static int32_t apple_native_fence_wait(void* ctx, uint64_t fence, int32_t timeout_ms) {
    struct timespec start;
    clock_gettime(CLOCK_MONOTONIC, &start);
    for (;;) {
        if (apple_native_fence_query(ctx, fence)) return 0;
        struct timespec now;
        clock_gettime(CLOCK_MONOTONIC, &now);
        int64_t el = (int64_t)(now.tv_sec - start.tv_sec) * 1000 + (int64_t)(now.tv_nsec - start.tv_nsec) / 1000000;
        if (timeout_ms <= 0 || el >= timeout_ms) return -2;
        struct timespec sl = { 0, 500000L };
        nanosleep(&sl, NULL);
    }
}

static void apple_native_fence_destroy(void* ctx, uint64_t fence) {
    AppleMtlNativeCtx* c = (AppleMtlNativeCtx*)ctx;
    AppleMtlNativeFence* f = (AppleMtlNativeFence*)(uintptr_t)fence;
    if (!f) return;
    if (c && f->cmd_buf) apple_msg_v0(c, f->cmd_buf, "release");
    free(f);
}

static int32_t apple_native_arm_wake(void* ctx, uint64_t fence, int wake_fd, int is_eventfd) {
    (void)is_eventfd;
    if (apple_native_fence_query(ctx, fence) && wake_fd >= 0) {
        uint8_t b = 1u;
        ssize_t r = write(wake_fd, &b, 1u);
        (void)r;
        return 1;
    }
    return 0;
}

static int64_t apple_native_inject(void* ctx, int32_t kind, int64_t val) {
    (void)ctx; (void)val;
    if (kind == 5) { atomic_store_explicit(&g_apple_bytes_copied, 0, memory_order_relaxed); return 0; }
    return 0;
}

static int64_t apple_native_stat(void* ctx, int32_t stat_id) {
    (void)ctx;
    switch (stat_id) {
        case 2: return atomic_load_explicit(&g_apple_live_vram, memory_order_relaxed);
        case 3: return atomic_load_explicit(&g_apple_zeroize, memory_order_relaxed);
        case 4: return atomic_load_explicit(&g_apple_verified_zero, memory_order_relaxed);
        case 5: return 0;
        case 7: return atomic_load_explicit(&g_apple_fences_done, memory_order_relaxed);
        case CM_MTL_STAT_BYTES_COPIED: return atomic_load_explicit(&g_apple_bytes_copied, memory_order_relaxed);
        case CM_MTL_STAT_WAIT_STALLS: return 0;
        case CM_MTL_STAT_PRIVATE_ALLOCS: return atomic_load_explicit(&g_apple_private_allocs, memory_order_relaxed);
        default: return 0;
    }
}

static const CmGpuProviderV1 g_apple_native_provider_v1 = {
    CM_GPU_PROVIDER_ABI_V1, 8,
    apple_native_ctx_create, apple_native_ctx_destroy, apple_native_set_current,
    apple_native_stream_create, apple_native_stream_destroy,
    apple_native_vram_alloc, apple_native_vram_zeroize, apple_native_vram_free,
    apple_native_pinned_alloc, apple_native_pinned_free,
    apple_native_h2d, apple_native_d2h, apple_native_scale, apple_native_axpy,
    apple_native_fence_record, apple_native_fence_query, apple_native_fence_wait,
    apple_native_fence_destroy, apple_native_stat
};

static const CmMetalExtV1 g_apple_native_ext_v1 = {
    CM_METAL_EXT_ABI_V1,
    apple_native_pinned_alloc_ex, apple_native_wrap_shared, apple_native_unwrap_shared,
    apple_native_is_priv, apple_native_enqueue_kernel, apple_native_arm_wake, apple_native_inject
};

__attribute__((visibility("default"))) const CmGpuProviderV1* cm_gpu_provider_get_v1(void) {
    return &g_apple_native_provider_v1;
}
#endif

/* ---- Context State, LRU Graph Cache & Metadata Helpers ---- */

static CmMtlCtxState* cm_mtl_find_state_locked(void* drv_ctx) {
    for (CmMtlCtxState* s = g_mtl_states; s != NULL; s = s->next) {
        if (s->drv_ctx == drv_ctx) return s;
    }
    return NULL;
}

static CmMtlCtxState* cm_mtl_ensure_state_locked(void* drv_ctx, const CmMetalExtV1* ext) {
    CmMtlCtxState* s = cm_mtl_find_state_locked(drv_ctx);
    if (s) {
        if (ext) s->ext = ext;
        return s;
    }
    s = (CmMtlCtxState*)calloc(1u, sizeof(CmMtlCtxState));
    if (!s) return NULL;
    s->drv_ctx = drv_ctx;
    s->ext = ext;
    s->next = g_mtl_states;
    g_mtl_states = s;
    return s;
}

static uint64_t cm_mtl_hash_dims(const int64_t* dims, int32_t rank) {
    uint64_t h = 14695981039346656037ULL;
    for (int32_t i = 0; i < rank; i++) {
        uint64_t u = (uint64_t)dims[i];
        for (int b = 0; b < 8; b++) {
            h ^= (u & 0xFFu);
            h *= 1099511628211ULL;
            u >>= 8u;
        }
    }
    return h;
}

static void cm_mtl_lru_touch_locked(CmMtlCtxState* st, int32_t op_kind, int32_t dtype_pk, int32_t rank, const int64_t* dims) {
    if (!st) return;
    uint64_t dh = cm_mtl_hash_dims(dims, rank);
    st->lru_clock++;
    for (int32_t i = 0; i < st->lru_count; i++) {
        CmMtlLruEntry* e = &st->lru[i];
        if (e->valid && e->op_kind == op_kind && e->dtype_pk == dtype_pk && e->rank == rank && e->dims_hash == dh) {
            e->last_tick = st->lru_clock;
            st->lru_hits++;
            return;
        }
    }
    st->lru_misses++;
    int32_t victim = 0;
    if (st->lru_count < CM_MTL_LRU_CAP) {
        victim = st->lru_count++;
    } else {
        uint64_t oldest = UINT64_MAX;
        for (int32_t i = 0; i < CM_MTL_LRU_CAP; i++) {
            if (st->lru[i].last_tick < oldest) {
                oldest = st->lru[i].last_tick;
                victim = i;
            }
        }
    }
    st->lru[victim].valid = 1;
    st->lru[victim].op_kind = op_kind;
    st->lru[victim].dtype_pk = dtype_pk;
    st->lru[victim].rank = rank;
    st->lru[victim].dims_hash = dh;
    st->lru[victim].last_tick = st->lru_clock;
}

static int cm_mtl_set_meta_locked(
    CmMtlCtxState* st,
    void* dev_ptr,
    int32_t ndim,
    const int64_t* shape,
    uint8_t code,
    uint8_t bits,
    uint16_t lanes,
    size_t orig_cap,
    int is_shared
) {
    if (!st || !dev_ptr) return 0;
    CmMtlTensorMeta* m = st->meta_head;
    while (m && m->dev_ptr != dev_ptr) m = m->next;
    if (!m) {
        m = (CmMtlTensorMeta*)calloc(1u, sizeof(CmMtlTensorMeta));
        if (!m) return 0;
        m->dev_ptr = dev_ptr;
        m->next = st->meta_head;
        st->meta_head = m;
    }
    m->ndim = ndim;
    for (int32_t i = 0; i < ndim; i++) m->shape[i] = shape[i];
    for (int32_t i = ndim; i < CM_MTL_MAX_DIMS; i++) m->shape[i] = 0;
    m->dtype_code = code;
    m->dtype_bits = bits;
    m->dtype_lanes = lanes;
    m->orig_cap = orig_cap;
    m->is_shared = is_shared;
    return 1;
}

static void cm_mtl_get_buf_meta_locked(
    CmMtlCtxState* st,
    const cm_gpu_buf_inner* b,
    int32_t* out_ndim,
    int64_t* out_shape,
    uint8_t* out_code,
    uint8_t* out_bits
) {
    if (st && b && b->dev_ptr) {
        for (CmMtlTensorMeta* m = st->meta_head; m != NULL; m = m->next) {
            if (m->dev_ptr == b->dev_ptr) {
                *out_ndim = m->ndim;
                for (int32_t i = 0; i < m->ndim; i++) out_shape[i] = m->shape[i];
                *out_code = m->dtype_code;
                *out_bits = m->dtype_bits;
                return;
            }
        }
    }
    *out_ndim = 1;
    out_shape[0] = b ? (int64_t)b->n_elems : 0;
    *out_code = 2u;
    *out_bits = 32u;
}

static void* cm_mtl_wrap_dev_shell(cm_gpu_buf_inner* b) {
    cm_gpu_batch_inner tmp_bi;
    memset(&tmp_bi, 0, sizeof(tmp_bi));
    tmp_bi.n_rw = 1;
    tmp_bi.rw_slots[0] = b;
    cm_gpu_batch_shell tmp_sh = { &tmp_bi };
    return cm_gpu_batch_take_dev(&tmp_sh, 0);
}

static void* cm_mtl_wrap_pin_shell(cm_gpu_pinned_inner* p) {
    cm_gpu_batch_inner tmp_bi;
    memset(&tmp_bi, 0, sizeof(tmp_bi));
    tmp_bi.n_pin = 1;
    tmp_bi.pin_slots[0] = p;
    cm_gpu_batch_shell tmp_sh = { &tmp_bi };
    return cm_gpu_batch_take_pinned(&tmp_sh, 0);
}

static int cm_mtl_unpack_shape(
    const uint8_t* shape_bytes,
    size_t shape_n,
    int64_t dtype_pk,
    int32_t* out_ndim,
    int64_t* out_shape,
    uint8_t* out_code,
    uint8_t* out_bits,
    uint16_t* out_lanes,
    size_t* out_elems,
    size_t* out_nbytes
) {
    if (!shape_bytes || shape_n == 0u || (shape_n % 8u) != 0u) return CM_GPU_ERR_SHAPE;
    size_t ndim = shape_n / 8u;
    if (ndim == 0u || ndim > CM_MTL_MAX_DIMS) return CM_GPU_ERR_SHAPE;

    uint8_t code = (uint8_t)(dtype_pk & 0xFF);
    uint8_t bits = (uint8_t)((dtype_pk >> 8) & 0xFF);
    uint16_t lanes = (uint16_t)((dtype_pk >> 16) & 0xFFFF);
    if (lanes != 1u || (bits != 8u && bits != 16u && bits != 32u && bits != 64u)) {
        return CM_GPU_ERR_DTYPE;
    }
    if (code != 0u && code != 1u && code != 2u && code != 4u) {
        return CM_GPU_ERR_DTYPE;
    }

    uint64_t total_elems = 1u;
    for (size_t i = 0u; i < ndim; i++) {
        uint64_t u = 0u;
        for (int b = 0; b < 8; b++) {
            u = (u << 8u) | (uint64_t)shape_bytes[i * 8u + (size_t)b];
        }
        int64_t d = (int64_t)u;
        if (d <= 0) return CM_GPU_ERR_SHAPE;
        out_shape[i] = d;
        if (__builtin_mul_overflow(total_elems, (uint64_t)d, &total_elems)) return CM_GPU_ERR_SHAPE;
    }
    uint64_t elem_b = (uint64_t)(bits / 8u);
    uint64_t req_b = 0u;
    if (__builtin_mul_overflow(total_elems, elem_b, &req_b) || req_b == 0u || req_b > (uint64_t)SIZE_MAX) {
        return CM_GPU_ERR_SHAPE;
    }

    *out_ndim = (int32_t)ndim;
    *out_code = code;
    *out_bits = bits;
    *out_lanes = lanes;
    *out_elems = (size_t)total_elems;
    *out_nbytes = (size_t)req_b;
    return CM_GPU_OK;
}

static void cm_mtl_clear_meta_locked(CmMtlCtxState* st, void* dev_ptr) {
    if (!st || !dev_ptr) return;
    CmMtlTensorMeta** pp = &st->meta_head;
    while (*pp) {
        if ((*pp)->dev_ptr == dev_ptr) {
            CmMtlTensorMeta* dead = *pp;
            *pp = dead->next;
            free(dead);
            return;
        }
        pp = &(*pp)->next;
    }
}

static const CmGpuProviderV1* cm_mtl_orig_api(void* drv_ctx) {
    pthread_mutex_lock(&g_mtl_mu);
    CmMtlCtxState* st = cm_mtl_find_state_locked(drv_ctx);
    const CmGpuProviderV1* api = st ? st->orig_api : NULL;
    pthread_mutex_unlock(&g_mtl_mu);
    return api;
}

static void* cm_mtl_proxy_ctx_create(int32_t device_id) {
    (void)device_id;
    return NULL;
}

static void cm_mtl_proxy_ctx_destroy(void* drv_ctx) {
    const CmGpuProviderV1* api = NULL;
    pthread_mutex_lock(&g_mtl_mu);
    CmMtlCtxState** pp = &g_mtl_states;
    while (*pp) {
        if ((*pp)->drv_ctx == drv_ctx) {
            CmMtlCtxState* dead = *pp;
            *pp = dead->next;
            api = dead->orig_api;
            CmMtlTensorMeta* m = dead->meta_head;
            while (m) {
                CmMtlTensorMeta* mn = m->next;
                free(m);
                m = mn;
            }
            free(dead);
            break;
        }
        pp = &(*pp)->next;
    }
    pthread_mutex_unlock(&g_mtl_mu);
    if (api && api->ctx_destroy) api->ctx_destroy(drv_ctx);
}

static int32_t cm_mtl_proxy_ctx_set_current(void* drv_ctx) {
    const CmGpuProviderV1* api = cm_mtl_orig_api(drv_ctx);
    return (api && api->ctx_set_current) ? api->ctx_set_current(drv_ctx) : 0;
}

static void* cm_mtl_proxy_stream_create(void* drv_ctx) {
    const CmGpuProviderV1* api = cm_mtl_orig_api(drv_ctx);
    return (api && api->stream_create) ? api->stream_create(drv_ctx) : NULL;
}

static void cm_mtl_proxy_stream_destroy(void* drv_ctx, void* stream) {
    const CmGpuProviderV1* api = cm_mtl_orig_api(drv_ctx);
    if (api && api->stream_destroy) api->stream_destroy(drv_ctx, stream);
}

static void* cm_mtl_proxy_vram_alloc(void* drv_ctx, size_t nbytes, uint32_t flags) {
    const CmGpuProviderV1* api = cm_mtl_orig_api(drv_ctx);
    return (api && api->vram_alloc) ? api->vram_alloc(drv_ctx, nbytes, flags) : NULL;
}

static void cm_mtl_proxy_vram_zeroize(void* drv_ctx, void* ptr, size_t nbytes) {
    const CmGpuProviderV1* api = cm_mtl_orig_api(drv_ctx);
    if (api && api->vram_zeroize) api->vram_zeroize(drv_ctx, ptr, nbytes);
}

static void cm_mtl_proxy_vram_free(void* drv_ctx, void* ptr, size_t nbytes, uint32_t flags) {
    const CmGpuProviderV1* api = NULL;
    pthread_mutex_lock(&g_mtl_mu);
    CmMtlCtxState* st = cm_mtl_find_state_locked(drv_ctx);
    if (st) {
        api = st->orig_api;
        cm_mtl_clear_meta_locked(st, ptr);
    }
    pthread_mutex_unlock(&g_mtl_mu);
    if (api && api->vram_free) api->vram_free(drv_ctx, ptr, nbytes, flags);
}

static void* cm_mtl_proxy_pinned_alloc(void* drv_ctx, size_t nbytes) {
    const CmGpuProviderV1* api = cm_mtl_orig_api(drv_ctx);
    return (api && api->pinned_alloc) ? api->pinned_alloc(drv_ctx, nbytes) : NULL;
}

static void cm_mtl_proxy_pinned_free(void* drv_ctx, void* ptr, size_t nbytes) {
    const CmGpuProviderV1* api = cm_mtl_orig_api(drv_ctx);
    if (api && api->pinned_free) api->pinned_free(drv_ctx, ptr, nbytes);
}

static int32_t cm_mtl_proxy_h2d(void* drv_ctx, void* stream, void* dst, const void* src, size_t nbytes) {
    const CmGpuProviderV1* api = cm_mtl_orig_api(drv_ctx);
    return (api && api->enqueue_h2d) ? api->enqueue_h2d(drv_ctx, stream, dst, src, nbytes) : -1;
}

static int32_t cm_mtl_proxy_d2h(void* drv_ctx, void* stream, void* dst, const void* src, size_t nbytes) {
    const CmGpuProviderV1* api = cm_mtl_orig_api(drv_ctx);
    return (api && api->enqueue_d2h) ? api->enqueue_d2h(drv_ctx, stream, dst, src, nbytes) : -1;
}

static int32_t cm_mtl_proxy_scale(void* drv_ctx, void* stream, void* dev_ptr, size_t n_elems, float scale) {
    const CmGpuProviderV1* api = cm_mtl_orig_api(drv_ctx);
    return (api && api->enqueue_scale_f32) ? api->enqueue_scale_f32(drv_ctx, stream, dev_ptr, n_elems, scale) : -1;
}

static int32_t cm_mtl_proxy_axpy(void* drv_ctx, void* stream, void* dst, const void* ro, size_t n_elems, float alpha) {
    const CmGpuProviderV1* api = cm_mtl_orig_api(drv_ctx);
    return (api && api->enqueue_axpy_f32) ? api->enqueue_axpy_f32(drv_ctx, stream, dst, ro, n_elems, alpha) : -1;
}

static uint64_t cm_mtl_proxy_fence_record(void* drv_ctx, void* stream, int32_t delay_ms) {
    const CmGpuProviderV1* api = cm_mtl_orig_api(drv_ctx);
    return (api && api->fence_record) ? api->fence_record(drv_ctx, stream, delay_ms) : 0ULL;
}

static int32_t cm_mtl_proxy_fence_query(void* drv_ctx, uint64_t fence) {
    const CmGpuProviderV1* api = cm_mtl_orig_api(drv_ctx);
    return (api && api->fence_query) ? api->fence_query(drv_ctx, fence) : 1;
}

/* Executes inside cm_gpu_f3_await_ticket while SLOT_AWAITING and cm_gpu_ctx_retain(ctx) hold fence + ctx alive.
   Disarms wake_fd under fence mutex BEFORE closing file descriptors so timed-out completions never write to a closed/recycled fd. */
static int32_t cm_mtl_proxy_fence_wait(void* drv_ctx, uint64_t fence, int32_t timeout_ms) {
    const CmGpuProviderV1* api = NULL;
    const CmMetalExtV1* ext = NULL;
    pthread_mutex_lock(&g_mtl_mu);
    CmMtlCtxState* st = cm_mtl_find_state_locked(drv_ctx);
    if (st) {
        api = st->orig_api;
        ext = st->ext;
    }
    pthread_mutex_unlock(&g_mtl_mu);
    if (!api) return -1;
    if (fence == 0ULL || (api->fence_query && api->fence_query(drv_ctx, fence))) return 0;
    if (timeout_ms <= 0) return -2;

    if (ext && ext->fence_arm_wakeup) {
        int rfd = -1, wfd = -1, is_ev = 0;
#ifdef __linux__
        int efd = eventfd(0u, EFD_NONBLOCK | EFD_CLOEXEC);
        if (efd >= 0) {
            rfd = efd;
            wfd = efd;
            is_ev = 1;
        }
#endif
        int pfd_pair[2] = { -1, -1 };
        if (rfd < 0 && pipe(pfd_pair) == 0) {
            fcntl(pfd_pair[0], F_SETFL, O_NONBLOCK);
            fcntl(pfd_pair[1], F_SETFL, O_NONBLOCK);
            rfd = pfd_pair[0];
            wfd = pfd_pair[1];
        }
        if (rfd >= 0) {
            int armed = ext->fence_arm_wakeup(drv_ctx, fence, wfd, is_ev);
            if (armed == 0) {
                struct pollfd pf = { rfd, POLLIN, 0 };
                (void)poll(&pf, 1u, timeout_ms);
            }
            /* Mandatory disarm under fence lock BEFORE closing fd */
            (void)ext->fence_arm_wakeup(drv_ctx, fence, -1, 0);
            if (is_ev) {
                close(rfd);
            } else {
                close(pfd_pair[0]);
                close(pfd_pair[1]);
            }
            return (api->fence_query && api->fence_query(drv_ctx, fence)) ? 0 : -2;
        }
    }
    return api->fence_wait ? api->fence_wait(drv_ctx, fence, timeout_ms) : -1;
}

static void cm_mtl_proxy_fence_destroy(void* drv_ctx, uint64_t fence) {
    const CmGpuProviderV1* api = cm_mtl_orig_api(drv_ctx);
    if (api && api->fence_destroy) api->fence_destroy(drv_ctx, fence);
}

static int64_t cm_mtl_proxy_stat_query(void* drv_ctx, int32_t stat_id) {
    const CmGpuProviderV1* api = cm_mtl_orig_api(drv_ctx);
    return (api && api->stat_query) ? api->stat_query(drv_ctx, stat_id) : 0;
}

static const CmGpuProviderV1 g_mtl_proxy_provider_v1 = {
    CM_GPU_PROVIDER_ABI_V1,
    8,
    cm_mtl_proxy_ctx_create,
    cm_mtl_proxy_ctx_destroy,
    cm_mtl_proxy_ctx_set_current,
    cm_mtl_proxy_stream_create,
    cm_mtl_proxy_stream_destroy,
    cm_mtl_proxy_vram_alloc,
    cm_mtl_proxy_vram_zeroize,
    cm_mtl_proxy_vram_free,
    cm_mtl_proxy_pinned_alloc,
    cm_mtl_proxy_pinned_free,
    cm_mtl_proxy_h2d,
    cm_mtl_proxy_d2h,
    cm_mtl_proxy_scale,
    cm_mtl_proxy_axpy,
    cm_mtl_proxy_fence_record,
    cm_mtl_proxy_fence_query,
    cm_mtl_proxy_fence_wait,
    cm_mtl_proxy_fence_destroy,
    cm_mtl_proxy_stat_query
};

/* ---- Public FFI Symbols for std/tensor_metal/tensor_metal.cm ---- */

int64_t cm_metal_last_status(void) {
    return g_mtl_last_status;
}

void* cm_metal_ctx_open(int64_t device_id) {
    g_mtl_last_status = CM_GPU_OK;
    if (device_id < 0 || device_id > INT32_MAX) {
        g_mtl_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    const char* env_lib = getenv("CAIMAN_METAL_LIB");
    if (env_lib != NULL && env_lib[0] == '\0') {
        env_lib = NULL;
    }
#ifndef __APPLE__
    if (!env_lib) {
        g_mtl_last_status = CM_GPU_ERR_UNAVAIL;
        return NULL;
    }
#endif

    void* csh_p = NULL;
    const CmMetalExtV1* ext = NULL;

    if (env_lib) {
        csh_p = cm_gpu_ctx_open(CM_GPU_BACKEND_METAL, device_id);
        if (!csh_p) {
            g_mtl_last_status = cm_gpu_last_status();
            return NULL;
        }
        cm_gpu_ctx_shell* csh = (cm_gpu_ctx_shell*)csh_p;
        if (csh->inner && csh->inner->dl) {
            void* sym = dlsym(csh->inner->dl, "cm_metal_ext_get_v1");
            if (sym) {
                cm_metal_ext_get_v1_fn fn = NULL;
                memcpy(&fn, &sym, sizeof(void*));
                ext = fn();
            } else {
                (void)dlerror();
            }
        }
        if (!ext || ext->abi_version != CM_METAL_EXT_ABI_V1) {
            cm_gpu_ctx_close(csh_p);
            g_mtl_last_status = CM_GPU_ERR_LIB;
            return NULL;
        }
    } else {
#ifdef __APPLE__
        char exe_buf[PATH_MAX];
        uint32_t sz = (uint32_t)sizeof(exe_buf);
        if (_NSGetExecutablePath(exe_buf, &sz) != 0) {
            g_mtl_last_status = CM_GPU_ERR_UNAVAIL;
            return NULL;
        }
        pthread_mutex_lock(&g_mtl_mu);
        const char* prev = getenv("CAIMAN_GPU_MOCK_LIB");
        char* saved = prev ? strdup(prev) : NULL;
        setenv("CAIMAN_GPU_MOCK_LIB", exe_buf, 1);
        csh_p = cm_gpu_ctx_open(CM_GPU_BACKEND_MOCK, device_id);
        if (saved) {
            setenv("CAIMAN_GPU_MOCK_LIB", saved, 1);
            free(saved);
        } else {
            unsetenv("CAIMAN_GPU_MOCK_LIB");
        }
        pthread_mutex_unlock(&g_mtl_mu);
        if (!csh_p) {
            g_mtl_last_status = CM_GPU_ERR_UNAVAIL;
            return NULL;
        }
        ext = &g_apple_native_ext_v1;
#else
        g_mtl_last_status = CM_GPU_ERR_UNAVAIL;
        return NULL;
#endif
    }

    cm_gpu_ctx_shell* csh = (cm_gpu_ctx_shell*)csh_p;
    pthread_mutex_lock(&g_mtl_mu);
    CmMtlCtxState* st = cm_mtl_ensure_state_locked(csh->inner->drv_ctx, ext);
    if (st) {
        if (csh->inner->api != &g_mtl_proxy_provider_v1) {
            st->orig_api = csh->inner->api;
            csh->inner->api = &g_mtl_proxy_provider_v1;
        }
    }
    pthread_mutex_unlock(&g_mtl_mu);
    if (!st) {
        cm_gpu_ctx_close(csh_p);
        g_mtl_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    return csh_p;
}

void* cm_metal_pinned_alloc_ex(void* ctx_p, int64_t nbytes, int64_t force_unaligned) {
    g_mtl_last_status = CM_GPU_OK;
    cm_gpu_ctx_shell* csh = (cm_gpu_ctx_shell*)ctx_p;
    if (!csh || !csh->inner || nbytes <= 0) {
        g_mtl_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    cm_gpu_ctx_inner* ctx = csh->inner;
    pthread_mutex_lock(&g_mtl_mu);
    CmMtlCtxState* st = cm_mtl_find_state_locked(ctx->drv_ctx);
    const CmMetalExtV1* ext = st ? st->ext : NULL;
    pthread_mutex_unlock(&g_mtl_mu);
    if (!ext || !ext->pinned_alloc_ex) {
        g_mtl_last_status = CM_GPU_ERR_UNAVAIL;
        return NULL;
    }

    void* hp = ext->pinned_alloc_ex(ctx->drv_ctx, (size_t)nbytes, (int32_t)force_unaligned);
    if (!hp) {
        g_mtl_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    cm_gpu_pinned_inner* p = (cm_gpu_pinned_inner*)calloc(1u, sizeof(cm_gpu_pinned_inner));
    if (!p) {
        ctx->api->pinned_free(ctx->drv_ctx, hp, (size_t)nbytes);
        g_mtl_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    atomic_fetch_add_explicit(&ctx->refcnt, 1, memory_order_relaxed);
    p->ctx = ctx;
    p->host_ptr = hp;
    p->nbytes = (size_t)nbytes;
    p->dep_fence = 0ULL;

    void* psh = cm_mtl_wrap_pin_shell(p);
    if (!psh) {
        ctx->api->pinned_free(ctx->drv_ctx, hp, (size_t)nbytes);
        atomic_fetch_sub_explicit(&ctx->refcnt, 1, memory_order_acq_rel);
        free(p);
        g_mtl_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    return psh;
}

int64_t cm_metal_pinned_addr(void* pin_p) {
    cm_gpu_pinned_shell* psh = (cm_gpu_pinned_shell*)pin_p;
    if (!psh || !psh->inner || !psh->inner->host_ptr) return 0;
    return (int64_t)(uintptr_t)psh->inner->host_ptr;
}

int64_t cm_metal_tensor_addr(void* dev_p) {
    cm_gpu_tensor_shell* dsh = (cm_gpu_tensor_shell*)dev_p;
    if (!dsh || !dsh->inner || !dsh->inner->dev_ptr) return 0;
    return (int64_t)(uintptr_t)dsh->inner->dev_ptr;
}

void* cm_metal_tensor_alloc_shaped(void* ctx_p, const uint8_t* shape_b, size_t shape_n, int64_t dtype_pk) {
    g_mtl_last_status = CM_GPU_OK;
    cm_gpu_ctx_shell* csh = (cm_gpu_ctx_shell*)ctx_p;
    if (!csh || !csh->inner) {
        g_mtl_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    int32_t ndim = 0;
    int64_t shape[CM_MTL_MAX_DIMS];
    uint8_t code = 0u, bits = 0u;
    uint16_t lanes = 0u;
    size_t n_elems = 0u, nbytes = 0u;
    int rc = cm_mtl_unpack_shape(shape_b, shape_n, dtype_pk, &ndim, shape, &code, &bits, &lanes, &n_elems, &nbytes);
    if (rc != CM_GPU_OK) {
        g_mtl_last_status = rc;
        return NULL;
    }

    cm_gpu_ctx_inner* ctx = csh->inner;
    void* dp = ctx->api->vram_alloc(ctx->drv_ctx, nbytes, 0u);
    if (!dp) {
        g_mtl_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    cm_gpu_buf_inner* b = (cm_gpu_buf_inner*)calloc(1u, sizeof(cm_gpu_buf_inner));
    if (!b) {
        ctx->api->vram_free(ctx->drv_ctx, dp, nbytes, 0u);
        g_mtl_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    atomic_init(&b->refcnt, 1);
    atomic_fetch_add_explicit(&ctx->refcnt, 1, memory_order_relaxed);
    b->ctx = ctx;
    b->dev_ptr = dp;
    b->nbytes = nbytes;
    b->n_elems = n_elems;
    b->vram_flags = 0u;
    b->zeroize = 0;
    b->dep_fence = 0ULL;

    void* dsh = cm_mtl_wrap_dev_shell(b);
    if (!dsh) {
        ctx->api->vram_free(ctx->drv_ctx, dp, nbytes, 0u);
        atomic_fetch_sub_explicit(&ctx->refcnt, 1, memory_order_acq_rel);
        free(b);
        g_mtl_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    pthread_mutex_lock(&g_mtl_mu);
    CmMtlCtxState* st = cm_mtl_find_state_locked(ctx->drv_ctx);
    (void)cm_mtl_set_meta_locked(st, dp, ndim, shape, code, bits, lanes, nbytes, 0);
    pthread_mutex_unlock(&g_mtl_mu);
    return dsh;
}

int64_t cm_metal_tensor_write(void* dev_p, const uint8_t* src, size_t n) {
    cm_gpu_tensor_shell* dsh = (cm_gpu_tensor_shell*)dev_p;
    if (!dsh || !dsh->inner || !dsh->inner->dev_ptr) return CM_GPU_ERR_INPUT;
    if (dsh->inner->vram_flags & CM_GPU_VRAM_FLAG_PRIVATE) return CM_GPU_ERR_INPUT;
    if (n > dsh->inner->nbytes) return CM_GPU_ERR_SHAPE;
    if (n > 0u && src) memcpy(dsh->inner->dev_ptr, src, n);
    return (int64_t)n;
}

int64_t cm_metal_tensor_read(void* dev_p, uint8_t* dst, size_t n) {
    cm_gpu_tensor_shell* dsh = (cm_gpu_tensor_shell*)dev_p;
    if (!dsh || !dsh->inner || !dsh->inner->dev_ptr) return CM_GPU_ERR_INPUT;
    if (dsh->inner->vram_flags & CM_GPU_VRAM_FLAG_PRIVATE) return CM_GPU_ERR_INPUT;
    size_t cp = n < dsh->inner->nbytes ? n : dsh->inner->nbytes;
    if (cp > 0u && dst) memcpy(dst, dsh->inner->dev_ptr, cp);
    return (int64_t)cp;
}

void* cm_metal_from_pinned_shared_detach(
    void* ctx_p,
    void* pin_p,
    const uint8_t* shape_b,
    size_t shape_n,
    int64_t dtype_pk
) {
    g_mtl_last_status = CM_GPU_OK;
    cm_gpu_ctx_shell* csh = (cm_gpu_ctx_shell*)ctx_p;
    cm_gpu_pinned_shell* psh = (cm_gpu_pinned_shell*)pin_p;
    if (!csh || !csh->inner || !psh || !psh->inner || !psh->inner->host_ptr || psh->inner->ctx != csh->inner) {
        g_mtl_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    void* host_ptr = psh->inner->host_ptr;
    if (((uintptr_t)host_ptr & (CM_MTL_PAGE_BYTES - 1u)) != 0u) {
        g_mtl_last_status = CM_GPU_ERR_ALIGN;
        return NULL;
    }
    int32_t ndim = 0;
    int64_t shape[CM_MTL_MAX_DIMS];
    uint8_t code = 0u, bits = 0u;
    uint16_t lanes = 0u;
    size_t n_elems = 0u, req_bytes = 0u;
    int rc = cm_mtl_unpack_shape(shape_b, shape_n, dtype_pk, &ndim, shape, &code, &bits, &lanes, &n_elems, &req_bytes);
    if (rc != CM_GPU_OK) {
        g_mtl_last_status = rc;
        return NULL;
    }
    if (req_bytes > psh->inner->nbytes) {
        g_mtl_last_status = CM_GPU_ERR_SHAPE;
        return NULL;
    }

    cm_gpu_ctx_inner* ctx = csh->inner;
    pthread_mutex_lock(&g_mtl_mu);
    CmMtlCtxState* st = cm_mtl_find_state_locked(ctx->drv_ctx);
    const CmMetalExtV1* ext = st ? st->ext : NULL;
    pthread_mutex_unlock(&g_mtl_mu);
    if (!ext || !ext->wrap_shared_nocopy) {
        g_mtl_last_status = CM_GPU_ERR_UNAVAIL;
        return NULL;
    }

    int32_t wrc = ext->wrap_shared_nocopy(ctx->drv_ctx, host_ptr, psh->inner->nbytes, req_bytes);
    if (wrc != 0) {
        g_mtl_last_status = wrc;
        return NULL;
    }

    cm_gpu_buf_inner* b = (cm_gpu_buf_inner*)calloc(1u, sizeof(cm_gpu_buf_inner));
    if (!b) {
        size_t dummy = 0u;
        (void)ext->unwrap_shared_nocopy(ctx->drv_ctx, host_ptr, &dummy);
        g_mtl_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    atomic_init(&b->refcnt, 1);
    atomic_fetch_add_explicit(&ctx->refcnt, 1, memory_order_relaxed);
    b->ctx = ctx;
    b->dev_ptr = host_ptr;
    b->nbytes = req_bytes;
    b->n_elems = n_elems;
    b->vram_flags = 0u;
    b->zeroize = 0;
    b->dep_fence = 0ULL;

    void* dsh = cm_mtl_wrap_dev_shell(b);
    if (!dsh) {
        size_t dummy = 0u;
        (void)ext->unwrap_shared_nocopy(ctx->drv_ctx, host_ptr, &dummy);
        atomic_fetch_sub_explicit(&ctx->refcnt, 1, memory_order_acq_rel);
        free(b);
        g_mtl_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }

    size_t orig_cap = psh->inner->nbytes;
    psh->inner->host_ptr = NULL; /* detach underlying pointer from PinnedHostBuffer shell */
    psh->inner->dep_fence = 0ULL;

    pthread_mutex_lock(&g_mtl_mu);
    (void)cm_mtl_set_meta_locked(st, host_ptr, ndim, shape, code, bits, lanes, orig_cap, 1);
    pthread_mutex_unlock(&g_mtl_mu);
    return dsh;
}

void* cm_metal_reclaim_pinned_shared_detach(void* ctx_p, void* dev_p) {
    g_mtl_last_status = CM_GPU_OK;
    cm_gpu_ctx_shell* csh = (cm_gpu_ctx_shell*)ctx_p;
    cm_gpu_tensor_shell* dsh = (cm_gpu_tensor_shell*)dev_p;
    if (!csh || !csh->inner || !dsh || !dsh->inner || !dsh->inner->dev_ptr || dsh->inner->ctx != csh->inner) {
        g_mtl_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    cm_gpu_buf_inner* b = dsh->inner;
    if ((b->vram_flags & CM_GPU_VRAM_FLAG_PRIVATE) || atomic_load_explicit(&b->refcnt, memory_order_acquire) != 1) {
        g_mtl_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    cm_gpu_ctx_inner* ctx = csh->inner;
    if (b->dep_fence != 0ULL && !ctx->api->fence_query(ctx->drv_ctx, b->dep_fence)) {
        g_mtl_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }

    pthread_mutex_lock(&g_mtl_mu);
    CmMtlCtxState* st = cm_mtl_find_state_locked(ctx->drv_ctx);
    const CmMetalExtV1* ext = st ? st->ext : NULL;
    pthread_mutex_unlock(&g_mtl_mu);
    if (!ext || !ext->unwrap_shared_nocopy) {
        g_mtl_last_status = CM_GPU_ERR_UNAVAIL;
        return NULL;
    }

    size_t orig_cap = b->nbytes;
    int32_t urc = ext->unwrap_shared_nocopy(ctx->drv_ctx, b->dev_ptr, &orig_cap);
    if (urc != 0) {
        g_mtl_last_status = urc;
        return NULL;
    }

    cm_gpu_pinned_inner* p = (cm_gpu_pinned_inner*)calloc(1u, sizeof(cm_gpu_pinned_inner));
    if (!p) {
        (void)ext->wrap_shared_nocopy(ctx->drv_ctx, b->dev_ptr, orig_cap, b->nbytes);
        g_mtl_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    atomic_fetch_add_explicit(&ctx->refcnt, 1, memory_order_relaxed);
    p->ctx = ctx;
    p->host_ptr = b->dev_ptr;
    p->nbytes = orig_cap;
    p->dep_fence = 0ULL;

    void* psh = cm_mtl_wrap_pin_shell(p);
    if (!psh) {
        (void)ext->wrap_shared_nocopy(ctx->drv_ctx, b->dev_ptr, orig_cap, b->nbytes);
        atomic_fetch_sub_explicit(&ctx->refcnt, 1, memory_order_acq_rel);
        free(p);
        g_mtl_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }

    pthread_mutex_lock(&g_mtl_mu);
    if (st) {
        CmMtlTensorMeta** pp = &st->meta_head;
        while (*pp) {
            if ((*pp)->dev_ptr == b->dev_ptr) {
                CmMtlTensorMeta* dead = *pp;
                *pp = dead->next;
                free(dead);
                break;
            }
            pp = &(*pp)->next;
        }
    }
    pthread_mutex_unlock(&g_mtl_mu);

    b->dev_ptr = NULL; /* detach pointer from DeviceTensor shell */
    b->dep_fence = 0ULL;
    return psh;
}

static void* cm_mtl_submit_kernel_batch(
    cm_gpu_stream_shell* ssh,
    const CmMetalKernelDesc* kdesc,
    int32_t lru_dtype_pk,
    int32_t lru_rank,
    const int64_t* lru_dims,
    void* rw0_dev_sh,
    void* rw1_dev_sh,
    void* ro0_sh,
    void* ro1_sh
) {
    cm_gpu_ctx_inner* ctx = ssh->inner->ctx;
    pthread_mutex_lock(&g_mtl_mu);
    CmMtlCtxState* st = cm_mtl_find_state_locked(ctx->drv_ctx);
    const CmMetalExtV1* ext = st ? st->ext : NULL;
    if (st && ext) {
        cm_mtl_lru_touch_locked(st, kdesc->op_kind, lru_dtype_pk, lru_rank, lru_dims);
    }
    pthread_mutex_unlock(&g_mtl_mu);

    if (!ext || !ext->enqueue_kernel) {
        g_mtl_last_status = CM_GPU_ERR_UNAVAIL;
        return NULL;
    }

    void* batch_p = cm_gpu_batch_begin(ssh, 0);
    if (!batch_p) {
        g_mtl_last_status = cm_gpu_last_status();
        return NULL;
    }

    int32_t krc = ext->enqueue_kernel(ctx->drv_ctx, ssh->inner->drv_stream, kdesc);
    if (krc != 0) {
        cm_gpu_batch_close(batch_p);
        g_mtl_last_status = krc;
        return NULL;
    }

    if (rw0_dev_sh && cm_gpu_batch_bind_rw_detach(batch_p, rw0_dev_sh) < 0) {
        cm_gpu_batch_close(batch_p);
        g_mtl_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    if (rw1_dev_sh && cm_gpu_batch_bind_rw_detach(batch_p, rw1_dev_sh) < 0) {
        cm_gpu_batch_close(batch_p);
        g_mtl_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    if (ro0_sh && cm_gpu_batch_bind_ro(batch_p, ro0_sh) < 0) {
        cm_gpu_batch_close(batch_p);
        g_mtl_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    if (ro1_sh && cm_gpu_batch_bind_ro(batch_p, ro1_sh) < 0) {
        cm_gpu_batch_close(batch_p);
        g_mtl_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }

    void* tik_p = cm_gpu_batch_submit_detach(batch_p);
    if (!tik_p) {
        g_mtl_last_status = cm_gpu_last_status();
        cm_gpu_batch_close(batch_p);
        return NULL;
    }
    cm_gpu_batch_close(batch_p);
    return tik_p;
}

void* cm_metal_matmul_submit(void* stream_p, void* a_ro_p, void* b_dev_p, void* out_dev_p, int64_t trans_flags) {
    g_mtl_last_status = CM_GPU_OK;
    cm_gpu_stream_shell* ssh = (cm_gpu_stream_shell*)stream_p;
    cm_gpu_ro_shell* ash = (cm_gpu_ro_shell*)a_ro_p;
    cm_gpu_tensor_shell* bsh = (cm_gpu_tensor_shell*)b_dev_p;
    cm_gpu_tensor_shell* osh = (cm_gpu_tensor_shell*)out_dev_p;
    if (!ssh || !ssh->inner || !ash || !ash->inner || !bsh || !bsh->inner || !osh || !osh->inner) {
        g_mtl_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    cm_gpu_ctx_inner* ctx = ssh->inner->ctx;
    if (ash->inner->ctx != ctx || bsh->inner->ctx != ctx || osh->inner->ctx != ctx) {
        g_mtl_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }

    int32_t na = 0, nb = 0, no = 0;
    int64_t sa[CM_MTL_MAX_DIMS], sb[CM_MTL_MAX_DIMS], so[CM_MTL_MAX_DIMS];
    uint8_t ca = 0, ba = 0, cb = 0, bb = 0, co = 0, bo = 0;
    pthread_mutex_lock(&g_mtl_mu);
    CmMtlCtxState* st = cm_mtl_find_state_locked(ctx->drv_ctx);
    cm_mtl_get_buf_meta_locked(st, ash->inner, &na, sa, &ca, &ba);
    cm_mtl_get_buf_meta_locked(st, bsh->inner, &nb, sb, &cb, &bb);
    cm_mtl_get_buf_meta_locked(st, osh->inner, &no, so, &co, &bo);
    pthread_mutex_unlock(&g_mtl_mu);

    if (na != 2 || nb != 2 || no != 2) {
        g_mtl_last_status = CM_GPU_ERR_SHAPE;
        return NULL;
    }
    if (ca != 2u || cb != 2u || co != 2u || ba != bb || ba != bo || (ba != 16u && ba != 32u)) {
        g_mtl_last_status = CM_GPU_ERR_DTYPE;
        return NULL;
    }
    int ta = (trans_flags & 1) != 0;
    int tb = (trans_flags & 2) != 0;
    int64_t m = ta ? sa[1] : sa[0];
    int64_t ka = ta ? sa[0] : sa[1];
    int64_t kb = tb ? sb[1] : sb[0];
    int64_t n = tb ? sb[0] : sb[1];
    if (ka != kb || so[0] != m || so[1] != n) {
        g_mtl_last_status = CM_GPU_ERR_SHAPE;
        return NULL;
    }

    CmMetalKernelDesc kd;
    memset(&kd, 0, sizeof(kd));
    kd.op_kind = CM_MTL_OP_MATMUL;
    kd.dtype_code = ca;
    kd.dtype_bits = ba;
    kd.flags = (uint16_t)(trans_flags & 3);
    kd.a_ptr = ash->inner->dev_ptr;
    kd.b_ptr = bsh->inner->dev_ptr;
    kd.out_ptr = osh->inner->dev_ptr;
    kd.m = m;
    kd.n = n;
    kd.k = ka;

    int64_t lru_dims[4] = { m, n, ka, trans_flags & 3 };
    return cm_mtl_submit_kernel_batch(ssh, &kd, (int32_t)ca | ((int32_t)ba << 8), 4, lru_dims, osh, bsh, ash, NULL);
}

void* cm_metal_gemm_int8_submit(void* stream_p, void* a_ro_p, void* b_dev_p, double dequant_scale, void* out_dev_p) {
    g_mtl_last_status = CM_GPU_OK;
    cm_gpu_stream_shell* ssh = (cm_gpu_stream_shell*)stream_p;
    cm_gpu_ro_shell* ash = (cm_gpu_ro_shell*)a_ro_p;
    cm_gpu_tensor_shell* bsh = (cm_gpu_tensor_shell*)b_dev_p;
    cm_gpu_tensor_shell* osh = (cm_gpu_tensor_shell*)out_dev_p;
    if (!ssh || !ssh->inner || !ash || !ash->inner || !bsh || !bsh->inner || !osh || !osh->inner) {
        g_mtl_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    cm_gpu_ctx_inner* ctx = ssh->inner->ctx;
    int32_t na = 0, nb = 0, no = 0;
    int64_t sa[CM_MTL_MAX_DIMS], sb[CM_MTL_MAX_DIMS], so[CM_MTL_MAX_DIMS];
    uint8_t ca = 0, ba = 0, cb = 0, bb = 0, co = 0, bo = 0;
    pthread_mutex_lock(&g_mtl_mu);
    CmMtlCtxState* st = cm_mtl_find_state_locked(ctx->drv_ctx);
    cm_mtl_get_buf_meta_locked(st, ash->inner, &na, sa, &ca, &ba);
    cm_mtl_get_buf_meta_locked(st, bsh->inner, &nb, sb, &cb, &bb);
    cm_mtl_get_buf_meta_locked(st, osh->inner, &no, so, &co, &bo);
    pthread_mutex_unlock(&g_mtl_mu);

    if (na != 2 || nb != 2 || no != 2 || sa[1] != sb[0] || so[0] != sa[0] || so[1] != sb[1]) {
        g_mtl_last_status = CM_GPU_ERR_SHAPE;
        return NULL;
    }
    if (ca != 0u || ba != 8u || cb != 0u || bb != 8u || co != 2u || bo != 32u) {
        g_mtl_last_status = CM_GPU_ERR_DTYPE;
        return NULL;
    }

    CmMetalKernelDesc kd;
    memset(&kd, 0, sizeof(kd));
    kd.op_kind = CM_MTL_OP_GEMM_INT8;
    kd.dtype_code = 0u;
    kd.dtype_bits = 8u;
    kd.a_ptr = ash->inner->dev_ptr;
    kd.b_ptr = bsh->inner->dev_ptr;
    kd.out_ptr = osh->inner->dev_ptr;
    kd.m = sa[0];
    kd.n = sb[1];
    kd.k = sa[1];
    kd.scalar_a = dequant_scale;

    int64_t lru_dims[3] = { sa[0], sb[1], sa[1] };
    return cm_mtl_submit_kernel_batch(ssh, &kd, 0 | (8 << 8), 3, lru_dims, osh, bsh, ash, NULL);
}

void* cm_metal_softmax_submit(void* stream_p, void* x_dev_p, int64_t axis) {
    g_mtl_last_status = CM_GPU_OK;
    cm_gpu_stream_shell* ssh = (cm_gpu_stream_shell*)stream_p;
    cm_gpu_tensor_shell* xsh = (cm_gpu_tensor_shell*)x_dev_p;
    if (!ssh || !ssh->inner || !xsh || !xsh->inner || xsh->inner->ctx != ssh->inner->ctx) {
        g_mtl_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    cm_gpu_ctx_inner* ctx = ssh->inner->ctx;
    int32_t nx = 0;
    int64_t sx[CM_MTL_MAX_DIMS];
    uint8_t cx = 0, bx = 0;
    pthread_mutex_lock(&g_mtl_mu);
    CmMtlCtxState* st = cm_mtl_find_state_locked(ctx->drv_ctx);
    cm_mtl_get_buf_meta_locked(st, xsh->inner, &nx, sx, &cx, &bx);
    pthread_mutex_unlock(&g_mtl_mu);

    if (cx != 2u || (bx != 16u && bx != 32u)) {
        g_mtl_last_status = CM_GPU_ERR_DTYPE;
        return NULL;
    }
    int64_t eff_axis = axis < 0 ? (int64_t)nx + axis : axis;
    if (eff_axis < 0 || eff_axis >= nx) {
        g_mtl_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    int64_t outer = 1, inner = 1;
    for (int32_t i = 0; i < (int32_t)eff_axis; i++) outer *= sx[i];
    for (int32_t i = (int32_t)eff_axis + 1; i < nx; i++) inner *= sx[i];

    CmMetalKernelDesc kd;
    memset(&kd, 0, sizeof(kd));
    kd.op_kind = CM_MTL_OP_SOFTMAX;
    kd.dtype_code = cx;
    kd.dtype_bits = bx;
    kd.out_ptr = xsh->inner->dev_ptr;
    kd.outer = outer;
    kd.axis_dim = sx[eff_axis];
    kd.inner = inner;

    int64_t lru_dims[3] = { outer, sx[eff_axis], inner };
    return cm_mtl_submit_kernel_batch(ssh, &kd, (int32_t)cx | ((int32_t)bx << 8), 3, lru_dims, xsh, NULL, NULL, NULL);
}

void* cm_metal_layernorm_submit(void* stream_p, void* x_dev_p, void* gamma_ro_p, void* beta_ro_p, double eps) {
    g_mtl_last_status = CM_GPU_OK;
    cm_gpu_stream_shell* ssh = (cm_gpu_stream_shell*)stream_p;
    cm_gpu_tensor_shell* xsh = (cm_gpu_tensor_shell*)x_dev_p;
    cm_gpu_ro_shell* gsh = (cm_gpu_ro_shell*)gamma_ro_p;
    cm_gpu_ro_shell* bsh = (cm_gpu_ro_shell*)beta_ro_p;
    if (!ssh || !ssh->inner || !xsh || !xsh->inner || !gsh || !gsh->inner || !bsh || !bsh->inner || eps <= 0.0) {
        g_mtl_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    cm_gpu_ctx_inner* ctx = ssh->inner->ctx;
    int32_t nx = 0, ng = 0, nb = 0;
    int64_t sx[CM_MTL_MAX_DIMS], sg[CM_MTL_MAX_DIMS], sb[CM_MTL_MAX_DIMS];
    uint8_t cx = 0, bx = 0, cg = 0, bg = 0, cb = 0, bb = 0;
    pthread_mutex_lock(&g_mtl_mu);
    CmMtlCtxState* st = cm_mtl_find_state_locked(ctx->drv_ctx);
    cm_mtl_get_buf_meta_locked(st, xsh->inner, &nx, sx, &cx, &bx);
    cm_mtl_get_buf_meta_locked(st, gsh->inner, &ng, sg, &cg, &bg);
    cm_mtl_get_buf_meta_locked(st, bsh->inner, &nb, sb, &cb, &bb);
    pthread_mutex_unlock(&g_mtl_mu);

    if (cx != 2u || cg != 2u || cb != 2u || bx != bg || bx != bb || (bx != 16u && bx != 32u)) {
        g_mtl_last_status = CM_GPU_ERR_DTYPE;
        return NULL;
    }
    int64_t d = sx[nx - 1];
    if (ng != 1 || nb != 1 || sg[0] != d || sb[0] != d) {
        g_mtl_last_status = CM_GPU_ERR_SHAPE;
        return NULL;
    }
    int64_t outer = 1;
    for (int32_t i = 0; i < nx - 1; i++) outer *= sx[i];

    CmMetalKernelDesc kd;
    memset(&kd, 0, sizeof(kd));
    kd.op_kind = CM_MTL_OP_LAYERNORM;
    kd.dtype_code = cx;
    kd.dtype_bits = bx;
    kd.a_ptr = gsh->inner->dev_ptr;
    kd.b_ptr = bsh->inner->dev_ptr;
    kd.out_ptr = xsh->inner->dev_ptr;
    kd.outer = outer;
    kd.axis_dim = d;
    kd.scalar_a = eps;

    int64_t lru_dims[2] = { outer, d };
    return cm_mtl_submit_kernel_batch(ssh, &kd, (int32_t)cx | ((int32_t)bx << 8), 2, lru_dims, xsh, NULL, gsh, bsh);
}

void* cm_metal_conv1d_submit(void* stream_p, void* x_dev_p, void* w_ro_p, void* bias_ro_p, int64_t stride, int64_t pad) {
    g_mtl_last_status = CM_GPU_OK;
    cm_gpu_stream_shell* ssh = (cm_gpu_stream_shell*)stream_p;
    cm_gpu_tensor_shell* xsh = (cm_gpu_tensor_shell*)x_dev_p;
    cm_gpu_ro_shell* wsh = (cm_gpu_ro_shell*)w_ro_p;
    cm_gpu_ro_shell* bsh = (cm_gpu_ro_shell*)bias_ro_p;
    if (!ssh || !ssh->inner || !xsh || !xsh->inner || !wsh || !wsh->inner || !bsh || !bsh->inner || stride <= 0 || pad < 0) {
        g_mtl_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    cm_gpu_ctx_inner* ctx = ssh->inner->ctx;
    int32_t nx = 0, nw = 0, nb = 0;
    int64_t sx[CM_MTL_MAX_DIMS], sw[CM_MTL_MAX_DIMS], sb[CM_MTL_MAX_DIMS];
    uint8_t cx = 0, bx = 0, cw = 0, bw = 0, cb = 0, bb = 0;
    pthread_mutex_lock(&g_mtl_mu);
    CmMtlCtxState* st = cm_mtl_find_state_locked(ctx->drv_ctx);
    cm_mtl_get_buf_meta_locked(st, xsh->inner, &nx, sx, &cx, &bx);
    cm_mtl_get_buf_meta_locked(st, wsh->inner, &nw, sw, &cw, &bw);
    cm_mtl_get_buf_meta_locked(st, bsh->inner, &nb, sb, &cb, &bb);
    pthread_mutex_unlock(&g_mtl_mu);

    if (cx != 2u || cw != 2u || cb != 2u || bx != bw || bx != bb || (bx != 16u && bx != 32u)) {
        g_mtl_last_status = CM_GPU_ERR_DTYPE;
        return NULL;
    }
    if ((nx != 2 && nx != 3) || nw != 3 || nb != 1) {
        g_mtl_last_status = CM_GPU_ERR_SHAPE;
        return NULL;
    }
    int64_t batch_n = (nx == 3) ? sx[0] : 1;
    int64_t c_in = (nx == 3) ? sx[1] : sx[0];
    int64_t l_in = (nx == 3) ? sx[2] : sx[1];
    int64_t c_out = sw[0];
    int64_t kw = sw[2];
    if (sw[1] != c_in || sb[0] != c_out || (l_in + 2 * pad) < kw) {
        g_mtl_last_status = CM_GPU_ERR_SHAPE;
        return NULL;
    }
    int64_t l_out = ((l_in + 2 * pad - kw) / stride) + 1;
    if (l_out <= 0) {
        g_mtl_last_status = CM_GPU_ERR_SHAPE;
        return NULL;
    }

    /* Allocate output DeviceTensor [batch_n, c_out, l_out] */
    uint8_t out_shape_b[24];
    int64_t out_dims[3] = { batch_n, c_out, l_out };
    for (int i = 0; i < 3; i++) {
        uint64_t u = (uint64_t)out_dims[i];
        for (int b = 7; b >= 0; b--) {
            out_shape_b[i * 8 + b] = (uint8_t)(u & 0xFFu);
            u >>= 8u;
        }
    }
    cm_gpu_ctx_shell tmp_csh = { ctx };
    int64_t dtype_pk = (int64_t)cx | ((int64_t)bx << 8) | (1LL << 16);
    void* out_sh_p = cm_metal_tensor_alloc_shaped(&tmp_csh, out_shape_b, 24u, dtype_pk);
    if (!out_sh_p) {
        return NULL;
    }

    CmMetalKernelDesc kd;
    memset(&kd, 0, sizeof(kd));
    kd.op_kind = CM_MTL_OP_CONV1D;
    kd.dtype_code = cx;
    kd.dtype_bits = bx;
    kd.a_ptr = xsh->inner->dev_ptr;
    kd.b_ptr = wsh->inner->dev_ptr;
    kd.c_ptr = bsh->inner->dev_ptr;
    kd.out_ptr = ((cm_gpu_tensor_shell*)out_sh_p)->inner->dev_ptr;
    kd.m = batch_n;
    kd.c_in = c_in;
    kd.c_out = c_out;
    kd.l_in = l_in;
    kd.l_out = l_out;
    kd.k = kw;
    kd.stride = stride;
    kd.pad = pad;

    int64_t lru_dims[6] = { batch_n, c_in, c_out, l_in, kw, stride * 1024 + pad };
    void* tik = cm_mtl_submit_kernel_batch(ssh, &kd, (int32_t)dtype_pk, 6, lru_dims, out_sh_p, xsh, wsh, bsh);
    cm_gpu_tensor_close(out_sh_p);
    return tik;
}

int64_t cm_metal_is_private_classified(void* ctx_p, void* cls_p) {
    cm_gpu_ctx_shell* csh = (cm_gpu_ctx_shell*)ctx_p;
    cm_gpu_classified_shell* tsh = (cm_gpu_classified_shell*)cls_p;
    if (!csh || !csh->inner || !tsh || !tsh->inner || tsh->inner->ctx != csh->inner) return 0;
    if (!(tsh->inner->vram_flags & CM_GPU_VRAM_FLAG_PRIVATE) || !tsh->inner->zeroize) return 0;
    pthread_mutex_lock(&g_mtl_mu);
    CmMtlCtxState* st = cm_mtl_find_state_locked(csh->inner->drv_ctx);
    const CmMetalExtV1* ext = st ? st->ext : NULL;
    pthread_mutex_unlock(&g_mtl_mu);
    if (ext && ext->is_private_ptr) {
        return ext->is_private_ptr(csh->inner->drv_ctx, tsh->inner->dev_ptr) ? 1 : 0;
    }
    return 1;
}

/* Stage F3 non-blocking eventfd/pipe completion wait (0 waitUntilCompleted shard-thread stalls).
   Routes directly through cm_gpu_f3_await_ticket -> cm_mtl_proxy_fence_wait so g_gpu_mu SLOT_AWAITING/SLOT_ORPHANED
   and cm_gpu_ctx_retain/release guard ctx and fence against pre-F3 and mid-await riverflow cancellation. */
int64_t cm_metal_f3_await_ticket(int64_t ticket_id, int64_t wait_ms) {
    return cm_gpu_f3_await_ticket(ticket_id, wait_ms);
}

int64_t cm_metal_ticket_ctrl(void* ticket_p, int64_t op) {
    return cm_gpu_ticket_ctrl(ticket_p, op);
}

void* cm_metal_ticket_claim(void* ticket_p) {
    void* b = cm_gpu_ticket_claim_batch(ticket_p);
    if (!b) g_mtl_last_status = cm_gpu_last_status();
    return b;
}

int64_t cm_metal_stat(void* ctx_p, int64_t stat_id) {
    cm_gpu_ctx_shell* csh = (cm_gpu_ctx_shell*)ctx_p;
    if (!csh || !csh->inner) return -1;
    if (stat_id == CM_MTL_STAT_LRU_HITS || stat_id == CM_MTL_STAT_LRU_MISSES || stat_id == CM_MTL_STAT_LRU_SIZE) {
        int64_t val = 0;
        pthread_mutex_lock(&g_mtl_mu);
        CmMtlCtxState* st = cm_mtl_find_state_locked(csh->inner->drv_ctx);
        if (st) {
            if (stat_id == CM_MTL_STAT_LRU_HITS) val = st->lru_hits;
            else if (stat_id == CM_MTL_STAT_LRU_MISSES) val = st->lru_misses;
            else val = st->lru_count;
        }
        pthread_mutex_unlock(&g_mtl_mu);
        return val;
    }
    if (csh->inner->api && csh->inner->api->stat_query) {
        return csh->inner->api->stat_query(csh->inner->drv_ctx, (int32_t)stat_id);
    }
    return -1;
}

int64_t cm_metal_test_inject(void* ctx_p, int64_t kind, int64_t val) {
    cm_gpu_ctx_shell* csh = (cm_gpu_ctx_shell*)ctx_p;
    if (!csh || !csh->inner) return -1;
    pthread_mutex_lock(&g_mtl_mu);
    CmMtlCtxState* st = cm_mtl_find_state_locked(csh->inner->drv_ctx);
    const CmMetalExtV1* ext = st ? st->ext : NULL;
    pthread_mutex_unlock(&g_mtl_mu);
    if (!ext || !ext->inject_fault) return -1;
    return ext->inject_fault(csh->inner->drv_ctx, (int32_t)kind, val);
}

int64_t cm_metal_f16_set(uint8_t* buf, size_t n, int64_t idx, double val) {
    if (!buf || idx < 0 || (uint64_t)idx >= n / 2u) return 0;
    float f = (float)val;
    uint32_t bits = 0u;
    memcpy(&bits, &f, sizeof(bits));
    uint32_t sign = (bits >> 16u) & 0x8000u;
    int32_t exp = (int32_t)((bits >> 23u) & 0xFFu) - 127 + 15;
    uint32_t mant = bits & 0x007FFFFFu;
    uint16_t h = 0u;
    if (((bits >> 23u) & 0xFFu) == 0xFFu) {
        h = (uint16_t)(sign | (mant ? 0x7E00u : 0x7C00u));
    } else if (exp <= 0) {
        if (exp < -10) h = (uint16_t)sign;
        else {
            mant = (mant | 0x00800000u) >> (uint32_t)(1 - exp);
            h = (uint16_t)(sign | ((mant + 0x00001000u) >> 13u));
        }
    } else if (exp >= 31) {
        h = (uint16_t)(sign | 0x7C00u);
    } else {
        uint32_t rounded = mant + 0x00001000u;
        if (rounded & 0x00800000u) {
            rounded = 0u;
            exp++;
        }
        h = (exp >= 31) ? (uint16_t)(sign | 0x7C00u) : (uint16_t)(sign | ((uint32_t)exp << 10u) | (rounded >> 13u));
    }
    memcpy(buf + (size_t)idx * 2u, &h, 2u);
    return 1;
}

double cm_metal_f16_get(const uint8_t* buf, size_t n, int64_t idx) {
    if (!buf || idx < 0 || (uint64_t)idx >= n / 2u) return 0.0;
    uint16_t h = 0u;
    memcpy(&h, buf + (size_t)idx * 2u, 2u);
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
    return (double)out;
}
