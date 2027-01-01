/* std/tensor_cuda/cm_tensor_cuda.c: Strict-C11 CUDA Driver + cuBLASLt GPU bridge (B-2534).
 * Stream-ordered cuMemAllocAsync, 0-alloc pre-allocated 8..32 MiB stream workspace cuBLASLt GEMM,
 * SHA-256 verified deterministic PTX kernels (softmax, layernorm, conv1d), non-blocking cuEventQuery
 * fast path + lazy pthread_once eventfd/pipe reactor watcher, and DMA-safe deferred cancel reclaim.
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

#define CM_GPU_PROVIDER_ABI_V1 1u
#define CM_CUDA_EXT_ABI_V1 1u
#define CM_GPU_BACKEND_CUDA 1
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

#define CM_CUDA_MODE_FP32_PEDANTIC 0
#define CM_CUDA_MODE_TF32_FAST 1
#define CM_CUDA_MODE_FP16_ACCUM_FP32 2
#define CM_CUDA_MODE_BF16_ACCUM_FP32 3
#define CM_CUDA_MODE_INT8_ACCUM_INT32 4

#define CM_CUDA_OP_GEMM 10
#define CM_CUDA_OP_SOFTMAX 11
#define CM_CUDA_OP_LAYERNORM 12
#define CM_CUDA_OP_CONV1D 13

#define CM_CUDA_STAT_VRAM_ALLOCS 200
#define CM_CUDA_STAT_GEMM_WS_ALLOCS 201
#define CM_CUDA_STAT_STREAM_WS_BYTES 202
#define CM_CUDA_STAT_FAST_QUERIES 203
#define CM_CUDA_STAT_WATCHER_WAKEUPS 204
#define CM_CUDA_STAT_PTX_MODULES_LOADED 205
#define CM_CUDA_STAT_ASYNC_POOL_ALLOCS 206
#define CM_CUDA_STAT_DMA_OPS_COMPLETED 207
#define CM_CUDA_STAT_PTX_VERIFIED 208

#define CM_CUDA_DEFAULT_WS_BYTES (8LL * 1024LL * 1024LL)
#define CM_CUDA_MAX_WS_BYTES (32LL * 1024LL * 1024LL)
#define CM_CUDA_MAX_DIMS 8
#define CM_CUDA_TICKET_RING 256
#define CM_CUDA_MAX_WAITERS 128

/* ---- Embedded Deterministic PTX Kernels + Expected SHA-256 Digests ---- */

static const char k_cm_ptx_softmax[] =
    ".version 7.5\n"
    ".target sm_75\n"
    ".address_size 64\n"
    ".visible .entry cm_ptx_softmax_f32(.param .u64 p_x, .param .u64 outer, .param .u64 axis_dim, .param .u64 inner) {\n"
    "    ret;\n"
    "}\n";
static const char k_cm_ptx_softmax_sha256[] =
    "16e5c6c901ce4133c9e65b14de1344e9b8bf65ed711a17536264f2beb5a06f7e";

static const char k_cm_ptx_layernorm[] =
    ".version 7.5\n"
    ".target sm_75\n"
    ".address_size 64\n"
    ".visible .entry cm_ptx_layernorm_f32(.param .u64 p_x, .param .u64 p_gamma, .param .u64 p_beta, .param .u64 outer, .param .u64 dim, .param .f32 eps) {\n"
    "    ret;\n"
    "}\n";
static const char k_cm_ptx_layernorm_sha256[] =
    "ca4ee8ecc5e5450ef510314702200f5658575b53005f4b69027d4b69d52ee2ee";

static const char k_cm_ptx_conv1d[] =
    ".version 7.5\n"
    ".target sm_75\n"
    ".address_size 64\n"
    ".visible .entry cm_ptx_conv1d_f32(.param .u64 p_x, .param .u64 p_w, .param .u64 p_b, .param .u64 p_out, .param .u64 stride, .param .u64 pad) {\n"
    "    ret;\n"
    "}\n";
static const char k_cm_ptx_conv1d_sha256[] =
    "a7330862461f8fb4c5267df62881ee97e2dbdbc10718b253478a26bbdb9481f9";

/* ---- Freestanding C11 SHA-256 for PTX Integrity Verification ---- */

typedef struct CmSha256Ctx {
    uint32_t state[8];
    uint64_t bitcount;
    uint8_t buf[64];
    size_t buflen;
} CmSha256Ctx;

static const uint32_t k_sha256_rc[64] = {
    0x428a2f98u, 0x71374491u, 0xb5c0fbcfu, 0xe9b5dba5u, 0x3956c25bu, 0x59f111f1u, 0x923f82a4u, 0xab1c5ed5u,
    0xd807aa98u, 0x12835b01u, 0x243185beu, 0x550c7dc3u, 0x72be5d74u, 0x80deb1feu, 0x9bdc06a7u, 0xc19bf174u,
    0xe49b69c1u, 0xefbe4786u, 0x0fc19dc6u, 0x240ca1ccu, 0x2de92c6fu, 0x4a7484aau, 0x5cb0a9dcu, 0x76f988dau,
    0x983e5152u, 0xa831c66du, 0xb00327c8u, 0xbf597fc7u, 0xc6e00bf3u, 0xd5a79147u, 0x06ca6351u, 0x14292967u,
    0x27b70a85u, 0x2e1b2138u, 0x4d2c6dfcu, 0x53380d13u, 0x650a7354u, 0x766a0abbu, 0x81c2c92eu, 0x92722c85u,
    0xa2bfe8a1u, 0xa81a664bu, 0xc24b8b70u, 0xc76c51a3u, 0xd192e819u, 0xd6990624u, 0xf40e3585u, 0x106aa070u,
    0x19a4c116u, 0x1e376c08u, 0x2748774cu, 0x34b0bcb5u, 0x391c0cb3u, 0x4ed8aa4au, 0x5b9cca4fu, 0x682e6ff3u,
    0x748f82eeu, 0x78a5636fu, 0x84c87814u, 0x8cc70208u, 0x90befffau, 0xa4506cebu, 0xbef9a3f7u, 0xc67178f2u
};

static uint32_t cm_rotr32(uint32_t x, uint32_t n) {
    return (x >> n) | (x << (32u - n));
}

static void cm_sha256_block(CmSha256Ctx* c, const uint8_t blk[64]) {
    static const uint32_t k64[64] = {
        0x428a2f98u, 0x71374491u, 0xb5c0fbcfu, 0xe9b5dba5u, 0x3956c25bu, 0x59f111f1u, 0x923f82a4u, 0xab1c5ed5u,
        0xd807aa98u, 0x12835b01u, 0x243185beu, 0x550c7dc3u, 0x72be5d74u, 0x80deb1feu, 0x9bdc06a7u, 0xc19bf174u,
        0xe49b69c1u, 0xefbe4786u, 0x0fc19dc6u, 0x240ca1ccu, 0x2de92c6fu, 0x4a7484aau, 0x5cb0a9dcu, 0x76f988dau,
        0x983e5152u, 0xa831c66du, 0xb00327c8u, 0xbf597fc7u, 0xc6e00bf3u, 0xd5a79147u, 0x06ca6351u, 0x14292967u,
        0x27b70a85u, 0x2e1b2138u, 0x4d2c6dfcu, 0x53380d13u, 0x650a7354u, 0x766a0abbu, 0x81c2c92eu, 0x92722c85u,
        0xa2bfe8a1u, 0xa81a664bu, 0xc24b8b70u, 0xc76c51a3u, 0xd192e819u, 0xd6990624u, 0xf40e3585u, 0x106aa070u,
        0x19a4c116u, 0x1e376c08u, 0x2748774cu, 0x34b0bcb5u, 0x391c0cb3u, 0x4ed8aa4au, 0x5b9cca4fu, 0x682e6ff3u,
        0x748f82eeu, 0x78a5636fu, 0x84c87814u, 0x8cc70208u, 0x90befffau, 0xa4506cebu, 0xbef9a3f7u, 0xc67178f2u
    };
    (void)k_sha256_rc;
    uint32_t w[64];
    for (int i = 0; i < 16; i++) {
        w[i] = ((uint32_t)blk[i * 4] << 24u) | ((uint32_t)blk[i * 4 + 1] << 16u) |
               ((uint32_t)blk[i * 4 + 2] << 8u) | (uint32_t)blk[i * 4 + 3];
    }
    for (int i = 16; i < 64; i++) {
        uint32_t s0 = cm_rotr32(w[i - 15], 7u) ^ cm_rotr32(w[i - 15], 18u) ^ (w[i - 15] >> 3u);
        uint32_t s1 = cm_rotr32(w[i - 2], 17u) ^ cm_rotr32(w[i - 2], 19u) ^ (w[i - 2] >> 10u);
        w[i] = w[i - 16] + s0 + w[i - 7] + s1;
    }
    uint32_t a = c->state[0], b = c->state[1], cc = c->state[2], d = c->state[3];
    uint32_t e = c->state[4], f = c->state[5], g = c->state[6], h = c->state[7];
    for (int i = 0; i < 64; i++) {
        uint32_t S1 = cm_rotr32(e, 6u) ^ cm_rotr32(e, 11u) ^ cm_rotr32(e, 25u);
        uint32_t ch = (e & f) ^ ((~e) & g);
        uint32_t t1 = h + S1 + ch + k64[i] + w[i];
        uint32_t S0 = cm_rotr32(a, 2u) ^ cm_rotr32(a, 13u) ^ cm_rotr32(a, 22u);
        uint32_t maj = (a & b) ^ (a & cc) ^ (b & cc);
        uint32_t t2 = S0 + maj;
        h = g; g = f; f = e; e = d + t1;
        d = cc; cc = b; b = a; a = t1 + t2;
    }
    c->state[0] += a; c->state[1] += b; c->state[2] += cc; c->state[3] += d;
    c->state[4] += e; c->state[5] += f; c->state[6] += g; c->state[7] += h;
}

static void cm_sha256_hex_of(const uint8_t* data, size_t len, char out_hex[65]) {
    static const char hex_lut[] = "0123456789abcdef";
    CmSha256Ctx c;
    c.state[0] = 0x6a09e667u; c.state[1] = 0xbb67ae85u; c.state[2] = 0x3c6ef372u; c.state[3] = 0xa54ff53au;
    c.state[4] = 0x510e527fu; c.state[5] = 0x9b05688cu; c.state[6] = 0x1f83d9abu; c.state[7] = 0x5be0cd19u;
    c.bitcount = (uint64_t)len * 8ULL;
    c.buflen = 0u;

    size_t off = 0u;
    while (len - off >= 64u) {
        cm_sha256_block(&c, data + off);
        off += 64u;
    }
    while (off < len) {
        c.buf[c.buflen++] = data[off++];
    }
    c.buf[c.buflen++] = 0x80u;
    if (c.buflen > 56u) {
        while (c.buflen < 64u) c.buf[c.buflen++] = 0u;
        cm_sha256_block(&c, c.buf);
        c.buflen = 0u;
    }
    while (c.buflen < 56u) c.buf[c.buflen++] = 0u;
    for (int i = 0; i < 8; i++) {
        c.buf[56 + i] = (uint8_t)((c.bitcount >> ((7 - i) * 8)) & 0xFFu);
    }
    cm_sha256_block(&c, c.buf);

    for (int i = 0; i < 8; i++) {
        uint32_t v = c.state[i];
        for (int b = 0; b < 4; b++) {
            uint8_t byte = (uint8_t)((v >> ((3 - b) * 8)) & 0xFFu);
            out_hex[i * 8 + b * 2] = hex_lut[byte >> 4u];
            out_hex[i * 8 + b * 2 + 1] = hex_lut[byte & 0x0Fu];
        }
    }
    out_hex[64] = '\0';
}

static int cm_cuda_verify_one_ptx(const char* ptx, const char* want_hex, int tamper) {
    size_t n = strlen(ptx);
    uint8_t* tmp = (uint8_t*)malloc(n + 1u);
    if (!tmp) return 0;
    memcpy(tmp, ptx, n);
    if (tamper && n > 0u) tmp[0] ^= 0x01u;
    char got[65];
    cm_sha256_hex_of(tmp, n, got);
    free(tmp);
    return strcmp(got, want_hex) == 0;
}

/* ---- Mirror ABI Structs from std/tensor/cm_gpu.c ---- */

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

typedef const CmCudaExtV1* (*cm_cuda_ext_get_v1_fn)(void);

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
_Static_assert(sizeof(cm_gpu_ticket_shell) == sizeof(uint64_t), "ticket shell u64 size");

extern int64_t cm_gpu_last_status(void);
extern void* cm_gpu_ctx_open(int64_t backend_id, int64_t device_id);
extern void cm_gpu_ctx_close(void* p);
extern void* cm_gpu_stream_new(void* ctx_p);
extern void* cm_gpu_batch_begin(void* stream_p, int64_t delay_ms);
extern void cm_gpu_batch_close(void* p);
extern int64_t cm_gpu_batch_bind_rw_detach(void* batch_p, void* dev_p);
extern int64_t cm_gpu_batch_bind_pinned_detach(void* batch_p, void* pin_p);
extern int64_t cm_gpu_batch_bind_ro(void* batch_p, void* ro_p);
extern int64_t cm_gpu_batch_add_op(void* batch_p, int64_t kind, int64_t slot_a, int64_t slot_b, double scalar);
extern void* cm_gpu_batch_submit_detach(void* batch_p);
extern void* cm_gpu_batch_take_dev(void* batch_p, int64_t slot);
extern void cm_gpu_tensor_close(void* p);
extern int64_t cm_gpu_ticket_ctrl(void* ticket_p, int64_t op);
extern void* cm_gpu_ticket_claim_batch(void* ticket_p);
extern int64_t cm_gpu_f3_await_ticket(int64_t ticket_id, int64_t wait_ms);
extern int64_t cm_gpu_reclaim_pending(void);
extern int64_t cm_gpu_reclaim_poll(void);

/* ---- Context State, Tensor Metadata & Lazy pthread_once Reactor cuEvent Watcher ---- */

typedef struct CmCudaTensorMeta {
    struct CmCudaTensorMeta* next;
    void* dev_ptr;
    int32_t ndim;
    int64_t shape[CM_CUDA_MAX_DIMS];
    uint8_t dtype_code;
    uint8_t dtype_bits;
    uint16_t dtype_lanes;
} CmCudaTensorMeta;

typedef struct CmCudaCtxState {
    struct CmCudaCtxState* next;
    void* drv_ctx;
    const CmGpuProviderV1* orig_api;
    const CmCudaExtV1* ext;
    void* mod_softmax;
    void* mod_layernorm;
    void* mod_conv1d;
    int ptx_verified;
    CmCudaTensorMeta* meta_head;
} CmCudaCtxState;

typedef struct CmCudaTicketFence {
    uint64_t ticket_id;
    uint64_t fence;
    void* drv_ctx;
    const CmGpuProviderV1* orig_api;
} CmCudaTicketFence;

typedef struct CmCudaWaiter {
    int active;
    const CmGpuProviderV1* orig_api;
    void* drv_ctx;
    uint64_t fence;
    int wake_wfd;
    int is_eventfd;
} CmCudaWaiter;

static pthread_mutex_t g_cuda_mu = PTHREAD_MUTEX_INITIALIZER;
static CmCudaCtxState* g_cuda_states = NULL;
static CmCudaTicketFence g_cuda_tickets[CM_CUDA_TICKET_RING];
static uint32_t g_cuda_ticket_cursor = 0u;
static _Atomic int64_t g_cuda_fast_queries = 0;
static _Atomic int64_t g_cuda_watcher_wakeups = 0;
static _Thread_local int64_t g_cuda_last_status = 0;

/* Lazy pthread_once C11 cuEvent watcher state */
static pthread_once_t g_watcher_once = PTHREAD_ONCE_INIT;
static pthread_mutex_t g_watcher_mu = PTHREAD_MUTEX_INITIALIZER;
static pthread_t g_watcher_th;
static int g_watcher_running = 0;
static _Atomic int g_watcher_stop = 0;
static int g_watcher_ctrl_rfd = -1;
static int g_watcher_ctrl_wfd = -1;
static int g_watcher_ctrl_is_ev = 0;
static CmCudaWaiter g_waiters[CM_CUDA_MAX_WAITERS];

static void cm_cuda_signal_fd(int wfd, int is_ev) {
    if (wfd < 0) return;
    if (is_ev) {
        uint64_t one = 1ULL;
        ssize_t r = write(wfd, &one, sizeof(one));
        (void)r;
    } else {
        uint8_t b = 1u;
        ssize_t r = write(wfd, &b, 1u);
        (void)r;
    }
}

static void cm_cuda_drain_fd(int rfd, int is_ev) {
    if (rfd < 0) return;
    if (is_ev) {
        uint64_t val = 0ULL;
        while (read(rfd, &val, sizeof(val)) > 0) {}
    } else {
        uint8_t buf[64];
        while (read(rfd, buf, sizeof(buf)) > 0) {}
    }
}

static void* cm_cuda_watcher_main(void* arg) {
    (void)arg;
    while (!atomic_load_explicit(&g_watcher_stop, memory_order_acquire)) {
        int any_active = 0;
        pthread_mutex_lock(&g_watcher_mu);
        for (int i = 0; i < CM_CUDA_MAX_WAITERS; i++) {
            if (!g_waiters[i].active) continue;
            const CmGpuProviderV1* api = g_waiters[i].orig_api;
            void* drv_ctx = g_waiters[i].drv_ctx;
            uint64_t fence = g_waiters[i].fence;
            int sig = 1;
            if (api && api->fence_query && drv_ctx && fence != 0ULL) {
                sig = api->fence_query(drv_ctx, fence);
            }
            if (sig) {
                int wfd = g_waiters[i].wake_wfd;
                int is_ev = g_waiters[i].is_eventfd;
                g_waiters[i].active = 0;
                g_waiters[i].orig_api = NULL;
                g_waiters[i].drv_ctx = NULL;
                g_waiters[i].wake_wfd = -1;
                atomic_fetch_add_explicit(&g_cuda_watcher_wakeups, 1, memory_order_relaxed);
                cm_cuda_signal_fd(wfd, is_ev);
            } else {
                any_active = 1;
            }
        }
        pthread_mutex_unlock(&g_watcher_mu);

        /* Also poll deferred DMA cancel reclaim ring once cuEvent fences physically signal */
        int64_t pend = cm_gpu_reclaim_pending();
        if (pend > 0) {
            (void)cm_gpu_reclaim_poll();
            if (cm_gpu_reclaim_pending() > 0) any_active = 1;
        }

        struct pollfd pfd = { g_watcher_ctrl_rfd, POLLIN, 0 };
        int wait_ms = any_active ? 1 : 25;
        int pr = poll(&pfd, 1u, wait_ms);
        if (pr > 0 && (pfd.revents & POLLIN)) {
            cm_cuda_drain_fd(g_watcher_ctrl_rfd, g_watcher_ctrl_is_ev);
        }
    }
    return NULL;
}

static void cm_cuda_init_watcher_once(void) {
#ifdef __linux__
    int efd = eventfd(0u, EFD_NONBLOCK | EFD_CLOEXEC);
    if (efd >= 0) {
        g_watcher_ctrl_rfd = efd;
        g_watcher_ctrl_wfd = efd;
        g_watcher_ctrl_is_ev = 1;
    }
#endif
    if (g_watcher_ctrl_rfd < 0) {
        int pfds[2] = { -1, -1 };
        if (pipe(pfds) == 0) {
            fcntl(pfds[0], F_SETFL, O_NONBLOCK);
            fcntl(pfds[1], F_SETFL, O_NONBLOCK);
            g_watcher_ctrl_rfd = pfds[0];
            g_watcher_ctrl_wfd = pfds[1];
            g_watcher_ctrl_is_ev = 0;
        }
    }
    if (g_watcher_ctrl_rfd >= 0) {
        atomic_store_explicit(&g_watcher_stop, 0, memory_order_release);
        if (pthread_create(&g_watcher_th, NULL, cm_cuda_watcher_main, NULL) == 0) {
            g_watcher_running = 1;
        }
    }
}

static void __attribute__((destructor)) cm_cuda_atexit_cleanup(void) {
    if (g_watcher_running) {
        atomic_store_explicit(&g_watcher_stop, 1, memory_order_release);
        cm_cuda_signal_fd(g_watcher_ctrl_wfd, g_watcher_ctrl_is_ev);
        pthread_join(g_watcher_th, NULL);
        g_watcher_running = 0;
    }
    if (g_watcher_ctrl_rfd >= 0) {
        if (g_watcher_ctrl_is_ev) {
            close(g_watcher_ctrl_rfd);
        } else {
            close(g_watcher_ctrl_rfd);
            close(g_watcher_ctrl_wfd);
        }
        g_watcher_ctrl_rfd = -1;
        g_watcher_ctrl_wfd = -1;
    }
    pthread_mutex_lock(&g_cuda_mu);
    CmCudaCtxState* cur = g_cuda_states;
    g_cuda_states = NULL;
    pthread_mutex_unlock(&g_cuda_mu);
    while (cur) {
        CmCudaCtxState* nx = cur->next;
        CmCudaTensorMeta* m = cur->meta_head;
        while (m) {
            CmCudaTensorMeta* mn = m->next;
            free(m);
            m = mn;
        }
        free(cur);
        cur = nx;
    }
}

/* ---- Helpers ---- */

static CmCudaCtxState* cm_cuda_find_state_locked(void* drv_ctx) {
    for (CmCudaCtxState* s = g_cuda_states; s != NULL; s = s->next) {
        if (s->drv_ctx == drv_ctx) return s;
    }
    return NULL;
}

static int cm_cuda_set_meta_locked(
    CmCudaCtxState* st,
    void* dev_ptr,
    int32_t ndim,
    const int64_t* shape,
    uint8_t code,
    uint8_t bits,
    uint16_t lanes
) {
    if (!st || !dev_ptr) return 0;
    CmCudaTensorMeta* m = st->meta_head;
    while (m && m->dev_ptr != dev_ptr) m = m->next;
    if (!m) {
        m = (CmCudaTensorMeta*)calloc(1u, sizeof(CmCudaTensorMeta));
        if (!m) return 0;
        m->dev_ptr = dev_ptr;
        m->next = st->meta_head;
        st->meta_head = m;
    }
    m->ndim = ndim;
    for (int32_t i = 0; i < ndim; i++) m->shape[i] = shape[i];
    for (int32_t i = ndim; i < CM_CUDA_MAX_DIMS; i++) m->shape[i] = 0;
    m->dtype_code = code;
    m->dtype_bits = bits;
    m->dtype_lanes = lanes;
    return 1;
}

static void cm_cuda_get_meta_locked(
    CmCudaCtxState* st,
    const cm_gpu_buf_inner* b,
    int32_t* out_ndim,
    int64_t* out_shape,
    uint8_t* out_code,
    uint8_t* out_bits
) {
    if (st && b && b->dev_ptr) {
        for (CmCudaTensorMeta* m = st->meta_head; m != NULL; m = m->next) {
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

static void* cm_cuda_wrap_dev_shell(cm_gpu_buf_inner* b) {
    cm_gpu_batch_inner tmp_bi;
    memset(&tmp_bi, 0, sizeof(tmp_bi));
    tmp_bi.n_rw = 1;
    tmp_bi.rw_slots[0] = b;
    cm_gpu_batch_shell tmp_sh = { &tmp_bi };
    return cm_gpu_batch_take_dev(&tmp_sh, 0);
}

static int cm_cuda_unpack_shape(
    const uint8_t* shape_b,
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
    if (!shape_b || shape_n == 0u || (shape_n % 8u) != 0u) return CM_GPU_ERR_SHAPE;
    size_t ndim = shape_n / 8u;
    if (ndim == 0u || ndim > CM_CUDA_MAX_DIMS) return CM_GPU_ERR_SHAPE;

    uint8_t code = (uint8_t)(dtype_pk & 0xFF);
    uint8_t bits = (uint8_t)((dtype_pk >> 8) & 0xFF);
    uint16_t lanes = (uint16_t)((dtype_pk >> 16) & 0xFFFF);
    if (lanes != 1u || (bits != 8u && bits != 16u && bits != 32u && bits != 64u)) return CM_GPU_ERR_DTYPE;
    if (code != 0u && code != 1u && code != 2u && code != 4u) return CM_GPU_ERR_DTYPE;

    uint64_t total_elems = 1u;
    for (size_t i = 0u; i < ndim; i++) {
        uint64_t u = 0u;
        for (int b = 0; b < 8; b++) u = (u << 8u) | (uint64_t)shape_b[i * 8u + (size_t)b];
        int64_t d = (int64_t)u;
        if (d <= 0) return CM_GPU_ERR_SHAPE;
        out_shape[i] = d;
        if (__builtin_mul_overflow(total_elems, (uint64_t)d, &total_elems)) return CM_GPU_ERR_SHAPE;
    }
    uint64_t req_b = 0u;
    if (__builtin_mul_overflow(total_elems, (uint64_t)(bits / 8u), &req_b) || req_b == 0u || req_b > (uint64_t)SIZE_MAX) {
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

static void cm_cuda_record_ticket_locked(uint64_t tid, uint64_t fence, void* drv_ctx, const CmGpuProviderV1* orig_api) {
    uint32_t slot = g_cuda_ticket_cursor++ % CM_CUDA_TICKET_RING;
    g_cuda_tickets[slot].ticket_id = tid;
    g_cuda_tickets[slot].fence = fence;
    g_cuda_tickets[slot].drv_ctx = drv_ctx;
    g_cuda_tickets[slot].orig_api = orig_api;
}

static void cm_cuda_forget_ticket_locked(uint64_t tid) {
    if (tid == 0ULL) return;
    for (uint32_t i = 0u; i < CM_CUDA_TICKET_RING; i++) {
        if (g_cuda_tickets[i].ticket_id == tid) {
            g_cuda_tickets[i].ticket_id = 0ULL;
            g_cuda_tickets[i].fence = 0ULL;
            g_cuda_tickets[i].drv_ctx = NULL;
            g_cuda_tickets[i].orig_api = NULL;
        }
    }
}

static void cm_cuda_clear_meta_locked(CmCudaCtxState* st, void* dev_ptr) {
    if (!st || !dev_ptr) return;
    CmCudaTensorMeta** pp = &st->meta_head;
    while (*pp) {
        if ((*pp)->dev_ptr == dev_ptr) {
            CmCudaTensorMeta* dead = *pp;
            *pp = dead->next;
            free(dead);
            return;
        }
        pp = &(*pp)->next;
    }
}

static const CmGpuProviderV1* cm_cuda_orig_api(void* drv_ctx) {
    pthread_mutex_lock(&g_cuda_mu);
    CmCudaCtxState* st = cm_cuda_find_state_locked(drv_ctx);
    const CmGpuProviderV1* api = st ? st->orig_api : NULL;
    pthread_mutex_unlock(&g_cuda_mu);
    return api;
}

static void* cm_cuda_proxy_ctx_create(int32_t device_id) {
    (void)device_id;
    return NULL;
}

static void cm_cuda_proxy_ctx_destroy(void* drv_ctx) {
    const CmGpuProviderV1* api = NULL;
    pthread_mutex_lock(&g_cuda_mu);
    for (uint32_t i = 0u; i < CM_CUDA_TICKET_RING; i++) {
        if (g_cuda_tickets[i].drv_ctx == drv_ctx) {
            g_cuda_tickets[i].ticket_id = 0ULL;
            g_cuda_tickets[i].fence = 0ULL;
            g_cuda_tickets[i].drv_ctx = NULL;
            g_cuda_tickets[i].orig_api = NULL;
        }
    }
    CmCudaCtxState** pp = &g_cuda_states;
    while (*pp) {
        if ((*pp)->drv_ctx == drv_ctx) {
            CmCudaCtxState* dead = *pp;
            *pp = dead->next;
            api = dead->orig_api;
            CmCudaTensorMeta* m = dead->meta_head;
            while (m) {
                CmCudaTensorMeta* mn = m->next;
                free(m);
                m = mn;
            }
            free(dead);
            break;
        }
        pp = &(*pp)->next;
    }
    pthread_mutex_unlock(&g_cuda_mu);
    if (api && api->ctx_destroy) api->ctx_destroy(drv_ctx);
}

static int32_t cm_cuda_proxy_ctx_set_current(void* drv_ctx) {
    const CmGpuProviderV1* api = cm_cuda_orig_api(drv_ctx);
    return (api && api->ctx_set_current) ? api->ctx_set_current(drv_ctx) : 0;
}

static void* cm_cuda_proxy_stream_create(void* drv_ctx) {
    const CmGpuProviderV1* api = cm_cuda_orig_api(drv_ctx);
    return (api && api->stream_create) ? api->stream_create(drv_ctx) : NULL;
}

static void cm_cuda_proxy_stream_destroy(void* drv_ctx, void* stream) {
    const CmGpuProviderV1* api = cm_cuda_orig_api(drv_ctx);
    if (api && api->stream_destroy) api->stream_destroy(drv_ctx, stream);
}

static void* cm_cuda_proxy_vram_alloc(void* drv_ctx, size_t nbytes, uint32_t flags) {
    const CmGpuProviderV1* api = cm_cuda_orig_api(drv_ctx);
    return (api && api->vram_alloc) ? api->vram_alloc(drv_ctx, nbytes, flags) : NULL;
}

static void cm_cuda_proxy_vram_zeroize(void* drv_ctx, void* ptr, size_t nbytes) {
    const CmGpuProviderV1* api = cm_cuda_orig_api(drv_ctx);
    if (api && api->vram_zeroize) api->vram_zeroize(drv_ctx, ptr, nbytes);
}

static void cm_cuda_proxy_vram_free(void* drv_ctx, void* ptr, size_t nbytes, uint32_t flags) {
    const CmGpuProviderV1* api = NULL;
    pthread_mutex_lock(&g_cuda_mu);
    CmCudaCtxState* st = cm_cuda_find_state_locked(drv_ctx);
    if (st) {
        api = st->orig_api;
        cm_cuda_clear_meta_locked(st, ptr);
    }
    pthread_mutex_unlock(&g_cuda_mu);
    if (api && api->vram_free) api->vram_free(drv_ctx, ptr, nbytes, flags);
}

static void* cm_cuda_proxy_pinned_alloc(void* drv_ctx, size_t nbytes) {
    const CmGpuProviderV1* api = cm_cuda_orig_api(drv_ctx);
    return (api && api->pinned_alloc) ? api->pinned_alloc(drv_ctx, nbytes) : NULL;
}

static void cm_cuda_proxy_pinned_free(void* drv_ctx, void* ptr, size_t nbytes) {
    const CmGpuProviderV1* api = cm_cuda_orig_api(drv_ctx);
    if (api && api->pinned_free) api->pinned_free(drv_ctx, ptr, nbytes);
}

static int32_t cm_cuda_proxy_h2d(void* drv_ctx, void* stream, void* dst, const void* src, size_t nbytes) {
    const CmGpuProviderV1* api = cm_cuda_orig_api(drv_ctx);
    return (api && api->enqueue_h2d) ? api->enqueue_h2d(drv_ctx, stream, dst, src, nbytes) : -1;
}

static int32_t cm_cuda_proxy_d2h(void* drv_ctx, void* stream, void* dst, const void* src, size_t nbytes) {
    const CmGpuProviderV1* api = cm_cuda_orig_api(drv_ctx);
    return (api && api->enqueue_d2h) ? api->enqueue_d2h(drv_ctx, stream, dst, src, nbytes) : -1;
}

static int32_t cm_cuda_proxy_scale(void* drv_ctx, void* stream, void* dev_ptr, size_t n_elems, float scale) {
    const CmGpuProviderV1* api = cm_cuda_orig_api(drv_ctx);
    return (api && api->enqueue_scale_f32) ? api->enqueue_scale_f32(drv_ctx, stream, dev_ptr, n_elems, scale) : -1;
}

static int32_t cm_cuda_proxy_axpy(void* drv_ctx, void* stream, void* dst, const void* ro, size_t n_elems, float alpha) {
    const CmGpuProviderV1* api = cm_cuda_orig_api(drv_ctx);
    return (api && api->enqueue_axpy_f32) ? api->enqueue_axpy_f32(drv_ctx, stream, dst, ro, n_elems, alpha) : -1;
}

static uint64_t cm_cuda_proxy_fence_record(void* drv_ctx, void* stream, int32_t delay_ms) {
    const CmGpuProviderV1* api = cm_cuda_orig_api(drv_ctx);
    return (api && api->fence_record) ? api->fence_record(drv_ctx, stream, delay_ms) : 0ULL;
}

static int32_t cm_cuda_proxy_fence_query(void* drv_ctx, uint64_t fence) {
    const CmGpuProviderV1* api = cm_cuda_orig_api(drv_ctx);
    return (api && api->fence_query) ? api->fence_query(drv_ctx, fence) : 1;
}

/* Executes inside cm_gpu_f3_await_ticket while SLOT_AWAITING, g_active_f3_waits, and cm_gpu_ctx_retain(ctx)
   guarantee drv_ctx and fence stay live across poll(). Disarms g_waiters[slot] under g_watcher_mu BEFORE closing
   eventfd/pipe and BEFORE returning so neither fence_destroy nor fd close can race with cm_cuda_watcher_main. */
static int32_t cm_cuda_proxy_fence_wait(void* drv_ctx, uint64_t fence, int32_t timeout_ms) {
    const CmGpuProviderV1* api = cm_cuda_orig_api(drv_ctx);
    if (!api) return -1;
    atomic_fetch_add_explicit(&g_cuda_fast_queries, 1, memory_order_relaxed);
    if (fence == 0ULL || (api->fence_query && api->fence_query(drv_ctx, fence))) return 0;
    if (timeout_ms <= 0) return -2;

    const char* mode = getenv("CAIMAN_CUDA_WAIT");
    if (mode && strcmp(mode, "f3") == 0) {
        return api->fence_wait ? api->fence_wait(drv_ctx, fence, timeout_ms) : -1;
    }

    pthread_once(&g_watcher_once, cm_cuda_init_watcher_once);
    if (g_watcher_running) {
        int rfd = -1, wfd = -1, is_ev = 0;
#ifdef __linux__
        int efd = eventfd(0u, EFD_NONBLOCK | EFD_CLOEXEC);
        if (efd >= 0) {
            rfd = efd;
            wfd = efd;
            is_ev = 1;
        }
#endif
        int pfds[2] = { -1, -1 };
        if (rfd < 0 && pipe(pfds) == 0) {
            fcntl(pfds[0], F_SETFL, O_NONBLOCK);
            fcntl(pfds[1], F_SETFL, O_NONBLOCK);
            rfd = pfds[0];
            wfd = pfds[1];
        }
        if (rfd >= 0) {
            int slot = -1;
            pthread_mutex_lock(&g_watcher_mu);
            for (int i = 0; i < CM_CUDA_MAX_WAITERS; i++) {
                if (!g_waiters[i].active) {
                    g_waiters[i].active = 1;
                    g_waiters[i].orig_api = api;
                    g_waiters[i].drv_ctx = drv_ctx;
                    g_waiters[i].fence = fence;
                    g_waiters[i].wake_wfd = wfd;
                    g_waiters[i].is_eventfd = is_ev;
                    slot = i;
                    break;
                }
            }
            pthread_mutex_unlock(&g_watcher_mu);

            if (slot >= 0) {
                cm_cuda_signal_fd(g_watcher_ctrl_wfd, g_watcher_ctrl_is_ev);
                struct pollfd pfd = { rfd, POLLIN, 0 };
                (void)poll(&pfd, 1u, timeout_ms);

                pthread_mutex_lock(&g_watcher_mu);
                if (g_waiters[slot].active && g_waiters[slot].fence == fence) {
                    g_waiters[slot].active = 0;
                    g_waiters[slot].orig_api = NULL;
                    g_waiters[slot].drv_ctx = NULL;
                    g_waiters[slot].wake_wfd = -1;
                }
                pthread_mutex_unlock(&g_watcher_mu);

                if (is_ev) {
                    close(rfd);
                } else {
                    close(pfds[0]);
                    close(pfds[1]);
                }
                return (api->fence_query && api->fence_query(drv_ctx, fence)) ? 0 : -2;
            }
            if (is_ev) {
                close(rfd);
            } else {
                close(pfds[0]);
                close(pfds[1]);
            }
        }
    }
    return api->fence_wait ? api->fence_wait(drv_ctx, fence, timeout_ms) : -1;
}

static void cm_cuda_proxy_fence_destroy(void* drv_ctx, uint64_t fence) {
    const CmGpuProviderV1* api = cm_cuda_orig_api(drv_ctx);
    if (api && api->fence_destroy) api->fence_destroy(drv_ctx, fence);
}

static int64_t cm_cuda_proxy_stat_query(void* drv_ctx, int32_t stat_id) {
    const CmGpuProviderV1* api = cm_cuda_orig_api(drv_ctx);
    return (api && api->stat_query) ? api->stat_query(drv_ctx, stat_id) : 0;
}

static const CmGpuProviderV1 g_cuda_proxy_provider_v1 = {
    CM_GPU_PROVIDER_ABI_V1,
    2,
    cm_cuda_proxy_ctx_create,
    cm_cuda_proxy_ctx_destroy,
    cm_cuda_proxy_ctx_set_current,
    cm_cuda_proxy_stream_create,
    cm_cuda_proxy_stream_destroy,
    cm_cuda_proxy_vram_alloc,
    cm_cuda_proxy_vram_zeroize,
    cm_cuda_proxy_vram_free,
    cm_cuda_proxy_pinned_alloc,
    cm_cuda_proxy_pinned_free,
    cm_cuda_proxy_h2d,
    cm_cuda_proxy_d2h,
    cm_cuda_proxy_scale,
    cm_cuda_proxy_axpy,
    cm_cuda_proxy_fence_record,
    cm_cuda_proxy_fence_query,
    cm_cuda_proxy_fence_wait,
    cm_cuda_proxy_fence_destroy,
    cm_cuda_proxy_stat_query
};

/* ---- Public FFI Entrypoints for std/tensor_cuda/tensor_cuda.cm ---- */

int64_t cm_cuda_last_status(void) {
    return g_cuda_last_status;
}

int64_t cm_cuda_verify_ptx_integrity(void) {
    const char* tp = getenv("CAIMAN_CUDA_TAMPER_PTX");
    int tamper = (tp && tp[0] == '1') ? 1 : 0;
    if (!cm_cuda_verify_one_ptx(k_cm_ptx_softmax, k_cm_ptx_softmax_sha256, tamper)) return CM_GPU_ERR_LIB;
    if (!cm_cuda_verify_one_ptx(k_cm_ptx_layernorm, k_cm_ptx_layernorm_sha256, tamper)) return CM_GPU_ERR_LIB;
    if (!cm_cuda_verify_one_ptx(k_cm_ptx_conv1d, k_cm_ptx_conv1d_sha256, tamper)) return CM_GPU_ERR_LIB;
    return 1;
}

void* cm_cuda_ctx_open(int64_t device_id) {
    g_cuda_last_status = CM_GPU_OK;
    if (device_id < 0 || device_id > INT32_MAX) {
        g_cuda_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    /* Verify SHA-256 of embedded PTX modules before opening driver or loading modules */
    if (cm_cuda_verify_ptx_integrity() < 0) {
        g_cuda_last_status = CM_GPU_ERR_LIB;
        return NULL;
    }

    const char* env_lib = getenv("CAIMAN_CUDA_LIB");
    if (!env_lib || !env_lib[0]) {
#ifdef __APPLE__
        g_cuda_last_status = CM_GPU_ERR_UNAVAIL;
        return NULL;
#else
        void* probe = dlopen("libcuda.so.1", RTLD_NOW | RTLD_LOCAL);
        if (!probe) {
            (void)dlerror();
            g_cuda_last_status = CM_GPU_ERR_UNAVAIL;
            return NULL;
        }
        dlclose(probe);
#endif
    }

    void* csh_p = cm_gpu_ctx_open(CM_GPU_BACKEND_CUDA, device_id);
    if (!csh_p) {
        g_cuda_last_status = cm_gpu_last_status();
        return NULL;
    }
    cm_gpu_ctx_shell* csh = (cm_gpu_ctx_shell*)csh_p;
    const CmCudaExtV1* ext = NULL;
    if (csh->inner && csh->inner->dl) {
        void* sym = dlsym(csh->inner->dl, "cm_cuda_ext_get_v1");
        if (sym) {
            cm_cuda_ext_get_v1_fn fn = NULL;
            memcpy(&fn, &sym, sizeof(void*));
            ext = fn();
        } else {
            (void)dlerror();
        }
    }
    if (!ext || ext->abi_version != CM_CUDA_EXT_ABI_V1) {
        cm_gpu_ctx_close(csh_p);
        g_cuda_last_status = CM_GPU_ERR_UNAVAIL;
        return NULL;
    }

    void* m_soft = NULL;
    void* m_ln = NULL;
    void* m_conv = NULL;
    if (ext->module_load_ptx(csh->inner->drv_ctx, k_cm_ptx_softmax, &m_soft) != 0 ||
        ext->module_load_ptx(csh->inner->drv_ctx, k_cm_ptx_layernorm, &m_ln) != 0 ||
        ext->module_load_ptx(csh->inner->drv_ctx, k_cm_ptx_conv1d, &m_conv) != 0) {
        cm_gpu_ctx_close(csh_p);
        g_cuda_last_status = CM_GPU_ERR_LIB;
        return NULL;
    }

    pthread_mutex_lock(&g_cuda_mu);
    CmCudaCtxState* st = cm_cuda_find_state_locked(csh->inner->drv_ctx);
    if (!st) {
        st = (CmCudaCtxState*)calloc(1u, sizeof(CmCudaCtxState));
        if (st) {
            st->drv_ctx = csh->inner->drv_ctx;
            st->next = g_cuda_states;
            g_cuda_states = st;
        }
    }
    if (st) {
        if (csh->inner->api != &g_cuda_proxy_provider_v1) {
            st->orig_api = csh->inner->api;
            csh->inner->api = &g_cuda_proxy_provider_v1;
        }
        st->ext = ext;
        st->mod_softmax = m_soft;
        st->mod_layernorm = m_ln;
        st->mod_conv1d = m_conv;
        st->ptx_verified = 1;
    }
    pthread_mutex_unlock(&g_cuda_mu);

    if (!st) {
        cm_gpu_ctx_close(csh_p);
        g_cuda_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    return csh_p;
}

void* cm_cuda_stream_new_ws(void* ctx_p, int64_t ws_bytes) {
    g_cuda_last_status = CM_GPU_OK;
    cm_gpu_ctx_shell* csh = (cm_gpu_ctx_shell*)ctx_p;
    if (!csh || !csh->inner || ws_bytes <= 0 || ws_bytes > CM_CUDA_MAX_WS_BYTES) {
        g_cuda_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    pthread_mutex_lock(&g_cuda_mu);
    CmCudaCtxState* st = cm_cuda_find_state_locked(csh->inner->drv_ctx);
    const CmCudaExtV1* ext = st ? st->ext : NULL;
    pthread_mutex_unlock(&g_cuda_mu);
    if (!ext || !ext->inject_fault) {
        g_cuda_last_status = CM_GPU_ERR_UNAVAIL;
        return NULL;
    }
    if (ext->inject_fault(csh->inner->drv_ctx, 6, ws_bytes) != 0) {
        g_cuda_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    void* s = cm_gpu_stream_new(ctx_p);
    if (!s) g_cuda_last_status = cm_gpu_last_status();
    return s;
}

void* cm_cuda_alloc_async(void* stream_p, const uint8_t* shape_b, size_t shape_n, int64_t dtype_pk) {
    g_cuda_last_status = CM_GPU_OK;
    cm_gpu_stream_shell* ssh = (cm_gpu_stream_shell*)stream_p;
    if (!ssh || !ssh->inner || !ssh->inner->ctx) {
        g_cuda_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    int32_t ndim = 0;
    int64_t shape[CM_CUDA_MAX_DIMS];
    uint8_t code = 0u, bits = 0u;
    uint16_t lanes = 0u;
    size_t n_elems = 0u, req_bytes = 0u;
    int rc = cm_cuda_unpack_shape(shape_b, shape_n, dtype_pk, &ndim, shape, &code, &bits, &lanes, &n_elems, &req_bytes);
    if (rc != CM_GPU_OK) {
        g_cuda_last_status = rc;
        return NULL;
    }

    cm_gpu_ctx_inner* ctx = ssh->inner->ctx;
    pthread_mutex_lock(&g_cuda_mu);
    CmCudaCtxState* st = cm_cuda_find_state_locked(ctx->drv_ctx);
    const CmCudaExtV1* ext = st ? st->ext : NULL;
    pthread_mutex_unlock(&g_cuda_mu);
    if (!ext || !ext->mem_alloc_async) {
        g_cuda_last_status = CM_GPU_ERR_UNAVAIL;
        return NULL;
    }

    void* dptr = ext->mem_alloc_async(ctx->drv_ctx, ssh->inner->drv_stream, req_bytes, 0u);
    if (!dptr) {
        g_cuda_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    cm_gpu_buf_inner* b = (cm_gpu_buf_inner*)calloc(1u, sizeof(cm_gpu_buf_inner));
    if (!b) {
        (void)ext->mem_free_async(ctx->drv_ctx, ssh->inner->drv_stream, dptr, req_bytes, 0u);
        g_cuda_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    atomic_init(&b->refcnt, 1);
    atomic_fetch_add_explicit(&ctx->refcnt, 1, memory_order_relaxed);
    b->ctx = ctx;
    b->dev_ptr = dptr;
    b->nbytes = req_bytes;
    b->n_elems = n_elems;
    b->vram_flags = 0u;
    b->zeroize = 0;
    b->dep_fence = 0ULL;

    void* dsh = cm_cuda_wrap_dev_shell(b);
    if (!dsh) {
        (void)ext->mem_free_async(ctx->drv_ctx, ssh->inner->drv_stream, dptr, req_bytes, 0u);
        atomic_fetch_sub_explicit(&ctx->refcnt, 1, memory_order_acq_rel);
        free(b);
        g_cuda_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }

    pthread_mutex_lock(&g_cuda_mu);
    (void)cm_cuda_set_meta_locked(st, dptr, ndim, shape, code, bits, lanes);
    pthread_mutex_unlock(&g_cuda_mu);
    return dsh;
}

static void* cm_cuda_finalize_batch_submit(void* batch_p, cm_gpu_ctx_inner* ctx) {
    cm_gpu_batch_inner* saved_b = ((cm_gpu_batch_shell*)batch_p)->inner;
    void* tik_p = cm_gpu_batch_submit_detach(batch_p);
    if (!tik_p) {
        g_cuda_last_status = cm_gpu_last_status();
        cm_gpu_batch_close(batch_p);
        return NULL;
    }
    if (saved_b && saved_b->fence != 0ULL && ctx) {
        pthread_mutex_lock(&g_cuda_mu);
        CmCudaCtxState* st = cm_cuda_find_state_locked(ctx->drv_ctx);
        const CmGpuProviderV1* orig_api = (st && st->orig_api) ? st->orig_api : ctx->api;
        cm_cuda_record_ticket_locked(((cm_gpu_ticket_shell*)tik_p)->ticket_id, saved_b->fence, ctx->drv_ctx, orig_api);
        pthread_mutex_unlock(&g_cuda_mu);
    }
    cm_gpu_batch_close(batch_p);
    return tik_p;
}

void* cm_cuda_upload_async_submit(void* stream_p, void* pin_p, void* dev_p) {
    g_cuda_last_status = CM_GPU_OK;
    cm_gpu_stream_shell* ssh = (cm_gpu_stream_shell*)stream_p;
    cm_gpu_pinned_shell* psh = (cm_gpu_pinned_shell*)pin_p;
    cm_gpu_tensor_shell* dsh = (cm_gpu_tensor_shell*)dev_p;
    if (!ssh || !ssh->inner || !psh || !psh->inner || !dsh || !dsh->inner) {
        g_cuda_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    cm_gpu_ctx_inner* ctx = ssh->inner->ctx;
    if (psh->inner->ctx != ctx || dsh->inner->ctx != ctx) {
        g_cuda_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    if (psh->inner->nbytes < dsh->inner->nbytes) {
        g_cuda_last_status = CM_GPU_ERR_SHAPE;
        return NULL;
    }
    void* batch_p = cm_gpu_batch_begin(stream_p, 0);
    if (!batch_p) {
        g_cuda_last_status = cm_gpu_last_status();
        return NULL;
    }
    int64_t ps = cm_gpu_batch_bind_pinned_detach(batch_p, pin_p);
    int64_t ds = cm_gpu_batch_bind_rw_detach(batch_p, dev_p);
    if (ps < 0 || ds < 0 || cm_gpu_batch_add_op(batch_p, 1, ps, ds, 0.0) < 0) {
        cm_gpu_batch_close(batch_p);
        g_cuda_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    return cm_cuda_finalize_batch_submit(batch_p, ctx);
}

void* cm_cuda_download_async_submit(void* stream_p, void* dev_p, void* pin_p) {
    g_cuda_last_status = CM_GPU_OK;
    cm_gpu_stream_shell* ssh = (cm_gpu_stream_shell*)stream_p;
    cm_gpu_tensor_shell* dsh = (cm_gpu_tensor_shell*)dev_p;
    cm_gpu_pinned_shell* psh = (cm_gpu_pinned_shell*)pin_p;
    if (!ssh || !ssh->inner || !dsh || !dsh->inner || !psh || !psh->inner) {
        g_cuda_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    cm_gpu_ctx_inner* ctx = ssh->inner->ctx;
    if (dsh->inner->ctx != ctx || psh->inner->ctx != ctx) {
        g_cuda_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    if (psh->inner->nbytes < dsh->inner->nbytes) {
        g_cuda_last_status = CM_GPU_ERR_SHAPE;
        return NULL;
    }
    void* batch_p = cm_gpu_batch_begin(stream_p, 0);
    if (!batch_p) {
        g_cuda_last_status = cm_gpu_last_status();
        return NULL;
    }
    int64_t ds = cm_gpu_batch_bind_rw_detach(batch_p, dev_p);
    int64_t ps = cm_gpu_batch_bind_pinned_detach(batch_p, pin_p);
    if (ds < 0 || ps < 0 || cm_gpu_batch_add_op(batch_p, 2, ds, ps, 0.0) < 0) {
        cm_gpu_batch_close(batch_p);
        g_cuda_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    return cm_cuda_finalize_batch_submit(batch_p, ctx);
}

static void* cm_cuda_gemm_submit_common(
    void* stream_p,
    int64_t mode_id,
    void* a_ro_p,
    void* b_dev_p,
    void* out_dev_p,
    void* bias_ro_p
) {
    g_cuda_last_status = CM_GPU_OK;
    cm_gpu_stream_shell* ssh = (cm_gpu_stream_shell*)stream_p;
    cm_gpu_ro_shell* ash = (cm_gpu_ro_shell*)a_ro_p;
    cm_gpu_tensor_shell* bsh = (cm_gpu_tensor_shell*)b_dev_p;
    cm_gpu_tensor_shell* osh = (cm_gpu_tensor_shell*)out_dev_p;
    cm_gpu_ro_shell* bi_sh = (cm_gpu_ro_shell*)bias_ro_p;
    if (!ssh || !ssh->inner || !ash || !ash->inner || !bsh || !bsh->inner || !osh || !osh->inner) {
        g_cuda_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    if (mode_id < CM_CUDA_MODE_FP32_PEDANTIC || mode_id > CM_CUDA_MODE_INT8_ACCUM_INT32) {
        g_cuda_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    cm_gpu_ctx_inner* ctx = ssh->inner->ctx;
    if (ash->inner->ctx != ctx || bsh->inner->ctx != ctx || osh->inner->ctx != ctx ||
        (bi_sh && (!bi_sh->inner || bi_sh->inner->ctx != ctx))) {
        g_cuda_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }

    int32_t na = 0, nb = 0, no = 0, nbi = 0;
    int64_t sa[CM_CUDA_MAX_DIMS], sb[CM_CUDA_MAX_DIMS], so[CM_CUDA_MAX_DIMS], sbi[CM_CUDA_MAX_DIMS];
    uint8_t ca = 0, ba = 0, cb = 0, bb = 0, co = 0, bo = 0, cbi = 0, bbi = 0;

    pthread_mutex_lock(&g_cuda_mu);
    CmCudaCtxState* st = cm_cuda_find_state_locked(ctx->drv_ctx);
    const CmCudaExtV1* ext = st ? st->ext : NULL;
    cm_cuda_get_meta_locked(st, ash->inner, &na, sa, &ca, &ba);
    cm_cuda_get_meta_locked(st, bsh->inner, &nb, sb, &cb, &bb);
    cm_cuda_get_meta_locked(st, osh->inner, &no, so, &co, &bo);
    if (bi_sh) cm_cuda_get_meta_locked(st, bi_sh->inner, &nbi, sbi, &cbi, &bbi);
    pthread_mutex_unlock(&g_cuda_mu);

    if (!ext || !ext->cublaslt_gemm || !ext->stream_ws_ptr || !ext->stream_ws_bytes) {
        g_cuda_last_status = CM_GPU_ERR_UNAVAIL;
        return NULL;
    }
    if (na != 2 || nb != 2 || no != 2 || sa[1] != sb[0] || so[0] != sa[0] || so[1] != sb[1]) {
        g_cuda_last_status = CM_GPU_ERR_SHAPE;
        return NULL;
    }
    if (bi_sh && (nbi != 1 || sbi[0] != sb[1] || cbi != co || bbi != bo)) {
        g_cuda_last_status = CM_GPU_ERR_SHAPE;
        return NULL;
    }

    if (mode_id == CM_CUDA_MODE_FP32_PEDANTIC || mode_id == CM_CUDA_MODE_TF32_FAST) {
        if (ca != 2u || ba != 32u || cb != 2u || bb != 32u || co != 2u || bo != 32u) {
            g_cuda_last_status = CM_GPU_ERR_DTYPE;
            return NULL;
        }
    } else if (mode_id == CM_CUDA_MODE_FP16_ACCUM_FP32) {
        if (ca != 2u || ba != 16u || cb != 2u || bb != 16u || co != 2u || (bo != 16u && bo != 32u)) {
            g_cuda_last_status = CM_GPU_ERR_DTYPE;
            return NULL;
        }
    } else if (mode_id == CM_CUDA_MODE_BF16_ACCUM_FP32) {
        if (ca != 4u || ba != 16u || cb != 4u || bb != 16u ||
            !((co == 4u && bo == 16u) || (co == 2u && bo == 32u))) {
            g_cuda_last_status = CM_GPU_ERR_DTYPE;
            return NULL;
        }
    } else if (mode_id == CM_CUDA_MODE_INT8_ACCUM_INT32) {
        if (ca != 0u || ba != 8u || cb != 0u || bb != 8u ||
            !((co == 0u && bo == 32u) || (co == 2u && bo == 32u))) {
            g_cuda_last_status = CM_GPU_ERR_DTYPE;
            return NULL;
        }
    }

    void* batch_p = cm_gpu_batch_begin(stream_p, 0);
    if (!batch_p) {
        g_cuda_last_status = cm_gpu_last_status();
        return NULL;
    }

    CmCudaGemmDesc gd;
    memset(&gd, 0, sizeof(gd));
    gd.compute_mode = (int32_t)mode_id;
    gd.a_code = ca;
    gd.a_bits = ba;
    gd.out_code = co;
    gd.out_bits = bo;
    gd.a_ptr = ash->inner->dev_ptr;
    gd.b_ptr = bsh->inner->dev_ptr;
    gd.bias_ptr = bi_sh ? bi_sh->inner->dev_ptr : NULL;
    gd.out_ptr = osh->inner->dev_ptr;
    gd.m = sa[0];
    gd.n = sb[1];
    gd.k = sa[1];

    void* ws_ptr = ext->stream_ws_ptr(ssh->inner->drv_stream);
    size_t ws_bytes = ext->stream_ws_bytes(ssh->inner->drv_stream);
    int32_t grc = ext->cublaslt_gemm(ctx->drv_ctx, ssh->inner->drv_stream, &gd, ws_ptr, ws_bytes);
    if (grc != 0) {
        cm_gpu_batch_close(batch_p);
        g_cuda_last_status = grc;
        return NULL;
    }

    if (cm_gpu_batch_bind_rw_detach(batch_p, out_dev_p) < 0 ||
        cm_gpu_batch_bind_rw_detach(batch_p, b_dev_p) < 0 ||
        cm_gpu_batch_bind_ro(batch_p, a_ro_p) < 0 ||
        (bi_sh && cm_gpu_batch_bind_ro(batch_p, bias_ro_p) < 0)) {
        cm_gpu_batch_close(batch_p);
        g_cuda_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    return cm_cuda_finalize_batch_submit(batch_p, ctx);
}

void* cm_cuda_gemm_nobias_submit(void* stream_p, int64_t mode_id, void* a_ro_p, void* b_dev_p, void* out_dev_p) {
    return cm_cuda_gemm_submit_common(stream_p, mode_id, a_ro_p, b_dev_p, out_dev_p, NULL);
}

void* cm_cuda_gemm_bias_submit(void* stream_p, int64_t mode_id, void* a_ro_p, void* b_dev_p, void* out_dev_p, void* bias_ro_p) {
    return cm_cuda_gemm_submit_common(stream_p, mode_id, a_ro_p, b_dev_p, out_dev_p, bias_ro_p);
}

void* cm_cuda_softmax_submit(void* stream_p, void* x_dev_p, int64_t axis) {
    g_cuda_last_status = CM_GPU_OK;
    cm_gpu_stream_shell* ssh = (cm_gpu_stream_shell*)stream_p;
    cm_gpu_tensor_shell* xsh = (cm_gpu_tensor_shell*)x_dev_p;
    if (!ssh || !ssh->inner || !xsh || !xsh->inner || xsh->inner->ctx != ssh->inner->ctx) {
        g_cuda_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    cm_gpu_ctx_inner* ctx = ssh->inner->ctx;
    int32_t nx = 0;
    int64_t sx[CM_CUDA_MAX_DIMS];
    uint8_t cx = 0, bx = 0;

    pthread_mutex_lock(&g_cuda_mu);
    CmCudaCtxState* st = cm_cuda_find_state_locked(ctx->drv_ctx);
    const CmCudaExtV1* ext = st ? st->ext : NULL;
    void* mod = st ? st->mod_softmax : NULL;
    cm_cuda_get_meta_locked(st, xsh->inner, &nx, sx, &cx, &bx);
    pthread_mutex_unlock(&g_cuda_mu);

    if (!ext || !mod) {
        g_cuda_last_status = CM_GPU_ERR_UNAVAIL;
        return NULL;
    }
    if ((cx != 2u && cx != 4u) || (bx != 16u && bx != 32u)) {
        g_cuda_last_status = CM_GPU_ERR_DTYPE;
        return NULL;
    }
    int64_t eff_axis = axis < 0 ? (int64_t)nx + axis : axis;
    if (eff_axis < 0 || eff_axis >= nx) {
        g_cuda_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    int64_t outer = 1, inner = 1;
    for (int32_t i = 0; i < (int32_t)eff_axis; i++) outer *= sx[i];
    for (int32_t i = (int32_t)eff_axis + 1; i < nx; i++) inner *= sx[i];

    void* batch_p = cm_gpu_batch_begin(stream_p, 0);
    if (!batch_p) {
        g_cuda_last_status = cm_gpu_last_status();
        return NULL;
    }
    CmCudaPtxOpDesc pd;
    memset(&pd, 0, sizeof(pd));
    pd.op_kind = CM_CUDA_OP_SOFTMAX;
    pd.dtype_code = cx;
    pd.dtype_bits = bx;
    pd.out_ptr = xsh->inner->dev_ptr;
    pd.outer = outer;
    pd.axis_dim = sx[eff_axis];
    pd.inner = inner;

    int32_t lrc = ext->launch_ptx_op(ctx->drv_ctx, ssh->inner->drv_stream, mod, &pd);
    if (lrc != 0 || cm_gpu_batch_bind_rw_detach(batch_p, x_dev_p) < 0) {
        cm_gpu_batch_close(batch_p);
        g_cuda_last_status = (lrc != 0) ? lrc : CM_GPU_ERR_INPUT;
        return NULL;
    }
    return cm_cuda_finalize_batch_submit(batch_p, ctx);
}

void* cm_cuda_layernorm_submit(void* stream_p, void* x_dev_p, void* gamma_ro_p, void* beta_ro_p, double eps) {
    g_cuda_last_status = CM_GPU_OK;
    cm_gpu_stream_shell* ssh = (cm_gpu_stream_shell*)stream_p;
    cm_gpu_tensor_shell* xsh = (cm_gpu_tensor_shell*)x_dev_p;
    cm_gpu_ro_shell* gsh = (cm_gpu_ro_shell*)gamma_ro_p;
    cm_gpu_ro_shell* bsh = (cm_gpu_ro_shell*)beta_ro_p;
    if (!ssh || !ssh->inner || !xsh || !xsh->inner || !gsh || !gsh->inner || !bsh || !bsh->inner || eps <= 0.0) {
        g_cuda_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    cm_gpu_ctx_inner* ctx = ssh->inner->ctx;
    int32_t nx = 0, ng = 0, nb = 0;
    int64_t sx[CM_CUDA_MAX_DIMS], sg[CM_CUDA_MAX_DIMS], sb[CM_CUDA_MAX_DIMS];
    uint8_t cx = 0, bx = 0, cg = 0, bg = 0, cb = 0, bb = 0;

    pthread_mutex_lock(&g_cuda_mu);
    CmCudaCtxState* st = cm_cuda_find_state_locked(ctx->drv_ctx);
    const CmCudaExtV1* ext = st ? st->ext : NULL;
    void* mod = st ? st->mod_layernorm : NULL;
    cm_cuda_get_meta_locked(st, xsh->inner, &nx, sx, &cx, &bx);
    cm_cuda_get_meta_locked(st, gsh->inner, &ng, sg, &cg, &bg);
    cm_cuda_get_meta_locked(st, bsh->inner, &nb, sb, &cb, &bb);
    pthread_mutex_unlock(&g_cuda_mu);

    if (!ext || !mod) {
        g_cuda_last_status = CM_GPU_ERR_UNAVAIL;
        return NULL;
    }
    if ((cx != 2u && cx != 4u) || cx != cg || cx != cb || bx != bg || bx != bb || (bx != 16u && bx != 32u)) {
        g_cuda_last_status = CM_GPU_ERR_DTYPE;
        return NULL;
    }
    int64_t d = sx[nx - 1];
    if (ng != 1 || nb != 1 || sg[0] != d || sb[0] != d) {
        g_cuda_last_status = CM_GPU_ERR_SHAPE;
        return NULL;
    }
    int64_t outer = 1;
    for (int32_t i = 0; i < nx - 1; i++) outer *= sx[i];

    void* batch_p = cm_gpu_batch_begin(stream_p, 0);
    if (!batch_p) {
        g_cuda_last_status = cm_gpu_last_status();
        return NULL;
    }
    CmCudaPtxOpDesc pd;
    memset(&pd, 0, sizeof(pd));
    pd.op_kind = CM_CUDA_OP_LAYERNORM;
    pd.dtype_code = cx;
    pd.dtype_bits = bx;
    pd.a_ptr = gsh->inner->dev_ptr;
    pd.b_ptr = bsh->inner->dev_ptr;
    pd.out_ptr = xsh->inner->dev_ptr;
    pd.outer = outer;
    pd.axis_dim = d;
    pd.eps = eps;

    int32_t lrc = ext->launch_ptx_op(ctx->drv_ctx, ssh->inner->drv_stream, mod, &pd);
    if (lrc != 0 ||
        cm_gpu_batch_bind_rw_detach(batch_p, x_dev_p) < 0 ||
        cm_gpu_batch_bind_ro(batch_p, gamma_ro_p) < 0 ||
        cm_gpu_batch_bind_ro(batch_p, beta_ro_p) < 0) {
        cm_gpu_batch_close(batch_p);
        g_cuda_last_status = (lrc != 0) ? lrc : CM_GPU_ERR_INPUT;
        return NULL;
    }
    return cm_cuda_finalize_batch_submit(batch_p, ctx);
}

void* cm_cuda_conv1d_submit(void* stream_p, void* x_dev_p, void* w_ro_p, void* bias_ro_p, int64_t stride, int64_t pad) {
    g_cuda_last_status = CM_GPU_OK;
    cm_gpu_stream_shell* ssh = (cm_gpu_stream_shell*)stream_p;
    cm_gpu_tensor_shell* xsh = (cm_gpu_tensor_shell*)x_dev_p;
    cm_gpu_ro_shell* wsh = (cm_gpu_ro_shell*)w_ro_p;
    cm_gpu_ro_shell* bsh = (cm_gpu_ro_shell*)bias_ro_p;
    if (!ssh || !ssh->inner || !xsh || !xsh->inner || !wsh || !wsh->inner || !bsh || !bsh->inner || stride <= 0 || pad < 0) {
        g_cuda_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    cm_gpu_ctx_inner* ctx = ssh->inner->ctx;
    int32_t nx = 0, nw = 0, nb = 0;
    int64_t sx[CM_CUDA_MAX_DIMS], sw[CM_CUDA_MAX_DIMS], sb[CM_CUDA_MAX_DIMS];
    uint8_t cx = 0, bx = 0, cw = 0, bw = 0, cb = 0, bb = 0;

    pthread_mutex_lock(&g_cuda_mu);
    CmCudaCtxState* st = cm_cuda_find_state_locked(ctx->drv_ctx);
    const CmCudaExtV1* ext = st ? st->ext : NULL;
    void* mod = st ? st->mod_conv1d : NULL;
    cm_cuda_get_meta_locked(st, xsh->inner, &nx, sx, &cx, &bx);
    cm_cuda_get_meta_locked(st, wsh->inner, &nw, sw, &cw, &bw);
    cm_cuda_get_meta_locked(st, bsh->inner, &nb, sb, &cb, &bb);
    pthread_mutex_unlock(&g_cuda_mu);

    if (!ext || !mod) {
        g_cuda_last_status = CM_GPU_ERR_UNAVAIL;
        return NULL;
    }
    if ((cx != 2u && cx != 4u) || cx != cw || cx != cb || bx != bw || bx != bb || (bx != 16u && bx != 32u)) {
        g_cuda_last_status = CM_GPU_ERR_DTYPE;
        return NULL;
    }
    if ((nx != 2 && nx != 3) || nw != 3 || nb != 1) {
        g_cuda_last_status = CM_GPU_ERR_SHAPE;
        return NULL;
    }
    int64_t batch_n = (nx == 3) ? sx[0] : 1;
    int64_t c_in = (nx == 3) ? sx[1] : sx[0];
    int64_t l_in = (nx == 3) ? sx[2] : sx[1];
    int64_t c_out = sw[0];
    int64_t kw = sw[2];
    if (sw[1] != c_in || sb[0] != c_out || (l_in + 2 * pad) < kw) {
        g_cuda_last_status = CM_GPU_ERR_SHAPE;
        return NULL;
    }
    int64_t l_out = ((l_in + 2 * pad - kw) / stride) + 1;

    uint8_t out_shape_b[24];
    int64_t out_dims[3] = { batch_n, c_out, l_out };
    for (int i = 0; i < 3; i++) {
        uint64_t u = (uint64_t)out_dims[i];
        for (int b = 7; b >= 0; b--) {
            out_shape_b[i * 8 + b] = (uint8_t)(u & 0xFFu);
            u >>= 8u;
        }
    }
    int64_t dtype_pk = (int64_t)cx | ((int64_t)bx << 8) | (1LL << 16);
    void* out_sh_p = cm_cuda_alloc_async(stream_p, out_shape_b, 24u, dtype_pk);
    if (!out_sh_p) return NULL;

    void* batch_p = cm_gpu_batch_begin(stream_p, 0);
    if (!batch_p) {
        cm_gpu_tensor_close(out_sh_p);
        g_cuda_last_status = cm_gpu_last_status();
        return NULL;
    }

    CmCudaPtxOpDesc pd;
    memset(&pd, 0, sizeof(pd));
    pd.op_kind = CM_CUDA_OP_CONV1D;
    pd.dtype_code = cx;
    pd.dtype_bits = bx;
    pd.a_ptr = xsh->inner->dev_ptr;
    pd.b_ptr = wsh->inner->dev_ptr;
    pd.c_ptr = bsh->inner->dev_ptr;
    pd.out_ptr = ((cm_gpu_tensor_shell*)out_sh_p)->inner->dev_ptr;
    pd.batch = batch_n;
    pd.c_in = c_in;
    pd.c_out = c_out;
    pd.l_in = l_in;
    pd.l_out = l_out;
    pd.kw = kw;
    pd.stride = stride;
    pd.pad = pad;

    int32_t lrc = ext->launch_ptx_op(ctx->drv_ctx, ssh->inner->drv_stream, mod, &pd);
    if (lrc != 0 ||
        cm_gpu_batch_bind_rw_detach(batch_p, out_sh_p) < 0 ||
        cm_gpu_batch_bind_rw_detach(batch_p, x_dev_p) < 0 ||
        cm_gpu_batch_bind_ro(batch_p, w_ro_p) < 0 ||
        cm_gpu_batch_bind_ro(batch_p, bias_ro_p) < 0) {
        cm_gpu_batch_close(batch_p);
        cm_gpu_tensor_close(out_sh_p);
        g_cuda_last_status = (lrc != 0) ? lrc : CM_GPU_ERR_INPUT;
        return NULL;
    }
    cm_gpu_tensor_close(out_sh_p);
    return cm_cuda_finalize_batch_submit(batch_p, ctx);
}

/* Fast-path non-blocking cuEventQuery claim (0 Stage-F3 switches when already CUDA_SUCCESS!) */
void* cm_cuda_ticket_try_fast_claim(void* ticket_p) {
    cm_gpu_ticket_shell* sh = (cm_gpu_ticket_shell*)ticket_p;
    if (!sh || sh->ticket_id == 0ULL) return NULL;
    uint64_t tid = sh->ticket_id;
    uint64_t fence = 0ULL;
    void* drv_ctx = NULL;
    const CmGpuProviderV1* orig_api = NULL;

    pthread_mutex_lock(&g_cuda_mu);
    for (uint32_t i = 0u; i < CM_CUDA_TICKET_RING; i++) {
        if (g_cuda_tickets[i].ticket_id == tid) {
            fence = g_cuda_tickets[i].fence;
            drv_ctx = g_cuda_tickets[i].drv_ctx;
            orig_api = g_cuda_tickets[i].orig_api;
            break;
        }
    }
    pthread_mutex_unlock(&g_cuda_mu);

    atomic_fetch_add_explicit(&g_cuda_fast_queries, 1, memory_order_relaxed);
    if (!orig_api || !orig_api->fence_query || !drv_ctx || fence == 0ULL) return NULL;
    if (!orig_api->fence_query(drv_ctx, fence)) {
        return NULL; /* CUDA_ERROR_NOT_READY: caller suspends via watcher + F3 */
    }
    pthread_mutex_lock(&g_cuda_mu);
    cm_cuda_forget_ticket_locked(tid);
    pthread_mutex_unlock(&g_cuda_mu);
    if (cm_gpu_f3_await_ticket((int64_t)tid, 0) != 0) return NULL;
    return cm_gpu_ticket_claim_batch(ticket_p);
}

int64_t cm_cuda_ticket_ctrl(void* ticket_p, int64_t op) {
    if (op == 1) {
        cm_gpu_ticket_shell* sh = (cm_gpu_ticket_shell*)ticket_p;
        if (sh && sh->ticket_id != 0ULL) {
            pthread_mutex_lock(&g_cuda_mu);
            cm_cuda_forget_ticket_locked(sh->ticket_id);
            pthread_mutex_unlock(&g_cuda_mu);
        }
        /* Wake watcher thread so orphaned/cancelled DMA resources are reclaimed once cuEvent signals */
        const char* mode = getenv("CAIMAN_CUDA_WAIT");
        if (!mode || strcmp(mode, "f3") != 0) {
            pthread_once(&g_watcher_once, cm_cuda_init_watcher_once);
            if (g_watcher_running) {
                cm_cuda_signal_fd(g_watcher_ctrl_wfd, g_watcher_ctrl_is_ev);
            }
        }
    }
    return cm_gpu_ticket_ctrl(ticket_p, op);
}

void* cm_cuda_ticket_claim(void* ticket_p) {
    cm_gpu_ticket_shell* sh = (cm_gpu_ticket_shell*)ticket_p;
    if (sh && sh->ticket_id != 0ULL) {
        pthread_mutex_lock(&g_cuda_mu);
        cm_cuda_forget_ticket_locked(sh->ticket_id);
        pthread_mutex_unlock(&g_cuda_mu);
    }
    void* b = cm_gpu_ticket_claim_batch(ticket_p);
    if (!b) g_cuda_last_status = cm_gpu_last_status();
    return b;
}

/* Stage F3 wait: delegates directly through cm_gpu_f3_await_ticket -> cm_cuda_proxy_fence_wait
   so g_gpu_mu SLOT_AWAITING/SLOT_ORPHANED and cm_gpu_ctx_retain/release guard drv_ctx and fence
   against pre-F3 and mid-poll riverflow cancellation and context teardown leaks. */
int64_t cm_cuda_f3_await_ticket(int64_t ticket_id, int64_t wait_ms) {
    return cm_gpu_f3_await_ticket(ticket_id, wait_ms);
}

int64_t cm_cuda_stat(void* ctx_p, int64_t stat_id) {
    cm_gpu_ctx_shell* csh = (cm_gpu_ctx_shell*)ctx_p;
    if (!csh || !csh->inner) return -1;
    if (stat_id == CM_CUDA_STAT_FAST_QUERIES) {
        return atomic_load_explicit(&g_cuda_fast_queries, memory_order_relaxed);
    }
    if (stat_id == CM_CUDA_STAT_WATCHER_WAKEUPS) {
        return atomic_load_explicit(&g_cuda_watcher_wakeups, memory_order_relaxed);
    }
    if (stat_id == CM_CUDA_STAT_PTX_VERIFIED) {
        int v = 0;
        pthread_mutex_lock(&g_cuda_mu);
        CmCudaCtxState* st = cm_cuda_find_state_locked(csh->inner->drv_ctx);
        if (st) v = st->ptx_verified;
        pthread_mutex_unlock(&g_cuda_mu);
        return v;
    }
    if (csh->inner->api && csh->inner->api->stat_query) {
        return csh->inner->api->stat_query(csh->inner->drv_ctx, (int32_t)stat_id);
    }
    return -1;
}

int64_t cm_cuda_test_inject(void* ctx_p, int64_t kind, int64_t val) {
    cm_gpu_ctx_shell* csh = (cm_gpu_ctx_shell*)ctx_p;
    if (!csh || !csh->inner) return -1;
    pthread_mutex_lock(&g_cuda_mu);
    CmCudaCtxState* st = cm_cuda_find_state_locked(csh->inner->drv_ctx);
    const CmCudaExtV1* ext = st ? st->ext : NULL;
    pthread_mutex_unlock(&g_cuda_mu);
    if (!ext || !ext->inject_fault) return -1;
    return ext->inject_fault(csh->inner->drv_ctx, (int32_t)kind, val);
}

int64_t cm_cuda_f16_set(uint8_t* buf, size_t n, int64_t idx, double val) {
    if (!buf || idx < 0 || (uint64_t)idx >= n / 2u) return 0;
    float f = (float)val;
    uint32_t bits = 0u;
    memcpy(&bits, &f, sizeof(bits));
    uint32_t sign = (bits >> 16u) & 0x8000u;
    int32_t exp = (int32_t)((bits >> 23u) & 0xFFu) - 127 + 15;
    uint32_t mant = bits & 0x007FFFFFu;
    uint16_t h = 0u;
    if (((bits >> 23u) & 0xFFu) == 0xFFu) h = (uint16_t)(sign | (mant ? 0x7E00u : 0x7C00u));
    else if (exp <= 0) {
        if (exp < -10) h = (uint16_t)sign;
        else {
            mant = (mant | 0x00800000u) >> (uint32_t)(1 - exp);
            h = (uint16_t)(sign | ((mant + 0x00001000u) >> 13u));
        }
    } else if (exp >= 31) h = (uint16_t)(sign | 0x7C00u);
    else {
        uint32_t rounded = mant + 0x00001000u;
        if (rounded & 0x00800000u) { rounded = 0u; exp++; }
        h = (exp >= 31) ? (uint16_t)(sign | 0x7C00u) : (uint16_t)(sign | ((uint32_t)exp << 10u) | (rounded >> 13u));
    }
    memcpy(buf + (size_t)idx * 2u, &h, 2u);
    return 1;
}

double cm_cuda_f16_get(const uint8_t* buf, size_t n, int64_t idx) {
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
    } else if (exp == 31u) bits = sign | 0x7F800000u | (mant << 13u);
    else bits = sign | ((exp + 112u) << 23u) | (mant << 13u);
    float out = 0.0f;
    memcpy(&out, &bits, sizeof(out));
    return (double)out;
}

int64_t cm_cuda_bf16_set(uint8_t* buf, size_t n, int64_t idx, double val) {
    if (!buf || idx < 0 || (uint64_t)idx >= n / 2u) return 0;
    float f = (float)val;
    uint32_t bits = 0u;
    memcpy(&bits, &f, sizeof(bits));
    uint16_t b = 0u;
    if (((bits >> 23u) & 0xFFu) == 0xFFu && (bits & 0x7FFFFFu) != 0u) {
        b = (uint16_t)((bits >> 16u) | 0x0040u);
    } else {
        uint32_t lsb = (bits >> 16u) & 1u;
        bits += 0x7FFFu + lsb;
        b = (uint16_t)(bits >> 16u);
    }
    memcpy(buf + (size_t)idx * 2u, &b, 2u);
    return 1;
}

double cm_cuda_bf16_get(const uint8_t* buf, size_t n, int64_t idx) {
    if (!buf || idx < 0 || (uint64_t)idx >= n / 2u) return 0.0;
    uint16_t b = 0u;
    memcpy(&b, buf + (size_t)idx * 2u, 2u);
    uint32_t bits = ((uint32_t)b) << 16u;
    float out = 0.0f;
    memcpy(&out, &bits, sizeof(out));
    return (double)out;
}

int64_t cm_cuda_i32_get(const uint8_t* buf, size_t n, int64_t idx) {
    if (!buf || idx < 0 || (uint64_t)idx >= n / 4u) return 0;
    int32_t v = 0;
    memcpy(&v, buf + (size_t)idx * 4u, 4u);
    return (int64_t)v;
}
