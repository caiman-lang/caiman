/* B-2381 / B-2441 (DECISIONS 119.2; docs/spec/STD_ONNX.md): POSIX dlopen shim for ONNX Runtime C API
   (OrtApiBase / OrtApi). Mutex-guarded shared OrtEnv + dlopen cache with process-exit cleanup (0 LSan leaks),
   zero per-call malloc/free in *_into paths, and dynamic CAIMAN_ORT_LIB / standard path resolution. */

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
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define CM_ONNX_MAX_BYTES (64u * 1024u * 1024u)
#define CM_ONNX_MAX_DIMS 8

#define CM_OX_OK 0
#define CM_OX_ERR_LIB (-1)
#define CM_OX_ERR_MODEL (-2)
#define CM_OX_ERR_SHAPE (-3)
#define CM_OX_ERR_RUN (-4)
#define CM_OX_ERR_INPUT (-5)

#define CM_ORT_TYPE_FLOAT 1
#define CM_ORT_TYPE_UINT8 2

#define CM_ORT_LOG_ERROR 3
#define CM_ORT_ALLOC_DEVICE 1
#define CM_ORT_MEM_DEFAULT 0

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
typedef struct OrtApiBase OrtApiBase;
typedef struct OrtApi OrtApi;

/* Binary-compatible ONNX Runtime 1.x OrtApiBase / OrtApi vtable prefix (slots 0..99). */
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
    void *SetIntraOpNumThreads;                                                     /* 24 */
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
    void *CreateTensorAsOrtValue;                                                   /* 47 */
    OrtStatus *(*CreateTensorWithDataAsOrtValue)(const OrtMemoryInfo *info,
                                                 void *p_data, size_t p_data_len,
                                                 const int64_t *shape,
                                                 size_t shape_len, int type,
                                                 OrtValue **out);                   /* 48 */
    OrtStatus *(*IsTensor)(const OrtValue *value, int *out);                        /* 49 */
    OrtStatus *(*GetTensorMutableData)(OrtValue *value, void **out);                /* 50 */
    void *FillStringTensor;                                                         /* 51 */
    void *GetStringTensorDataLength;                                                /* 52 */
    void *GetStringTensorContent;                                                   /* 53 */
    void *CastTypeInfoToTensorInfo;                                                 /* 54 */
    void *GetOnnxTypeFromTypeInfo;                                                  /* 55 */
    void *CreateTensorTypeAndShapeInfo;                                             /* 56 */
    void *SetTensorElementType;                                                     /* 57 */
    void *SetDimensions;                                                            /* 58 */
    OrtStatus *(*GetTensorElementType)(const OrtTensorTypeAndShapeInfo *info,
                                       int *out);                                   /* 59 */
    OrtStatus *(*GetDimensionsCount)(const OrtTensorTypeAndShapeInfo *info,
                                     size_t *out);                                  /* 60 */
    OrtStatus *(*GetDimensions)(const OrtTensorTypeAndShapeInfo *info,
                                int64_t *dim_values, size_t dim_values_length);     /* 61 */
    void *GetSymbolicDimensions;                                                    /* 62 */
    OrtStatus *(*GetTensorShapeElementCount)(const OrtTensorTypeAndShapeInfo *info,
                                             size_t *out);                          /* 63 */
    OrtStatus *(*GetTensorTypeAndShape)(const OrtValue *value,
                                        OrtTensorTypeAndShapeInfo **out);           /* 64 */
    void *GetTypeInfo;                                                              /* 65 */
    void *GetValueType;                                                             /* 66 */
    void *CreateMemoryInfo;                                                         /* 67 */
    OrtStatus *(*CreateCpuMemoryInfo)(int type, int mem_type, OrtMemoryInfo **out); /* 68 */
    void *CompareMemoryInfo;                                                        /* 69 */
    void *MemoryInfoGetName;                                                        /* 70 */
    void *MemoryInfoGetId;                                                          /* 71 */
    void *MemoryInfoGetMemType;                                                     /* 72 */
    void *MemoryInfoGetType;                                                        /* 73 */
    void *AllocatorAlloc;                                                           /* 74 */
    OrtStatus *(*AllocatorFree)(OrtAllocator *allocator, void *p);                  /* 75 */
    void *AllocatorGetInfo;                                                         /* 76 */
    OrtStatus *(*GetAllocatorWithDefaultOptions)(OrtAllocator **out);               /* 77 */
    void *AddFreeDimensionOverride;                                                 /* 78 */
    void *GetValue;                                                                 /* 79 */
    void *GetValueCount;                                                            /* 80 */
    void *CreateValue;                                                              /* 81 */
    void *CreateOpaqueValue;                                                        /* 82 */
    void *GetOpaqueValue;                                                           /* 83 */
    void *KernelInfoGetAttribute_float;                                             /* 84 */
    void *KernelInfoGetAttribute_int64;                                             /* 85 */
    void *KernelInfoGetAttribute_string;                                            /* 86 */
    void *KernelContext_GetInputCount;                                              /* 87 */
    void *KernelContext_GetOutputCount;                                             /* 88 */
    void *KernelContext_GetInput;                                                   /* 89 */
    void *KernelContext_GetOutput;                                                  /* 90 */
    void (*ReleaseEnv)(OrtEnv *input);                                              /* 91 */
    void (*ReleaseStatus)(OrtStatus *input);                                        /* 92 */
    void (*ReleaseMemoryInfo)(OrtMemoryInfo *input);                                /* 93 */
    void (*ReleaseSession)(OrtSession *input);                                      /* 94 */
    void (*ReleaseValue)(OrtValue *input);                                          /* 95 */
    void (*ReleaseRunOptions)(OrtRunOptions *input);                                /* 96 */
    void (*ReleaseTypeInfo)(OrtTypeInfo *input);                                    /* 97 */
    void (*ReleaseTensorTypeAndShapeInfo)(OrtTensorTypeAndShapeInfo *input);        /* 98 */
    void (*ReleaseSessionOptions)(OrtSessionOptions *input);                        /* 99 */
};

typedef struct {
    void *dl;
    const OrtApi *api;
    OrtEnv *env;
    char key[PATH_MAX];
    int64_t refs;
} cm_onnx_rt;

typedef struct {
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
    char last_err[512];
} cm_onnx_sess;

static pthread_mutex_t cm_onnx_mu = PTHREAD_MUTEX_INITIALIZER;
static cm_onnx_rt *cm_onnx_cached_rt = NULL;
static int64_t cm_onnx_live_cnt = 0;
static int64_t cm_onnx_closed_cnt = 0;
static _Thread_local int64_t cm_onnx_open_rc = 0;
static _Thread_local char cm_onnx_open_err[512] = "";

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
/* On macOS dyld4, calling dlsym() for a missing symbol allocates an internal error string via
   dyld4::APIs::setErrorString that LeakSanitizer reports as a 256-byte leak. Pre-check the loaded
   Mach-O image's LC_SYMTAB when present (deferring to dlsym on LC_REEXPORT_DYLIB umbrella images)
   so missing OrtGetApiBase never triggers dyld4::setErrorString. */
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

static void *open_ort_dl(char *loaded_path, size_t loaded_cap) {
    char resolved[PATH_MAX];
    const char *override = getenv("CAIMAN_ORT_LIB");
    if (override != NULL) {
        if (override[0] == '\0') {
            copy_err_msg(cm_onnx_open_err, sizeof cm_onnx_open_err,
                         "CAIMAN_ORT_LIB is empty");
            return NULL;
        }
        if (strchr(override, '/')) {
            if (!file_readable(override)) {
                copy_err_msg(cm_onnx_open_err, sizeof cm_onnx_open_err,
                             "CAIMAN_ORT_LIB path not readable");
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
        copy_err_msg(cm_onnx_open_err, sizeof cm_onnx_open_err,
                     "CAIMAN_ORT_LIB library name not found");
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
        copy_err_msg(cm_onnx_open_err, sizeof cm_onnx_open_err,
                     "OrtGetApiBase symbol not found");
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
    copy_err_msg(rt->key, sizeof rt->key, req_key);
    /* One ref for cm_onnx_cached_rt and one ref returned to the caller. */
    rt->refs = 2;
    cm_onnx_cached_rt = rt;
    return rt;
}

void *cm_onnx_session_open(const char *path, size_t n) {
    cm_onnx_open_rc = CM_OX_OK;
    cm_onnx_open_err[0] = '\0';
    if (!path || n == 0 || n > (size_t)INT_MAX - 1 || memchr(path, 0, n)) {
        cm_onnx_open_rc = CM_OX_ERR_INPUT;
        copy_err_msg(cm_onnx_open_err, sizeof cm_onnx_open_err, "invalid model path");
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
    s->rt = rt;
    s->api = api;

    OrtStatus *st = api->CreateSessionOptions(&s->opts);
    if (record_ort_status(api, st, cm_onnx_open_err, sizeof cm_onnx_open_err)) goto fail;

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
    pthread_mutex_unlock(&cm_onnx_mu);
    return s;

fail:
    free(cpath);
    free(s->in_name);
    free(s->out_name);
    if (s->mem_info) api->ReleaseMemoryInfo(s->mem_info);
    if (s->sess) api->ReleaseSession(s->sess);
    if (s->opts) api->ReleaseSessionOptions(s->opts);
    cm_onnx_rt_release_locked(rt);
    free(s);
    cm_onnx_open_rc = CM_OX_ERR_MODEL;
    pthread_mutex_unlock(&cm_onnx_mu);
    return NULL;
}

int64_t cm_onnx_open_status(void) {
    return cm_onnx_open_rc;
}

void cm_onnx_session_close(void *h) {
    if (!h) return;
    cm_onnx_sess *s = (cm_onnx_sess *)h;
    const OrtApi *api = s->api;
    free(s->out_buf);
    free(s->in_name);
    free(s->out_name);
    if (s->mem_info) api->ReleaseMemoryInfo(s->mem_info);
    if (s->sess) api->ReleaseSession(s->sess);
    if (s->opts) api->ReleaseSessionOptions(s->opts);
    pthread_mutex_lock(&cm_onnx_mu);
    cm_onnx_rt_release_locked(s->rt);
    cm_onnx_live_cnt--;
    cm_onnx_closed_cnt++;
    pthread_mutex_unlock(&cm_onnx_mu);
    free(s);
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

static int64_t run_tensor_common(cm_onnx_sess *s, const uint8_t *in_p, size_t in_n,
                                 int64_t rows, int64_t cols, int elem_type,
                                 int direct_mode, uint8_t *direct_out, size_t direct_cap) {
    if (!s || !s->sess || !s->api) return CM_OX_ERR_INPUT;
    s->last_err[0] = '\0';
    if (rows <= 0 || cols <= 0) {
        copy_err_msg(s->last_err, sizeof s->last_err, "tensor dimensions must be positive");
        return CM_OX_ERR_INPUT;
    }
    size_t elem_size = (elem_type == CM_ORT_TYPE_FLOAT) ? 4u : 1u;
    if (rows > INT64_MAX / cols) {
        copy_err_msg(s->last_err, sizeof s->last_err, "tensor element count overflow");
        return CM_OX_ERR_INPUT;
    }
    int64_t elems = rows * cols;
    if ((uint64_t)elems > (uint64_t)CM_ONNX_MAX_BYTES / elem_size) {
        copy_err_msg(s->last_err, sizeof s->last_err, "input tensor exceeds byte limit");
        return CM_OX_ERR_INPUT;
    }
    size_t expected = (size_t)elems * elem_size;
    if (in_n != expected) {
        snprintf(s->last_err, sizeof s->last_err,
                 "input byte length %zu does not match [%lld, %lld] (%zu bytes)",
                 in_n, (long long)rows, (long long)cols, expected);
        return CM_OX_ERR_SHAPE;
    }
    uint8_t dummy_byte = 0;
    void *in_data = (expected > 0 && in_p != NULL) ? (void *)(uintptr_t)in_p : (void *)&dummy_byte;
    if (expected > 0 && in_p == NULL) {
        copy_err_msg(s->last_err, sizeof s->last_err, "null input tensor buffer");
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
    if (out_type != elem_type) {
        snprintf(s->last_err, sizeof s->last_err,
                 "output tensor element type %d does not match expected %d",
                 out_type, elem_type);
        rc = CM_OX_ERR_SHAPE;
        goto cleanup;
    }

    size_t ndims = 0;
    st = api->GetDimensionsCount(info, &ndims);
    if (record_ort_status(api, st, s->last_err, sizeof s->last_err)) {
        rc = CM_OX_ERR_SHAPE;
        goto cleanup;
    }
    if (ndims > 0 && ndims <= CM_ONNX_MAX_DIMS) {
        int64_t dims[CM_ONNX_MAX_DIMS];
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
    if (out_elems > (size_t)CM_ONNX_MAX_BYTES / elem_size) {
        copy_err_msg(s->last_err, sizeof s->last_err, "output tensor exceeds byte limit");
        rc = CM_OX_ERR_SHAPE;
        goto cleanup;
    }
    size_t out_bytes = out_elems * elem_size;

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
    return rc;
}

int64_t cm_onnx_run_f32(void *h, const uint8_t *in_p, size_t in_n, int64_t rows, int64_t cols) {
    return run_tensor_common((cm_onnx_sess *)h, in_p, in_n, rows, cols, CM_ORT_TYPE_FLOAT, 0, NULL, 0);
}

int64_t cm_onnx_run_u8(void *h, const uint8_t *in_p, size_t in_n, int64_t rows, int64_t cols) {
    return run_tensor_common((cm_onnx_sess *)h, in_p, in_n, rows, cols, CM_ORT_TYPE_UINT8, 0, NULL, 0);
}

int64_t cm_onnx_copy_out(void *h, uint8_t *dst, size_t cap) {
    cm_onnx_sess *s = (cm_onnx_sess *)h;
    if (!s || (s->out_len > 0 && !dst)) return CM_OX_ERR_INPUT;
    if (cap < s->out_len) return CM_OX_ERR_SHAPE;
    if (s->out_len > 0) memcpy(dst, s->out_buf, s->out_len);
    return (int64_t)s->out_len;
}

int64_t cm_onnx_run_f32_into(void *h, const uint8_t *in_p, size_t in_n,
                             int64_t rows, int64_t cols, uint8_t *out_p, size_t out_cap) {
    return run_tensor_common((cm_onnx_sess *)h, in_p, in_n, rows, cols, CM_ORT_TYPE_FLOAT, 1, out_p, out_cap);
}

int64_t cm_onnx_run_u8_into(void *h, const uint8_t *in_p, size_t in_n,
                            int64_t rows, int64_t cols, uint8_t *out_p, size_t out_cap) {
    return run_tensor_common((cm_onnx_sess *)h, in_p, in_n, rows, cols, CM_ORT_TYPE_UINT8, 1, out_p, out_cap);
}

int64_t cm_onnx_last_err_len(void *h) {
    if (h) {
        const char *msg = ((cm_onnx_sess *)h)->last_err;
        return msg ? (int64_t)strlen(msg) : 0;
    }
    return (int64_t)strlen(cm_onnx_open_err);
}

int64_t cm_onnx_last_err_copy(void *h, uint8_t *buf, size_t cap) {
    if (cap > 0 && !buf) return 0;
    if (h) {
        const char *msg = ((cm_onnx_sess *)h)->last_err;
        if (!msg) return 0;
        size_t n = strlen(msg);
        if (n > cap) n = cap;
        if (n > 0) memcpy(buf, msg, n);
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
    if (n >= sizeof s->last_err) n = sizeof s->last_err - 1;
    if (n > 0 && msg) memcpy(s->last_err, msg, n);
    s->last_err[n] = '\0';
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
