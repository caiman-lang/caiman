/* C11 GPU/Engine provider vtable ABI & caiman bind probe header for std/tensor/gpu.cbind.toml. */
#ifndef CAIMAN_VENDOR_CM_GPU_ABI_H
#define CAIMAN_VENDOR_CM_GPU_ABI_H

#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>

#define CM_GPU_PROVIDER_ABI_V1 1u

#define CM_GPU_BACKEND_MOCK 0
#define CM_GPU_BACKEND_CUDA 1
#define CM_GPU_BACKEND_VULKAN 2
#define CM_GPU_BACKEND_METAL 3
#define CM_GPU_BACKEND_GGML 4
#define CM_GPU_BACKEND_VECIDX 5

#define CM_GPU_VRAM_FLAG_PRIVATE (1u << 0u)

#define CM_GPU_STAT_LIVE_CTX 1
#define CM_GPU_STAT_LIVE_VRAM 2
#define CM_GPU_STAT_ZEROIZE_CALLS 3
#define CM_GPU_STAT_CLASSIFIED_VERIFIED_ZERO 4
#define CM_GPU_STAT_CLASSIFIED_DIRTY 5
#define CM_GPU_STAT_CTX_SET_CURRENT 6
#define CM_GPU_STAT_FENCES_COMPLETED 7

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

typedef const CmGpuProviderV1* (*cm_gpu_provider_get_v1_fn)(void);

typedef struct CmBindGpuHandle {
    int32_t backend_id;
    int32_t device_id;
} CmBindGpuHandle;

static inline __attribute__((unused)) CmBindGpuHandle* cm_bind_gpu_probe_open(int32_t backend_id, int32_t device_id) {
    if (backend_id < 0 || backend_id > CM_GPU_BACKEND_VECIDX || device_id < 0) return NULL;
    CmBindGpuHandle* h = (CmBindGpuHandle*)calloc(1u, sizeof(CmBindGpuHandle));
    if (!h) return NULL;
    h->backend_id = backend_id;
    h->device_id = device_id;
    return h;
}

static inline __attribute__((unused)) void cm_bind_gpu_probe_close(CmBindGpuHandle* h) {
    free(h);
}

static inline __attribute__((unused)) CmGpuDeviceInfo cm_bind_gpu_device_info(CmBindGpuHandle* h) {
    CmGpuDeviceInfo info = { 1, 0, 0, 1 };
    if (h) {
        info.backend_id = h->backend_id;
        info.device_id = h->device_id;
    }
    return info;
}

static inline __attribute__((unused)) int32_t cm_bind_gpu_wait_noop(int64_t ticket_id) {
    return ticket_id >= 0 ? 0 : -1;
}

#endif /* CAIMAN_VENDOR_CM_GPU_ABI_H */
