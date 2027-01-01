//! B-2534 (`std/tensor_cuda`): End-to-end integration, sanitizer (`ASan+UBSan+LSan`), `caiman bind`,
//! stream-ordered `cuMemAllocAsync`, `0`-alloc pre-allocated workspace `cuBLASLt` GEMM across all 5
//! `CudaComputeMode` modes, SHA-256-locked PTX kernels (`E1502` tamper refusal), non-blocking `cuEventQuery`
//! fast path + lazy `pthread_once` `eventfd`/pipe watcher (`O7` + `CAIMAN_CUDA_WAIT=f3` fallback),
//! empirical ASan DMA-safe mid-flight cancel reclaim proof, `200`-seed cancellation simulation, and compile-fail suite.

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
    let dir = repo().join("scratch").join("tensor_cuda_ffi").join(name);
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

fn no_fail_lines(out: &Output) {
    let so = text(&out.stdout);
    let bad: Vec<&str> = so
        .lines()
        .filter(|l| l.starts_with("FAIL") || l.contains(" FAIL"))
        .collect();
    assert!(bad.is_empty(), "lines reporting FAIL: {bad:?}\n{}", report(out));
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

fn build_mock_cuda(dir: &Path) -> PathBuf {
    let src = repo().join("std/tensor_cuda/mock_cuda.c");
    let lib = dir.join(format!("libmock_cuda.{}", shared_ext()));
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
        "-o",
    ])
    .arg(&lib)
    .arg(&src)
    .args(["-lpthread", "-lm"])
    .env("PATH", path_with_macos_llvm());
    let out = output_within(&mut cmd, scaled(60), "cc mock_cuda").unwrap_or_else(|e| panic!("{e}"));
    assert!(out.status.success(), "compile mock_cuda failed:\n{}", report(&out));
    lib
}

fn prepare_app(label: &str, entry_name: &str, src: &str) -> PathBuf {
    let dir = fresh_dir(label);
    std::fs::write(
        dir.join("caiman.toml"),
        "package = \"cuda_app\"\nlayer = 4\ndepends = [\"std\", \"tensor\", \"tensor_cuda\"]\nshared = [\"std\", \"tensor\", \"tensor_cuda\"]\n",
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
    cmd.arg(entry_name)
        .current_dir(dir)
        .env("CAIMAN_LINT", "deny");
    output_within(&mut cmd, scaled(120), &format!("caiman-proto {entry_name}"))
        .unwrap_or_else(|e| panic!("{e}"))
}

// =================================================================================================
// T01: caiman.lock, E1502 PTX tamper refusal, runtime PTX SHA-256 check, strict C11, --engine both
// =================================================================================================

#[test]
fn t01_cuda_lock_e1502_ptx_tamper_strict_c11_and_dual_engine_tests() {
    let root = repo();
    let lock_out = output_within(
        Command::new(BIN).args(["--lock-check", "std/tensor_cuda"]).current_dir(&root),
        scaled(30),
        "caiman-proto --lock-check std/tensor_cuda",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(lock_out.status.code(), Some(0), "lock-check failed:\n{}", report(&lock_out));

    // 1. Tamper embedded PTX inside cm_tensor_cuda.c in a scratch std tree -> compiler refuses with E1502!
    let tamper_dir = fresh_dir("t01_ptx_tamper_e1502");
    for f in ["caiman.toml", "caiman.lock", "cm_tensor_cuda.c", "tensor_cuda.cm"] {
        std::fs::copy(root.join("std/tensor_cuda").join(f), tamper_dir.join(f)).expect("copy");
    }
    let orig_c = std::fs::read_to_string(tamper_dir.join("cm_tensor_cuda.c")).expect("read c");
    assert!(orig_c.contains(".target sm_75"));
    let tampered_c = orig_c.replacen(".target sm_75", ".target sm_80", 1);
    std::fs::write(tamper_dir.join("cm_tensor_cuda.c"), tampered_c).expect("write tampered ptx");

    let tamper_out = output_within(
        Command::new(BIN).arg("--lock-check").arg(&tamper_dir).current_dir(&root),
        scaled(30),
        "lock-check tampered PTX",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert_ne!(tamper_out.status.code(), Some(0), "tampered PTX must fail lock-check");
    assert!(
        text(&tamper_out.stderr).contains("error[E1502]"),
        "expected E1502 on tampered PTX in cm_tensor_cuda.c:\n{}",
        report(&tamper_out)
    );

    // 2. Strict C11 -Wall -Wextra -Werror compile check (plain & sanitized)
    let c_dir = fresh_dir("t01_c11");
    for src_name in ["cm_tensor_cuda.c", "mock_cuda.c"] {
        let src_path = root.join("std/tensor_cuda").join(src_name);
        for (tag, flags) in [("plain", PLAIN_FLAGS), ("san", SAN_FLAGS)] {
            let obj = c_dir.join(format!("{src_name}.{tag}.o"));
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
            assert!(out.status.success(), "C11 compile failed for {src_name}:\n{}", report(&out));
        }
    }

    // 3. Inline unit tests on BOTH interpreter and C engines under CAIMAN_LINT=deny
    let unit_out = output_within(
        Command::new(BIN)
            .args(["test", "--engine", "both", "std/tensor_cuda/tensor_cuda.cm"])
            .current_dir(&root)
            .env("CAIMAN_LINT", "deny")
            .env("PATH", path_with_macos_llvm()),
        scaled(120),
        "caiman-proto test --engine both tensor_cuda.cm",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(unit_out.status.code(), Some(0), "inline tests failed:\n{}", report(&unit_out));

    let _ = std::fs::remove_dir_all(&tamper_dir);
    let _ = std::fs::remove_dir_all(&c_dir);
}

// =================================================================================================
// T02: `caiman bind generate` & `caiman bind test --sanitize` directly against `mock_cuda.c`
// =================================================================================================

#[test]
fn t02_cbind_generate_and_test_sanitized_against_mock_cuda() {
    let dir = fresh_dir("t02_cbind_cuda");
    std::fs::copy(
        repo().join("std/tensor_cuda/mock_cuda.c"),
        dir.join("mock_cuda_impl.c"),
    )
    .expect("copy mock_cuda.c");

    std::fs::write(
        dir.join("cuda_bind_probe.h"),
        "#ifndef CM_CUDA_BIND_PROBE_H\n#define CM_CUDA_BIND_PROBE_H\n#define CM_MOCK_EXPORT static inline __attribute__((unused))\n#include \"mock_cuda_impl.c\"\n#endif\n",
    )
    .expect("write probe header");

    let contract = r#"stem = "cuda_bind"
lib = "Cuda"
link = ["pthread", "m"]
header = "cuda_bind_probe.h"
shim_header = "stdint.h"
isolation = "none"
seed_standin = false
error_type = "GpuError"
max_probe_bytes = 4096

[[type]]
name = "CmGpuDeviceInfo"
kind = "repr_c"
ctype = "CmGpuDeviceInfo"
size = 16
align = 4
fields = [
  { name = "device_type", ctype = "int32_t", cm_type = "Int32", offset = 0, signed = true },
  { name = "device_id", ctype = "int32_t", cm_type = "Int32", offset = 4, signed = true },
  { name = "backend_id", ctype = "int32_t", cm_type = "Int32", offset = 8, signed = true },
  { name = "supports_private_vram", ctype = "int32_t", cm_type = "Int32", offset = 12, signed = true },
]

[[type]]
name = "CmCudaBindHandle"
kind = "handle"
ctype = "CmCudaBindHandle"
closes = "cm_cuda_bind_close"
reason = "O(1) non-blocking release of CUDA probe handle"
size = 8
align = 4
fields = [
  { name = "device_id", ctype = "int32_t", cm_type = "Int32", offset = 0, signed = true },
  { name = "compute_cap", ctype = "int32_t", cm_type = "Int32", offset = 4, signed = true },
]

[[fn]]
name = "cuda_probe_open"
symbol = "cm_cuda_bind_open"
reason = "opens lightweight CUDA adapter probe handle"
ret = "Option[CmCudaBindHandle]"
params = [{ name = "device_id", cm_type = "Int32", c_type = "int32_t" }]

[[fn]]
name = "cuda_device_info"
symbol = "cm_cuda_bind_device_info"
reason = "returns CmGpuDeviceInfo for kDLCUDA=2 across C ABI"
ret = "CmGpuDeviceInfo"
params = [{ name = "h", cm_type = "borrow CmCudaBindHandle", c_type = "CmCudaBindHandle*" }]

[[fn]]
name = "cuda_wait_probe"
symbol = "cm_cuda_bind_wait_probe"
reason = "Stage F3 blocking cuEvent completion probe passing scalar ticket_id"
blocking = true
deadline_ms = 1000
ret = "Int32"
params = [{ name = "ticket_id", cm_type = "Int64", c_type = "int64_t" }]
"#;
    std::fs::write(dir.join("cuda.cbind.toml"), contract).expect("write cuda.cbind.toml");

    let g1 = dir.join("gen1");
    let g2 = dir.join("gen2");
    for out_d in [&g1, &g2] {
        let r = output_within(
            Command::new(BIN)
                .args(["bind", "generate", "cuda.cbind.toml", "--out-dir"])
                .arg(out_d)
                .current_dir(&dir),
            scaled(30),
            "caiman-proto bind generate cuda.cbind.toml",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(r.status.code(), Some(0), "bind generate failed:\n{}", report(&r));
    }
    for suffix in ["_shim.h", "_shim.c", "_worker.c", ".cm"] {
        let f = format!("cuda_bind{suffix}");
        assert_eq!(
            std::fs::read(g1.join(&f)).unwrap(),
            std::fs::read(g2.join(&f)).unwrap(),
            "non-deterministic bind output for {f}"
        );
    }

    let tr = output_within(
        Command::new(BIN)
            .args(["bind", "test", "cuda.cbind.toml", "--sanitize"])
            .current_dir(&dir)
            .env("PATH", path_with_macos_llvm()),
        scaled(120),
        "caiman-proto bind test cuda.cbind.toml --sanitize",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(tr.status.code(), Some(0), "bind test --sanitize failed:\n{}", report(&tr));
    assert_clean_san(&tr);

    let _ = std::fs::remove_dir_all(&dir);
}

// =================================================================================================
// T03: Missing Driver / Runtime PTX SHA-256 Guard
// =================================================================================================

#[test]
fn t03_cuda_absent_backend_and_runtime_ptx_sha256_guard_sanitized() {
    let src = r#"import std.tensor.gpu;
import std.tensor_cuda.tensor_cuda;

pub fn main() with Foreign[Cuda], Foreign[Gpu] {
    match cuda_verify_ptx_integrity() {
        Ok(_) => print("ptx_sha256_ok"),
        Err(_) => print("ptx_sha256_rejected"),
    }
    match cuda_ctx_open(0) {
        Ok(ctx) => {
            print("cuda_opened");
            discard ctx.close();
        },
        Err(e) => match e {
            GpuError::BackendUnavailable => print("err_backend_unavailable"),
            GpuError::LibraryNotFound => print("err_library_not_found"),
            _ => print("FAIL_unexpected_err"),
        },
    }
    print("live_end", gpu_live_handles());
}
"#;
    let dir = prepare_app("t03_cuda_avail", "avail.cm", src);
    let lib = build_mock_cuda(&dir);

    // 1. Missing library path -> LibraryNotFound
    let bogus = dir.join("missing_libcuda.so.1");
    let out_missing = run_c_app(
        &dir,
        "avail.cm",
        Build::Sanitized,
        &[("CAIMAN_CUDA_LIB", bogus.to_str().unwrap())],
    );
    assert_eq!(out_missing.status.code(), Some(0), "{}", report(&out_missing));
    has_line(&out_missing, "ptx_sha256_ok");
    has_line(&out_missing, "err_library_not_found");
    has_line(&out_missing, "live_end 0");

    // 2. Runtime PTX bit-flip simulation -> refused before cuModuleLoadDataEx!
    let out_tamper = run_c_app(
        &dir,
        "avail.cm",
        Build::Sanitized,
        &[
            ("CAIMAN_CUDA_LIB", lib.to_str().unwrap()),
            ("CAIMAN_CUDA_TAMPER_PTX", "1"),
        ],
    );
    assert_eq!(out_tamper.status.code(), Some(0), "{}", report(&out_tamper));
    has_line(&out_tamper, "ptx_sha256_rejected");
    has_line(&out_tamper, "err_library_not_found");
    has_line(&out_tamper, "live_end 0");

    // 3. Empty CAIMAN_CUDA_LIB when host lacks libcuda.so.1 -> BackendUnavailable
    if !Path::new("/usr/lib/x86_64-linux-gnu/libcuda.so.1").exists()
        && !Path::new("/usr/lib/aarch64-linux-gnu/libcuda.so.1").exists()
        && !Path::new("/usr/lib64/libcuda.so.1").exists()
    {
        let out_unavail = run_c_app(&dir, "avail.cm", Build::Sanitized, &[("CAIMAN_CUDA_LIB", "")]);
        assert_eq!(out_unavail.status.code(), Some(0), "{}", report(&out_unavail));
        has_line(&out_unavail, "err_backend_unavailable");
        has_line(&out_unavail, "live_end 0");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

// =================================================================================================
// T04 & T05: Stream-Ordered Pool, 0-Alloc Workspace cuBLASLt GEMM (All 5 Modes), PTX Kernels,
//            cuEventQuery Fast Path + Watcher Wakeup + Mid-Flight DMA Cancel Reclaim Proof
// =================================================================================================

const CUDA_SUITE_CM: &str = r#"
import std.classified;
import std.tensor.dlpack;
import std.tensor.gpu;
import std.tensor_cuda.tensor_cuda;

fn approx(a: Float, b: Float, tol: Float): Bool {
    abs(a - b) <= tol
}

fn upload_and_freeze(
    ctx: borrow DeviceContext,
    st: borrow DeviceStream,
    raw: borrow Bytes,
    shape: borrow Slice[Int],
    dt: DLDataType
): Result[GpuError, ReadOnlyTensor] with Foreign[Cuda], Foreign[Gpu], Suspend {
    let nb = bytes_len(raw);
    let pin = gpu_pinned_alloc(ctx, nb)?;
    discard gpu_pinned_write(pin, raw);
    let dev = match cuda_alloc_async(st, shape, dt) {
        Ok(d) => d,
        Err(e) => { discard pin.close(); return Err(e); },
    };
    let tik = cuda_upload_async(st, pin, dev)?;
    let batch = cuda_await_ticket(tik, 1000)?;
    let dev2 = match gpu_batch_take_dev(batch, 0) {
        Ok(d) => { discard batch.close(); d },
        Err(e) => { discard batch.close(); return Err(e); },
    };
    gpu_tensor_freeze(dev2)
}

fn upload_rw(
    ctx: borrow DeviceContext,
    st: borrow DeviceStream,
    raw: borrow Bytes,
    shape: borrow Slice[Int],
    dt: DLDataType
): Result[GpuError, DeviceTensor] with Foreign[Cuda], Foreign[Gpu], Suspend {
    let nb = bytes_len(raw);
    let pin = gpu_pinned_alloc(ctx, nb)?;
    discard gpu_pinned_write(pin, raw);
    let dev = match cuda_alloc_async(st, shape, dt) {
        Ok(d) => d,
        Err(e) => { discard pin.close(); return Err(e); },
    };
    let tik = cuda_upload_async(st, pin, dev)?;
    let batch = cuda_await_ticket(tik, 1000)?;
    match gpu_batch_take_dev(batch, 0) {
        Ok(d) => { discard batch.close(); Ok(d) },
        Err(e) => { discard batch.close(); Err(e) },
    }
}

fn download_bytes(
    ctx: borrow DeviceContext,
    st: borrow DeviceStream,
    own dev: DeviceTensor,
    nbytes: Int
): Result[GpuError, Bytes] with Foreign[Cuda], Foreign[Gpu], Suspend {
    let pin = match gpu_pinned_alloc(ctx, nbytes) {
        Ok(p) => p,
        Err(e) => { discard dev.close(); return Err(e); },
    };
    let tik = cuda_download_async(st, dev, pin)?;
    let batch = cuda_await_ticket(tik, 1000)?;
    let pin2 = match gpu_batch_take_pinned(batch, 0) {
        Ok(p) => { discard batch.close(); p },
        Err(e) => { discard batch.close(); return Err(e); },
    };
    var out = bytes_new(nbytes);
    discard gpu_pinned_read(pin2, out);
    discard pin2.close();
    Ok(out)
}

fn test_workspace_and_all_5_gemm_modes(ctx: borrow DeviceContext, st: borrow DeviceStream) with Foreign[Cuda], Foreign[Gpu], Foreign[DlPack], Suspend {
    // Verify default 8 MiB workspace on stream & reject > 32 MiB cap
    if cuda_stat(ctx, 202) == 8388608 && cuda_stat(ctx, 208) == 1 && cuda_stat(ctx, 205) == 3 {
        print("ok_8mib_default_ws_and_3_ptx_loaded");
    } else {
        print("FAIL_ws_ptx", cuda_stat(ctx, 202), cuda_stat(ctx, 208), cuda_stat(ctx, 205));
    }
    match cuda_stream_new_ws(ctx, 64 * 1024 * 1024) {
        Ok(s_bad) => { discard s_bad.close(); print("FAIL_ws_over_32mib_allowed"); },
        Err(e) => match e {
            GpuError::InvalidInput => print("ok_ws_32mib_cap_enforced"),
            _ => print("FAIL_ws_cap_err"),
        },
    }
    match cuda_stream_new_ws(ctx, 16 * 1024 * 1024) {
        Ok(s16) => {
            if cuda_stat(ctx, 202) == 16777216 { print("ok_16mib_custom_ws"); }
            discard s16.close();
        },
        Err(_) => print("FAIL_ws_16mib"),
    }

    // Prepare 2x2 matrices: A = [[1.5, 2.0], [-1.0, 0.5]], B = [[2.0, -0.5], [1.0, 3.0]], bias = [0.25, -0.25]
    // A*B = [[5.0, 5.25], [-1.5, 2.0]]; A*B + bias = [[5.25, 5.0], [-1.25, 1.75]]
    let sh22: Vec[Int] = [2, 2];
    let sh2: Vec[Int] = [2];
    var a32 = bytes_new(16);
    var b32 = bytes_new(16);
    var bi32 = bytes_new(8);
    discard gpu_f32_set(a32, 0, 1.5);  discard gpu_f32_set(a32, 1, 2.0);
    discard gpu_f32_set(a32, 2, -1.0); discard gpu_f32_set(a32, 3, 0.5);
    discard gpu_f32_set(b32, 0, 2.0);  discard gpu_f32_set(b32, 1, -0.5);
    discard gpu_f32_set(b32, 2, 1.0);  discard gpu_f32_set(b32, 3, 3.0);
    discard gpu_f32_set(bi32, 0, 0.25); discard gpu_f32_set(bi32, 1, -0.25);

    let ro_a32 = match upload_and_freeze(ctx, st, a32, sh22, dl_dtype_f32()) { Ok(r) => r, Err(_) => { return {}; } };
    let ro_bi32 = match upload_and_freeze(ctx, st, bi32, sh2, dl_dtype_f32()) { Ok(r) => r, Err(_) => { discard ro_a32.close(); return {}; } };
    let b_dev1 = match upload_rw(ctx, st, b32, sh22, dl_dtype_f32()) { Ok(d) => d, Err(_) => { discard ro_bi32.close(); discard ro_a32.close(); return {}; } };
    let out_dev1 = match cuda_alloc_async(st, sh22, dl_dtype_f32()) { Ok(d) => d, Err(_) => { discard b_dev1.close(); discard ro_bi32.close(); discard ro_a32.close(); return {}; } };
    let b_dev2 = match upload_rw(ctx, st, b32, sh22, dl_dtype_f32()) { Ok(d) => d, Err(_) => { discard out_dev1.close(); discard b_dev1.close(); discard ro_bi32.close(); discard ro_a32.close(); return {}; } };
    let out_dev2 = match cuda_alloc_async(st, sh22, dl_dtype_f32()) { Ok(d) => d, Err(_) => { discard b_dev2.close(); discard out_dev1.close(); discard b_dev1.close(); discard ro_bi32.close(); discard ro_a32.close(); return {}; } };

    // Snapshot VRAM alloc count BEFORE GEMM launches -> assert 0 per-call VRAM allocations!
    let allocs_before = cuda_stat(ctx, 200);
    let bi_clone = match gpu_ro_clone(ro_bi32) { Ok(c) => c, Err(_) => { discard out_dev2.close(); discard b_dev2.close(); discard out_dev1.close(); discard b_dev1.close(); discard ro_bi32.close(); discard ro_a32.close(); return {}; } };

    // Mode 1: Fp32Pedantic + Some(bias)
    let tik1 = match cuda_cublaslt_gemm(st, CudaComputeMode::Fp32Pedantic, ro_a32, b_dev1, out_dev1, Some(bi_clone)) {
        Ok(t) => t,
        Err(_) => { discard out_dev2.close(); discard b_dev2.close(); discard ro_bi32.close(); discard ro_a32.close(); print("FAIL_gemm_fp32"); return {}; },
    };
    let mb1 = match cuda_await_ticket(tik1, 1000) { Ok(b) => b, Err(_) => { discard out_dev2.close(); discard b_dev2.close(); discard ro_bi32.close(); discard ro_a32.close(); return {}; } };
    let o1 = match gpu_batch_take_dev(mb1, 0) { Ok(d) => d, Err(_) => { discard mb1.close(); discard out_dev2.close(); discard b_dev2.close(); discard ro_bi32.close(); discard ro_a32.close(); return {}; } };
    discard mb1.close();

    // Mode 2: Tf32Fast + None
    let tik2 = match cuda_cublaslt_gemm(st, CudaComputeMode::Tf32Fast, ro_a32, b_dev2, out_dev2, None) {
        Ok(t) => t,
        Err(_) => { discard o1.close(); discard ro_bi32.close(); discard ro_a32.close(); print("FAIL_gemm_tf32"); return {}; },
    };
    let mb2 = match cuda_await_ticket(tik2, 1000) { Ok(b) => b, Err(_) => { discard o1.close(); discard ro_bi32.close(); discard ro_a32.close(); return {}; } };
    let o2 = match gpu_batch_take_dev(mb2, 0) { Ok(d) => d, Err(_) => { discard mb2.close(); discard o1.close(); discard ro_bi32.close(); discard ro_a32.close(); return {}; } };
    discard mb2.close();
    let allocs_after = cuda_stat(ctx, 200);

    discard ro_bi32.close();
    discard ro_a32.close();

    if allocs_after == allocs_before && cuda_stat(ctx, 201) == 0 {
        print("ok_gemm_zero_per_call_vram_allocs");
    } else {
        print("FAIL_gemm_vram_allocs", allocs_before, allocs_after, cuda_stat(ctx, 201));
    }

    match download_bytes(ctx, st, o1, 16) {
        Ok(g1) => {
            if approx(gpu_f32_get(g1, 0), 5.25, 0.0001) && approx(gpu_f32_get(g1, 1), 5.0, 0.0001) &&
               approx(gpu_f32_get(g1, 2), -1.25, 0.0001) && approx(gpu_f32_get(g1, 3), 1.75, 0.0001) {
                print("ok_gemm_fp32_pedantic_bias");
            } else { print("FAIL_gemm_fp32_vals"); }
        },
        Err(_) => print("FAIL_dl_o1"),
    }
    match download_bytes(ctx, st, o2, 16) {
        Ok(g2) => {
            if approx(gpu_f32_get(g2, 0), 5.0, 0.01) && approx(gpu_f32_get(g2, 1), 5.25, 0.01) {
                print("ok_gemm_tf32_fast");
            } else { print("FAIL_gemm_tf32_vals"); }
        },
        Err(_) => print("FAIL_dl_o2"),
    }

    // Mode 3: Fp16AccumFp32
    var a16 = bytes_new(8); var b16 = bytes_new(8);
    discard cuda_f16_set(a16, 0, 1.5);  discard cuda_f16_set(a16, 1, 2.0);
    discard cuda_f16_set(a16, 2, -1.0); discard cuda_f16_set(a16, 3, 0.5);
    discard cuda_f16_set(b16, 0, 2.0);  discard cuda_f16_set(b16, 1, -0.5);
    discard cuda_f16_set(b16, 2, 1.0);  discard cuda_f16_set(b16, 3, 3.0);
    let ro_a16 = match upload_and_freeze(ctx, st, a16, sh22, cuda_dtype_f16()) { Ok(r) => r, Err(_) => { return {}; } };
    let db16 = match upload_rw(ctx, st, b16, sh22, cuda_dtype_f16()) { Ok(d) => d, Err(_) => { discard ro_a16.close(); return {}; } };
    let do16 = match cuda_alloc_async(st, sh22, dl_dtype_f32()) { Ok(d) => d, Err(_) => { discard db16.close(); discard ro_a16.close(); return {}; } };
    let a16_pre = cuda_stat(ctx, 200);
    let tik16 = match cuda_cublaslt_gemm(st, CudaComputeMode::Fp16AccumFp32, ro_a16, db16, do16, None) { Ok(t) => t, Err(_) => { discard ro_a16.close(); return {}; } };
    let mb16 = match cuda_await_ticket(tik16, 1000) { Ok(b) => b, Err(_) => { discard ro_a16.close(); return {}; } };
    let o16 = match gpu_batch_take_dev(mb16, 0) { Ok(d) => d, Err(_) => { discard mb16.close(); discard ro_a16.close(); return {}; } };
    discard mb16.close();
    discard ro_a16.close();
    let a16_post = cuda_stat(ctx, 200);
    match download_bytes(ctx, st, o16, 16) {
        Ok(g16) => if a16_pre == a16_post && approx(gpu_f32_get(g16, 0), 5.0, 0.01) && approx(gpu_f32_get(g16, 3), 2.0, 0.01) {
            print("ok_gemm_fp16_accum_fp32");
        },
        Err(_) => print("FAIL_dl_16"),
    }

    // Mode 4: Bf16AccumFp32
    var abf = bytes_new(8); var bbf = bytes_new(8);
    discard cuda_bf16_set(abf, 0, 1.5);  discard cuda_bf16_set(abf, 1, 2.0);
    discard cuda_bf16_set(abf, 2, -1.0); discard cuda_bf16_set(abf, 3, 0.5);
    discard cuda_bf16_set(bbf, 0, 2.0);  discard cuda_bf16_set(bbf, 1, -0.5);
    discard cuda_bf16_set(bbf, 2, 1.0);  discard cuda_bf16_set(bbf, 3, 3.0);
    let ro_abf = match upload_and_freeze(ctx, st, abf, sh22, cuda_dtype_bf16()) { Ok(r) => r, Err(_) => { return {}; } };
    let dbbf = match upload_rw(ctx, st, bbf, sh22, cuda_dtype_bf16()) { Ok(d) => d, Err(_) => { discard ro_abf.close(); return {}; } };
    let dobf = match cuda_alloc_async(st, sh22, dl_dtype_f32()) { Ok(d) => d, Err(_) => { discard dbbf.close(); discard ro_abf.close(); return {}; } };
    let tikbf = match cuda_cublaslt_gemm(st, CudaComputeMode::Bf16AccumFp32, ro_abf, dbbf, dobf, None) { Ok(t) => t, Err(_) => { discard ro_abf.close(); return {}; } };
    let mbbf = match cuda_await_ticket(tikbf, 1000) { Ok(b) => b, Err(_) => { discard ro_abf.close(); return {}; } };
    let obf = match gpu_batch_take_dev(mbbf, 0) { Ok(d) => d, Err(_) => { discard mbbf.close(); discard ro_abf.close(); return {}; } };
    discard mbbf.close();
    discard ro_abf.close();
    match download_bytes(ctx, st, obf, 16) {
        Ok(gbf) => if approx(gpu_f32_get(gbf, 0), 5.0, 0.02) && approx(gpu_f32_get(gbf, 1), 5.25, 0.02) {
            print("ok_gemm_bf16_accum_fp32");
        },
        Err(_) => print("FAIL_dl_bf"),
    }

    // Mode 5: Int8AccumInt32
    var ai8 = bytes_new(4); var bi8 = bytes_new(4);
    discard cuda_i8_set(ai8, 0, 4);  discard cuda_i8_set(ai8, 1, -2);
    discard cuda_i8_set(ai8, 2, 10); discard cuda_i8_set(ai8, 3, 3);
    discard cuda_i8_set(bi8, 0, 5);  discard cuda_i8_set(bi8, 1, -4);
    discard cuda_i8_set(bi8, 2, 2);  discard cuda_i8_set(bi8, 3, 6);
    let ro_ai8 = match upload_and_freeze(ctx, st, ai8, sh22, cuda_dtype_i8()) { Ok(r) => r, Err(_) => { return {}; } };
    let dbi8 = match upload_rw(ctx, st, bi8, sh22, cuda_dtype_i8()) { Ok(d) => d, Err(_) => { discard ro_ai8.close(); return {}; } };
    let doi32 = match cuda_alloc_async(st, sh22, cuda_dtype_i32()) { Ok(d) => d, Err(_) => { discard dbi8.close(); discard ro_ai8.close(); return {}; } };
    let tiki8 = match cuda_cublaslt_gemm(st, CudaComputeMode::Int8AccumInt32, ro_ai8, dbi8, doi32, None) { Ok(t) => t, Err(_) => { discard ro_ai8.close(); return {}; } };
    let mbi8 = match cuda_await_ticket(tiki8, 1000) { Ok(b) => b, Err(_) => { discard ro_ai8.close(); return {}; } };
    let oi32 = match gpu_batch_take_dev(mbi8, 0) { Ok(d) => d, Err(_) => { discard mbi8.close(); discard ro_ai8.close(); return {}; } };
    discard mbi8.close();
    discard ro_ai8.close();
    match download_bytes(ctx, st, oi32, 16) {
        Ok(gi32) => if cuda_i32_get(gi32, 0) == 16 && cuda_i32_get(gi32, 1) == -28 &&
                       cuda_i32_get(gi32, 2) == 56 && cuda_i32_get(gi32, 3) == -22 {
            print("ok_gemm_int8_accum_int32");
        },
        Err(_) => print("FAIL_dl_i32"),
    }
}

fn test_ptx_kernels_and_watcher(ctx: borrow DeviceContext, st: borrow DeviceStream) with Foreign[Cuda], Foreign[Gpu], Foreign[DlPack], Suspend {
    // 1. PTX Softmax ([1, 4]: [1, 2, 3, 4])
    let sh14: Vec[Int] = [1, 4];
    var xs = bytes_new(16);
    discard gpu_f32_set(xs, 0, 1.0); discard gpu_f32_set(xs, 1, 2.0);
    discard gpu_f32_set(xs, 2, 3.0); discard gpu_f32_set(xs, 3, 4.0);
    let dxs = match upload_rw(ctx, st, xs, sh14, dl_dtype_f32()) { Ok(d) => d, Err(_) => { return {}; } };
    let stik = match cuda_softmax(st, dxs, -1) { Ok(t) => t, Err(_) => { return {}; } };
    let sb = match cuda_await_ticket(stik, 1000) { Ok(b) => b, Err(_) => { return {}; } };
    let so = match gpu_batch_take_dev(sb, 0) { Ok(d) => d, Err(_) => { discard sb.close(); return {}; } };
    discard sb.close();
    match download_bytes(ctx, st, so, 16) {
        Ok(gs) => {
            let sum = gpu_f32_get(gs, 0) + gpu_f32_get(gs, 1) + gpu_f32_get(gs, 2) + gpu_f32_get(gs, 3);
            if approx(sum, 1.0, 0.0001) && gpu_f32_get(gs, 3) > gpu_f32_get(gs, 0) {
                print("ok_ptx_softmax");
            }
        },
        Err(_) => print("FAIL_ptx_softmax"),
    }

    // 2. PTX LayerNorm ([1, 4]: [1, 3, 5, 7], gamma=2, beta=1)
    let sh4: Vec[Int] = [4];
    var xln = bytes_new(16); var gln = bytes_new(16); var bln = bytes_new(16);
    discard gpu_f32_set(xln, 0, 1.0); discard gpu_f32_set(xln, 1, 3.0);
    discard gpu_f32_set(xln, 2, 5.0); discard gpu_f32_set(xln, 3, 7.0);
    var i = 0;
    while i < 4 { discard gpu_f32_set(gln, i, 2.0); discard gpu_f32_set(bln, i, 1.0); i = i + 1; }
    let rog = match upload_and_freeze(ctx, st, gln, sh4, dl_dtype_f32()) { Ok(r) => r, Err(_) => { return {}; } };
    let rob = match upload_and_freeze(ctx, st, bln, sh4, dl_dtype_f32()) { Ok(r) => r, Err(_) => { discard rog.close(); return {}; } };
    let dxln = match upload_rw(ctx, st, xln, sh14, dl_dtype_f32()) { Ok(d) => d, Err(_) => { discard rob.close(); discard rog.close(); return {}; } };
    let ltik = match cuda_layernorm(st, dxln, rog, rob, 0.00001) { Ok(t) => t, Err(_) => { discard rob.close(); discard rog.close(); return {}; } };
    let lb = match cuda_await_ticket(ltik, 1000) { Ok(b) => b, Err(_) => { discard rob.close(); discard rog.close(); return {}; } };
    let lo = match gpu_batch_take_dev(lb, 0) { Ok(d) => d, Err(_) => { discard lb.close(); discard rob.close(); discard rog.close(); return {}; } };
    discard lb.close();
    discard rob.close();
    discard rog.close();
    let inv = 1.0 / sqrt(5.00001);
    match download_bytes(ctx, st, lo, 16) {
        Ok(gl) => if approx(gpu_f32_get(gl, 0), (1.0 - 4.0) * inv * 2.0 + 1.0, 0.0001) &&
                     approx(gpu_f32_get(gl, 3), (7.0 - 4.0) * inv * 2.0 + 1.0, 0.0001) {
            print("ok_ptx_layernorm");
        },
        Err(_) => print("FAIL_ptx_ln"),
    }

    // 3. PTX Conv1D ([1, 1, 5] * [1, 1, 3] + [0.5], stride=1, pad=1)
    let sh_xc: Vec[Int] = [1, 1, 5];
    let sh_wc: Vec[Int] = [1, 1, 3];
    let sh_bc: Vec[Int] = [1];
    var xc = bytes_new(20); var wc = bytes_new(12); var bc = bytes_new(4);
    var c = 0;
    while c < 5 { discard gpu_f32_set(xc, c, float(c + 1)); c = c + 1; }
    discard gpu_f32_set(wc, 0, 1.0); discard gpu_f32_set(wc, 1, 0.0); discard gpu_f32_set(wc, 2, -1.0);
    discard gpu_f32_set(bc, 0, 0.5);
    let rowc = match upload_and_freeze(ctx, st, wc, sh_wc, dl_dtype_f32()) { Ok(r) => r, Err(_) => { return {}; } };
    let robc = match upload_and_freeze(ctx, st, bc, sh_bc, dl_dtype_f32()) { Ok(r) => r, Err(_) => { discard rowc.close(); return {}; } };
    let dxc = match upload_rw(ctx, st, xc, sh_xc, dl_dtype_f32()) { Ok(d) => d, Err(_) => { discard robc.close(); discard rowc.close(); return {}; } };
    let ctik = match cuda_conv1d(st, dxc, rowc, robc, 1, 1) { Ok(t) => t, Err(_) => { discard robc.close(); discard rowc.close(); return {}; } };
    let cb = match cuda_await_ticket(ctik, 1000) { Ok(b) => b, Err(_) => { discard robc.close(); discard rowc.close(); return {}; } };
    let co = match gpu_batch_take_dev(cb, 0) { Ok(d) => d, Err(_) => { discard cb.close(); discard robc.close(); discard rowc.close(); return {}; } };
    discard cb.close();
    discard robc.close();
    discard rowc.close();
    match download_bytes(ctx, st, co, 20) {
        Ok(gc) => if approx(gpu_f32_get(gc, 0), -1.5, 0.0001) && approx(gpu_f32_get(gc, 4), 4.5, 0.0001) {
            print("ok_ptx_conv1d");
        },
        Err(_) => print("FAIL_ptx_conv1d"),
    }

    // 4. Non-blocking cuEventQuery fast-path verified + async eventfd/pipe watcher wakeup + out-of-order completion
    if cuda_stat(ctx, 203) >= 5 { print("ok_cuevent_fast_path_queries"); }
    let d_slow = match cuda_alloc_async(st, sh14, dl_dtype_f32()) { Ok(d) => d, Err(_) => { return {}; } };
    let d_fast = match cuda_alloc_async(st, sh14, dl_dtype_f32()) { Ok(d) => d, Err(_) => { discard d_slow.close(); return {}; } };
    discard cuda_test_inject(ctx, 4, 40);
    let t_slow = match cuda_softmax(st, d_slow, 1) { Ok(t) => t, Err(_) => { discard d_fast.close(); return {}; } };
    discard cuda_test_inject(ctx, 4, 8);
    let t_fast = match cuda_softmax(st, d_fast, 1) { Ok(t) => t, Err(_) => { discard t_slow.close(); return {}; } };
    match cuda_await_ticket(t_fast, 1000) {
        Ok(bf) => { discard bf.close(); },
        Err(_) => print("FAIL_fast_ooo"),
    }
    match cuda_await_ticket(t_slow, 1000) {
        Ok(bs) => { discard bs.close(); print("ok_watcher_out_of_order_events"); },
        Err(_) => print("FAIL_slow_ooo"),
    }

    // 5. OutOfVram, DeviceLost & ClassifiedDeviceTensor cuMemsetD8Async zero-scrub
    discard cuda_test_inject(ctx, 2, 1);
    match cuda_alloc_async(st, sh14, dl_dtype_f32()) {
        Ok(t) => { discard t.close(); print("FAIL_oom"); },
        Err(e) => match e { GpuError::OutOfVram => print("ok_cuda_out_of_vram"), _ => print("FAIL_oom_err") },
    }
    let dlost = match cuda_alloc_async(st, sh14, dl_dtype_f32()) { Ok(d) => d, Err(_) => { return {}; } };
    discard cuda_test_inject(ctx, 3, 1);
    match cuda_softmax(st, dlost, 1) {
        Ok(t) => { discard t.close(); print("FAIL_lost"); },
        Err(e) => match e { GpuError::DeviceLost => print("ok_cuda_device_lost"), _ => print("FAIL_lost_err") },
    }
    var sec = bytes_new(16);
    discard gpu_f32_set(sec, 0, 777.0);
    let hcls = gpu_classified_host_new(sec, classify(99));
    match gpu_upload_classified(ctx, st, hcls) {
        Ok(cls_dev) => { discard cls_dev.close(); },
        Err(_) => print("FAIL_cls_up"),
    }
    gpu_classified_host_wipe(hcls);
}

// Empirical DMA cancellation proof: 40ms async H2D & D2H DMA transfers touch 16 KiB pinned + VRAM slabs
// right before cuEvent signals, while this riverflow cancels at ~2ms! If slabs were freed early on cancel,
// ASan would deterministically fire heap-use-after-free when the DMA worker runs memcpy at t=40ms!
fn slow_dma_cancel_arm(): Int with Foreign[Cuda], Foreign[Gpu], Foreign[DlPack], Suspend {
    let ctx = match cuda_ctx_open(0) { Ok(c) => c, Err(_) => { return 0; } };
    let st = match gpu_stream_new(ctx) { Ok(s) => s, Err(_) => { discard ctx.close(); return 0; } };
    discard cuda_test_inject(ctx, 1, 40);

    let pin_h2d = match gpu_pinned_alloc(ctx, 16384) { Ok(p) => p, Err(_) => { discard st.close(); discard ctx.close(); return 0; } };
    let sh: Vec[Int] = [64, 64];
    let dev_h2d = match cuda_alloc_async(st, sh, dl_dtype_f32()) { Ok(d) => d, Err(_) => { discard pin_h2d.close(); discard st.close(); discard ctx.close(); return 0; } };
    let tik_up = match cuda_upload_async(st, pin_h2d, dev_h2d) { Ok(t) => t, Err(_) => { discard st.close(); discard ctx.close(); return 0; } };

    let dev_d2h = match cuda_alloc_async(st, sh, dl_dtype_f32()) { Ok(d) => d, Err(_) => { discard tik_up.close(); discard st.close(); discard ctx.close(); return 0; } };
    let pin_d2h = match gpu_pinned_alloc(ctx, 16384) { Ok(p) => p, Err(_) => { discard dev_d2h.close(); discard tik_up.close(); discard st.close(); discard ctx.close(); return 0; } };
    let tik_dn = match cuda_download_async(st, dev_d2h, pin_d2h) { Ok(t) => t, Err(_) => { discard tik_up.close(); discard st.close(); discard ctx.close(); return 0; } };

    var spins = 0;
    while spins < 32 {
        yield();
        spins = spins + 1;
    }
    discard tik_dn.close();
    discard tik_up.close();
    discard st.close();
    discard ctx.close();
    1
}

fn fast_dma_winner(): Int with Suspend {
    yield();
    99
}

// Cancels an arm while it is actively suspended INSIDE `cuda_await_ticket` (testing both pre-F3-entry
// and mid-poll cancellation plus timeout-followed-by-ctx-close under ASan+UBSan+LSan).
fn mid_await_cuda_cancel_arm(): Int with Foreign[Cuda], Foreign[Gpu], Foreign[DlPack], Suspend {
    let ctx = match cuda_ctx_open(0) { Ok(c) => c, Err(_) => { return 0; } };
    let st = match gpu_stream_new(ctx) { Ok(s) => s, Err(_) => { discard ctx.close(); return 0; } };
    discard cuda_test_inject(ctx, 1, 65);
    let sh: Vec[Int] = [32, 32];
    let dev = match cuda_alloc_async(st, sh, dl_dtype_f32()) { Ok(d) => d, Err(_) => { discard st.close(); discard ctx.close(); return 0; } };
    let pin = match gpu_pinned_alloc(ctx, 4096) { Ok(p) => p, Err(_) => { discard dev.close(); discard st.close(); discard ctx.close(); return 0; } };
    let tik = match cuda_upload_async(st, pin, dev) { Ok(t) => t, Err(_) => { discard st.close(); discard ctx.close(); return 0; } };
    match cuda_await_ticket(tik, 2000) {
        Ok(b) => { discard b.close(); },
        Err(_) => {},
    }
    discard st.close();
    discard ctx.close();
    1
}

fn mid_await_cuda_fast_0(): Int { 91 }

fn mid_await_cuda_timeout_winner(): Int with Foreign[Cuda], Foreign[Gpu], Foreign[DlPack], Suspend {
    let ctx = match cuda_ctx_open(0) { Ok(c) => c, Err(_) => { return 92; } };
    let st = match gpu_stream_new(ctx) { Ok(s) => s, Err(_) => { discard ctx.close(); return 92; } };
    discard cuda_test_inject(ctx, 1, 60);
    let sh: Vec[Int] = [32, 32];
    match cuda_alloc_async(st, sh, dl_dtype_f32()) {
        Ok(dev) => {
            match cuda_softmax(st, dev, 1) {
                Ok(tik) => {
                    // Timeout at 8ms while cuEvent signals at 60ms, then close st + ctx immediately!
                    match cuda_await_ticket(tik, 8) {
                        Ok(b) => { discard b.close(); },
                        Err(_) => {},
                    }
                },
                Err(_) => {},
            }
        },
        Err(_) => {},
    }
    discard st.close();
    discard ctx.close();
    92
}

pub fn main() with Foreign[Cuda], Foreign[Gpu], Foreign[DlPack], Spawn, Suspend {
    let ctx = match cuda_ctx_open(0) { Ok(c) => c, Err(_) => { print("FAIL_ctx"); return {}; } };
    let st = match gpu_stream_new(ctx) { Ok(s) => s, Err(_) => { discard ctx.close(); return {}; } };

    test_workspace_and_all_5_gemm_modes(ctx, st);
    test_ptx_kernels_and_watcher(ctx, st);

    discard st.close();
    discard gpu_reclaim_drain(3000);
    if cuda_stat(ctx, 4) >= 1 && cuda_stat(ctx, 5) == 0 {
        print("ok_cuda_classified_scrub_verified_zero");
    } else {
        print("FAIL_cls_scrub", cuda_stat(ctx, 4), cuda_stat(ctx, 5));
    }
    discard ctx.close();

    // Empirical ASan DMA cancel reclaim + mid-await race cancellation + timeout ctx teardown test
    let deq0 = gpu_deferred_enqueued();
    let w = race(slow_dma_cancel_arm, fast_dma_winner);
    let w_pre = race(mid_await_cuda_cancel_arm, mid_await_cuda_fast_0);
    let w_mid = race(mid_await_cuda_cancel_arm, mid_await_cuda_timeout_winner);
    if w == 99 && w_pre == 91 && w_mid == 92 && gpu_deferred_enqueued() > deq0 {
        print("ok_dma_cancel_deferred_reclaim_enqueued");
    } else {
        print("FAIL_dma_cancel", w, w_pre, w_mid, gpu_deferred_enqueued() - deq0);
    }
    discard gpu_reclaim_drain(3000);
    print("gpu_live_end", gpu_live_handles());
    print("gpu_reclaim_pending_end", gpu_reclaim_pending());
}
"#;

fn run_cuda_suite(build: Build, wait_mode: Option<&str>) {
    let tag = match wait_mode {
        Some(m) => format!("suite_{}_{m}", build.tag()),
        None => format!("suite_{}", build.tag()),
    };
    let dir = prepare_app(&tag, "main.cm", CUDA_SUITE_CM);
    let lib = build_mock_cuda(&dir);
    let mut envs = vec![("CAIMAN_CUDA_LIB", lib.to_str().unwrap())];
    if let Some(m) = wait_mode {
        envs.push(("CAIMAN_CUDA_WAIT", m));
    }
    let out = run_c_app(&dir, "main.cm", build, &envs);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_fail_lines(&out);
    for line in [
        "ok_8mib_default_ws_and_3_ptx_loaded",
        "ok_ws_32mib_cap_enforced",
        "ok_16mib_custom_ws",
        "ok_gemm_zero_per_call_vram_allocs",
        "ok_gemm_fp32_pedantic_bias",
        "ok_gemm_tf32_fast",
        "ok_gemm_fp16_accum_fp32",
        "ok_gemm_bf16_accum_fp32",
        "ok_gemm_int8_accum_int32",
        "ok_ptx_softmax",
        "ok_ptx_layernorm",
        "ok_ptx_conv1d",
        "ok_cuevent_fast_path_queries",
        "ok_watcher_out_of_order_events",
        "ok_cuda_out_of_vram",
        "ok_cuda_device_lost",
        "ok_cuda_classified_scrub_verified_zero",
        "ok_dma_cancel_deferred_reclaim_enqueued",
        "gpu_live_end 0",
        "gpu_reclaim_pending_end 0",
    ] {
        has_line(&out, line);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn t04_cuda_suite_watcher_plain() {
    run_cuda_suite(Build::Plain, None);
}

#[test]
fn t05_cuda_suite_watcher_and_f3_fallback_sanitized() {
    run_cuda_suite(Build::Sanitized, None);
    run_cuda_suite(Build::Sanitized, Some("f3"));
}

// =================================================================================================
// T06: 200 `--seed` Deterministic Cancellation Schedules + Compile-Fail Linearity Gates
// =================================================================================================

#[test]
fn t06_200_seed_cancellation_schedules_and_compile_fail_dma_linearity() {
    let dir = fresh_dir("t06_seeds");
    let sim_cm = r#"
enum CuSimErr { Aborted }
impl Error for CuSimErr { code: "cusim", retryable: false, personal: false }

resource type SimDmaTicket closes CuSimErr {
    bytes: Int,
    on_unwind(self) {
        discard self.close();
    }
}

fn dma_upload_leg(): Int with Suspend {
    let tik = SimDmaTicket { bytes: 16384 };
    yield();
    yield();
    discard tik.close();
    11
}

fn dma_fast_leg(): Int with Suspend {
    let tik = SimDmaTicket { bytes: 4096 };
    yield();
    discard tik.close();
    22
}

pub fn main() with Spawn, Suspend {
    let r = race(dma_upload_leg, dma_fast_leg);
    if r != 11 && r != 22 { exit(1); }
}
"#;
    std::fs::write(dir.join("sim_cuda.cm"), sim_cm).expect("write sim_cuda.cm");
    for seed in 1..=200 {
        let sout = output_within(
            Command::new(BIN)
                .args([
                    "--seed",
                    &seed.to_string(),
                    "--loss",
                    "100",
                    "--max-delay",
                    "8",
                    "--max-skew",
                    "5",
                    "sim_cuda.cm",
                ])
                .current_dir(&dir),
            scaled(30),
            "sim cuda seed",
        )
        .unwrap_or_else(|e| panic!("seed {seed}: {e}"));
        assert_eq!(sout.status.code(), Some(0), "seed {seed} failed:\n{}", report(&sout));
    }
    let _ = std::fs::remove_dir_all(&dir);

    // Compile-fail DMA aliasing & linearity gates
    let cases: &[(&str, &str, &str)] = &[
        (
            "cpu_read_pinned_after_cuda_upload_async",
            "E0107",
            r#"import std.tensor.dlpack;
import std.tensor.gpu;
import std.tensor_cuda.tensor_cuda;

pub fn main() with Foreign[Cuda], Foreign[Gpu] {
    let ctx = match cuda_ctx_open(0) { Ok(c) => c, Err(_) => { return {}; } };
    let st = match gpu_stream_new(ctx) { Ok(s) => s, Err(_) => { discard ctx.close(); return {}; } };
    let pin = match gpu_pinned_alloc(ctx, 64) { Ok(p) => p, Err(_) => { discard st.close(); discard ctx.close(); return {}; } };
    let sh: Vec[Int] = [4, 4];
    let dev = match cuda_alloc_async(st, sh, dl_dtype_f32()) { Ok(d) => d, Err(_) => { discard pin.close(); discard st.close(); discard ctx.close(); return {}; } };
    match cuda_upload_async(st, pin, dev) {
        Ok(tik) => {
            var illegal_read = bytes_new(16);
            discard gpu_pinned_read(pin, illegal_read);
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
            "unclosed_cuda_gemm_ticket_e0107",
            "E0107",
            r#"import std.tensor.dlpack;
import std.tensor.gpu;
import std.tensor_cuda.tensor_cuda;

pub fn main() with Foreign[Cuda], Foreign[Gpu] {
    let ctx = match cuda_ctx_open(0) { Ok(c) => c, Err(_) => { return {}; } };
    let st = match gpu_stream_new(ctx) { Ok(s) => s, Err(_) => { discard ctx.close(); return {}; } };
    let sh: Vec[Int] = [2, 2];
    let x = match cuda_alloc_async(st, sh, dl_dtype_f32()) { Ok(d) => d, Err(_) => { discard st.close(); discard ctx.close(); return {}; } };
    match cuda_softmax(st, x, 1) {
        Ok(_leaked) => {},
        Err(_) => {},
    }
    discard st.close();
    discard ctx.close();
}
"#,
        ),
        (
            "e0102_use_after_move_classified_host_cuda",
            "E0102",
            r#"import std.classified;
import std.tensor.gpu;
fn eat(own c: ClassifiedHostTensor) with Foreign[Gpu] {
    gpu_classified_host_wipe(c);
}
pub fn main() with Foreign[Gpu] {
    let h = gpu_classified_host_new(bytes_from_str("secret-cuda"), classify(7));
    eat(h);
    print(gpu_classified_host_len(h));
}
"#,
        ),
    ];

    for (tag, want_code, src) in cases {
        let cdir = prepare_app(&format!("cf_{tag}"), "bad.cm", src);
        let out = run_check(&cdir, "bad.cm");
        assert!(
            !out.status.success(),
            "{tag}: expected `{want_code}`, succeeded:\n{}",
            report(&out)
        );
        let combined = format!("{}\n{}", text(&out.stdout), text(&out.stderr));
        assert!(
            combined.contains(want_code),
            "{tag}: expected `{want_code}`, got:\n{combined}"
        );
        let _ = std::fs::remove_dir_all(&cdir);
    }
}
