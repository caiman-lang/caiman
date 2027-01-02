/* Self-contained C11 mock ONNX Runtime shared library for prototype/tests/onnx_ffi.rs.
   Exports OrtGetApiBase with the OrtApiBase / OrtApi vtable layout expected by std/onnx/cm_onnx.c. */

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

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

struct OrtStatus {
    int code;
    char *msg;
};

struct OrtEnv {
    int log_level;
    char *logid;
};

struct OrtSessionOptions {
    int dummy;
};

struct OrtMemoryInfo {
    int type;
    int mem_type;
};

struct OrtAllocator {
    int dummy;
};

enum mock_kind {
    MODEL_F32_PRIMARY = 1,
    MODEL_F32_FALLBACK = 2,
    MODEL_U8_OCR_PRIMARY = 3,
    MODEL_U8_OCR_FALLBACK = 4,
    MODEL_EMPTY_IO = 5,
    MODEL_TYPE_MISMATCH = 6,
    MODEL_BAD_UTF8 = 7
};

struct OrtSession {
    enum mock_kind kind;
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
    size_t ndims;
    int64_t dims[8];
    size_t elem_count;
    uint8_t *data;
    size_t data_bytes;
};

struct OrtApiBase {
    const OrtApi *(*GetApi)(uint32_t version);
    const char *(*GetVersionString)(void);
};

struct OrtApi {
    OrtStatus *(*CreateStatus)(int code, const char *msg);
    int (*GetErrorCode)(const OrtStatus *status);
    const char *(*GetErrorMessage)(const OrtStatus *status);
    OrtStatus *(*CreateEnv)(int log_level, const char *logid, OrtEnv **out);
    void *CreateEnvWithCustomLogger;
    void *EnableTelemetryEvents;
    void *DisableTelemetryEvents;
    OrtStatus *(*CreateSession)(const OrtEnv *env, const char *model_path,
                                const OrtSessionOptions *options, OrtSession **out);
    void *CreateSessionFromArray;
    OrtStatus *(*Run)(OrtSession *sess, const OrtRunOptions *run_options,
                      const char *const *input_names, const OrtValue *const *inputs,
                      size_t input_len, const char *const *output_names,
                      size_t output_names_len, OrtValue **outputs);
    OrtStatus *(*CreateSessionOptions)(OrtSessionOptions **out);
    void *SetOptimizedModelFilePath;
    void *CloneSessionOptions;
    void *SetSessionExecutionMode;
    void *EnableProfiling;
    void *DisableProfiling;
    void *EnableMemPattern;
    void *DisableMemPattern;
    void *EnableCpuMemArena;
    void *DisableCpuMemArena;
    void *SetSessionLogId;
    void *SetSessionLogVerbosityLevel;
    void *SetSessionLogSeverityLevel;
    void *SetSessionGraphOptimizationLevel;
    void *SetIntraOpNumThreads;
    void *SetInterOpNumThreads;
    void *CreateCustomOpDomain;
    void *CustomOpDomain_Add;
    void *AddCustomOpDomain;
    void *RegisterCustomOpsLibrary;
    OrtStatus *(*SessionGetInputCount)(const OrtSession *sess, size_t *out);
    OrtStatus *(*SessionGetOutputCount)(const OrtSession *sess, size_t *out);
    void *SessionGetOverridableInitializerCount;
    void *SessionGetInputTypeInfo;
    void *SessionGetOutputTypeInfo;
    void *SessionGetOverridableInitializerTypeInfo;
    OrtStatus *(*SessionGetInputName)(const OrtSession *sess, size_t index,
                                      OrtAllocator *allocator, char **value);
    OrtStatus *(*SessionGetOutputName)(const OrtSession *sess, size_t index,
                                       OrtAllocator *allocator, char **value);
    void *SessionGetOverridableInitializerName;
    void *CreateRunOptions;
    void *RunOptionsSetRunLogVerbosityLevel;
    void *RunOptionsSetRunLogSeverityLevel;
    void *RunOptionsSetRunTag;
    void *RunOptionsGetRunLogVerbosityLevel;
    void *RunOptionsGetRunLogSeverityLevel;
    void *RunOptionsGetRunTag;
    void *RunOptionsSetTerminate;
    void *RunOptionsUnsetTerminate;
    void *CreateTensorAsOrtValue;
    OrtStatus *(*CreateTensorWithDataAsOrtValue)(const OrtMemoryInfo *info,
                                                 void *p_data, size_t p_data_len,
                                                 const int64_t *shape,
                                                 size_t shape_len, int type,
                                                 OrtValue **out);
    OrtStatus *(*IsTensor)(const OrtValue *value, int *out);
    OrtStatus *(*GetTensorMutableData)(OrtValue *value, void **out);
    void *FillStringTensor;
    void *GetStringTensorDataLength;
    void *GetStringTensorContent;
    void *CastTypeInfoToTensorInfo;
    void *GetOnnxTypeFromTypeInfo;
    void *CreateTensorTypeAndShapeInfo;
    void *SetTensorElementType;
    void *SetDimensions;
    OrtStatus *(*GetTensorElementType)(const OrtTensorTypeAndShapeInfo *info, int *out);
    OrtStatus *(*GetDimensionsCount)(const OrtTensorTypeAndShapeInfo *info, size_t *out);
    OrtStatus *(*GetDimensions)(const OrtTensorTypeAndShapeInfo *info,
                                int64_t *dim_values, size_t dim_values_length);
    void *GetSymbolicDimensions;
    OrtStatus *(*GetTensorShapeElementCount)(const OrtTensorTypeAndShapeInfo *info, size_t *out);
    OrtStatus *(*GetTensorTypeAndShape)(const OrtValue *value, OrtTensorTypeAndShapeInfo **out);
    void *GetTypeInfo;
    void *GetValueType;
    void *CreateMemoryInfo;
    OrtStatus *(*CreateCpuMemoryInfo)(int type, int mem_type, OrtMemoryInfo **out);
    void *CompareMemoryInfo;
    void *MemoryInfoGetName;
    void *MemoryInfoGetId;
    void *MemoryInfoGetMemType;
    void *MemoryInfoGetType;
    void *AllocatorAlloc;
    OrtStatus *(*AllocatorFree)(OrtAllocator *allocator, void *p);
    void *AllocatorGetInfo;
    OrtStatus *(*GetAllocatorWithDefaultOptions)(OrtAllocator **out);
    void *AddFreeDimensionOverride;
    void *GetValue;
    void *GetValueCount;
    void *CreateValue;
    void *CreateOpaqueValue;
    void *GetOpaqueValue;
    void *KernelInfoGetAttribute_float;
    void *KernelInfoGetAttribute_int64;
    void *KernelInfoGetAttribute_string;
    void *KernelContext_GetInputCount;
    void *KernelContext_GetOutputCount;
    void *KernelContext_GetInput;
    void *KernelContext_GetOutput;
    void (*ReleaseEnv)(OrtEnv *input);
    void (*ReleaseStatus)(OrtStatus *input);
    void (*ReleaseMemoryInfo)(OrtMemoryInfo *input);
    void (*ReleaseSession)(OrtSession *input);
    void (*ReleaseValue)(OrtValue *input);
    void (*ReleaseRunOptions)(OrtRunOptions *input);
    void (*ReleaseTypeInfo)(OrtTypeInfo *input);
    void (*ReleaseTensorTypeAndShapeInfo)(OrtTensorTypeAndShapeInfo *input);
    void (*ReleaseSessionOptions)(OrtSessionOptions *input);
};

static OrtAllocator g_mock_alloc = { 1 };

static char *mock_strdup(const char *s) {
    size_t n = s ? strlen(s) : 0;
    char *p = (char *)malloc(n + 1);
    if (!p) return NULL;
    if (n > 0) memcpy(p, s, n);
    p[n] = '\0';
    return p;
}

static OrtStatus *mock_create_status(int code, const char *msg) {
    OrtStatus *st = (OrtStatus *)malloc(sizeof(OrtStatus));
    if (!st) return NULL;
    st->code = code;
    st->msg = mock_strdup(msg ? msg : "error");
    return st;
}

static int mock_get_error_code(const OrtStatus *st) {
    return st ? st->code : 0;
}

static const char *mock_get_error_message(const OrtStatus *st) {
    return (st && st->msg) ? st->msg : "";
}

static void mock_release_status(OrtStatus *st) {
    if (!st) return;
    free(st->msg);
    free(st);
}

static OrtStatus *mock_create_env(int log_level, const char *logid, OrtEnv **out) {
    OrtEnv *e = (OrtEnv *)calloc(1, sizeof(OrtEnv));
    if (!e) return mock_create_status(1, "oom");
    e->log_level = log_level;
    e->logid = mock_strdup(logid ? logid : "");
    *out = e;
    return NULL;
}

static void mock_release_env(OrtEnv *e) {
    if (!e) return;
    free(e->logid);
    free(e);
}

static OrtStatus *mock_create_session_options(OrtSessionOptions **out) {
    OrtSessionOptions *o = (OrtSessionOptions *)calloc(1, sizeof(OrtSessionOptions));
    if (!o) return mock_create_status(1, "oom");
    *out = o;
    return NULL;
}

static void mock_release_session_options(OrtSessionOptions *o) {
    free(o);
}

static int ends_with(const char *s, const char *suf) {
    size_t ns = strlen(s);
    size_t nq = strlen(suf);
    return ns >= nq && strcmp(s + (ns - nq), suf) == 0;
}

static OrtStatus *mock_create_session(const OrtEnv *env, const char *model_path,
                                      const OrtSessionOptions *options, OrtSession **out) {
    (void)env;
    (void)options;
    if (!model_path || ends_with(model_path, "bad_model.onnx") || ends_with(model_path, "missing_model.onnx")) {
        return mock_create_status(2, "failed to load model");
    }
    OrtSession *s = (OrtSession *)calloc(1, sizeof(OrtSession));
    if (!s) return mock_create_status(1, "oom");
    if (ends_with(model_path, "empty_io_model.onnx")) s->kind = MODEL_EMPTY_IO;
    else if (ends_with(model_path, "f32_fallback.onnx")) s->kind = MODEL_F32_FALLBACK;
    else if (ends_with(model_path, "u8_ocr_primary.onnx")) s->kind = MODEL_U8_OCR_PRIMARY;
    else if (ends_with(model_path, "u8_ocr_fallback.onnx")) s->kind = MODEL_U8_OCR_FALLBACK;
    else if (ends_with(model_path, "type_mismatch.onnx")) s->kind = MODEL_TYPE_MISMATCH;
    else if (ends_with(model_path, "bad_utf8_ocr.onnx")) s->kind = MODEL_BAD_UTF8;
    else s->kind = MODEL_F32_PRIMARY;
    *out = s;
    return NULL;
}

static void mock_release_session(OrtSession *s) {
    free(s);
}

static OrtStatus *mock_session_get_input_count(const OrtSession *s, size_t *out) {
    *out = (s && s->kind == MODEL_EMPTY_IO) ? 0 : 1;
    return NULL;
}

static OrtStatus *mock_session_get_output_count(const OrtSession *s, size_t *out) {
    *out = (s && s->kind == MODEL_EMPTY_IO) ? 0 : 1;
    return NULL;
}

static OrtStatus *mock_get_allocator(OrtAllocator **out) {
    *out = &g_mock_alloc;
    return NULL;
}

static OrtStatus *mock_allocator_free(OrtAllocator *alloc, void *p) {
    (void)alloc;
    free(p);
    return NULL;
}

static OrtStatus *mock_session_get_input_name(const OrtSession *s, size_t idx,
                                             OrtAllocator *alloc, char **value) {
    (void)s; (void)idx; (void)alloc;
    *value = mock_strdup("input");
    return NULL;
}

static OrtStatus *mock_session_get_output_name(const OrtSession *s, size_t idx,
                                              OrtAllocator *alloc, char **value) {
    (void)s; (void)idx; (void)alloc;
    *value = mock_strdup("output");
    return NULL;
}

static OrtStatus *mock_create_cpu_memory_info(int type, int mem_type, OrtMemoryInfo **out) {
    OrtMemoryInfo *m = (OrtMemoryInfo *)calloc(1, sizeof(OrtMemoryInfo));
    if (!m) return mock_create_status(1, "oom");
    m->type = type;
    m->mem_type = mem_type;
    *out = m;
    return NULL;
}

static void mock_release_memory_info(OrtMemoryInfo *m) {
    free(m);
}

static OrtStatus *mock_create_tensor_with_data(const OrtMemoryInfo *info,
                                               void *p_data, size_t p_data_len,
                                               const int64_t *shape, size_t shape_len,
                                               int type, OrtValue **out) {
    (void)info;
    if (!p_data || !shape || shape_len == 0 || shape_len > 8) {
        return mock_create_status(3, "invalid tensor args");
    }
    OrtValue *v = (OrtValue *)calloc(1, sizeof(OrtValue));
    if (!v) return mock_create_status(1, "oom");
    v->is_tensor = 1;
    v->elem_type = type;
    v->ndims = shape_len;
    size_t elems = 1;
    for (size_t i = 0; i < shape_len; i++) {
        v->dims[i] = shape[i];
        elems *= (size_t)shape[i];
    }
    v->elem_count = elems;
    v->data_bytes = p_data_len;
    v->data = (uint8_t *)malloc(p_data_len ? p_data_len : 1);
    if (!v->data) {
        free(v);
        return mock_create_status(1, "oom");
    }
    if (p_data_len > 0) memcpy(v->data, p_data, p_data_len);
    *out = v;
    return NULL;
}

static void mock_release_value(OrtValue *v) {
    if (!v) return;
    free(v->data);
    free(v);
}

static OrtStatus *mock_is_tensor(const OrtValue *v, int *out) {
    *out = (v && v->is_tensor) ? 1 : 0;
    return NULL;
}

static OrtStatus *mock_get_tensor_mutable_data(OrtValue *v, void **out) {
    if (!v || !v->is_tensor) return mock_create_status(4, "not a tensor");
    *out = v->data;
    return NULL;
}

static OrtStatus *mock_get_tensor_type_and_shape(const OrtValue *v, OrtTensorTypeAndShapeInfo **out) {
    if (!v || !v->is_tensor) return mock_create_status(4, "not a tensor");
    OrtTensorTypeAndShapeInfo *info = (OrtTensorTypeAndShapeInfo *)calloc(1, sizeof(OrtTensorTypeAndShapeInfo));
    if (!info) return mock_create_status(1, "oom");
    info->elem_type = v->elem_type;
    info->ndims = v->ndims;
    memcpy(info->dims, v->dims, sizeof info->dims);
    info->elem_count = v->elem_count;
    *out = info;
    return NULL;
}

static void mock_release_tensor_type_and_shape(OrtTensorTypeAndShapeInfo *info) {
    free(info);
}

static OrtStatus *mock_get_tensor_element_type(const OrtTensorTypeAndShapeInfo *info, int *out) {
    *out = info->elem_type;
    return NULL;
}

static OrtStatus *mock_get_dimensions_count(const OrtTensorTypeAndShapeInfo *info, size_t *out) {
    *out = info->ndims;
    return NULL;
}

static OrtStatus *mock_get_dimensions(const OrtTensorTypeAndShapeInfo *info, int64_t *dims, size_t n) {
    for (size_t i = 0; i < n && i < info->ndims; i++) dims[i] = info->dims[i];
    return NULL;
}

static OrtStatus *mock_get_tensor_shape_elem_count(const OrtTensorTypeAndShapeInfo *info, size_t *out) {
    *out = info->elem_count;
    return NULL;
}

static OrtValue *make_f32_out(const float *vals, size_t n) {
    OrtValue *v = (OrtValue *)calloc(1, sizeof(OrtValue));
    if (!v) return NULL;
    v->is_tensor = 1;
    v->elem_type = 1;
    v->ndims = 2;
    v->dims[0] = 1;
    v->dims[1] = (int64_t)n;
    v->elem_count = n;
    v->data_bytes = n * 4u;
    v->data = (uint8_t *)malloc(v->data_bytes);
    if (!v->data) {
        free(v);
        return NULL;
    }
    memcpy(v->data, vals, v->data_bytes);
    return v;
}

static OrtValue *make_u8_out(const uint8_t *bytes, size_t n) {
    OrtValue *v = (OrtValue *)calloc(1, sizeof(OrtValue));
    if (!v) return NULL;
    v->is_tensor = 1;
    v->elem_type = 2;
    v->ndims = 2;
    v->dims[0] = 1;
    v->dims[1] = (int64_t)n;
    v->elem_count = n;
    v->data_bytes = n;
    v->data = (uint8_t *)malloc(n ? n : 1);
    if (!v->data) {
        free(v);
        return NULL;
    }
    if (n > 0) memcpy(v->data, bytes, n);
    return v;
}

static OrtStatus *mock_run(OrtSession *sess, const OrtRunOptions *run_options,
                           const char *const *input_names, const OrtValue *const *inputs,
                           size_t input_len, const char *const *output_names,
                           size_t output_names_len, OrtValue **outputs) {
    (void)run_options; (void)input_names; (void)output_names;
    if (!sess || input_len != 1 || output_names_len != 1 || !inputs[0]) {
        return mock_create_status(5, "invalid run args");
    }
    const OrtValue *in = inputs[0];

    if (sess->kind == MODEL_TYPE_MISMATCH) {
        const uint8_t raw[4] = { 1, 2, 3, 4 };
        outputs[0] = make_u8_out(raw, 4);
        return outputs[0] ? NULL : mock_create_status(1, "oom");
    }

    if (sess->kind == MODEL_BAD_UTF8) {
        const uint8_t bad[4] = { 0xff, 0xfe, 0x80, 0x00 };
        outputs[0] = make_u8_out(bad, 4);
        return outputs[0] ? NULL : mock_create_status(1, "oom");
    }

    if (sess->kind == MODEL_F32_PRIMARY || sess->kind == MODEL_F32_FALLBACK) {
        if (in->elem_type != 1 || in->elem_count < 4) {
            return mock_create_status(6, "expected >=4 float32 inputs");
        }
        float x[4];
        memcpy(x, in->data, 16);
        if (x[3] < -900.0f) {
            return mock_create_status(7, "simulated runtime Run failure");
        }
        float out[4];
        if (sess->kind == MODEL_F32_PRIMARY) {
            if (x[0] < 0.0f) {
                /* Low-confidence / failed structural checksum triggers cascade fallback. */
                out[0] = 0.1f; out[1] = 0.2f; out[2] = 0.0f; out[3] = 0.0f;
            } else {
                out[0] = x[0] * 2.0f;
                out[1] = x[1] + 1.0f;
                out[2] = x[2] * 0.5f;
                out[3] = out[0] + out[1] + out[2];
            }
        } else {
            out[0] = 10.0f + x[0];
            out[1] = 20.0f + x[1];
            out[2] = 0.99f;
            out[3] = out[0] + out[1] + out[2];
        }
        outputs[0] = make_f32_out(out, 4);
        return outputs[0] ? NULL : mock_create_status(1, "oom");
    }

    if (sess->kind == MODEL_U8_OCR_PRIMARY || sess->kind == MODEL_U8_OCR_FALLBACK) {
        if (in->elem_type != 2 || in->elem_count < 1) {
            return mock_create_status(6, "expected uint8 input");
        }
        if (sess->kind == MODEL_U8_OCR_PRIMARY) {
            if (in->data[0] == 1) {
                const char *abstain = "ABSTAIN:low_conf";
                outputs[0] = make_u8_out((const uint8_t *)abstain, strlen(abstain) + 1);
            } else if (in->data[0] == 3) {
                /* Outputs valid UTF-8 that fails OcrOkPrefixValidator ("OK:"). */
                const char *abstain2 = "ABSTAIN:primary_bad";
                outputs[0] = make_u8_out((const uint8_t *)abstain2, strlen(abstain2) + 1);
            } else {
                char buf[128];
                snprintf(buf, sizeof buf, "OK:alice%cexample.com SSN 123-45-6789 tok_live_9876543210", '@');
                outputs[0] = make_u8_out((const uint8_t *)buf, strlen(buf) + 1);
            }
        } else {
            if (in->data[0] == 3) {
                const char *abstain_fb = "ABSTAIN:fallback_also_low";
                outputs[0] = make_u8_out((const uint8_t *)abstain_fb, strlen(abstain_fb) + 1);
            } else {
                char buf[128];
                snprintf(buf, sizeof buf, "OK:bob%cexample.org tel (555) 234-5678 sk_test_abc12345", '@');
                outputs[0] = make_u8_out((const uint8_t *)buf, strlen(buf) + 1);
            }
        }
        return outputs[0] ? NULL : mock_create_status(1, "oom");
    }

    return mock_create_status(8, "unsupported mock model");
}

static const OrtApi g_mock_api = {
    .CreateStatus = mock_create_status,
    .GetErrorCode = mock_get_error_code,
    .GetErrorMessage = mock_get_error_message,
    .CreateEnv = mock_create_env,
    .CreateSession = mock_create_session,
    .Run = mock_run,
    .CreateSessionOptions = mock_create_session_options,
    .SessionGetInputCount = mock_session_get_input_count,
    .SessionGetOutputCount = mock_session_get_output_count,
    .SessionGetInputName = mock_session_get_input_name,
    .SessionGetOutputName = mock_session_get_output_name,
    .CreateTensorWithDataAsOrtValue = mock_create_tensor_with_data,
    .IsTensor = mock_is_tensor,
    .GetTensorMutableData = mock_get_tensor_mutable_data,
    .GetTensorElementType = mock_get_tensor_element_type,
    .GetDimensionsCount = mock_get_dimensions_count,
    .GetDimensions = mock_get_dimensions,
    .GetTensorShapeElementCount = mock_get_tensor_shape_elem_count,
    .GetTensorTypeAndShape = mock_get_tensor_type_and_shape,
    .CreateCpuMemoryInfo = mock_create_cpu_memory_info,
    .AllocatorFree = mock_allocator_free,
    .GetAllocatorWithDefaultOptions = mock_get_allocator,
    .ReleaseEnv = mock_release_env,
    .ReleaseStatus = mock_release_status,
    .ReleaseMemoryInfo = mock_release_memory_info,
    .ReleaseSession = mock_release_session,
    .ReleaseValue = mock_release_value,
    .ReleaseTensorTypeAndShapeInfo = mock_release_tensor_type_and_shape,
    .ReleaseSessionOptions = mock_release_session_options,
};

static const OrtApi *mock_get_api(uint32_t version) {
    if (version >= 1 && version <= 24) return &g_mock_api;
    return NULL;
}

static const char *mock_get_version_string(void) {
    return "1.17.0-mock";
}

static const OrtApiBase g_mock_base = {
    .GetApi = mock_get_api,
    .GetVersionString = mock_get_version_string,
};

const OrtApiBase *OrtGetApiBase(void) {
    return &g_mock_base;
}
