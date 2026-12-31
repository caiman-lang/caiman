/* std/tensor/cm_gpu.c: Compile-time VRAM safety runtime, POSIX dlopen GPU/engine provider adapter,
 * atomic parent context refcounting, O(1) non-blocking closes: + deferred-reclaim queue,
 * Stage F3 blocking fence wait + timeout/cancel orphan reclamation, and ClassifiedDeviceTensor scrubbing.
 */
#ifndef _POSIX_C_SOURCE
#define _POSIX_C_SOURCE 200809L
#endif
#ifdef __APPLE__
#ifndef _DARWIN_C_SOURCE
#define _DARWIN_C_SOURCE
#endif
#endif

#include "vendor/cm_gpu_abi.h"
#include "vendor/cm_tensor_buf.h"
#include "vendor/dlpack.h"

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
#include <time.h>
#include <unistd.h>

_Static_assert(CM_GPU_PROVIDER_ABI_V1 == 1u, "GPU provider ABI v1");
_Static_assert(sizeof(CmGpuDeviceInfo) == 16, "CmGpuDeviceInfo size must be 16");
_Static_assert(offsetof(CmGpuDeviceInfo, device_type) == 0, "CmGpuDeviceInfo.device_type offset");
_Static_assert(offsetof(CmGpuDeviceInfo, device_id) == 4, "CmGpuDeviceInfo.device_id offset");
_Static_assert(offsetof(CmGpuDeviceInfo, backend_id) == 8, "CmGpuDeviceInfo.backend_id offset");
_Static_assert(offsetof(CmGpuDeviceInfo, supports_private_vram) == 12, "CmGpuDeviceInfo.supports_private_vram offset");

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
#define CM_GPU_ERR_CRASH (-11)
#define CM_GPU_ERR_AUDIT (-12)
#define CM_GPU_ERR_INPUT (-13)

#define CM_GPU_MAX_TICKETS 256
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
    uint32_t vram_flags; /* CM_GPU_VRAM_FLAG_PRIVATE for ClassifiedDeviceTensor */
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
    int kind; /* 1 = H2D, 2 = D2H, 3 = SCALE_F32, 4 = AXPY_F32 */
    int slot_a;
    int slot_b;
    float scalar;
} cm_gpu_op;

typedef struct cm_gpu_batch_inner {
    cm_gpu_ctx_inner* ctx;
    cm_gpu_stream_inner* stream; /* atomic-RC retained stream */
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

/* Stage-F2 outer handle shells (support linear own shell-detach cleanly) */
typedef struct { cm_gpu_ctx_inner* inner; } cm_gpu_ctx_shell;
typedef struct { cm_gpu_stream_inner* inner; } cm_gpu_stream_shell;
typedef struct { cm_gpu_buf_inner* inner; } cm_gpu_tensor_shell;
typedef struct { cm_gpu_buf_inner* inner; } cm_gpu_ro_shell;
typedef struct { cm_gpu_pinned_inner* inner; } cm_gpu_pinned_shell;
typedef struct { cm_gpu_batch_inner* inner; } cm_gpu_batch_shell;
typedef struct { uint64_t ticket_id; } cm_gpu_ticket_shell;
typedef struct { cm_gpu_buf_inner* inner; } cm_gpu_classified_shell;

enum {
    SLOT_FREE = 0,
    SLOT_SUBMITTED = 1,
    SLOT_AWAITING = 2,
    SLOT_COMPLETED = 3,
    SLOT_ORPHANED = 4
};

typedef struct cm_gpu_ticket_slot {
    uint64_t gen_id;
    int state;
    cm_gpu_batch_inner* batch;
    int32_t wait_rc;
} cm_gpu_ticket_slot;

enum {
    RECLAIM_VRAM = 1,
    RECLAIM_PINNED = 2,
    RECLAIM_STREAM = 3,
    RECLAIM_FENCE = 4,
    RECLAIM_BUF_REF = 5,
    RECLAIM_STREAM_REF = 6,
    RECLAIM_HOST_STAGE = 7
};

typedef struct cm_gpu_reclaim_node {
    struct cm_gpu_reclaim_node* next;
    cm_gpu_ctx_inner* ctx;
    int kind;
    void* ptr;
    size_t nbytes;
    uint32_t vram_flags;
    int zeroize;
    uint64_t fence;
    int owns_fence;
} cm_gpu_reclaim_node;

static pthread_mutex_t g_gpu_mu = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t g_gpu_cv = PTHREAD_COND_INITIALIZER;
static cm_gpu_ticket_slot g_tickets[CM_GPU_MAX_TICKETS];
static uint64_t g_ticket_gen = 1ULL;
static cm_gpu_reclaim_node* g_reclaim_head = NULL;
static int64_t g_reclaim_pending = 0;
static int64_t g_active_f3_waits = 0;
static _Atomic int64_t g_gpu_live_handles = 0;
static _Atomic int64_t g_gpu_deferred_enqueued = 0;
static _Atomic int64_t g_gpu_deferred_reclaimed = 0;
static _Thread_local int64_t g_gpu_last_status = 0;

static void cm_gpu_ctx_retain(cm_gpu_ctx_inner* c) {
    if (!c) return;
    atomic_fetch_add_explicit(&c->refcnt, 1, memory_order_relaxed);
}

static void cm_gpu_ctx_release(cm_gpu_ctx_inner* c) {
    if (!c) return;
    if (atomic_fetch_sub_explicit(&c->refcnt, 1, memory_order_acq_rel) == 1) {
        if (c->api && c->api->ctx_destroy && c->drv_ctx) {
            c->api->ctx_destroy(c->drv_ctx);
        }
        if (c->dl) {
            dlclose(c->dl);
        }
        free(c);
    }
}

static int cm_gpu_file_readable(const char* p) {
    return p && p[0] != '\0' && access(p, R_OK) == 0;
}

#ifdef __APPLE__
static int cm_gpu_macho_has_export(const char* path, const char* sym) {
    char real_buf[PATH_MAX];
    const char* want = realpath(path, real_buf) ? real_buf : path;
    uint32_t cnt = _dyld_image_count();
    for (uint32_t i = cnt; i > 0u; i--) {
        const char* iname = _dyld_get_image_name(i - 1u);
        if (!iname || (strcmp(iname, want) != 0 && strcmp(iname, path) != 0)) continue;
        const struct mach_header_64* mh = (const struct mach_header_64*)_dyld_get_image_header(i - 1u);
        if (!mh || mh->magic != MH_MAGIC_64) return 1;
        intptr_t slide = _dyld_get_image_vmaddr_slide(i - 1u);
        const uint8_t* cmdp = (const uint8_t*)(mh + 1);
        const struct segment_command_64* linkedit = NULL;
        const struct symtab_command* symtab = NULL;
        for (uint32_t c = 0u; c < mh->ncmds; c++) {
            const struct load_command* lc = (const struct load_command*)cmdp;
            if (lc->cmd == LC_SEGMENT_64) {
                const struct segment_command_64* seg = (const struct segment_command_64*)cmdp;
                if (strcmp(seg->segname, "__LINKEDIT") == 0) linkedit = seg;
            } else if (lc->cmd == LC_SYMTAB) {
                symtab = (const struct symtab_command*)cmdp;
            } else if (lc->cmd == LC_REEXPORT_DYLIB) {
                return 1;
            }
            cmdp += lc->cmdsize;
        }
        if (!linkedit || !symtab || symtab->nsyms == 0u) return 1;
        uintptr_t base = (uintptr_t)linkedit->vmaddr + (uintptr_t)slide - (uintptr_t)linkedit->fileoff;
        const struct nlist_64* syms = (const struct nlist_64*)(base + symtab->symoff);
        const char* strs = (const char*)(base + symtab->stroff);
        for (uint32_t s = 0u; s < symtab->nsyms; s++) {
            if ((syms[s].n_type & N_EXT) && (syms[s].n_type & N_TYPE) != N_UNDF &&
                syms[s].n_un.n_strx < symtab->strsize) {
                const char* sname = strs + syms[s].n_un.n_strx;
                if (sname[0] == '_' && strcmp(sname + 1, sym) == 0) return 1;
            }
        }
        return 0;
    }
    return 1;
}
#endif

static void* cm_gpu_try_dlopen(const char* path) {
    if (!path || !path[0]) return NULL;
    if (strchr(path, '/') && !cm_gpu_file_readable(path)) return NULL;
    void* dl = dlopen(path, RTLD_NOW | RTLD_LOCAL);
    if (!dl) (void)dlerror();
    return dl;
}

static int cm_gpu_provider_valid(const CmGpuProviderV1* p) {
    return p && p->abi_version == CM_GPU_PROVIDER_ABI_V1 &&
           p->ctx_create && p->ctx_destroy && p->ctx_set_current &&
           p->stream_create && p->stream_destroy &&
           p->vram_alloc && p->vram_zeroize && p->vram_free &&
           p->pinned_alloc && p->pinned_free &&
           p->enqueue_h2d && p->enqueue_d2h &&
           p->enqueue_scale_f32 && p->enqueue_axpy_f32 &&
           p->fence_record && p->fence_query && p->fence_wait && p->fence_destroy;
}

static int cm_gpu_open_backend_lib(int32_t backend_id, void** out_dl, const CmGpuProviderV1** out_api) {
    *out_dl = NULL;
    *out_api = NULL;
    const char* env_override = NULL;
    const char* const* fallbacks = NULL;
    size_t n_fallbacks = 0u;

    static const char* const cuda_paths[] = { "libcuda.so.1", "libcudart.so" };
    static const char* const vulkan_paths[] = { "libvulkan.so.1", "libMoltenVK.dylib" };
    static const char* const ggml_paths[] = { "libggml.so", "libggml.dylib", "libggml-base.so" };
    static const char* const vecidx_paths[] = { "libusearch_c.so", "libfaiss_c.so", "libusearch_c.dylib" };

    switch (backend_id) {
        case CM_GPU_BACKEND_MOCK:
            env_override = getenv("CAIMAN_GPU_MOCK_LIB");
            break;
        case CM_GPU_BACKEND_CUDA:
            env_override = getenv("CAIMAN_CUDA_LIB");
#ifdef __APPLE__
            if (!env_override || !env_override[0]) return CM_GPU_ERR_UNAVAIL;
#endif
            fallbacks = cuda_paths;
            n_fallbacks = sizeof cuda_paths / sizeof cuda_paths[0];
            break;
        case CM_GPU_BACKEND_VULKAN:
            env_override = getenv("CAIMAN_VULKAN_LIB");
            fallbacks = vulkan_paths;
            n_fallbacks = sizeof vulkan_paths / sizeof vulkan_paths[0];
            break;
        case CM_GPU_BACKEND_METAL:
            env_override = getenv("CAIMAN_METAL_LIB");
#ifndef __APPLE__
            if (!env_override || !env_override[0]) return CM_GPU_ERR_UNAVAIL;
#else
            if (!env_override || !env_override[0]) {
                void* mdl = cm_gpu_try_dlopen("/System/Library/Frameworks/Metal.framework/Metal");
                if (!mdl) return CM_GPU_ERR_LIB;
                *out_dl = mdl;
                return CM_GPU_OK;
            }
#endif
            break;
        case CM_GPU_BACKEND_GGML:
            env_override = getenv("CAIMAN_GGML_LIB");
            fallbacks = ggml_paths;
            n_fallbacks = sizeof ggml_paths / sizeof ggml_paths[0];
            break;
        case CM_GPU_BACKEND_VECIDX:
            env_override = getenv("CAIMAN_USEARCH_LIB");
            if (!env_override || !env_override[0]) env_override = getenv("CAIMAN_FAISS_LIB");
            fallbacks = vecidx_paths;
            n_fallbacks = sizeof vecidx_paths / sizeof vecidx_paths[0];
            break;
        default:
            return CM_GPU_ERR_INPUT;
    }

    const char* loaded_path = NULL;
    void* dl = NULL;
    if (env_override && env_override[0]) {
        dl = cm_gpu_try_dlopen(env_override);
        loaded_path = env_override;
        if (!dl) return CM_GPU_ERR_LIB;
    } else {
        for (size_t i = 0u; i < n_fallbacks; i++) {
            dl = cm_gpu_try_dlopen(fallbacks[i]);
            if (dl) {
                loaded_path = fallbacks[i];
                break;
            }
        }
        if (!dl) return CM_GPU_ERR_LIB;
    }

    int has_provider = 1;
#ifdef __APPLE__
    if (loaded_path) {
        has_provider = cm_gpu_macho_has_export(loaded_path, "cm_gpu_provider_get_v1");
    }
#else
    (void)loaded_path;
#endif
    if (has_provider) {
        void* sym = dlsym(dl, "cm_gpu_provider_get_v1");
        if (sym) {
            cm_gpu_provider_get_v1_fn get_v1 = NULL;
            memcpy(&get_v1, &sym, sizeof(void*));
            const CmGpuProviderV1* api = get_v1();
            if (cm_gpu_provider_valid(api)) {
                *out_dl = dl;
                *out_api = api;
                return CM_GPU_OK;
            }
        } else {
            (void)dlerror();
        }
    }
    *out_dl = dl;
    return CM_GPU_OK;
}

/* ---- Deferred-reclaim queue (caller holds g_gpu_mu) ---- */

static void cm_gpu_reclaim_push_locked(
    cm_gpu_ctx_inner* ctx,
    int kind,
    void* ptr,
    size_t nbytes,
    uint32_t vram_flags,
    int zeroize,
    uint64_t fence,
    int owns_fence
) {
    cm_gpu_reclaim_node* n = (cm_gpu_reclaim_node*)calloc(1u, sizeof(cm_gpu_reclaim_node));
    if (!n) return;
    cm_gpu_ctx_retain(ctx);
    n->ctx = ctx;
    n->kind = kind;
    n->ptr = ptr;
    n->nbytes = nbytes;
    n->vram_flags = vram_flags;
    n->zeroize = zeroize;
    n->fence = fence;
    n->owns_fence = owns_fence;
    n->next = g_reclaim_head;
    g_reclaim_head = n;
    g_reclaim_pending++;
    atomic_fetch_add_explicit(&g_gpu_deferred_enqueued, 1, memory_order_relaxed);
}

static void cm_gpu_buf_retire_o1(cm_gpu_buf_inner* b, uint64_t extra_fence);
static void cm_gpu_stream_release_o1(cm_gpu_stream_inner* s, uint64_t extra_fence);

static void cm_gpu_reclaim_exec_node(cm_gpu_reclaim_node* n) {
    if (!n) return;
    const CmGpuProviderV1* api = n->ctx ? n->ctx->api : NULL;
    void* drv = n->ctx ? n->ctx->drv_ctx : NULL;
    if (n->kind == RECLAIM_BUF_REF && n->ptr) {
        cm_gpu_buf_retire_o1((cm_gpu_buf_inner*)n->ptr, 0ULL);
    } else if (n->kind == RECLAIM_STREAM_REF && n->ptr) {
        cm_gpu_stream_release_o1((cm_gpu_stream_inner*)n->ptr, 0ULL);
    } else if (n->kind == RECLAIM_HOST_STAGE && n->ptr) {
        cm_tensor_secure_zero(n->ptr, n->nbytes);
        free(n->ptr);
    } else if (api && drv) {
        if (n->kind == RECLAIM_VRAM && n->ptr) {
            if (n->zeroize) api->vram_zeroize(drv, n->ptr, n->nbytes);
            api->vram_free(drv, n->ptr, n->nbytes, n->vram_flags);
        } else if (n->kind == RECLAIM_PINNED && n->ptr) {
            api->pinned_free(drv, n->ptr, n->nbytes);
        } else if (n->kind == RECLAIM_STREAM && n->ptr) {
            api->stream_destroy(drv, n->ptr);
        }
        if (n->owns_fence && n->fence != 0ULL) {
            api->fence_destroy(drv, n->fence);
        }
    }
    cm_gpu_ctx_release(n->ctx);
    free(n);
    atomic_fetch_add_explicit(&g_gpu_deferred_reclaimed, 1, memory_order_relaxed);
}

static void cm_gpu_stream_retain(cm_gpu_stream_inner* s) {
    if (!s) return;
    atomic_fetch_add_explicit(&s->refcnt, 1, memory_order_relaxed);
}

static void cm_gpu_stream_release_o1(cm_gpu_stream_inner* s, uint64_t extra_fence) {
    if (!s) return;
    if (atomic_fetch_sub_explicit(&s->refcnt, 1, memory_order_acq_rel) != 1) return;
    uint64_t f = extra_fence;
    int sig = 1;
    if (f != 0ULL && s->ctx && s->ctx->api && s->ctx->drv_ctx) {
        sig = s->ctx->api->fence_query(s->ctx->drv_ctx, f);
    }
    if (sig) {
        if (s->ctx && s->ctx->api && s->ctx->drv_ctx && s->drv_stream) {
            s->ctx->api->stream_destroy(s->ctx->drv_ctx, s->drv_stream);
        }
        cm_gpu_ctx_release(s->ctx);
    } else {
        pthread_mutex_lock(&g_gpu_mu);
        cm_gpu_reclaim_push_locked(s->ctx, RECLAIM_STREAM, s->drv_stream, 0u, 0u, 0, f, 0);
        pthread_mutex_unlock(&g_gpu_mu);
        cm_gpu_ctx_release(s->ctx);
    }
    free(s);
}

static int cm_gpu_fence_referenced_locked(uint64_t fence) {
    for (cm_gpu_reclaim_node* cur = g_reclaim_head; cur != NULL; cur = cur->next) {
        if (cur->kind != RECLAIM_FENCE && cur->fence == fence) return 1;
    }
    return 0;
}

static cm_gpu_reclaim_node* cm_gpu_reclaim_pop_ready_locked(void) {
    cm_gpu_reclaim_node* non_fences = NULL;
    cm_gpu_reclaim_node* fences = NULL;
    /* Pass 1: pop non-fence resources whose fence is signaled */
    cm_gpu_reclaim_node** pp = &g_reclaim_head;
    while (*pp) {
        cm_gpu_reclaim_node* cur = *pp;
        if (cur->kind == RECLAIM_FENCE) {
            pp = &cur->next;
            continue;
        }
        int sig = 1;
        if (cur->fence != 0ULL && cur->ctx && cur->ctx->api && cur->ctx->drv_ctx) {
            sig = cur->ctx->api->fence_query(cur->ctx->drv_ctx, cur->fence);
        }
        if (sig) {
            *pp = cur->next;
            g_reclaim_pending--;
            cur->next = non_fences;
            non_fences = cur;
        } else {
            pp = &cur->next;
        }
    }
    /* Pass 2: pop RECLAIM_FENCE nodes only when signaled AND unreferenced by any remaining node */
    pp = &g_reclaim_head;
    while (*pp) {
        cm_gpu_reclaim_node* cur = *pp;
        if (cur->kind != RECLAIM_FENCE) {
            pp = &cur->next;
            continue;
        }
        int sig = 1;
        if (cur->fence != 0ULL && cur->ctx && cur->ctx->api && cur->ctx->drv_ctx) {
            sig = cur->ctx->api->fence_query(cur->ctx->drv_ctx, cur->fence);
        }
        if (sig && !cm_gpu_fence_referenced_locked(cur->fence)) {
            *pp = cur->next;
            g_reclaim_pending--;
            cur->next = fences;
            fences = cur;
        } else {
            pp = &cur->next;
        }
    }
    /* Append fences AFTER non_fences so resources are always freed before fence_destroy runs */
    if (!non_fences) return fences;
    cm_gpu_reclaim_node* tail = non_fences;
    while (tail->next) tail = tail->next;
    tail->next = fences;
    return non_fences;
}

static void cm_gpu_reclaim_run_list(cm_gpu_reclaim_node* list) {
    while (list) {
        cm_gpu_reclaim_node* next = list->next;
        cm_gpu_reclaim_exec_node(list);
        list = next;
    }
}

/* Retire a cm_gpu_buf_inner in O(1) without blocking */
static void cm_gpu_buf_retire_o1(cm_gpu_buf_inner* b, uint64_t extra_fence) {
    if (!b) return;
    if (atomic_fetch_sub_explicit(&b->refcnt, 1, memory_order_acq_rel) != 1) return;
    uint64_t f = extra_fence ? extra_fence : b->dep_fence;
    int signaled = 1;
    if (f != 0ULL && b->ctx && b->ctx->api && b->ctx->drv_ctx) {
        signaled = b->ctx->api->fence_query(b->ctx->drv_ctx, f);
    }
    if (signaled && !b->zeroize) {
        if (b->ctx && b->ctx->api && b->ctx->drv_ctx && b->dev_ptr) {
            b->ctx->api->vram_free(b->ctx->drv_ctx, b->dev_ptr, b->nbytes, b->vram_flags);
        }
        cm_gpu_ctx_release(b->ctx);
    } else {
        pthread_mutex_lock(&g_gpu_mu);
        cm_gpu_reclaim_push_locked(b->ctx, RECLAIM_VRAM, b->dev_ptr, b->nbytes, b->vram_flags, b->zeroize, f, 0);
        pthread_mutex_unlock(&g_gpu_mu);
        cm_gpu_ctx_release(b->ctx);
    }
    free(b);
}

static void cm_gpu_pinned_retire_o1(cm_gpu_pinned_inner* p, uint64_t extra_fence) {
    if (!p) return;
    uint64_t f = extra_fence ? extra_fence : p->dep_fence;
    int signaled = 1;
    if (f != 0ULL && p->ctx && p->ctx->api && p->ctx->drv_ctx) {
        signaled = p->ctx->api->fence_query(p->ctx->drv_ctx, f);
    }
    if (signaled) {
        if (p->ctx && p->ctx->api && p->ctx->drv_ctx && p->host_ptr) {
            p->ctx->api->pinned_free(p->ctx->drv_ctx, p->host_ptr, p->nbytes);
        }
        cm_gpu_ctx_release(p->ctx);
    } else {
        pthread_mutex_lock(&g_gpu_mu);
        cm_gpu_reclaim_push_locked(p->ctx, RECLAIM_PINNED, p->host_ptr, p->nbytes, 0u, 0, f, 0);
        pthread_mutex_unlock(&g_gpu_mu);
        cm_gpu_ctx_release(p->ctx);
    }
    free(p);
}

static void cm_gpu_batch_retire_o1(cm_gpu_batch_inner* batch) {
    if (!batch) return;
    uint64_t f = batch->fence;
    int f_sig = 1;
    if (f != 0ULL && batch->ctx && batch->ctx->api && batch->ctx->drv_ctx) {
        f_sig = batch->ctx->api->fence_query(batch->ctx->drv_ctx, f);
    }
    for (int i = 0; i < batch->n_rw; i++) {
        if (batch->rw_slots[i]) {
            if (f != 0ULL && !f_sig) {
                pthread_mutex_lock(&g_gpu_mu);
                cm_gpu_reclaim_push_locked(batch->ctx, RECLAIM_BUF_REF, batch->rw_slots[i], 0u, 0u, 0, f, 0);
                pthread_mutex_unlock(&g_gpu_mu);
            } else {
                cm_gpu_buf_retire_o1(batch->rw_slots[i], 0ULL);
            }
            batch->rw_slots[i] = NULL;
        }
    }
    for (int i = 0; i < batch->n_ro; i++) {
        if (batch->ro_slots[i]) {
            if (f != 0ULL && !f_sig) {
                pthread_mutex_lock(&g_gpu_mu);
                cm_gpu_reclaim_push_locked(batch->ctx, RECLAIM_BUF_REF, batch->ro_slots[i], 0u, 0u, 0, f, 0);
                pthread_mutex_unlock(&g_gpu_mu);
            } else {
                cm_gpu_buf_retire_o1(batch->ro_slots[i], 0ULL);
            }
            batch->ro_slots[i] = NULL;
        }
    }
    for (int i = 0; i < batch->n_pin; i++) {
        if (batch->pin_slots[i]) {
            cm_gpu_pinned_retire_o1(batch->pin_slots[i], f_sig ? 0ULL : f);
            batch->pin_slots[i] = NULL;
        }
    }
    if (batch->stream) {
        if (f != 0ULL && !f_sig) {
            pthread_mutex_lock(&g_gpu_mu);
            cm_gpu_reclaim_push_locked(batch->ctx, RECLAIM_STREAM_REF, batch->stream, 0u, 0u, 0, f, 0);
            pthread_mutex_unlock(&g_gpu_mu);
        } else {
            cm_gpu_stream_release_o1(batch->stream, 0ULL);
        }
        batch->stream = NULL;
    }
    if (f != 0ULL) {
        if (f_sig) {
            if (batch->ctx && batch->ctx->api && batch->ctx->drv_ctx) {
                batch->ctx->api->fence_destroy(batch->ctx->drv_ctx, f);
            }
        } else {
            pthread_mutex_lock(&g_gpu_mu);
            cm_gpu_reclaim_push_locked(batch->ctx, RECLAIM_FENCE, NULL, 0u, 0u, 0, f, 1);
            pthread_mutex_unlock(&g_gpu_mu);
        }
    }
    cm_gpu_ctx_release(batch->ctx);
    free(batch);
}

/* ---- Public C FFI entrypoints ---- */

int64_t cm_gpu_last_status(void) { return g_gpu_last_status; }
int64_t cm_gpu_live_handles(void) { return atomic_load_explicit(&g_gpu_live_handles, memory_order_relaxed); }
int64_t cm_gpu_deferred_enqueued(void) { return atomic_load_explicit(&g_gpu_deferred_enqueued, memory_order_relaxed); }
int64_t cm_gpu_deferred_reclaimed(void) { return atomic_load_explicit(&g_gpu_deferred_reclaimed, memory_order_relaxed); }

int64_t cm_gpu_reclaim_pending(void) {
    pthread_mutex_lock(&g_gpu_mu);
    int64_t n = g_reclaim_pending;
    pthread_mutex_unlock(&g_gpu_mu);
    return n;
}

int64_t cm_gpu_probe_backend(int64_t backend_id) {
    if (backend_id < INT32_MIN || backend_id > INT32_MAX) return CM_GPU_ERR_INPUT;
    void* dl = NULL;
    const CmGpuProviderV1* api = NULL;
    int rc = cm_gpu_open_backend_lib((int32_t)backend_id, &dl, &api);
    if (dl) dlclose(dl);
    return (int64_t)rc;
}

void* cm_gpu_ctx_open(int64_t backend_id, int64_t device_id) {
    g_gpu_last_status = CM_GPU_OK;
    if (device_id < 0 || device_id > INT32_MAX || backend_id < INT32_MIN || backend_id > INT32_MAX) {
        g_gpu_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    void* dl = NULL;
    const CmGpuProviderV1* api = NULL;
    int rc = cm_gpu_open_backend_lib((int32_t)backend_id, &dl, &api);
    if (rc != CM_GPU_OK) {
        g_gpu_last_status = rc;
        return NULL;
    }
    if (!api) {
        if (dl) dlclose(dl);
        g_gpu_last_status = CM_GPU_ERR_UNAVAIL;
        return NULL;
    }
    void* drv = api->ctx_create((int32_t)device_id);
    if (!drv) {
        if (dl) dlclose(dl);
        g_gpu_last_status = CM_GPU_ERR_LOST;
        return NULL;
    }
    cm_gpu_ctx_inner* inner = (cm_gpu_ctx_inner*)calloc(1u, sizeof(cm_gpu_ctx_inner));
    cm_gpu_ctx_shell* sh = (cm_gpu_ctx_shell*)calloc(1u, sizeof(cm_gpu_ctx_shell));
    if (!inner || !sh) {
        api->ctx_destroy(drv);
        if (dl) dlclose(dl);
        free(inner);
        free(sh);
        g_gpu_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    atomic_init(&inner->refcnt, 1);
    inner->dl = dl;
    inner->api = api;
    inner->drv_ctx = drv;
    inner->backend_id = (int32_t)backend_id;
    inner->device_id = (int32_t)device_id;
    sh->inner = inner;
    atomic_fetch_add_explicit(&g_gpu_live_handles, 1, memory_order_relaxed);
    return sh;
}

void cm_gpu_ctx_close(void* p) {
    if (!p) return;
    cm_gpu_ctx_shell* sh = (cm_gpu_ctx_shell*)p;
    if (sh->inner) {
        cm_gpu_ctx_release(sh->inner);
        sh->inner = NULL;
    }
    free(sh);
    atomic_fetch_sub_explicit(&g_gpu_live_handles, 1, memory_order_relaxed);
}

int64_t cm_gpu_ctx_stat(void* ctx_p, int64_t stat_id) {
    cm_gpu_ctx_shell* sh = (cm_gpu_ctx_shell*)ctx_p;
    if (!sh || !sh->inner || !sh->inner->api || !sh->inner->api->stat_query) return -1;
    return sh->inner->api->stat_query(sh->inner->drv_ctx, (int32_t)stat_id);
}

void* cm_gpu_stream_new(void* ctx_p) {
    g_gpu_last_status = CM_GPU_OK;
    cm_gpu_ctx_shell* csh = (cm_gpu_ctx_shell*)ctx_p;
    if (!csh || !csh->inner) {
        g_gpu_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    cm_gpu_ctx_inner* ctx = csh->inner;
    void* drv_s = ctx->api->stream_create(ctx->drv_ctx);
    if (!drv_s) {
        g_gpu_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    cm_gpu_stream_inner* inner = (cm_gpu_stream_inner*)calloc(1u, sizeof(cm_gpu_stream_inner));
    cm_gpu_stream_shell* sh = (cm_gpu_stream_shell*)calloc(1u, sizeof(cm_gpu_stream_shell));
    if (!inner || !sh) {
        ctx->api->stream_destroy(ctx->drv_ctx, drv_s);
        free(inner);
        free(sh);
        g_gpu_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    atomic_init(&inner->refcnt, 1);
    cm_gpu_ctx_retain(ctx);
    inner->ctx = ctx;
    inner->drv_stream = drv_s;
    sh->inner = inner;
    atomic_fetch_add_explicit(&g_gpu_live_handles, 1, memory_order_relaxed);
    return sh;
}

void cm_gpu_stream_close(void* p) {
    if (!p) return;
    cm_gpu_stream_shell* sh = (cm_gpu_stream_shell*)p;
    if (sh->inner) {
        cm_gpu_stream_release_o1(sh->inner, 0ULL);
        sh->inner = NULL;
    }
    free(sh);
    atomic_fetch_sub_explicit(&g_gpu_live_handles, 1, memory_order_relaxed);
}

static cm_gpu_buf_inner* cm_gpu_alloc_buf_inner(cm_gpu_ctx_inner* ctx, int64_t n_elems, uint32_t vflags, int zeroize) {
    if (!ctx || n_elems <= 0) {
        g_gpu_last_status = CM_GPU_ERR_SHAPE;
        return NULL;
    }
    uint64_t nb = 0u;
    if (__builtin_mul_overflow((uint64_t)n_elems, (uint64_t)sizeof(float), &nb) || nb > (uint64_t)SIZE_MAX) {
        g_gpu_last_status = CM_GPU_ERR_SHAPE;
        return NULL;
    }
    void* dev_ptr = ctx->api->vram_alloc(ctx->drv_ctx, (size_t)nb, vflags);
    if (!dev_ptr) {
        g_gpu_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    cm_gpu_buf_inner* b = (cm_gpu_buf_inner*)calloc(1u, sizeof(cm_gpu_buf_inner));
    if (!b) {
        if (zeroize) ctx->api->vram_zeroize(ctx->drv_ctx, dev_ptr, (size_t)nb);
        ctx->api->vram_free(ctx->drv_ctx, dev_ptr, (size_t)nb, vflags);
        g_gpu_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    atomic_init(&b->refcnt, 1);
    cm_gpu_ctx_retain(ctx);
    b->ctx = ctx;
    b->dev_ptr = dev_ptr;
    b->nbytes = (size_t)nb;
    b->n_elems = (size_t)n_elems;
    b->vram_flags = vflags;
    b->zeroize = zeroize;
    b->dep_fence = 0ULL;
    return b;
}

void* cm_gpu_tensor_alloc_f32(void* ctx_p, int64_t n_elems) {
    g_gpu_last_status = CM_GPU_OK;
    cm_gpu_ctx_shell* csh = (cm_gpu_ctx_shell*)ctx_p;
    if (!csh || !csh->inner) {
        g_gpu_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    cm_gpu_buf_inner* b = cm_gpu_alloc_buf_inner(csh->inner, n_elems, 0u, 0);
    if (!b) return NULL;
    cm_gpu_tensor_shell* sh = (cm_gpu_tensor_shell*)calloc(1u, sizeof(cm_gpu_tensor_shell));
    if (!sh) {
        cm_gpu_buf_retire_o1(b, 0ULL);
        g_gpu_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    sh->inner = b;
    atomic_fetch_add_explicit(&g_gpu_live_handles, 1, memory_order_relaxed);
    return sh;
}

void cm_gpu_tensor_close(void* p) {
    if (!p) return;
    cm_gpu_tensor_shell* sh = (cm_gpu_tensor_shell*)p;
    if (sh->inner) {
        cm_gpu_buf_retire_o1(sh->inner, 0ULL);
        sh->inner = NULL;
    }
    free(sh);
    atomic_fetch_sub_explicit(&g_gpu_live_handles, 1, memory_order_relaxed);
}

int64_t cm_gpu_tensor_len(void* p) {
    cm_gpu_tensor_shell* sh = (cm_gpu_tensor_shell*)p;
    return (sh && sh->inner) ? (int64_t)sh->inner->n_elems : -1;
}

void* cm_gpu_ro_from_tensor_detach(void* dev_p) {
    g_gpu_last_status = CM_GPU_OK;
    cm_gpu_tensor_shell* dsh = (cm_gpu_tensor_shell*)dev_p;
    if (!dsh || !dsh->inner) {
        g_gpu_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    cm_gpu_ro_shell* rsh = (cm_gpu_ro_shell*)calloc(1u, sizeof(cm_gpu_ro_shell));
    if (!rsh) {
        g_gpu_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    rsh->inner = dsh->inner;
    dsh->inner = NULL; /* detach from outer shell */
    atomic_fetch_add_explicit(&g_gpu_live_handles, 1, memory_order_relaxed);
    return rsh;
}

void* cm_gpu_ro_clone(void* ro_p) {
    g_gpu_last_status = CM_GPU_OK;
    cm_gpu_ro_shell* src = (cm_gpu_ro_shell*)ro_p;
    if (!src || !src->inner) {
        g_gpu_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    cm_gpu_ro_shell* dst = (cm_gpu_ro_shell*)calloc(1u, sizeof(cm_gpu_ro_shell));
    if (!dst) {
        g_gpu_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    atomic_fetch_add_explicit(&src->inner->refcnt, 1, memory_order_relaxed);
    dst->inner = src->inner;
    atomic_fetch_add_explicit(&g_gpu_live_handles, 1, memory_order_relaxed);
    return dst;
}

void cm_gpu_ro_close(void* p) {
    if (!p) return;
    cm_gpu_ro_shell* sh = (cm_gpu_ro_shell*)p;
    if (sh->inner) {
        cm_gpu_buf_retire_o1(sh->inner, 0ULL);
        sh->inner = NULL;
    }
    free(sh);
    atomic_fetch_sub_explicit(&g_gpu_live_handles, 1, memory_order_relaxed);
}

void* cm_gpu_pinned_alloc(void* ctx_p, int64_t nbytes) {
    g_gpu_last_status = CM_GPU_OK;
    cm_gpu_ctx_shell* csh = (cm_gpu_ctx_shell*)ctx_p;
    if (!csh || !csh->inner || nbytes <= 0) {
        g_gpu_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    cm_gpu_ctx_inner* ctx = csh->inner;
    void* hp = ctx->api->pinned_alloc(ctx->drv_ctx, (size_t)nbytes);
    if (!hp) {
        g_gpu_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    cm_gpu_pinned_inner* inner = (cm_gpu_pinned_inner*)calloc(1u, sizeof(cm_gpu_pinned_inner));
    cm_gpu_pinned_shell* sh = (cm_gpu_pinned_shell*)calloc(1u, sizeof(cm_gpu_pinned_shell));
    if (!inner || !sh) {
        ctx->api->pinned_free(ctx->drv_ctx, hp, (size_t)nbytes);
        free(inner);
        free(sh);
        g_gpu_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    cm_gpu_ctx_retain(ctx);
    inner->ctx = ctx;
    inner->host_ptr = hp;
    inner->nbytes = (size_t)nbytes;
    inner->dep_fence = 0ULL;
    sh->inner = inner;
    atomic_fetch_add_explicit(&g_gpu_live_handles, 1, memory_order_relaxed);
    return sh;
}

void cm_gpu_pinned_close(void* p) {
    if (!p) return;
    cm_gpu_pinned_shell* sh = (cm_gpu_pinned_shell*)p;
    if (sh->inner) {
        cm_gpu_pinned_retire_o1(sh->inner, 0ULL);
        sh->inner = NULL;
    }
    free(sh);
    atomic_fetch_sub_explicit(&g_gpu_live_handles, 1, memory_order_relaxed);
}

int64_t cm_gpu_pinned_write(void* p, const uint8_t* src, size_t n) {
    cm_gpu_pinned_shell* sh = (cm_gpu_pinned_shell*)p;
    if (!sh || !sh->inner || !sh->inner->host_ptr) return CM_GPU_ERR_INPUT;
    if (n > sh->inner->nbytes) return CM_GPU_ERR_SHAPE;
    if (n > 0u && src) memcpy(sh->inner->host_ptr, src, n);
    return (int64_t)n;
}

int64_t cm_gpu_pinned_read(void* p, uint8_t* dst, size_t n) {
    cm_gpu_pinned_shell* sh = (cm_gpu_pinned_shell*)p;
    if (!sh || !sh->inner || !sh->inner->host_ptr) return CM_GPU_ERR_INPUT;
    size_t cp = n < sh->inner->nbytes ? n : sh->inner->nbytes;
    if (cp > 0u && dst) memcpy(dst, sh->inner->host_ptr, cp);
    return (int64_t)cp;
}

/* ---- ClassifiedDeviceTensor (private non-host-mappable VRAM + mandatory zero-on-free) ---- */

void* cm_gpu_classified_upload(void* ctx_p, void* stream_p, const uint8_t* src, size_t src_n) {
    g_gpu_last_status = CM_GPU_OK;
    cm_gpu_ctx_shell* csh = (cm_gpu_ctx_shell*)ctx_p;
    cm_gpu_stream_shell* ssh = (cm_gpu_stream_shell*)stream_p;
    if (!csh || !csh->inner || !ssh || !ssh->inner || ssh->inner->ctx != csh->inner ||
        !src || src_n == 0u || (src_n % sizeof(float)) != 0u) {
        g_gpu_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    (void)csh->inner->api->ctx_set_current(csh->inner->drv_ctx);
    int64_t n_elems = (int64_t)(src_n / sizeof(float));
    cm_gpu_buf_inner* b = cm_gpu_alloc_buf_inner(csh->inner, n_elems, CM_GPU_VRAM_FLAG_PRIVATE, 1);
    if (!b) return NULL;

    /* Copy through zero-initialized temporary host staging buffer and scrub before free */
    uint8_t* stage = (uint8_t*)calloc(1u, src_n);
    if (!stage) {
        cm_gpu_buf_retire_o1(b, 0ULL);
        g_gpu_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    memcpy(stage, src, src_n);
    int32_t rc = csh->inner->api->enqueue_h2d(csh->inner->drv_ctx, ssh->inner->drv_stream, b->dev_ptr, stage, src_n);
    if (rc != 0) {
        cm_tensor_secure_zero(stage, src_n);
        free(stage);
        cm_gpu_buf_retire_o1(b, 0ULL);
        g_gpu_last_status = CM_GPU_ERR_LOST;
        return NULL;
    }
    uint64_t f = csh->inner->api->fence_record(csh->inner->drv_ctx, ssh->inner->drv_stream, 0);
    if (f == 0ULL) {
        cm_tensor_secure_zero(stage, src_n);
        free(stage);
        cm_gpu_buf_retire_o1(b, 0ULL);
        g_gpu_last_status = CM_GPU_ERR_LOST;
        return NULL;
    }
    int32_t wrc = csh->inner->api->fence_wait(csh->inner->drv_ctx, f, 2000);
    if (wrc != 0) {
        /* DMA may still be in flight: defer staging wipe+free, buffer release, stream release, and fence destruction until f signals */
        cm_gpu_stream_retain(ssh->inner);
        pthread_mutex_lock(&g_gpu_mu);
        cm_gpu_reclaim_push_locked(csh->inner, RECLAIM_HOST_STAGE, stage, src_n, 0u, 1, f, 0);
        cm_gpu_reclaim_push_locked(csh->inner, RECLAIM_BUF_REF, b, 0u, 0u, 0, f, 0);
        cm_gpu_reclaim_push_locked(csh->inner, RECLAIM_STREAM_REF, ssh->inner, 0u, 0u, 0, f, 0);
        cm_gpu_reclaim_push_locked(csh->inner, RECLAIM_FENCE, NULL, 0u, 0u, 0, f, 1);
        pthread_mutex_unlock(&g_gpu_mu);
        g_gpu_last_status = (wrc == -2) ? CM_GPU_ERR_TIMEOUT : CM_GPU_ERR_LOST;
        return NULL;
    }
    csh->inner->api->fence_destroy(csh->inner->drv_ctx, f);
    cm_tensor_secure_zero(stage, src_n);
    free(stage);
    cm_gpu_classified_shell* sh = (cm_gpu_classified_shell*)calloc(1u, sizeof(cm_gpu_classified_shell));
    if (!sh) {
        cm_gpu_buf_retire_o1(b, 0ULL);
        g_gpu_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    sh->inner = b;
    atomic_fetch_add_explicit(&g_gpu_live_handles, 1, memory_order_relaxed);
    return sh;
}

void cm_gpu_classified_tensor_close(void* p) {
    if (!p) return;
    cm_gpu_classified_shell* sh = (cm_gpu_classified_shell*)p;
    if (sh->inner) {
        /* Always push ClassifiedDeviceTensor onto deferred-reclaim queue with zeroize=1 in O(1) */
        cm_gpu_buf_retire_o1(sh->inner, 0ULL);
        sh->inner = NULL;
    }
    free(sh);
    atomic_fetch_sub_explicit(&g_gpu_live_handles, 1, memory_order_relaxed);
}

int64_t cm_gpu_classified_len(void* p) {
    cm_gpu_classified_shell* sh = (cm_gpu_classified_shell*)p;
    return (sh && sh->inner) ? (int64_t)sh->inner->n_elems : -1;
}

void cm_gpu_secure_wipe_bytes(uint8_t* p, size_t n) {
    cm_tensor_secure_zero(p, n);
}

int64_t cm_gpu_classified_sum_f32_slot(void* cls_p, void* stream_p, uint8_t* out8, size_t out_n) {
    cm_gpu_classified_shell* csh = (cm_gpu_classified_shell*)cls_p;
    cm_gpu_stream_shell* ssh = (cm_gpu_stream_shell*)stream_p;
    if (!csh || !csh->inner || !ssh || !ssh->inner || ssh->inner->ctx != csh->inner->ctx || !out8 || out_n < 8u) {
        return CM_GPU_ERR_INPUT;
    }
    cm_gpu_buf_inner* b = csh->inner;
    (void)b->ctx->api->ctx_set_current(b->ctx->drv_ctx);
    uint8_t* stage = (uint8_t*)calloc(1u, b->nbytes > 0u ? b->nbytes : 1u);
    if (!stage) return CM_GPU_ERR_OOM;
    int32_t rc = b->ctx->api->enqueue_d2h(b->ctx->drv_ctx, ssh->inner->drv_stream, stage, b->dev_ptr, b->nbytes);
    if (rc != 0) {
        cm_tensor_secure_zero(stage, b->nbytes);
        free(stage);
        return CM_GPU_ERR_LOST;
    }
    uint64_t f = b->ctx->api->fence_record(b->ctx->drv_ctx, ssh->inner->drv_stream, 0);
    if (f == 0ULL) {
        cm_tensor_secure_zero(stage, b->nbytes);
        free(stage);
        return CM_GPU_ERR_LOST;
    }
    int32_t wrc = b->ctx->api->fence_wait(b->ctx->drv_ctx, f, 2000);
    if (wrc != 0) {
        atomic_fetch_add_explicit(&b->refcnt, 1, memory_order_relaxed);
        cm_gpu_stream_retain(ssh->inner);
        pthread_mutex_lock(&g_gpu_mu);
        cm_gpu_reclaim_push_locked(b->ctx, RECLAIM_HOST_STAGE, stage, b->nbytes, 0u, 1, f, 0);
        cm_gpu_reclaim_push_locked(b->ctx, RECLAIM_BUF_REF, b, 0u, 0u, 0, f, 0);
        cm_gpu_reclaim_push_locked(b->ctx, RECLAIM_STREAM_REF, ssh->inner, 0u, 0u, 0, f, 0);
        cm_gpu_reclaim_push_locked(b->ctx, RECLAIM_FENCE, NULL, 0u, 0u, 0, f, 1);
        pthread_mutex_unlock(&g_gpu_mu);
        return (wrc == -2) ? CM_GPU_ERR_TIMEOUT : CM_GPU_ERR_LOST;
    }
    b->ctx->api->fence_destroy(b->ctx->drv_ctx, f);
    double acc = 0.0;
    for (size_t i = 0u; i < b->n_elems; i++) {
        float v = 0.0f;
        memcpy(&v, stage + i * sizeof(float), sizeof(float));
        acc += (double)v;
    }
    cm_tensor_secure_zero(stage, b->nbytes);
    free(stage);
    uint64_t u = 0u;
    memcpy(&u, &acc, sizeof(u));
    for (int i = 7; i >= 0; i--) {
        out8[i] = (uint8_t)(u & 0xFFu);
        u >>= 8u;
    }
    return CM_GPU_OK;
}

/* ---- CommandBatch + InFlightTicket + Stage F3 Fence Sync ---- */

void* cm_gpu_batch_begin(void* stream_p, int64_t delay_ms) {
    g_gpu_last_status = CM_GPU_OK;
    cm_gpu_stream_shell* ssh = (cm_gpu_stream_shell*)stream_p;
    if (!ssh || !ssh->inner || delay_ms < 0 || delay_ms > INT32_MAX) {
        g_gpu_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    cm_gpu_batch_inner* inner = (cm_gpu_batch_inner*)calloc(1u, sizeof(cm_gpu_batch_inner));
    cm_gpu_batch_shell* sh = (cm_gpu_batch_shell*)calloc(1u, sizeof(cm_gpu_batch_shell));
    if (!inner || !sh) {
        free(inner);
        free(sh);
        g_gpu_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    cm_gpu_ctx_retain(ssh->inner->ctx);
    cm_gpu_stream_retain(ssh->inner);
    inner->ctx = ssh->inner->ctx;
    inner->stream = ssh->inner;
    inner->delay_ms = (int32_t)delay_ms;
    sh->inner = inner;
    atomic_fetch_add_explicit(&g_gpu_live_handles, 1, memory_order_relaxed);
    return sh;
}

void cm_gpu_batch_close(void* p) {
    if (!p) return;
    cm_gpu_batch_shell* sh = (cm_gpu_batch_shell*)p;
    if (sh->inner) {
        cm_gpu_batch_retire_o1(sh->inner);
        sh->inner = NULL;
    }
    free(sh);
    atomic_fetch_sub_explicit(&g_gpu_live_handles, 1, memory_order_relaxed);
}

int64_t cm_gpu_batch_bind_rw_detach(void* batch_p, void* dev_p) {
    cm_gpu_batch_shell* bsh = (cm_gpu_batch_shell*)batch_p;
    cm_gpu_tensor_shell* dsh = (cm_gpu_tensor_shell*)dev_p;
    if (!bsh || !bsh->inner || !dsh || !dsh->inner || bsh->inner->submitted || dsh->inner->ctx != bsh->inner->ctx) return CM_GPU_ERR_INPUT;
    if (bsh->inner->n_rw >= CM_GPU_MAX_BATCH_SLOTS) return CM_GPU_ERR_QFULL;
    int slot = bsh->inner->n_rw++;
    bsh->inner->rw_slots[slot] = dsh->inner;
    dsh->inner = NULL; /* shell-detached */
    return (int64_t)slot;
}

int64_t cm_gpu_batch_bind_pinned_detach(void* batch_p, void* pin_p) {
    cm_gpu_batch_shell* bsh = (cm_gpu_batch_shell*)batch_p;
    cm_gpu_pinned_shell* psh = (cm_gpu_pinned_shell*)pin_p;
    if (!bsh || !bsh->inner || !psh || !psh->inner || bsh->inner->submitted || psh->inner->ctx != bsh->inner->ctx) return CM_GPU_ERR_INPUT;
    if (bsh->inner->n_pin >= CM_GPU_MAX_BATCH_SLOTS) return CM_GPU_ERR_QFULL;
    int slot = bsh->inner->n_pin++;
    bsh->inner->pin_slots[slot] = psh->inner;
    psh->inner = NULL; /* shell-detached */
    return (int64_t)slot;
}

int64_t cm_gpu_batch_bind_ro(void* batch_p, void* ro_p) {
    cm_gpu_batch_shell* bsh = (cm_gpu_batch_shell*)batch_p;
    cm_gpu_ro_shell* rsh = (cm_gpu_ro_shell*)ro_p;
    if (!bsh || !bsh->inner || !rsh || !rsh->inner || bsh->inner->submitted || rsh->inner->ctx != bsh->inner->ctx) return CM_GPU_ERR_INPUT;
    if (bsh->inner->n_ro >= CM_GPU_MAX_BATCH_SLOTS) return CM_GPU_ERR_QFULL;
    int slot = bsh->inner->n_ro++;
    atomic_fetch_add_explicit(&rsh->inner->refcnt, 1, memory_order_relaxed);
    bsh->inner->ro_slots[slot] = rsh->inner;
    return (int64_t)slot;
}

int64_t cm_gpu_batch_add_op(void* batch_p, int64_t kind, int64_t slot_a, int64_t slot_b, double scalar) {
    cm_gpu_batch_shell* bsh = (cm_gpu_batch_shell*)batch_p;
    if (!bsh || !bsh->inner || bsh->inner->submitted) return CM_GPU_ERR_INPUT;
    if (bsh->inner->n_ops >= CM_GPU_MAX_BATCH_OPS) return CM_GPU_ERR_QFULL;
    cm_gpu_batch_inner* b = bsh->inner;
    if (kind == 1) { /* H2D: slot_a = pin, slot_b = rw */
        if (slot_a < 0 || slot_a >= b->n_pin || slot_b < 0 || slot_b >= b->n_rw) return CM_GPU_ERR_SHAPE;
        if (b->pin_slots[slot_a]->nbytes < b->rw_slots[slot_b]->nbytes) return CM_GPU_ERR_SHAPE;
    } else if (kind == 2) { /* D2H: slot_a = rw, slot_b = pin */
        if (slot_a < 0 || slot_a >= b->n_rw || slot_b < 0 || slot_b >= b->n_pin) return CM_GPU_ERR_SHAPE;
        if (b->pin_slots[slot_b]->nbytes < b->rw_slots[slot_a]->nbytes) return CM_GPU_ERR_SHAPE;
    } else if (kind == 3) { /* SCALE_F32: slot_a = rw */
        if (slot_a < 0 || slot_a >= b->n_rw) return CM_GPU_ERR_SHAPE;
    } else if (kind == 4) { /* AXPY_F32: slot_a = rw, slot_b = ro */
        if (slot_a < 0 || slot_a >= b->n_rw || slot_b < 0 || slot_b >= b->n_ro) return CM_GPU_ERR_SHAPE;
        if (b->rw_slots[slot_a]->n_elems != b->ro_slots[slot_b]->n_elems) return CM_GPU_ERR_SHAPE;
    } else {
        return CM_GPU_ERR_INPUT;
    }
    cm_gpu_op* op = &b->ops[b->n_ops++];
    op->kind = (int)kind;
    op->slot_a = (int)slot_a;
    op->slot_b = (int)slot_b;
    op->scalar = (float)scalar;
    return CM_GPU_OK;
}

static uint64_t cm_gpu_alloc_ticket_slot(cm_gpu_batch_inner* batch) {
    pthread_mutex_lock(&g_gpu_mu);
    for (int i = 0; i < CM_GPU_MAX_TICKETS; i++) {
        if (g_tickets[i].state == SLOT_FREE) {
            uint64_t gen = g_ticket_gen++;
            uint64_t tid = (gen << 8u) | (uint64_t)i;
            g_tickets[i].gen_id = tid;
            g_tickets[i].state = SLOT_SUBMITTED;
            g_tickets[i].batch = batch;
            g_tickets[i].wait_rc = 0;
            pthread_mutex_unlock(&g_gpu_mu);
            return tid;
        }
    }
    pthread_mutex_unlock(&g_gpu_mu);
    return 0ULL;
}

void* cm_gpu_batch_submit_detach(void* batch_p) {
    g_gpu_last_status = CM_GPU_OK;
    cm_gpu_batch_shell* bsh = (cm_gpu_batch_shell*)batch_p;
    if (!bsh || !bsh->inner || bsh->inner->submitted) {
        g_gpu_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    cm_gpu_batch_inner* b = bsh->inner;
    const CmGpuProviderV1* api = b->ctx->api;
    void* drv = b->ctx->drv_ctx;
    void* st = b->stream ? b->stream->drv_stream : NULL;
    (void)api->ctx_set_current(drv);

    for (int i = 0; i < b->n_ops; i++) {
        cm_gpu_op* op = &b->ops[i];
        int32_t rc = 0;
        if (op->kind == 1) {
            rc = api->enqueue_h2d(drv, st, b->rw_slots[op->slot_b]->dev_ptr,
                                  b->pin_slots[op->slot_a]->host_ptr, b->rw_slots[op->slot_b]->nbytes);
        } else if (op->kind == 2) {
            rc = api->enqueue_d2h(drv, st, b->pin_slots[op->slot_b]->host_ptr,
                                  b->rw_slots[op->slot_a]->dev_ptr, b->rw_slots[op->slot_a]->nbytes);
        } else if (op->kind == 3) {
            rc = api->enqueue_scale_f32(drv, st, b->rw_slots[op->slot_a]->dev_ptr,
                                        b->rw_slots[op->slot_a]->n_elems, op->scalar);
        } else if (op->kind == 4) {
            rc = api->enqueue_axpy_f32(drv, st, b->rw_slots[op->slot_a]->dev_ptr,
                                       b->ro_slots[op->slot_b]->dev_ptr,
                                       b->rw_slots[op->slot_a]->n_elems, op->scalar);
        }
        if (rc != 0) {
            if (i > 0) {
                /* Earlier ops are already queued on st: record a fence so batch.close() defers freeing bound buffers */
                b->fence = api->fence_record(drv, st, b->delay_ms);
            }
            g_gpu_last_status = CM_GPU_ERR_LOST;
            return NULL;
        }
    }

    uint64_t fence = api->fence_record(drv, st, b->delay_ms);
    if (fence == 0ULL) {
        g_gpu_last_status = CM_GPU_ERR_LOST;
        return NULL;
    }
    b->fence = fence;
    b->submitted = 1;

    uint64_t tid = cm_gpu_alloc_ticket_slot(b);
    if (tid == 0ULL) {
        g_gpu_last_status = CM_GPU_ERR_QFULL;
        return NULL;
    }
    cm_gpu_ticket_shell* tsh = (cm_gpu_ticket_shell*)calloc(1u, sizeof(cm_gpu_ticket_shell));
    if (!tsh) {
        pthread_mutex_lock(&g_gpu_mu);
        int idx = (int)(tid & 0xFFu);
        if (g_tickets[idx].gen_id == tid) {
            g_tickets[idx].state = SLOT_FREE;
            g_tickets[idx].batch = NULL;
        }
        pthread_mutex_unlock(&g_gpu_mu);
        g_gpu_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    tsh->ticket_id = tid;
    bsh->inner = NULL; /* shell-detached */
    atomic_fetch_add_explicit(&g_gpu_live_handles, 1, memory_order_relaxed);
    return tsh;
}

static void cm_gpu_retire_ticket_id_o1(uint64_t tid) {
    if (tid == 0ULL) return;
    int idx = (int)(tid & 0xFFu);
    cm_gpu_batch_inner* retire_batch = NULL;
    pthread_mutex_lock(&g_gpu_mu);
    if (g_tickets[idx].gen_id == tid) {
        if (g_tickets[idx].state == SLOT_AWAITING) {
            /* F3 worker is still executing fence_wait; orphan it so worker cleans up safely once fence completes */
            g_tickets[idx].state = SLOT_ORPHANED;
        } else if (g_tickets[idx].state == SLOT_SUBMITTED || g_tickets[idx].state == SLOT_COMPLETED) {
            retire_batch = g_tickets[idx].batch;
            g_tickets[idx].batch = NULL;
            g_tickets[idx].state = SLOT_FREE;
            g_tickets[idx].gen_id = 0ULL;
        }
    }
    pthread_mutex_unlock(&g_gpu_mu);
    if (retire_batch) {
        cm_gpu_batch_retire_o1(retire_batch);
    }
}

void cm_gpu_ticket_close(void* p) {
    if (!p) return;
    cm_gpu_ticket_shell* sh = (cm_gpu_ticket_shell*)p;
    if (sh->ticket_id != 0ULL) {
        cm_gpu_retire_ticket_id_o1(sh->ticket_id);
        sh->ticket_id = 0ULL;
    }
    free(sh);
    atomic_fetch_sub_explicit(&g_gpu_live_handles, 1, memory_order_relaxed);
}

int64_t cm_gpu_ticket_begin_await(void* ticket_p) {
    cm_gpu_ticket_shell* sh = (cm_gpu_ticket_shell*)ticket_p;
    if (!sh || sh->ticket_id == 0ULL) return 0;
    uint64_t tid = sh->ticket_id;
    int idx = (int)(tid & 0xFFu);
    pthread_mutex_lock(&g_gpu_mu);
    if (g_tickets[idx].gen_id != tid || g_tickets[idx].state != SLOT_SUBMITTED) {
        pthread_mutex_unlock(&g_gpu_mu);
        return 0;
    }
    /* Keep state == SLOT_SUBMITTED until the F3 worker actually enters cm_gpu_f3_await_ticket,
       so pre-dispatch cancellation retires the batch immediately instead of permanently orphaning it. */
    pthread_mutex_unlock(&g_gpu_mu);
    return (int64_t)tid;
}

/* Stage F3 blocking worker function (runs on OS worker pool thread, NEVER touches rt_blocks / rt_task). */
int64_t cm_gpu_f3_await_ticket(int64_t ticket_id, int64_t wait_ms) {
    uint64_t tid = (uint64_t)ticket_id;
    if (tid == 0ULL) return CM_GPU_ERR_INPUT;
    int idx = (int)(tid & 0xFFu);
    int32_t bounded_wait = (wait_ms <= 0) ? 0 : (wait_ms > INT32_MAX ? INT32_MAX : (int32_t)wait_ms);

    pthread_mutex_lock(&g_gpu_mu);
    if (g_tickets[idx].gen_id != tid) {
        pthread_mutex_unlock(&g_gpu_mu);
        return CM_GPU_ERR_CANCEL;
    }
    if (g_tickets[idx].state != SLOT_SUBMITTED) {
        pthread_mutex_unlock(&g_gpu_mu);
        return CM_GPU_ERR_INPUT;
    }
    g_tickets[idx].state = SLOT_AWAITING;
    cm_gpu_batch_inner* batch = g_tickets[idx].batch;
    cm_gpu_ctx_inner* ctx = batch->ctx;
    uint64_t fence = batch->fence;
    cm_gpu_ctx_retain(ctx);
    g_active_f3_waits++;
    pthread_mutex_unlock(&g_gpu_mu);

    (void)ctx->api->ctx_set_current(ctx->drv_ctx);
    int32_t wrc = ctx->api->fence_wait(ctx->drv_ctx, fence, bounded_wait);

    cm_gpu_batch_inner* orphan_batch = NULL;
    cm_gpu_reclaim_node* ready_reclaim = NULL;
    pthread_mutex_lock(&g_gpu_mu);
    if (g_tickets[idx].gen_id == tid) {
        if (g_tickets[idx].state == SLOT_ORPHANED) {
            orphan_batch = g_tickets[idx].batch;
            g_tickets[idx].batch = NULL;
            g_tickets[idx].state = SLOT_FREE;
            g_tickets[idx].gen_id = 0ULL;
        } else {
            g_tickets[idx].wait_rc = wrc;
            g_tickets[idx].state = SLOT_COMPLETED;
        }
    }
    ready_reclaim = cm_gpu_reclaim_pop_ready_locked();
    g_active_f3_waits--;
    pthread_cond_broadcast(&g_gpu_cv);
    pthread_mutex_unlock(&g_gpu_mu);

    if (orphan_batch) {
        cm_gpu_batch_retire_o1(orphan_batch);
    }
    cm_gpu_reclaim_run_list(ready_reclaim);
    cm_gpu_ctx_release(ctx);

    if (wrc == 0) return CM_GPU_OK;
    if (wrc == -2) return CM_GPU_ERR_TIMEOUT;
    return CM_GPU_ERR_LOST;
}

void* cm_gpu_ticket_claim_batch(void* ticket_p) {
    g_gpu_last_status = CM_GPU_OK;
    cm_gpu_ticket_shell* sh = (cm_gpu_ticket_shell*)ticket_p;
    if (!sh || sh->ticket_id == 0ULL) {
        g_gpu_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    uint64_t tid = sh->ticket_id;
    int idx = (int)(tid & 0xFFu);
    cm_gpu_batch_inner* batch = NULL;
    int32_t wrc = -1;

    pthread_mutex_lock(&g_gpu_mu);
    if (g_tickets[idx].gen_id == tid && g_tickets[idx].state == SLOT_COMPLETED) {
        batch = g_tickets[idx].batch;
        wrc = g_tickets[idx].wait_rc;
        g_tickets[idx].batch = NULL;
        g_tickets[idx].state = SLOT_FREE;
        g_tickets[idx].gen_id = 0ULL;
    }
    pthread_mutex_unlock(&g_gpu_mu);
    sh->ticket_id = 0ULL;

    if (!batch || wrc != 0) {
        if (batch) cm_gpu_batch_retire_o1(batch);
        g_gpu_last_status = (wrc == -2) ? CM_GPU_ERR_TIMEOUT : CM_GPU_ERR_LOST;
        return NULL;
    }
    if (batch->fence != 0ULL) {
        batch->ctx->api->fence_destroy(batch->ctx->drv_ctx, batch->fence);
        batch->fence = 0ULL;
    }
    cm_gpu_batch_shell* bsh = (cm_gpu_batch_shell*)calloc(1u, sizeof(cm_gpu_batch_shell));
    if (!bsh) {
        cm_gpu_batch_retire_o1(batch);
        g_gpu_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    bsh->inner = batch;
    atomic_fetch_add_explicit(&g_gpu_live_handles, 1, memory_order_relaxed);
    return bsh;
}

void cm_gpu_ticket_orphan(void* ticket_p) {
    cm_gpu_ticket_shell* sh = (cm_gpu_ticket_shell*)ticket_p;
    if (!sh || sh->ticket_id == 0ULL) return;
    cm_gpu_retire_ticket_id_o1(sh->ticket_id);
    sh->ticket_id = 0ULL;
}

int64_t cm_gpu_ticket_ctrl(void* ticket_p, int64_t op) {
    if (op == 0) return cm_gpu_ticket_begin_await(ticket_p);
    cm_gpu_ticket_orphan(ticket_p);
    return 0;
}

void* cm_gpu_batch_take_dev(void* batch_p, int64_t slot) {
    g_gpu_last_status = CM_GPU_OK;
    cm_gpu_batch_shell* bsh = (cm_gpu_batch_shell*)batch_p;
    if (!bsh || !bsh->inner || slot < 0 || slot >= bsh->inner->n_rw || !bsh->inner->rw_slots[slot]) {
        g_gpu_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    cm_gpu_tensor_shell* dsh = (cm_gpu_tensor_shell*)calloc(1u, sizeof(cm_gpu_tensor_shell));
    if (!dsh) {
        g_gpu_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    dsh->inner = bsh->inner->rw_slots[slot];
    bsh->inner->rw_slots[slot] = NULL;
    atomic_fetch_add_explicit(&g_gpu_live_handles, 1, memory_order_relaxed);
    return dsh;
}

void* cm_gpu_batch_take_pinned(void* batch_p, int64_t slot) {
    g_gpu_last_status = CM_GPU_OK;
    cm_gpu_batch_shell* bsh = (cm_gpu_batch_shell*)batch_p;
    if (!bsh || !bsh->inner || slot < 0 || slot >= bsh->inner->n_pin || !bsh->inner->pin_slots[slot]) {
        g_gpu_last_status = CM_GPU_ERR_INPUT;
        return NULL;
    }
    cm_gpu_pinned_shell* psh = (cm_gpu_pinned_shell*)calloc(1u, sizeof(cm_gpu_pinned_shell));
    if (!psh) {
        g_gpu_last_status = CM_GPU_ERR_OOM;
        return NULL;
    }
    psh->inner = bsh->inner->pin_slots[slot];
    bsh->inner->pin_slots[slot] = NULL;
    atomic_fetch_add_explicit(&g_gpu_live_handles, 1, memory_order_relaxed);
    return psh;
}

int64_t cm_gpu_reclaim_poll(void) {
    pthread_mutex_lock(&g_gpu_mu);
    cm_gpu_reclaim_node* ready = cm_gpu_reclaim_pop_ready_locked();
    int64_t rem = g_reclaim_pending;
    pthread_mutex_unlock(&g_gpu_mu);
    cm_gpu_reclaim_run_list(ready);
    return rem;
}

/* Stage F3 blocking drain: waits for active F3 waits and pending deferred fences so all VRAM is freed cleanly. */
int64_t cm_gpu_f3_reclaim_drain(int64_t timeout_ms) {
    if (timeout_ms <= 0) timeout_ms = 2000;
    struct timespec start;
    clock_gettime(CLOCK_MONOTONIC, &start);

    for (;;) {
        pthread_mutex_lock(&g_gpu_mu);
        cm_gpu_reclaim_node* ready = cm_gpu_reclaim_pop_ready_locked();
        int64_t active = g_active_f3_waits;
        int64_t pend = g_reclaim_pending;
        pthread_mutex_unlock(&g_gpu_mu);

        cm_gpu_reclaim_run_list(ready);
        if (active == 0 && pend == 0) return 0;

        struct timespec now;
        clock_gettime(CLOCK_MONOTONIC, &now);
        int64_t elapsed_ms = (int64_t)(now.tv_sec - start.tv_sec) * 1000 +
                             (int64_t)(now.tv_nsec - start.tv_nsec) / 1000000;
        if (elapsed_ms >= timeout_ms) {
            return pend + active;
        }
        struct timespec sl = { 0, 5000000L }; /* 5 ms */
        nanosleep(&sl, NULL);
    }
}

int64_t cm_gpu_f32_set(uint8_t* buf, size_t n, int64_t idx, double val) {
    if (!buf || idx < 0 || (uint64_t)idx >= n / sizeof(float)) return 0;
    float f = (float)val;
    memcpy(buf + (size_t)idx * sizeof(float), &f, sizeof(float));
    return 1;
}

double cm_gpu_f32_get(const uint8_t* buf, size_t n, int64_t idx) {
    if (!buf || idx < 0 || (uint64_t)idx >= n / sizeof(float)) return 0.0;
    float f = 0.0f;
    memcpy(&f, buf + (size_t)idx * sizeof(float), sizeof(float));
    return (double)f;
}
