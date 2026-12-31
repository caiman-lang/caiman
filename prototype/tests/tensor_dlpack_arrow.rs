//! B-2438 (`std/tensor`): End-to-end integration, sanitizer, ABI contract, CAIMAN_STATS, and
//! compile-fail test suite for DLPack v1.0/v0.8, Apache Arrow C Data & C Device Data (Stage F4),
//! `caiman bind`, POSIX `dlopen` GPU adapters, and compile-time VRAM safety (Stage F2/F3 + Classified).

mod common;

use common::{output_within, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const PLAIN_FLAGS: &str = "-O2 -ffp-contract=off";
const SAN_FLAGS: &str =
    "-O0 -g -ffp-contract=off -fsanitize=address,undefined -fno-sanitize-recover=undefined -fno-omit-frame-pointer";
const MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];

static RUN_C: Mutex<()> = Mutex::new(());

/// Self-contained C11 mock async-fence GPU provider shared library compiled into `scratch/tensor_dlpack_arrow/`.
const MOCK_GPU_C: &str = r#"
#ifndef _POSIX_C_SOURCE
#define _POSIX_C_SOURCE 200809L
#endif
#ifdef __APPLE__
#ifndef _DARWIN_C_SOURCE
#define _DARWIN_C_SOURCE
#endif
#endif

#include "vendor/cm_gpu_abi.h"

#include <errno.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#define MOCK_MAX_OPS 32

typedef struct MockOp {
    int kind; /* 1=H2D, 2=D2H, 3=SCALE, 4=AXPY */
    void* dst;
    const void* src;
    size_t n;
    float scalar;
} MockOp;

typedef struct MockStream {
    pthread_mutex_t mu;
    MockOp ops[MOCK_MAX_OPS];
    int n_ops;
} MockStream;

typedef struct MockFence {
    pthread_mutex_t mu;
    pthread_cond_t cv;
    int signaled;
    int has_thread;
    int32_t delay_ms;
    pthread_t th;
    MockOp ops[MOCK_MAX_OPS];
    int n_ops;
} MockFence;

typedef struct MockCtx {
    int32_t device_id;
} MockCtx;

static _Atomic int64_t g_live_ctx = 0;
static _Atomic int64_t g_live_vram = 0;
static _Atomic int64_t g_zeroize_calls = 0;
static _Atomic int64_t g_cls_verified_zero = 0;
static _Atomic int64_t g_cls_dirty = 0;
static _Atomic int64_t g_ctx_set_current = 0;
static _Atomic int64_t g_fences_completed = 0;

static void mock_exec_ops(const MockOp* ops, int n_ops) {
    for (int i = 0; i < n_ops; i++) {
        const MockOp* op = &ops[i];
        if (op->kind == 1 || op->kind == 2) {
            if (op->dst && op->src && op->n > 0u) {
                memcpy(op->dst, op->src, op->n);
            }
        } else if (op->kind == 3) {
            float* p = (float*)op->dst;
            for (size_t k = 0u; k < op->n; k++) {
                p[k] = p[k] * op->scalar;
            }
        } else if (op->kind == 4) {
            float* d = (float*)op->dst;
            const float* s = (const float*)op->src;
            for (size_t k = 0u; k < op->n; k++) {
                d[k] = d[k] + op->scalar * s[k];
            }
        }
    }
}

static void* mock_fence_worker(void* arg) {
    MockFence* f = (MockFence*)arg;
    if (f->delay_ms > 0) {
        struct timespec ts;
        ts.tv_sec = f->delay_ms / 1000;
        ts.tv_nsec = (long)(f->delay_ms % 1000) * 1000000L;
        nanosleep(&ts, NULL);
    }
    mock_exec_ops(f->ops, f->n_ops);
    pthread_mutex_lock(&f->mu);
    f->signaled = 1;
    atomic_fetch_add_explicit(&g_fences_completed, 1, memory_order_relaxed);
    pthread_cond_broadcast(&f->cv);
    pthread_mutex_unlock(&f->mu);
    return NULL;
}

static void* m_ctx_create(int32_t device_id) {
    MockCtx* c = (MockCtx*)calloc(1u, sizeof(MockCtx));
    if (!c) return NULL;
    c->device_id = device_id;
    atomic_fetch_add_explicit(&g_live_ctx, 1, memory_order_relaxed);
    return c;
}

static void m_ctx_destroy(void* ctx) {
    if (!ctx) return;
    free(ctx);
    atomic_fetch_sub_explicit(&g_live_ctx, 1, memory_order_relaxed);
}

static int32_t m_ctx_set_current(void* ctx) {
    (void)ctx;
    atomic_fetch_add_explicit(&g_ctx_set_current, 1, memory_order_relaxed);
    return 0;
}

static void* m_stream_create(void* ctx) {
    (void)ctx;
    MockStream* s = (MockStream*)calloc(1u, sizeof(MockStream));
    if (!s) return NULL;
    pthread_mutex_init(&s->mu, NULL);
    return s;
}

static void m_stream_destroy(void* ctx, void* stream) {
    (void)ctx;
    if (!stream) return;
    MockStream* s = (MockStream*)stream;
    pthread_mutex_destroy(&s->mu);
    free(s);
}

static void* m_vram_alloc(void* ctx, size_t nbytes, uint32_t flags) {
    (void)ctx;
    (void)flags;
    size_t sz = nbytes > 0u ? nbytes : 64u;
    void* p = NULL;
    if (posix_memalign(&p, 64u, sz) != 0 || !p) return NULL;
    memset(p, 0, sz);
    atomic_fetch_add_explicit(&g_live_vram, 1, memory_order_relaxed);
    return p;
}

static void m_vram_zeroize(void* ctx, void* ptr, size_t nbytes) {
    (void)ctx;
    if (!ptr || nbytes == 0u) return;
    volatile uint8_t* p = (volatile uint8_t*)ptr;
    for (size_t i = 0u; i < nbytes; i++) {
        p[i] = 0u;
    }
    atomic_fetch_add_explicit(&g_zeroize_calls, 1, memory_order_relaxed);
}

static void m_vram_free(void* ctx, void* ptr, size_t nbytes, uint32_t flags) {
    (void)ctx;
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
    free(ptr);
    atomic_fetch_sub_explicit(&g_live_vram, 1, memory_order_relaxed);
}

static void* m_pinned_alloc(void* ctx, size_t nbytes) {
    (void)ctx;
    size_t sz = nbytes > 0u ? nbytes : 64u;
    void* p = NULL;
    if (posix_memalign(&p, 64u, sz) != 0 || !p) return NULL;
    memset(p, 0, sz);
    return p;
}

static void m_pinned_free(void* ctx, void* ptr, size_t nbytes) {
    (void)ctx;
    (void)nbytes;
    free(ptr);
}

static int32_t m_push_op(void* stream, int kind, void* dst, const void* src, size_t n, float scalar) {
    MockStream* s = (MockStream*)stream;
    if (!s) return -1;
    pthread_mutex_lock(&s->mu);
    if (s->n_ops >= MOCK_MAX_OPS) {
        pthread_mutex_unlock(&s->mu);
        return -1;
    }
    MockOp* op = &s->ops[s->n_ops++];
    op->kind = kind;
    op->dst = dst;
    op->src = src;
    op->n = n;
    op->scalar = scalar;
    pthread_mutex_unlock(&s->mu);
    return 0;
}

static int32_t m_enqueue_h2d(void* ctx, void* stream, void* dst_dev, const void* src_host, size_t nbytes) {
    (void)ctx;
    return m_push_op(stream, 1, dst_dev, src_host, nbytes, 0.0f);
}

static int32_t m_enqueue_d2h(void* ctx, void* stream, void* dst_host, const void* src_dev, size_t nbytes) {
    (void)ctx;
    return m_push_op(stream, 2, dst_host, src_dev, nbytes, 0.0f);
}

static int32_t m_enqueue_scale(void* ctx, void* stream, void* dev_ptr, size_t n_elems, float scale) {
    (void)ctx;
    return m_push_op(stream, 3, dev_ptr, NULL, n_elems, scale);
}

static int32_t m_enqueue_axpy(void* ctx, void* stream, void* dst_ptr, const void* ro_ptr, size_t n_elems, float alpha) {
    (void)ctx;
    return m_push_op(stream, 4, dst_ptr, ro_ptr, n_elems, alpha);
}

static uint64_t m_fence_record(void* ctx, void* stream, int32_t delay_ms) {
    (void)ctx;
    MockStream* s = (MockStream*)stream;
    MockFence* f = (MockFence*)calloc(1u, sizeof(MockFence));
    if (!f) return 0ULL;
    pthread_mutex_init(&f->mu, NULL);
    pthread_cond_init(&f->cv, NULL);
    f->delay_ms = delay_ms;

    if (s) {
        pthread_mutex_lock(&s->mu);
        f->n_ops = s->n_ops;
        for (int i = 0; i < s->n_ops; i++) f->ops[i] = s->ops[i];
        s->n_ops = 0;
        pthread_mutex_unlock(&s->mu);
    }

    if (delay_ms > 0) {
        f->has_thread = 1;
        if (pthread_create(&f->th, NULL, mock_fence_worker, f) != 0) {
            f->has_thread = 0;
            mock_exec_ops(f->ops, f->n_ops);
            f->signaled = 1;
            atomic_fetch_add_explicit(&g_fences_completed, 1, memory_order_relaxed);
        }
    } else {
        mock_exec_ops(f->ops, f->n_ops);
        f->signaled = 1;
        atomic_fetch_add_explicit(&g_fences_completed, 1, memory_order_relaxed);
    }
    return (uint64_t)(uintptr_t)f;
}

static int32_t m_fence_query(void* ctx, uint64_t fence) {
    (void)ctx;
    MockFence* f = (MockFence*)(uintptr_t)fence;
    if (!f) return 1;
    pthread_mutex_lock(&f->mu);
    int sig = f->signaled;
    pthread_mutex_unlock(&f->mu);
    return sig;
}

static int32_t m_fence_wait(void* ctx, uint64_t fence, int32_t timeout_ms) {
    (void)ctx;
    MockFence* f = (MockFence*)(uintptr_t)fence;
    if (!f) return 0;
    pthread_mutex_lock(&f->mu);
    if (!f->signaled) {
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
        while (!f->signaled) {
            int rc = pthread_cond_timedwait(&f->cv, &f->mu, &abs_ts);
            if (rc == ETIMEDOUT) break;
        }
    }
    int sig = f->signaled;
    pthread_mutex_unlock(&f->mu);
    return sig ? 0 : -2;
}

static void m_fence_destroy(void* ctx, uint64_t fence) {
    (void)ctx;
    MockFence* f = (MockFence*)(uintptr_t)fence;
    if (!f) return;
    if (f->has_thread) {
        pthread_join(f->th, NULL);
        f->has_thread = 0;
    }
    pthread_cond_destroy(&f->cv);
    pthread_mutex_destroy(&f->mu);
    free(f);
}

static int64_t m_stat_query(void* ctx, int32_t stat_id) {
    (void)ctx;
    switch (stat_id) {
        case CM_GPU_STAT_LIVE_CTX: return atomic_load_explicit(&g_live_ctx, memory_order_relaxed);
        case CM_GPU_STAT_LIVE_VRAM: return atomic_load_explicit(&g_live_vram, memory_order_relaxed);
        case CM_GPU_STAT_ZEROIZE_CALLS: return atomic_load_explicit(&g_zeroize_calls, memory_order_relaxed);
        case CM_GPU_STAT_CLASSIFIED_VERIFIED_ZERO: return atomic_load_explicit(&g_cls_verified_zero, memory_order_relaxed);
        case CM_GPU_STAT_CLASSIFIED_DIRTY: return atomic_load_explicit(&g_cls_dirty, memory_order_relaxed);
        case CM_GPU_STAT_CTX_SET_CURRENT: return atomic_load_explicit(&g_ctx_set_current, memory_order_relaxed);
        case CM_GPU_STAT_FENCES_COMPLETED: return atomic_load_explicit(&g_fences_completed, memory_order_relaxed);
        default: return -1;
    }
}

static const CmGpuProviderV1 g_mock_v1 = {
    CM_GPU_PROVIDER_ABI_V1,
    2, /* kDLCUDA device_type */
    m_ctx_create,
    m_ctx_destroy,
    m_ctx_set_current,
    m_stream_create,
    m_stream_destroy,
    m_vram_alloc,
    m_vram_zeroize,
    m_vram_free,
    m_pinned_alloc,
    m_pinned_free,
    m_enqueue_h2d,
    m_enqueue_d2h,
    m_enqueue_scale,
    m_enqueue_axpy,
    m_fence_record,
    m_fence_query,
    m_fence_wait,
    m_fence_destroy,
    m_stat_query
};

const CmGpuProviderV1* cm_gpu_provider_get_v1(void) {
    return &g_mock_v1;
}
"#;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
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

fn shared_ext() -> &'static str {
    if cfg!(target_os = "macos") { "dylib" } else { "so" }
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
    let dir = repo()
        .join("scratch")
        .join("tensor_dlpack_arrow")
        .join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)
        .unwrap_or_else(|e| panic!("cannot create {}: {e}", dir.display()));
    dir
}

fn assert_clean_san(out: &Output) {
    let err = text(&out.stderr);
    if let Some(setup_err) = common::sanitizer_setup_error(&err) {
        panic!("{setup_err}\n{}", report(out));
    }
    for marker in MARKERS {
        assert!(
            !err.contains(marker),
            "sanitized run reported `{marker}`\n{}",
            report(out)
        );
    }
}

fn has_line(out: &Output, want: &str) {
    let so = text(&out.stdout);
    assert!(
        so.lines().any(|l| l == want),
        "missing expected stdout line `{want}`\n{}",
        report(out)
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Build {
    Plain,
    Sanitized,
}

impl Build {
    fn tag(self) -> &'static str {
        if self == Build::Plain { "plain" } else { "sanitized" }
    }
}

fn build_mock_gpu(dir: &Path) -> PathBuf {
    let src = dir.join("mock_gpu.c");
    std::fs::write(&src, MOCK_GPU_C).expect("write mock_gpu.c");
    let lib = dir.join(format!("libmock_gpu.{}", shared_ext()));
    let tensor_dir = repo().join("std/tensor");
    let mut cmd = Command::new("cc");
    cmd.args([
        "-std=c11",
        "-Wall",
        "-Wextra",
        "-Werror",
        "-O0",
        "-g",
        "-ffp-contract=off",
        "-shared",
        "-fPIC",
        "-I",
    ])
    .arg(&tensor_dir)
    .arg("-o")
    .arg(&lib)
    .arg(&src)
    .arg("-lpthread")
    .env("PATH", path_with_macos_llvm());
    let out = output_within(&mut cmd, scaled(60), "cc mock_gpu").unwrap_or_else(|e| panic!("{e}"));
    assert!(out.status.success(), "compile mock_gpu failed:\n{}", report(&out));
    lib
}

fn prepare_app(label: &str, entry_name: &str, src: &str) -> PathBuf {
    let dir = fresh_dir(label);
    std::fs::write(
        dir.join("caiman.toml"),
        "package = \"tensor_app\"\nlayer = 3\ndepends = [\"std\", \"tensor\"]\nshared = [\"std\", \"tensor\"]\n",
    )
    .expect("write caiman.toml");
    std::fs::write(dir.join(entry_name), src).expect("write entry");
    dir
}

fn run_c_app(dir: &Path, entry_name: &str, build: Build, extra_env: &[(&str, &str)]) -> Output {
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
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let out = output_within(
        &mut cmd,
        scaled(300),
        &format!("caiman-proto --run-c {entry_name} ({})", build.tag()),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    if build == Build::Sanitized {
        assert_clean_san(&out);
    }
    out
}

fn run_check(dir: &Path, entry_name: &str) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.arg(entry_name).current_dir(dir);
    output_within(&mut cmd, scaled(120), &format!("caiman-proto {entry_name}"))
        .unwrap_or_else(|e| panic!("{e}"))
}

// =================================================================================================
// T01: Lock check + strict C11 -Wall -Wextra -Werror compilation (plain & sanitized)
// =================================================================================================

#[test]
fn t01_caiman_lock_and_c11_strict_wall_werror() {
    let root = repo();
    let lock_out = output_within(
        Command::new(BIN).args(["--lock-check", "std/tensor"]).current_dir(&root),
        scaled(30),
        "caiman-proto --lock-check std/tensor",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(lock_out.status.code(), Some(0), "lock-check failed:\n{}", report(&lock_out));

    let dir = fresh_dir("t01_c11_strict");
    let tensor_dir = root.join("std/tensor");
    for src_name in ["cm_dlpack.c", "cm_arrow.c", "cm_gpu.c"] {
        let src_path = tensor_dir.join(src_name);
        for (tag, flags) in [("plain", PLAIN_FLAGS), ("san", SAN_FLAGS)] {
            let obj = dir.join(format!("{src_name}.{tag}.o"));
            let mut cmd = Command::new("cc");
            cmd.args(["-std=c11", "-Wall", "-Wextra", "-Werror"])
                .args(flags.split_whitespace())
                .arg("-c")
                .arg(&src_path)
                .arg("-o")
                .arg(&obj)
                .env("PATH", path_with_macos_llvm());
            let out = output_within(&mut cmd, scaled(60), &format!("cc {src_name} ({tag})"))
                .unwrap_or_else(|e| panic!("{e}"));
            assert!(
                out.status.success(),
                "strict C11 compile failed for {src_name} ({tag}):\n{}",
                report(&out)
            );
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

// =================================================================================================
// T02: caiman bind generate (determinism + _Static_asserts) & bind test --sanitize
// =================================================================================================

#[test]
fn t02_cbind_contracts_generate_and_test_sanitized() {
    let tensor_dir = repo().join("std/tensor");
    let dir = fresh_dir("t02_cbind");

    let contracts = [
        (
            "dlpack.cbind.toml",
            "dlpack_bind",
            &[
                "_Static_assert(sizeof(DLDevice) == 8",
                "_Static_assert(sizeof(DLDataType) == 4",
                "_Static_assert(sizeof(DLTensor) == 48",
                "_Static_assert(sizeof(DLManagedTensor) == 64",
                "_Static_assert(sizeof(DLManagedTensorVersioned) == 80",
            ][..],
        ),
        (
            "arrow.cbind.toml",
            "arrow_bind",
            &[
                "_Static_assert(sizeof(struct ArrowSchema) == 72",
                "_Static_assert(sizeof(struct ArrowArray) == 80",
                "_Static_assert(sizeof(struct ArrowDeviceArray) == 128",
                "_Static_assert(sizeof(struct ArrowDeviceArrayStream) == 48",
                "offsetof(struct ArrowDeviceArray, sync_event) == 96",
            ][..],
        ),
        (
            "gpu.cbind.toml",
            "gpu_bind",
            &[
                "_Static_assert(sizeof(CmGpuDeviceInfo) == 16",
                "_Static_assert(sizeof(CmBindGpuHandle) == 8",
            ][..],
        ),
    ];

    for (cfg, stem, asserts) in contracts {
        let g1 = dir.join(format!("{stem}_1"));
        let g2 = dir.join(format!("{stem}_2"));
        for out_d in [&g1, &g2] {
            let mut cmd = Command::new(BIN);
            cmd.args(["bind", "generate", cfg, "--out-dir"])
                .arg(out_d)
                .current_dir(&tensor_dir);
            let r = output_within(&mut cmd, scaled(30), &format!("bind generate {cfg}"))
                .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(r.status.code(), Some(0), "bind generate {cfg}:\n{}", report(&r));
        }

        for suffix in ["_shim.h", "_shim.c", "_worker.c", ".cm"] {
            let fname = format!("{stem}{suffix}");
            let b1 = std::fs::read(g1.join(&fname)).expect("read g1");
            let b2 = std::fs::read(g2.join(&fname)).expect("read g2");
            assert_eq!(b1, b2, "non-deterministic bind generate for {cfg}/{fname}");
        }

        let shim_c = std::fs::read_to_string(g1.join(format!("{stem}_shim.c"))).expect("read shim");
        for want in asserts {
            assert!(
                shim_c.contains(want),
                "{cfg} generated shim missing `{want}`:\n{shim_c}"
            );
        }

        let mut tcmd = Command::new(BIN);
        tcmd.args(["bind", "test", cfg, "--sanitize"])
            .current_dir(&tensor_dir)
            .env("PATH", path_with_macos_llvm());
        let tr = output_within(&mut tcmd, scaled(120), &format!("bind test {cfg}"))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(tr.status.code(), Some(0), "bind test {cfg} failed:\n{}", report(&tr));
        assert_clean_san(&tr);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

// =================================================================================================
// T03 & T04: DLPack v1.0 & v0.8 roundtrip, single-shot transfer, READ_ONLY, DeviceMismatch, overflow
// =================================================================================================

const DLPACK_TEST_CM: &str = r#"
import std.tensor.dlpack;

fn main() with Foreign[DlPack] {
    let del0 = dlpack_deleter_calls();

    // 1. DLPack v1.0 roundtrip + zero-copy pointer identity + single-shot transfer + double-export/double-consume
    var raw = bytes_new(16);
    discard dlpack_f32_set(raw, 0, 1.5);
    discard dlpack_f32_set(raw, 1, -2.5);
    discard dlpack_f32_set(raw, 2, 3.25);
    discard dlpack_f32_set(raw, 3, 4.75);

    match dlpack_new_cpu_2d(raw, 2, 2, dl_dtype_f32(), false) {
        Err(_) => print("FAIL_new_cpu_2d"),
        Ok(t) => {
            let addr0 = dlpack_data_addr(t);
            print("shape", dlpack_ndim(t), dlpack_shape_at(t, 0), dlpack_shape_at(t, 1), dlpack_byte_size(t));
            match dlpack_export_v1(t) {
                Err(_) => print("FAIL_export_v1"),
                Ok(cap) => {
                    // Double-export on the same tensor must return AlreadyConsumed
                    match dlpack_export_v1(t) {
                        Ok(c2) => { discard c2.close(); print("FAIL_double_export"); },
                        Err(e) => match e {
                            DlPackError::AlreadyConsumed => print("ok_double_export_rejected"),
                            _ => print("FAIL_double_export_wrong_err"),
                        },
                    }
                    match dlpack_adopt(cap) {
                        Err(_) => print("FAIL_adopt_v1"),
                        Ok(t2) => {
                            let addr1 = dlpack_data_addr(t2);
                            if addr0 == addr1 { print("ok_v1_zero_copy_ptr"); } else { print("FAIL_v1_ptr"); }
                            print("v1_major", dlpack_version_major(t2));
                            // Double-consume on same capsule must return AlreadyConsumed
                            match dlpack_adopt(cap) {
                                Ok(t3) => { discard t3.close(); print("FAIL_double_consume"); },
                                Err(e) => match e {
                                    DlPackError::AlreadyConsumed => print("ok_double_consume_rejected"),
                                    _ => print("FAIL_double_consume_wrong_err"),
                                },
                            }
                            match dlpack_mut_write_f32(t2, 1, 9.5) {
                                Ok(_) => print("ok_mut_write"),
                                Err(_) => print("FAIL_mut_write"),
                            }
                            match dlpack_read_f32(t2, 1) {
                                Ok(v) => if v > 9.49 && v < 9.51 { print("ok_read_mut"); } else { print("FAIL_read_mut"); },
                                Err(_) => print("FAIL_read_mut_err"),
                            }
                            discard t2.close();
                        },
                    }
                    discard cap.close();
                },
            }
            discard t.close();
        },
    }
    print("v1_deleter_delta", dlpack_deleter_calls() - del0);

    // 2. DLPack v0.8 legacy capsule roundtrip
    let del1 = dlpack_deleter_calls();
    match dlpack_new_cpu_1d(raw, 4, dl_dtype_f32(), false) {
        Err(_) => print("FAIL_v0_new"),
        Ok(t) => {
            let addr0 = dlpack_data_addr(t);
            match dlpack_export_v0(t) {
                Err(_) => print("FAIL_export_v0"),
                Ok(cap) => {
                    match dlpack_adopt(cap) {
                        Err(_) => print("FAIL_adopt_v0"),
                        Ok(t2) => {
                            if dlpack_data_addr(t2) == addr0 && dlpack_version_major(t2) == 0 {
                                print("ok_v0_roundtrip");
                            } else {
                                print("FAIL_v0_roundtrip");
                            }
                            discard t2.close();
                        },
                    }
                    discard cap.close();
                },
            }
            discard t.close();
        },
    }
    print("v0_deleter_delta", dlpack_deleter_calls() - del1);

    // 3. DLPACK_FLAG_BITMASK_READ_ONLY enforcement
    match dlpack_new_cpu_1d(raw, 4, dl_dtype_f32(), true) {
        Err(_) => print("FAIL_ro_new"),
        Ok(ro) => {
            if dlpack_is_read_only(ro) { print("ok_ro_flag"); } else { print("FAIL_ro_flag"); }
            match dlpack_mut_write_f32(ro, 0, 7.0) {
                Ok(_) => print("FAIL_ro_allowed_write"),
                Err(e) => match e {
                    DlPackError::ReadOnly => print("ok_ro_refused"),
                    _ => print("FAIL_ro_wrong_err"),
                },
            }
            var dst = bytes_new(16);
            match dlpack_copy_to_bytes(ro, dst) {
                Ok(n) => if n == 16 && dlpack_f32_get(dst, 2) > 3.24 && dlpack_f32_get(dst, 2) < 3.26 { print("ok_ro_read"); } else { print("FAIL_ro_read"); },
                Err(_) => print("FAIL_ro_read_err"),
            }
            discard ro.close();
        },
    }

    // 4. DeviceMismatch on non-CPU devices (kDLCUDA=2, kDLVulkan=7, kDLMetal=8)
    match dlpack_new_device_stub(dl_device(2, 0), 8, dl_dtype_f32(), false) {
        Err(_) => print("FAIL_cuda_stub"),
        Ok(gt) => {
            var dst = bytes_new(32);
            match dlpack_copy_to_bytes(gt, dst) {
                Ok(_) => print("FAIL_cuda_copy_allowed"),
                Err(e) => match e {
                    DlPackError::DeviceMismatch => print("ok_cuda_device_mismatch"),
                    _ => print("FAIL_cuda_wrong_err"),
                },
            }
            match dlpack_mut_write_f32(gt, 0, 1.0) {
                Ok(_) => print("FAIL_cuda_write_allowed"),
                Err(e) => match e {
                    DlPackError::DeviceMismatch => print("ok_cuda_write_mismatch"),
                    _ => print("FAIL_cuda_write_err"),
                },
            }
            discard gt.close();
        },
    }

    // 5. Inbound boundary validation (bad version, ndim > 16, negative stride, overflow) + deleter called once
    let del2 = dlpack_deleter_calls();
    match dlpack_probe_capsule_v1(2, 1, 4, 1, 0, 0) {
        Err(_) => print("FAIL_probe_ver"),
        Ok(cap) => {
            match dlpack_adopt(cap) {
                Ok(x) => { discard x.close(); print("FAIL_bad_ver_accepted"); },
                Err(e) => match e {
                    DlPackError::InvalidVersion => print("ok_bad_version_rejected"),
                    _ => print("FAIL_bad_ver_err"),
                },
            }
            discard cap.close();
        },
    }
    match dlpack_probe_capsule_v1(1, 17, 4, 1, 0, 0) {
        Err(_) => print("FAIL_probe_ndim"),
        Ok(cap) => {
            match dlpack_adopt(cap) {
                Ok(x) => { discard x.close(); print("FAIL_bad_ndim_accepted"); },
                Err(e) => match e {
                    DlPackError::InvalidShape => print("ok_bad_ndim_rejected"),
                    _ => print("FAIL_bad_ndim_err"),
                },
            }
            discard cap.close();
        },
    }
    match dlpack_probe_capsule_v1(1, 1, 4, -2, 0, 0) {
        Err(_) => print("FAIL_probe_stride"),
        Ok(cap) => {
            match dlpack_adopt(cap) {
                Ok(x) => { discard x.close(); print("FAIL_neg_stride_accepted"); },
                Err(e) => match e {
                    DlPackError::InvalidShape => print("ok_neg_stride_rejected"),
                    _ => print("FAIL_neg_stride_err"),
                },
            }
            discard cap.close();
        },
    }
    match dlpack_probe_capsule_v1(1, 1, 4611686018427387904, 1, 0, 0) {
        Err(_) => print("FAIL_probe_ovf"),
        Ok(cap) => {
            match dlpack_adopt(cap) {
                Ok(x) => { discard x.close(); print("FAIL_ovf_accepted"); },
                Err(e) => match e {
                    DlPackError::Overflow => print("ok_overflow_rejected"),
                    _ => print("FAIL_ovf_err"),
                },
            }
            discard cap.close();
        },
    }
    print("probe_deleter_delta", dlpack_deleter_calls() - del2);
    print("dlpack_live_end", dlpack_live_handles());
}
"#;

fn check_dlpack(build: Build) {
    let dir = prepare_app(&format!("dlpack_{}", build.tag()), "main.cm", DLPACK_TEST_CM);
    let out = run_c_app(&dir, "main.cm", build, &[]);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    for line in [
        "shape 2 2 2 16",
        "ok_double_export_rejected",
        "ok_v1_zero_copy_ptr",
        "v1_major 1",
        "ok_double_consume_rejected",
        "ok_mut_write",
        "ok_read_mut",
        "v1_deleter_delta 1",
        "ok_v0_roundtrip",
        "v0_deleter_delta 1",
        "ok_ro_flag",
        "ok_ro_refused",
        "ok_ro_read",
        "ok_cuda_device_mismatch",
        "ok_cuda_write_mismatch",
        "ok_bad_version_rejected",
        "ok_bad_ndim_rejected",
        "ok_neg_stride_rejected",
        "ok_overflow_rejected",
        "probe_deleter_delta 4",
        "dlpack_live_end 0",
    ] {
        has_line(&out, line);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn t03_dlpack_v1_v0_validation_plain() {
    check_dlpack(Build::Plain);
}

#[test]
fn t04_dlpack_v1_v0_validation_sanitized() {
    check_dlpack(Build::Sanitized);
}

// =================================================================================================
// T05 & T06: Arrow C Data & C Device Data, single-shot move, 64B alignment staging, stream, DLPack bridge
// =================================================================================================

const ARROW_TEST_CM: &str = r#"
import std.tensor.dlpack;
import std.tensor.arrow;

fn main() with Foreign[Arrow], Foreign[DlPack] {
    let rel0 = arrow_release_calls();

    // 1. ArrowSchema single-shot move & AlreadyReleased
    match arrow_schema_new("f", "score") {
        Err(_) => print("FAIL_schema_new"),
        Ok(s1) => {
            match arrow_schema_move(s1) {
                Err(_) => print("FAIL_schema_move"),
                Ok(s2) => {
                    match arrow_schema_format(s1) {
                        Ok(_) => print("FAIL_schema_used_after_move"),
                        Err(e) => match e {
                            ArrowError::AlreadyReleased => print("ok_schema_already_released"),
                            _ => print("FAIL_schema_wrong_err"),
                        },
                    }
                    match arrow_schema_format(s2) {
                        Ok(f) => if f == "f" { print("ok_schema_moved_fmt"); } else { print("FAIL_schema_fmt"); },
                        Err(_) => print("FAIL_schema_fmt_err"),
                    }
                    discard s2.close();
                },
            }
            discard s1.close();
        },
    }
    print("schema_rel_delta", arrow_release_calls() - rel0);

    // 2. ArrowArray f32/f64/i64 export, buffers[0]==NULL (null_count==0), 64-byte alignment, single-shot move, sum & dot
    let rel1 = arrow_release_calls();
    var vf32 = bytes_new(16);
    discard dlpack_f32_set(vf32, 0, 1.0);
    discard dlpack_f32_set(vf32, 1, 2.0);
    discard dlpack_f32_set(vf32, 2, 3.0);
    discard dlpack_f32_set(vf32, 3, 4.0);
    match arrow_array_export(vf32, 4, 1) {
        Err(_) => print("FAIL_arr_exp_f32"),
        Ok(a1) => {
            let addr1 = arrow_array_data_addr(a1);
            match arrow_array_is_aligned64(a1) {
                Ok(ok64) => if ok64 { print("ok_arr_aligned64"); } else { print("FAIL_arr_aligned64"); },
                Err(_) => print("FAIL_arr_aligned_err"),
            }
            match arrow_array_null_count(a1) {
                Ok(nc) => if nc == 0 { print("ok_null_count_0"); } else { print("FAIL_nc"); },
                Err(_) => print("FAIL_nc_err"),
            }
            match arrow_array_move(a1) {
                Err(_) => print("FAIL_arr_move"),
                Ok(a2) => {
                    if arrow_array_data_addr(a2) == addr1 { print("ok_arr_move_zero_copy"); } else { print("FAIL_arr_move_ptr"); }
                    match arrow_array_length(a1) {
                        Ok(_) => print("FAIL_arr_used_after_move"),
                        Err(e) => match e {
                            ArrowError::AlreadyReleased => print("ok_arr_already_released"),
                            _ => print("FAIL_arr_rel_err"),
                        },
                    }
                    match arrow_array_sum_f32(a2) {
                        Ok(s) => if s > 9.99 && s < 10.01 { print("ok_sum_f32"); } else { print("FAIL_sum_f32"); },
                        Err(_) => print("FAIL_sum_f32_err"),
                    }
                    match arrow_array_dot_f32(a2, a2) {
                        Ok(d) => if d > 29.99 && d < 30.01 { print("ok_dot_f32"); } else { print("FAIL_dot_f32"); },
                        Err(_) => print("FAIL_dot_f32_err"),
                    }
                    discard a2.close();
                },
            }
            discard a1.close();
        },
    }
    print("arr_rel_delta", arrow_release_calls() - rel1);

    // 3. Unaligned external host buffer staged once to 64-byte alignment
    let staged0 = arrow_staged_align_count();
    match arrow_array_make_unaligned(vf32, 4, 1, 4) {
        Err(_) => print("FAIL_make_unaligned"),
        Ok(ua) => {
            match arrow_array_is_aligned64(ua) {
                Ok(ok64) => if !ok64 { print("ok_was_unaligned"); } else { print("FAIL_was_aligned"); },
                Err(_) => print("FAIL_ua_check"),
            }
            match arrow_array_adopt_aligned(ua) {
                Err(_) => print("FAIL_adopt_aligned"),
                Ok(al) => {
                    match arrow_array_is_aligned64(al) {
                        Ok(ok64) => if ok64 { print("ok_now_aligned64"); } else { print("FAIL_still_unaligned"); },
                        Err(_) => print("FAIL_al_check"),
                    }
                    match arrow_array_sum_f32(al) {
                        Ok(s) => if s > 9.99 && s < 10.01 { print("ok_staged_sum_f32"); } else { print("FAIL_staged_sum"); },
                        Err(_) => print("FAIL_staged_sum_err"),
                    }
                    // Adopting an already-aligned array must NOT stage again
                    let al_addr = arrow_array_data_addr(al);
                    match arrow_array_adopt_aligned(al) {
                        Err(_) => print("FAIL_adopt_aligned2"),
                        Ok(al2) => {
                            if arrow_array_data_addr(al2) == al_addr { print("ok_aligned_zero_stage"); } else { print("FAIL_aligned_restaged"); }
                            discard al2.close();
                        },
                    }
                    discard al.close();
                },
            }
            discard ua.close();
        },
    }
    print("staged_delta", arrow_staged_align_count() - staged0);

    // 4. Zero-copy ArrowDeviceArray <-> DlTensorHandle bridge (CPU & CUDA metadata + sync_event)
    match arrow_device_export(vf32, 4, 1, 1, 0, 12345) {
        Err(_) => print("FAIL_dev_exp_cpu"),
        Ok(da) => {
            let da_addr = arrow_device_data_addr(da);
            match arrow_device_to_dlpack(da) {
                Err(_) => print("FAIL_da_to_dl"),
                Ok(dl) => {
                    if dlpack_data_addr(dl) == da_addr { print("ok_bridge_cpu_zero_copy"); } else { print("FAIL_bridge_cpu_ptr"); }
                    match arrow_device_from_dlpack(dl) {
                        Err(_) => print("FAIL_dl_to_da"),
                        Ok(da2) => {
                            let same = arrow_device_data_addr(da2) == da_addr;
                            match arrow_device_sync_event(da2) {
                                Ok(ev) => if same && ev == 12345 { print("ok_bridge_roundtrip_sync"); } else { print("FAIL_bridge_sync"); },
                                Err(_) => print("FAIL_bridge_sync_err"),
                            }
                            discard da2.close();
                        },
                    }
                    discard dl.close();
                },
            }
            discard da.close();
        },
    }
    match arrow_device_export(vf32, 4, 1, 2, 1, 98765) {
        Err(_) => print("FAIL_dev_exp_cuda"),
        Ok(da) => {
            match arrow_device_to_dlpack(da) {
                Err(_) => print("FAIL_cuda_da_to_dl"),
                Ok(dl) => {
                    if dlpack_device_type(dl) == 2 && dlpack_device_id(dl) == 1 && dlpack_data_addr(dl) == arrow_device_data_addr(da) {
                        print("ok_bridge_cuda_zero_copy");
                    } else {
                        print("FAIL_bridge_cuda_meta");
                    }
                    match dlpack_read_f32(dl, 0) {
                        Ok(_) => print("FAIL_bridge_cuda_cpu_read"),
                        Err(e) => match e {
                            DlPackError::DeviceMismatch => print("ok_bridge_cuda_device_guard"),
                            _ => print("FAIL_bridge_cuda_guard_err"),
                        },
                    }
                    discard dl.close();
                },
            }
            discard da.close();
        },
    }

    // 5. ArrowDeviceStream pull: clean EOF + error stream get_last_error
    match arrow_stream_new_f32(vf32, 2, 2, 1, -1) {
        Err(_) => print("FAIL_stream_new"),
        Ok(st) => {
            match arrow_stream_schema(st) {
                Ok(sc) => { discard sc.close(); print("ok_stream_schema"); },
                Err(_) => print("FAIL_stream_schema"),
            }
            var chunks = 0;
            var done = false;
            while !done {
                match arrow_stream_next_opt(st) {
                    Some(c) => {
                        chunks = chunks + 1;
                        discard c.close();
                    },
                    None => {
                        match arrow_stream_eof_status(st) {
                            Ok(_) => { print("ok_stream_eof"); done = true; },
                            Err(_) => { print("FAIL_stream_eof_err"); done = true; },
                        }
                    },
                }
            }
            print("stream_chunks", chunks);
            discard st.close();
        },
    }
    match arrow_stream_new_f32(vf32, 2, 2, 1, 1) {
        Err(_) => print("FAIL_err_stream_new"),
        Ok(st) => {
            match arrow_stream_next(st) {
                Ok(c0) => { discard c0.close(); },
                Err(_) => print("FAIL_err_stream_c0"),
            }
            match arrow_stream_next(st) {
                Ok(c1) => { discard c1.close(); print("FAIL_err_stream_should_fail"); },
                Err(e) => match e {
                    ArrowError::StreamError => {
                        if len(arrow_stream_last_error(st)) > 0 { print("ok_stream_last_error"); } else { print("FAIL_empty_last_err"); }
                    },
                    _ => print("FAIL_err_stream_wrong_err"),
                },
            }
            discard st.close();
        },
    }

    // Regression (B3/B4): 2D negative cols rejected, and read-only flag preserved across DLPack -> ArrowDeviceArray -> DLPack -> export_v1 -> adopt
    match dlpack_new_cpu_2d(bytes_new(16), 2, -2, dl_dtype_f32(), false) {
        Ok(bad2d) => { discard bad2d.close(); print("FAIL_neg_cols_accepted"); },
        Err(e) => match e { DlPackError::InvalidShape => print("ok_2d_neg_cols_rejected"), _ => print("FAIL_neg_cols_wrong_err") },
    }
    match dlpack_new_cpu_1d(bytes_new(16), 4, dl_dtype_f32(), true) {
        Err(_) => print("FAIL_ro_dl1"),
        Ok(ro_t1) => {
            match arrow_device_from_dlpack(ro_t1) {
                Err(_) => print("FAIL_ro_ar"),
                Ok(ro_da) => {
                    match arrow_device_to_dlpack(ro_da) {
                        Err(_) => print("FAIL_ro_dl2"),
                        Ok(ro_t2) => {
                            match dlpack_export_v1(ro_t2) {
                                Err(_) => print("FAIL_ro_exp"),
                                Ok(ro_cap) => {
                                    match dlpack_adopt(ro_cap) {
                                        Err(_) => print("FAIL_ro_adopt"),
                                        Ok(ro_t3) => {
                                            if dlpack_is_read_only(ro_t3) {
                                                match dlpack_mut_write_f32(ro_t3, 0, 99.0) {
                                                    Ok(_) => print("FAIL_ro_write_allowed"),
                                                    Err(e) => match e {
                                                        DlPackError::ReadOnly => print("ok_bridge_readonly_preserved"),
                                                        _ => print("FAIL_ro_wrong_err"),
                                                    },
                                                }
                                            } else {
                                                print("FAIL_ro_flag_dropped");
                                            }
                                            discard ro_t3.close();
                                        },
                                    }
                                    discard ro_cap.close();
                                },
                            }
                            discard ro_t2.close();
                        },
                    }
                    discard ro_da.close();
                },
            }
            discard ro_t1.close();
        },
    }

    print("arrow_live_end", arrow_live_handles());
    print("dlpack_live_end", dlpack_live_handles());
}
"#;

fn check_arrow(build: Build) {
    let dir = prepare_app(&format!("arrow_{}", build.tag()), "main.cm", ARROW_TEST_CM);
    let out = run_c_app(&dir, "main.cm", build, &[]);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    for line in [
        "ok_schema_already_released",
        "ok_schema_moved_fmt",
        "schema_rel_delta 1",
        "ok_arr_aligned64",
        "ok_null_count_0",
        "ok_arr_move_zero_copy",
        "ok_arr_already_released",
        "ok_sum_f32",
        "ok_dot_f32",
        "arr_rel_delta 1",
        "ok_was_unaligned",
        "ok_now_aligned64",
        "ok_staged_sum_f32",
        "ok_aligned_zero_stage",
        "staged_delta 1",
        "ok_bridge_cpu_zero_copy",
        "ok_bridge_roundtrip_sync",
        "ok_bridge_cuda_zero_copy",
        "ok_bridge_cuda_device_guard",
        "ok_stream_schema",
        "ok_stream_eof",
        "stream_chunks 2",
        "ok_stream_last_error",
        "ok_2d_neg_cols_rejected",
        "ok_bridge_readonly_preserved",
        "arrow_live_end 0",
        "dlpack_live_end 0",
    ] {
        has_line(&out, line);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn t05_arrow_c_data_device_stream_bridge_plain() {
    check_arrow(Build::Plain);
}

#[test]
fn t06_arrow_c_data_device_stream_bridge_sanitized() {
    check_arrow(Build::Sanitized);
}

// =================================================================================================
// T07 & T08: Async GPU pipeline, early ctx.close(), race cancel O(1) unwind, F3 timeout orphan,
//            ClassifiedDeviceTensor zero-on-free verification, absent backend probing
// =================================================================================================

const GPU_TEST_CM: &str = r#"
import std.classified;
import std.tensor.gpu;

fn race_slow_stream(ctx: borrow DeviceContext, st: borrow DeviceStream): Result[GpuError, Int] with Foreign[Gpu], Suspend {
    let pin = gpu_pinned_alloc(ctx, 16)?;
    let dev = match gpu_tensor_alloc_f32(ctx, 4) {
        Ok(d) => d,
        Err(e) => { discard pin.close(); return Err(e); },
    };
    let ro_raw = match gpu_tensor_alloc_f32(ctx, 4) {
        Ok(d) => d,
        Err(e) => { discard pin.close(); discard dev.close(); return Err(e); },
    };
    let ro = match gpu_tensor_freeze(ro_raw) {
        Ok(r) => r,
        Err(e) => { discard pin.close(); discard dev.close(); return Err(e); },
    };
    with ro = ro {
        let b = match gpu_batch_begin(st, 220) {
            Ok(v) => v,
            Err(e) => { discard pin.close(); discard dev.close(); return Err(e); },
        };
        let ps = match gpu_batch_bind_pinned(b, pin) {
            Ok(s) => s,
            Err(e) => { discard b.close(); discard dev.close(); return Err(e); },
        };
        let ds = match gpu_batch_bind_rw(b, dev) {
            Ok(s) => s,
            Err(e) => { discard b.close(); return Err(e); },
        };
        let rs = match gpu_batch_bind_ro(b, ro) {
            Ok(s) => s,
            Err(e) => { discard b.close(); return Err(e); },
        };
        discard gpu_batch_add_h2d(b, ps, ds);
        discard gpu_batch_add_axpy_f32(b, ds, rs, 1.0);
        let ticket = gpu_batch_submit(b)?;
        with ticket = ticket {
            yield();
            yield();
            yield();
            Ok(1)
        }
    }
}

fn race_slow_unwind_worker(): Int with Foreign[Gpu], Suspend {
    let r: Result[GpuError, Int] = try {
        let ctx = gpu_ctx_open(0, 0)?;
        with ctx = ctx {
            let st = gpu_stream_new(ctx)?;
            with st = st {
                race_slow_stream(ctx, st)
            }
        }
    };
    match r { Ok(v) => v, Err(_) => -1 }
}

fn race_fast_winner(): Int with Suspend {
    yield();
    77
}

fn verify_axpy_done(done_b: borrow CommandBatch) with Foreign[Gpu] {
    match gpu_batch_take_pinned(done_b, 0) {
        Err(_) => print("FAIL_take_pin"),
        Ok(p_out) => {
            var rbuf = bytes_new(16);
            discard gpu_pinned_read(p_out, rbuf);
            let v0 = gpu_f32_get(rbuf, 0);
            let v3 = gpu_f32_get(rbuf, 3);
            if v0 > 6.99 && v0 < 7.01 && v3 > 27.99 && v3 < 28.01 {
                print("ok_async_compute_result");
            } else {
                print("FAIL_compute_val", v0, v3);
            }
            discard p_out.close();
        },
    }
    match gpu_batch_take_dev(done_b, 0) {
        Ok(d_out) => {
            if gpu_tensor_len(d_out) == 4 { print("ok_reclaimed_dev"); }
            discard d_out.close();
        },
        Err(_) => print("FAIL_take_dev"),
    }
}

fn run_axpy_batch(ctx: borrow DeviceContext, st: borrow DeviceStream, ro_w: borrow ReadOnlyTensor) with Foreign[Gpu], Suspend {
    // x = [1, 2, 3, 4] -> scale by 2.0 -> axpy 0.5 * w -> [7, 14, 21, 28]
    var xbytes = bytes_new(16);
    discard gpu_f32_set(xbytes, 0, 1.0);
    discard gpu_f32_set(xbytes, 1, 2.0);
    discard gpu_f32_set(xbytes, 2, 3.0);
    discard gpu_f32_set(xbytes, 3, 4.0);

    let xpin = match gpu_pinned_alloc(ctx, 16) { Ok(p) => p, Err(_) => { print("FAIL_xpin"); return {}; } };
    discard gpu_pinned_write(xpin, xbytes);
    let xdev = match gpu_tensor_alloc_f32(ctx, 4) { Ok(d) => d, Err(_) => { discard xpin.close(); print("FAIL_xdev"); return {}; } };
    let b = match gpu_batch_begin(st, 15) { Ok(v) => v, Err(_) => { discard xpin.close(); discard xdev.close(); print("FAIL_batch_begin"); return {}; } };
    let ps = match gpu_batch_bind_pinned(b, xpin) { Ok(s) => s, Err(_) => -1 };
    let ds = match gpu_batch_bind_rw(b, xdev) { Ok(s) => s, Err(_) => -1 };
    let rs = match gpu_batch_bind_ro(b, ro_w) { Ok(s) => s, Err(_) => -1 };
    discard gpu_batch_add_h2d(b, ps, ds);
    discard gpu_batch_add_scale_f32(b, ds, 2.0);
    discard gpu_batch_add_axpy_f32(b, ds, rs, 0.5);
    discard gpu_batch_add_d2h(b, ds, ps);
    let tik = match gpu_batch_submit(b) { Ok(t) => t, Err(_) => { print("FAIL_submit"); return {}; } };
    let done_b = match gpu_await_batch(tik, 1000) { Ok(d) => d, Err(_) => { print("FAIL_await"); return {}; } };
    verify_axpy_done(done_b);
    discard done_b.close();
}

fn run_compute_pipeline(ctx: borrow DeviceContext, st: borrow DeviceStream) with Foreign[Gpu], Suspend {
    // Prepare weights w = [10, 20, 30, 40] -> freeze into shared ReadOnlyTensor
    var wbytes = bytes_new(16);
    discard gpu_f32_set(wbytes, 0, 10.0);
    discard gpu_f32_set(wbytes, 1, 20.0);
    discard gpu_f32_set(wbytes, 2, 30.0);
    discard gpu_f32_set(wbytes, 3, 40.0);

    let wpin = match gpu_pinned_alloc(ctx, 16) { Ok(p) => p, Err(_) => { print("FAIL_wpin"); return {}; } };
    discard gpu_pinned_write(wpin, wbytes);
    let wdev = match gpu_tensor_alloc_f32(ctx, 4) { Ok(d) => d, Err(_) => { discard wpin.close(); print("FAIL_wdev"); return {}; } };
    let wtik = match gpu_upload_async(st, wpin, wdev, 10) { Ok(t) => t, Err(_) => { print("FAIL_wup"); return {}; } };
    let wb = match gpu_await_batch(wtik, 1000) { Ok(b) => b, Err(_) => { print("FAIL_wawait"); return {}; } };
    let wdev2 = match gpu_batch_take_dev(wb, 0) { Ok(d) => d, Err(_) => { discard wb.close(); print("FAIL_wtake"); return {}; } };
    discard wb.close();
    match gpu_tensor_freeze(wdev2) {
        Err(_) => print("FAIL_wfreeze"),
        Ok(ro_w) => {
            run_axpy_batch(ctx, st, ro_w);
            discard ro_w.close();
        },
    }
}

fn run_timeout_test(ctx: borrow DeviceContext, st: borrow DeviceStream) with Foreign[Gpu], Suspend {
    let pin = match gpu_pinned_alloc(ctx, 16) { Ok(p) => p, Err(_) => { print("FAIL_tpin"); return {}; } };
    let dev = match gpu_tensor_alloc_f32(ctx, 4) { Ok(d) => d, Err(_) => { discard pin.close(); print("FAIL_tdev"); return {}; } };
    let tik = match gpu_upload_async(st, pin, dev, 220) { Ok(t) => t, Err(_) => { print("FAIL_tup"); return {}; } };
    match gpu_await_batch(tik, 40) {
        Ok(b) => { discard b.close(); print("FAIL_expected_timeout"); },
        Err(e) => match e {
            GpuError::Timeout => print("ok_f3_timeout_orphan"),
            _ => print("FAIL_timeout_wrong_err"),
        },
    }
}

fn run_classified_test(ctx: borrow DeviceContext, st: borrow DeviceStream) with Foreign[Gpu], Suspend {
    var sec_bytes = bytes_new(16);
    discard gpu_f32_set(sec_bytes, 0, 11.0);
    discard gpu_f32_set(sec_bytes, 1, 22.0);
    discard gpu_f32_set(sec_bytes, 2, 33.0);
    discard gpu_f32_set(sec_bytes, 3, 44.0);
    let tag = classify(9001);
    let host_cls = gpu_classified_host_new(sec_bytes, tag);

    match gpu_upload_classified(ctx, st, host_cls) {
        Err(_) => print("FAIL_cls_upload"),
        Ok(cls_dev) => {
            let ch_ok: Channel[RevealEntry] = channel(2, Block);
            match gpu_classified_reveal_sum_f32(cls_dev, st, tag, ch_ok.clone(), 42, 7) {
                Ok(sum) => if sum > 109.99 && sum < 110.01 { print("ok_cls_reveal_sum"); } else { print("FAIL_cls_sum"); },
                Err(_) => print("FAIL_cls_reveal_err"),
            }
            let ev = recv(ch_ok);
            if ev.principal == 42 && ev.reason == 7 { print("ok_cls_audit_entry"); }

            let ch_full: Channel[RevealEntry] = channel(1, DropNewest);
            discard send(ch_full, RevealEntry { principal: 1, kind: 1, object: 1, reason: 1 });
            match gpu_classified_reveal_sum_f32(cls_dev, st, tag, ch_full, 42, 7) {
                Ok(_) => print("FAIL_cls_full_allowed"),
                Err(e) => match e {
                    GpuError::AuditRefused => print("ok_cls_audit_refused"),
                    _ => print("FAIL_cls_audit_wrong_err"),
                },
            }
            discard cls_dev.close();
        },
    }
    gpu_classified_host_wipe(host_cls);
}

fn run_early_close_and_suite() with Foreign[Gpu], Suspend {
    match gpu_ctx_open(0, 0) {
        Err(_) => print("FAIL_early_ctx"),
        Ok(ctx0) => {
            match gpu_tensor_alloc_f32(ctx0, 4) {
                Err(_) => { discard ctx0.close(); print("FAIL_early_dev"); },
                Ok(dev0) => {
                    discard ctx0.close();
                    if gpu_tensor_len(dev0) == 4 { print("ok_child_outlived_ctx"); }
                    discard dev0.close();
                },
            }
        },
    }

    let ctx = match gpu_ctx_open(0, 0) { Ok(c) => c, Err(_) => { print("FAIL_ctx_open"); return {}; } };
    match gpu_stream_new(ctx) {
        Err(_) => print("FAIL_stream_new"),
        Ok(st) => {
            run_compute_pipeline(ctx, st);
            run_timeout_test(ctx, st);
            run_classified_test(ctx, st);
            discard st.close();
        },
    }
    match gpu_reclaim_drain(3000) {
        Ok(rem) => if rem == 0 { print("ok_drain_before_stats"); } else { print("FAIL_drain_rem", rem); },
        Err(_) => print("FAIL_drain_timeout"),
    }
    if gpu_ctx_stat(ctx, 6) >= 1 { print("ok_ctx_set_current_called"); }
    if gpu_ctx_stat(ctx, 7) >= 3 { print("ok_fences_completed"); }
    if gpu_ctx_stat(ctx, 3) >= 1 { print("ok_zeroize_called"); }
    if gpu_ctx_stat(ctx, 4) >= 1 && gpu_ctx_stat(ctx, 5) == 0 {
        print("ok_classified_vram_verified_zero");
    } else {
        print("FAIL_cls_zero_verify", gpu_ctx_stat(ctx, 4), gpu_ctx_stat(ctx, 5));
    }
    if gpu_ctx_stat(ctx, 2) == 0 { print("ok_live_vram_zero"); } else { print("FAIL_live_vram", gpu_ctx_stat(ctx, 2)); }
    discard ctx.close();
}

fn main() with Foreign[Gpu], Spawn, Suspend {
    run_early_close_and_suite();

    // Riverflow race cancellation mid-flight -> O(1) non-blocking on_unwind deferred reclaim
    let deq_before = gpu_deferred_enqueued();
    let winner = race(race_slow_unwind_worker, race_fast_winner);
    print("race_winner", winner);
    if gpu_deferred_enqueued() > deq_before { print("ok_race_o1_deferred_enqueued"); } else { print("FAIL_race_not_deferred"); }
    match gpu_reclaim_drain(3000) {
        Ok(rem) => if rem == 0 { print("ok_race_drain_clean"); } else { print("FAIL_race_drain_rem", rem); },
        Err(_) => print("FAIL_race_drain_timeout"),
    }

    // 4. Absent backend probing (GGML & VecIdx missing override -> LibraryNotFound; OS-absent backend -> BackendUnavailable)
    match gpu_probe_backend(4) {
        Ok(_) => print("FAIL_ggml_unexpected_ok"),
        Err(e) => match e {
            GpuError::LibraryNotFound => print("ok_ggml_lib_not_found"),
            _ => print("FAIL_ggml_err"),
        },
    }
    match gpu_probe_backend(5) {
        Ok(_) => print("FAIL_vecidx_unexpected_ok"),
        Err(e) => match e {
            GpuError::LibraryNotFound => print("ok_vecidx_lib_not_found"),
            _ => print("FAIL_vecidx_err"),
        },
    }
    print("gpu_live_end", gpu_live_handles());
    print("gpu_reclaim_pending_end", gpu_reclaim_pending());
}
"#;

fn check_gpu(build: Build) {
    let dir = prepare_app(&format!("gpu_{}", build.tag()), "main.cm", GPU_TEST_CM);
    let lib = build_mock_gpu(&dir);
    let bogus = dir.join("does_not_exist_lib.so");
    let bogus_s = bogus.to_str().unwrap();
    let lib_s = lib.to_str().unwrap();

    let out = run_c_app(
        &dir,
        "main.cm",
        build,
        &[
            ("CAIMAN_GPU_MOCK_LIB", lib_s),
            ("CAIMAN_GGML_LIB", bogus_s),
            ("CAIMAN_USEARCH_LIB", bogus_s),
            ("CAIMAN_FAISS_LIB", bogus_s),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    for line in [
        "ok_child_outlived_ctx",
        "ok_async_compute_result",
        "ok_reclaimed_dev",
        "ok_f3_timeout_orphan",
        "ok_cls_reveal_sum",
        "ok_cls_audit_entry",
        "ok_cls_audit_refused",
        "ok_drain_before_stats",
        "ok_ctx_set_current_called",
        "ok_fences_completed",
        "ok_zeroize_called",
        "ok_classified_vram_verified_zero",
        "ok_live_vram_zero",
        "race_winner 77",
        "ok_race_o1_deferred_enqueued",
        "ok_race_drain_clean",
        "ok_ggml_lib_not_found",
        "ok_vecidx_lib_not_found",
        "gpu_live_end 0",
        "gpu_reclaim_pending_end 0",
    ] {
        has_line(&out, line);
    }

    // Also verify OS-absent backend returns BackendUnavailable (Metal=3 on Linux, CUDA=1 on macOS)
    let absent_id = if cfg!(target_os = "macos") { 1 } else { 3 };
    let probe_src = format!(
        r#"import std.tensor.gpu;
fn main() with Foreign[Gpu] {{
    match gpu_probe_backend({absent_id}) {{
        Ok(_) => print("FAIL_unexpected_ok"),
        Err(e) => match e {{
            GpuError::BackendUnavailable => print("ok_backend_unavailable"),
            _ => print("FAIL_wrong_err"),
        }},
    }}
}}
"#
    );
    let pdir = prepare_app(&format!("gpu_unavail_{}", build.tag()), "probe.cm", &probe_src);
    let pout = run_c_app(
        &pdir,
        "probe.cm",
        build,
        &[("CAIMAN_METAL_LIB", ""), ("CAIMAN_CUDA_LIB", "")],
    );
    assert_eq!(pout.status.code(), Some(0), "{}", report(&pout));
    has_line(&pout, "ok_backend_unavailable");

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&pdir);
}

#[test]
fn t07_gpu_async_pipeline_cancel_timeout_classified_plain() {
    check_gpu(Build::Plain);
}

#[test]
fn t08_gpu_async_pipeline_cancel_timeout_classified_sanitized() {
    check_gpu(Build::Sanitized);
}

// =================================================================================================
// T09: CAIMAN_STATS=1 steady-state zero-leak (`live == 0`) & zero `alloc_grow` across 200 cycles
// =================================================================================================

fn parse_stat_key(stderr: &str, key: &str) -> u64 {
    let line = stderr
        .lines()
        .rev()
        .find(|l| l.starts_with("stats: "))
        .unwrap_or_else(|| panic!("missing stats line in stderr:\n{stderr}"));
    let prefix = format!("{key}=");
    for tok in line["stats: ".len()..].split_whitespace() {
        if let Some(val) = tok.strip_prefix(&prefix) {
            return val.parse::<u64>().unwrap_or_else(|e| panic!("bad {key}={val}: {e}"));
        }
    }
    panic!("missing key `{key}` in stats line: {line}");
}

#[test]
fn t09_stats_steady_state_zero_live_and_zero_alloc_grow() {
    let template = r#"
import std.tensor.dlpack;
import std.tensor.arrow;
import std.tensor.gpu;

fn step_dlpack(src: borrow Bytes, dst: var Bytes) with Foreign[DlPack] {
    let t = match dlpack_new_cpu_1d(src, 4, dl_dtype_f32(), false) { Ok(v) => v, Err(_) => { return {}; } };
    match dlpack_export_v1(t) {
        Ok(c) => {
            match dlpack_adopt(c) {
                Ok(t2) => {
                    discard dlpack_copy_to_bytes(t2, dst);
                    discard t2.close();
                },
                Err(_) => {},
            }
            discard c.close();
        },
        Err(_) => {},
    }
    discard t.close();
}

fn step_arrow(src: borrow Bytes, seq: Int) with Foreign[Arrow], Foreign[DlPack] {
    let da = match arrow_device_export(src, 4, 1, 1, 0, seq) { Ok(v) => v, Err(_) => { return {}; } };
    match arrow_device_to_dlpack(da) {
        Ok(dl) => { discard dl.close(); },
        Err(_) => {},
    }
    discard da.close();
}

fn step_gpu(ctx: borrow DeviceContext, st: borrow DeviceStream, src: borrow Bytes) with Foreign[Gpu], Suspend {
    let pin = match gpu_pinned_alloc(ctx, 16) { Ok(v) => v, Err(_) => { return {}; } };
    discard gpu_pinned_write(pin, src);
    let dev = match gpu_tensor_alloc_f32(ctx, 4) { Ok(v) => v, Err(_) => { discard pin.close(); return {}; } };
    match gpu_upload_async(st, pin, dev, 0) {
        Ok(tik) => {
            match gpu_await_batch(tik, 1000) {
                Ok(b) => { discard b.close(); },
                Err(_) => {},
            }
        },
        Err(_) => {},
    }
}

fn main() with Foreign[DlPack], Foreign[Arrow], Foreign[Gpu], Suspend {
    let n = __CYCLES__;
    var src = bytes_new(16);
    var dst = bytes_new(16);
    discard dlpack_f32_set(src, 0, 1.25);
    discard dlpack_f32_set(src, 1, 2.5);
    discard dlpack_f32_set(src, 2, 3.75);
    discard dlpack_f32_set(src, 3, 5.0);

    let ctx = match gpu_ctx_open(0, 0) { Ok(c) => c, Err(_) => { print("FAIL_ctx"); return {}; } };
    match gpu_stream_new(ctx) {
        Err(_) => print("FAIL_st"),
        Ok(st) => {
            var i = 0;
            while i < n {
                step_dlpack(src, dst);
                step_arrow(src, i);
                step_gpu(ctx, st, src);
                i = i + 1;
            }
            discard st.close();
        },
    }
    discard gpu_reclaim_drain(2000);
    let vram_live = gpu_ctx_stat(ctx, 2);
    discard ctx.close();
    print("stats_ok", dlpack_live_handles(), arrow_live_handles(), gpu_live_handles(), vram_live);
}
"#;

    let base_dir = fresh_dir("t09_stats");
    let lib = build_mock_gpu(&base_dir);
    let lib_s = lib.to_str().unwrap();

    let mut abytes_20 = 0u64;
    let mut abytes_200 = 0u64;
    let mut ablock_20 = 0u64;
    let mut ablock_200 = 0u64;
    let mut live_20 = 0u64;
    let mut live_200 = 0u64;
    let mut peak_20 = 0u64;
    let mut peak_200 = 0u64;

    for cycles in [20usize, 200usize] {
        let src = template.replace("__CYCLES__", &cycles.to_string());
        let dir = prepare_app(&format!("t09_stats_{cycles}"), "main.cm", &src);
        let out = run_c_app(
            &dir,
            "main.cm",
            Build::Plain,
            &[("CAIMAN_GPU_MOCK_LIB", lib_s), ("CAIMAN_STATS", "1")],
        );
        assert_eq!(out.status.code(), Some(0), "cycles={cycles}:\n{}", report(&out));
        has_line(&out, "stats_ok 0 0 0 0");
        let err = text(&out.stderr);
        let live = parse_stat_key(&err, "live");
        let abytes = parse_stat_key(&err, "alloc_bytes");
        let ablock = parse_stat_key(&err, "alloc_block");
        let grow = parse_stat_key(&err, "alloc_grow");
        let peak = parse_stat_key(&err, "peak_live_bytes");
        assert_eq!(grow, 0, "expected alloc_grow==0 at cycles={cycles}\n{err}");
        if cycles == 20 {
            abytes_20 = abytes;
            ablock_20 = ablock;
            live_20 = live;
            peak_20 = peak;
        } else {
            abytes_200 = abytes;
            ablock_200 = ablock;
            live_200 = live;
            peak_200 = peak;
            // Also verify 0 leaks under ASan+UBSan+LSan at 200 cycles
            let san_out = run_c_app(
                &dir,
                "main.cm",
                Build::Sanitized,
                &[("CAIMAN_GPU_MOCK_LIB", lib_s)],
            );
            assert_eq!(san_out.status.code(), Some(0), "sanitized 200 cycles:\n{}", report(&san_out));
            has_line(&san_out, "stats_ok 0 0 0 0");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    assert_eq!(
        live_200, live_20,
        "steady-state live blocks must not grow across 200 cycles (n=20 live={live_20}, n=200 live={live_200})"
    );
    assert_eq!(
        abytes_200, abytes_20,
        "steady-state alloc_bytes must not grow across 200 cycles (n=20 {abytes_20}, n=200 {abytes_200})"
    );
    assert_eq!(
        ablock_200, ablock_20,
        "steady-state alloc_block must not grow across 200 cycles (n=20 {ablock_20}, n=200 {ablock_200})"
    );
    assert_eq!(
        peak_200, peak_20,
        "steady-state peak_live_bytes must not grow across 200 cycles (n=20 peak={peak_20}, n=200 peak={peak_200})"
    );

    let _ = std::fs::remove_dir_all(&base_dir);
}

// =================================================================================================
// T10: Compile-fail negative tests (E0107, E0102, E0403, E0406, E1401, E0706)
// =================================================================================================

#[test]
fn t10_compile_fail_vram_linearity_send_classified_opaque() {
    let cases: &[(&str, &str, &str)] = &[
        (
            "e0107_unclosed_device_tensor",
            "E0107",
            r#"import std.tensor.gpu;
fn main() with Foreign[Gpu] {
    match gpu_ctx_open(0, 0) {
        Ok(ctx) => {
            match gpu_tensor_alloc_f32(ctx, 4) {
                Ok(_dev) => {},
                Err(_) => {},
            }
            discard ctx.close();
        },
        Err(_) => {},
    }
}
"#,
        ),
        (
            "e0107_unclosed_device_stream",
            "E0107",
            r#"import std.tensor.gpu;
fn main() with Foreign[Gpu] {
    match gpu_ctx_open(0, 0) {
        Ok(ctx) => {
            match gpu_stream_new(ctx) {
                Ok(_st) => {},
                Err(_) => {},
            }
            discard ctx.close();
        },
        Err(_) => {},
    }
}
"#,
        ),
        (
            "e0107_unclosed_inflight_ticket",
            "E0107",
            r#"import std.tensor.gpu;
fn main() with Foreign[Gpu] {
    match gpu_ctx_open(0, 0) {
        Ok(ctx) => {
            match gpu_stream_new(ctx) {
                Ok(st) => {
                    match gpu_batch_begin(st, 0) {
                        Ok(b) => {
                            match gpu_batch_submit(b) {
                                Ok(_tik) => {},
                                Err(_) => {},
                            }
                        },
                        Err(_) => {},
                    }
                    discard st.close();
                },
                Err(_) => {},
            }
            discard ctx.close();
        },
        Err(_) => {},
    }
}
"#,
        ),
        (
            "e0107_unclosed_dlpack_handle",
            "E0107",
            r#"import std.tensor.dlpack;
fn main() with Foreign[DlPack] {
    let b = bytes_new(16);
    match dlpack_new_cpu_1d(b, 4, dl_dtype_f32(), false) {
        Ok(_t) => {},
        Err(_) => {},
    }
}
"#,
        ),
        (
            "e0107_unclosed_arrow_array",
            "E0107",
            r#"import std.tensor.arrow;
fn main() with Foreign[Arrow] {
    let b = bytes_new(16);
    match arrow_array_export(b, 4, 1) {
        Ok(_a) => {},
        Err(_) => {},
    }
}
"#,
        ),
        (
            "e0107_use_dev_after_move_into_inflight_ticket",
            "E0107",
            r#"import std.tensor.gpu;
fn main() with Foreign[Gpu] {
    let ctx = match gpu_ctx_open(0, 0) { Ok(c) => c, Err(_) => { return {}; } };
    let st = match gpu_stream_new(ctx) { Ok(s) => s, Err(_) => { discard ctx.close(); return {}; } };
    let pin = match gpu_pinned_alloc(ctx, 16) { Ok(p) => p, Err(_) => { discard st.close(); discard ctx.close(); return {}; } };
    let dev = match gpu_tensor_alloc_f32(ctx, 4) { Ok(d) => d, Err(_) => { discard pin.close(); discard st.close(); discard ctx.close(); return {}; } };
    match gpu_upload_async(st, pin, dev, 10) {
        Ok(tik) => {
            print(gpu_tensor_len(dev));
            discard tik.close();
        },
        Err(_) => {},
    }
    discard st.close();
    discard ctx.close();
}
"#,
        ),
        (
            "e0107_use_dev_after_move_into_command_batch",
            "E0107",
            r#"import std.tensor.gpu;
fn main() with Foreign[Gpu] {
    let ctx = match gpu_ctx_open(0, 0) { Ok(c) => c, Err(_) => { return {}; } };
    let st = match gpu_stream_new(ctx) { Ok(s) => s, Err(_) => { discard ctx.close(); return {}; } };
    let b = match gpu_batch_begin(st, 0) { Ok(v) => v, Err(_) => { discard st.close(); discard ctx.close(); return {}; } };
    match gpu_tensor_alloc_f32(ctx, 4) {
        Ok(dev) => {
            discard gpu_batch_bind_rw(b, dev);
            print(gpu_tensor_len(dev));
        },
        Err(_) => {},
    }
    discard b.close();
    discard st.close();
    discard ctx.close();
}
"#,
        ),
        (
            "e0102_use_classified_host_after_move",
            "E0102",
            r#"import std.classified;
import std.tensor.gpu;
fn consume_cls(own h: ClassifiedHostTensor) {
    gpu_classified_host_wipe(h);
}
fn main() {
    let h = gpu_classified_host_new(bytes_from_str("secret"), classify(1));
    consume_cls(h);
    print(gpu_classified_host_len(h));
}
"#,
        ),
        (
            "e0403_not_send_spawn_device_tensor",
            "E0403",
            r#"import std.tensor.gpu;
fn touch(own d: DeviceTensor): Int with Foreign[Gpu] {
    let n = gpu_tensor_len(d);
    discard d.close();
    n
}
fn main() with Foreign[Gpu], Spawn, Suspend {
    match gpu_ctx_open(0, 0) {
        Ok(ctx) => {
            match gpu_tensor_alloc_f32(ctx, 4) {
                Ok(dev) => {
                    let h = spawn touch(dev);
                    print(h.join());
                },
                Err(_) => {},
            }
            discard ctx.close();
        },
        Err(_) => {},
    }
}
"#,
        ),
        (
            "e0403_not_send_spawn_device_stream",
            "E0403",
            r#"import std.tensor.gpu;
fn use_st(own s: DeviceStream): Int with Foreign[Gpu] {
    discard s.close();
    1
}
fn main() with Foreign[Gpu], Spawn, Suspend {
    match gpu_ctx_open(0, 0) {
        Ok(ctx) => {
            match gpu_stream_new(ctx) {
                Ok(st) => {
                    let h = spawn use_st(st);
                    print(h.join());
                },
                Err(_) => {},
            }
            discard ctx.close();
        },
        Err(_) => {},
    }
}
"#,
        ),
        (
            "e0406_print_classified_host_tensor",
            "E0406",
            r#"import std.classified;
import std.tensor.gpu;
fn main() {
    let ch = gpu_classified_host_new(bytes_from_str("secret"), classify(1));
    print(ch);
}
"#,
        ),
        (
            "e0406_check_sink_classified_host_tensor",
            "E0406",
            r#"import std.classified;
import std.tensor.gpu;
fn id_cls(own c: ClassifiedHostTensor): ClassifiedHostTensor { c }
fn main() {
    let ch = id_cls(gpu_classified_host_new(bytes_from_str("secret"), classify(1)));
    print("leak", ch);
}
"#,
        ),
        (
            "e1002_disk_write_classified_host_tensor",
            "E1002",
            r#"import std.classified;
import std.tensor.gpu;
fn main() with Disk {
    let ch = gpu_classified_host_new(bytes_from_str("secret"), classify(1));
    discard disk_write(ch);
}
"#,
        ),
        (
            "e1401_eq_classified_host_tensor",
            "E1401",
            r#"import std.classified;
import std.tensor.gpu;
fn main() {
    let a = gpu_classified_host_new(bytes_from_str("secret"), classify(1));
    let b = gpu_classified_host_new(bytes_from_str("secret"), classify(1));
    print(a == b);
}
"#,
        ),
        (
            "e0706_construct_opaque_classified_host_tensor",
            "E0706",
            r#"import std.classified;
import std.tensor.gpu;
fn main() {
    let ch = ClassifiedHostTensor { buf: bytes_new(4), audit_tag: classify(1) };
    print(gpu_classified_host_len(ch));
}
"#,
        ),
        (
            "e0706_field_access_opaque_classified_host_tensor",
            "E0706",
            r#"import std.classified;
import std.tensor.gpu;
fn main() {
    let ch = gpu_classified_host_new(bytes_from_str("secret"), classify(1));
    print(bytes_len(ch.buf));
}
"#,
        ),
    ];

    for (tag, want_code, src) in cases {
        let dir = prepare_app(&format!("cf_{tag}"), "bad.cm", src);
        let out = run_check(&dir, "bad.cm");
        assert!(
            !out.status.success(),
            "{tag}: expected compile failure ({want_code}), but succeeded:\n{}",
            report(&out)
        );
        let combined = format!("{}\n{}", text(&out.stdout), text(&out.stderr));
        assert!(
            combined.contains(want_code),
            "{tag}: expected `{want_code}` in diagnostics, got:\n{combined}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
