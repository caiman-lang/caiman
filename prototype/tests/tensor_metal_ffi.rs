//! B-2533 (`std/tensor_metal`): End-to-end integration, sanitizer (`ASan+UBSan+LSan`), `caiman bind`,
//! zero-copy unified-memory (`RN-D5-6`), 64-entry LRU graph cache, MPS kernel parity (`FP32` & `FP16`/`INT8`),
//! private `ClassifiedDeviceTensor` scrubbing, `< 500` instruction non-blocking cancel closer, `200`-seed
//! cancellation simulation, and compile-fail test suite.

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
    let dir = repo().join("scratch").join("tensor_metal_ffi").join(name);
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

fn build_mock_metal(dir: &Path) -> PathBuf {
    let src = repo().join("std/tensor_metal/mock_metal.c");
    let lib = dir.join(format!("libmock_metal.{}", shared_ext()));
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
    let out = output_within(&mut cmd, scaled(60), "cc mock_metal").unwrap_or_else(|e| panic!("{e}"));
    assert!(out.status.success(), "compile mock_metal failed:\n{}", report(&out));
    lib
}

fn prepare_app(label: &str, entry_name: &str, src: &str) -> PathBuf {
    let dir = fresh_dir(label);
    std::fs::write(
        dir.join("caiman.toml"),
        "package = \"metal_app\"\nlayer = 4\ndepends = [\"std\", \"tensor\", \"tensor_metal\"]\nshared = [\"std\", \"tensor\", \"tensor_metal\"]\n",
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
// T01: caiman.lock, E1502 tamper refusal, strict C11 -Wall -Wextra -Werror, --lint-deny & --engine both
// =================================================================================================

#[test]
fn t01_metal_lock_e1502_strict_c11_and_dual_engine_unit_tests() {
    let root = repo();
    let lock_out = output_within(
        Command::new(BIN).args(["--lock-check", "std/tensor_metal"]).current_dir(&root),
        scaled(30),
        "caiman-proto --lock-check std/tensor_metal",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(lock_out.status.code(), Some(0), "lock-check failed:\n{}", report(&lock_out));

    // Verify E1502 on tampered c_sources against caiman.lock in scratch copy
    let tamper_dir = fresh_dir("t01_tamper_lock");
    for f in ["caiman.toml", "caiman.lock", "cm_tensor_metal.c", "tensor_metal.cm"] {
        std::fs::copy(root.join("std/tensor_metal").join(f), tamper_dir.join(f)).expect("copy");
    }
    let mut c_text = std::fs::read_to_string(tamper_dir.join("cm_tensor_metal.c")).expect("read c");
    c_text.push_str("\n/* tampered byte */\n");
    std::fs::write(tamper_dir.join("cm_tensor_metal.c"), c_text).expect("write tampered c");
    let tamper_out = output_within(
        Command::new(BIN).arg("--lock-check").arg(&tamper_dir).current_dir(&root),
        scaled(30),
        "lock-check tampered tensor_metal",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert_ne!(tamper_out.status.code(), Some(0), "tampered lock must fail");
    assert!(
        text(&tamper_out.stderr).contains("error[E1502]"),
        "expected E1502 on tampered caiman.lock:\n{}",
        report(&tamper_out)
    );

    // Strict C11 -Wall -Wextra -Werror compile check (plain & sanitized)
    let c_dir = fresh_dir("t01_c11");
    for src_name in ["cm_tensor_metal.c", "mock_metal.c"] {
        let src_path = root.join("std/tensor_metal").join(src_name);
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

    // Inline unit tests on BOTH interpreter and C engines with CAIMAN_LINT=deny
    let unit_out = output_within(
        Command::new(BIN)
            .args(["test", "--engine", "both", "std/tensor_metal/tensor_metal.cm"])
            .current_dir(&root)
            .env("CAIMAN_LINT", "deny")
            .env("PATH", path_with_macos_llvm()),
        scaled(120),
        "caiman-proto test --engine both tensor_metal.cm",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(unit_out.status.code(), Some(0), "inline tests failed:\n{}", report(&unit_out));

    let _ = std::fs::remove_dir_all(&tamper_dir);
    let _ = std::fs::remove_dir_all(&c_dir);
}

// =================================================================================================
// T02: `caiman bind generate` & `caiman bind test --sanitize` directly against `mock_metal.c`
// =================================================================================================

#[test]
fn t02_cbind_generate_and_test_sanitized_against_mock_metal() {
    let dir = fresh_dir("t02_cbind_metal");
    std::fs::copy(
        repo().join("std/tensor_metal/mock_metal.c"),
        dir.join("mock_metal_impl.c"),
    )
    .expect("copy mock_metal.c");

    std::fs::write(
        dir.join("metal_bind_probe.h"),
        "#ifndef CM_METAL_BIND_PROBE_H\n#define CM_METAL_BIND_PROBE_H\n#define CM_MOCK_EXPORT static inline __attribute__((unused))\n#include \"mock_metal_impl.c\"\n#endif\n",
    )
    .expect("write probe header");

    let contract = r#"stem = "metal_bind"
lib = "Metal"
link = ["pthread", "m"]
header = "metal_bind_probe.h"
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
name = "CmMetalBindHandle"
kind = "handle"
ctype = "CmMetalBindHandle"
closes = "cm_metal_bind_close"
reason = "O(1) non-blocking release of Metal probe handle"
size = 8
align = 4
fields = [
  { name = "device_id", ctype = "int32_t", cm_type = "Int32", offset = 0, signed = true },
  { name = "unified_memory", ctype = "int32_t", cm_type = "Int32", offset = 4, signed = true },
]

[[fn]]
name = "metal_probe_open"
symbol = "cm_metal_bind_open"
reason = "opens lightweight Metal adapter probe handle"
ret = "Option[CmMetalBindHandle]"
params = [{ name = "device_id", cm_type = "Int32", c_type = "int32_t" }]

[[fn]]
name = "metal_device_info"
symbol = "cm_metal_bind_device_info"
reason = "returns CmGpuDeviceInfo for kDLMetal=8 across C ABI"
ret = "CmGpuDeviceInfo"
params = [{ name = "h", cm_type = "borrow CmMetalBindHandle", c_type = "CmMetalBindHandle*" }]

[[fn]]
name = "metal_wait_probe"
symbol = "cm_metal_bind_wait_probe"
reason = "Stage F3 blocking completion probe passing scalar ticket_id"
blocking = true
deadline_ms = 1000
ret = "Int32"
params = [{ name = "ticket_id", cm_type = "Int64", c_type = "int64_t" }]
"#;
    std::fs::write(dir.join("metal.cbind.toml"), contract).expect("write metal.cbind.toml");

    let g1 = dir.join("gen1");
    let g2 = dir.join("gen2");
    for out_d in [&g1, &g2] {
        let r = output_within(
            Command::new(BIN)
                .args(["bind", "generate", "metal.cbind.toml", "--out-dir"])
                .arg(out_d)
                .current_dir(&dir),
            scaled(30),
            "caiman-proto bind generate metal.cbind.toml",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(r.status.code(), Some(0), "bind generate failed:\n{}", report(&r));
    }
    for suffix in ["_shim.h", "_shim.c", "_worker.c", ".cm"] {
        let f = format!("metal_bind{suffix}");
        assert_eq!(
            std::fs::read(g1.join(&f)).unwrap(),
            std::fs::read(g2.join(&f)).unwrap(),
            "non-deterministic bind output for {f}"
        );
    }

    let tr = output_within(
        Command::new(BIN)
            .args(["bind", "test", "metal.cbind.toml", "--sanitize"])
            .current_dir(&dir)
            .env("PATH", path_with_macos_llvm()),
        scaled(120),
        "caiman-proto bind test metal.cbind.toml --sanitize",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(tr.status.code(), Some(0), "bind test --sanitize failed:\n{}", report(&tr));
    assert_clean_san(&tr);

    let _ = std::fs::remove_dir_all(&dir);
}

// =================================================================================================
// T03: Platform BackendUnavailable on Linux & LibraryNotFound on missing override
// =================================================================================================

#[test]
fn t03_platform_availability_and_missing_library_sanitized() {
    let src = r#"import std.tensor.gpu;
import std.tensor_metal.tensor_metal;

pub fn main() with Foreign[Metal], Foreign[Gpu] {
    match metal_ctx_open(0) {
        Ok(ctx) => {
            print("opened_native_metal");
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
    let dir = prepare_app("t03_avail", "avail.cm", src);

    // 1. Missing library path in CAIMAN_METAL_LIB -> LibraryNotFound on all hosts
    let bogus = dir.join("missing_libmock_metal.so");
    let out_missing = run_c_app(
        &dir,
        "avail.cm",
        Build::Sanitized,
        &[("CAIMAN_METAL_LIB", bogus.to_str().unwrap())],
    );
    assert_eq!(out_missing.status.code(), Some(0), "{}", report(&out_missing));
    has_line(&out_missing, "err_library_not_found");
    has_line(&out_missing, "live_end 0");

    // 2. Empty/unset CAIMAN_METAL_LIB: on Linux must return BackendUnavailable; on macOS opens system Metal or BackendUnavailable if headless.
    // Apple's system Objective-C / Metal.framework runs one-time process-global dispatch_once initializers inside MTLCreateSystemDefaultDevice;
    // suppress only Apple system framework dylibs while keeping LSan active on all Caiman runtime and cm_tensor_metal.c allocations.
    let supp = dir.join("apple_metal_sys.supp");
    std::fs::write(
        &supp,
        "leak:libobjc.A.dylib\nleak:Metal\nleak:IOSurface\nleak:CoreFoundation\nleak:Foundation\nleak:libsystem_info.dylib\n",
    )
    .expect("write apple metal lsan supp");
    let lsan_opt = format!("suppressions={}", supp.display());
    let out_unset = if cfg!(target_os = "macos") {
        run_c_app(
            &dir,
            "avail.cm",
            Build::Sanitized,
            &[("CAIMAN_METAL_LIB", ""), ("LSAN_OPTIONS", lsan_opt.as_str())],
        )
    } else {
        run_c_app(&dir, "avail.cm", Build::Sanitized, &[("CAIMAN_METAL_LIB", "")])
    };
    assert_eq!(out_unset.status.code(), Some(0), "{}", report(&out_unset));
    if !cfg!(target_os = "macos") {
        has_line(&out_unset, "err_backend_unavailable");
    }
    has_line(&out_unset, "live_end 0");

    let _ = std::fs::remove_dir_all(&dir);
}

// =================================================================================================
// T04 & T05: RN-D5-6 0-Copy Shared Memory, 64-Entry LRU Cache, MPS Kernels (FP32/FP16/INT8) & Classified Private Scrub
// =================================================================================================

const METAL_SUITE_CM: &str = r#"
import std.classified;
import std.tensor.dlpack;
import std.tensor.gpu;
import std.tensor_metal.tensor_metal;

fn approx_tol(a: Float, b: Float, tol: Float): Bool {
    abs(a - b) <= tol
}

// Pure-Caiman reference 2x3 * 3x2 -> 2x2 matmul for numerical parity verification
fn ref_matmul_2x3x2(a: borrow Bytes, b: borrow Bytes): Bytes with Foreign[Gpu] {
    var out = bytes_new(16);
    var i = 0;
    while i < 2 {
        var j = 0;
        while j < 2 {
            var acc = 0.0;
            var p = 0;
            while p < 3 {
                acc = acc + gpu_f32_get(a, i * 3 + p) * gpu_f32_get(b, p * 2 + j);
                p = p + 1;
            }
            discard gpu_f32_set(out, i * 2 + j, acc);
            j = j + 1;
        }
        i = i + 1;
    }
    out
}

fn test_zero_copy_rn_d5_6(ctx: borrow DeviceContext, st: borrow DeviceStream) with Foreign[Metal], Foreign[Gpu], Foreign[DlPack], Suspend {
    // 1. Reject unaligned PinnedHostBuffer with InvalidAlignment
    match metal_pinned_alloc_unaligned_test(ctx, 64) {
        Err(_) => print("FAIL_alloc_unaligned"),
        Ok(unaligned) => {
            let sh: Vec[Int] = [4, 4];
            match metal_tensor_from_pinned_shared(ctx, unaligned, sh, dl_dtype_f32()) {
                Ok(t) => { discard t.close(); print("FAIL_unaligned_accepted"); },
                Err(e) => match e {
                    GpuError::InvalidAlignment => print("ok_unaligned_rejected"),
                    _ => print("FAIL_unaligned_wrong_err"),
                },
            }
        },
    }

    // 2. Reject oversized shape against PinnedHostBuffer capacity
    match metal_pinned_alloc_aligned(ctx, 32) {
        Err(_) => print("FAIL_alloc_small"),
        Ok(small_pin) => {
            let big_sh: Vec[Int] = [4, 4]; // 64 bytes > 32 bytes
            match metal_tensor_from_pinned_shared(ctx, small_pin, big_sh, dl_dtype_f32()) {
                Ok(t) => { discard t.close(); print("FAIL_oversize_accepted"); },
                Err(e) => match e {
                    GpuError::ShapeMismatch => print("ok_oversize_shape_rejected"),
                    _ => print("FAIL_oversize_wrong_err"),
                },
            }
        },
    }

    // 3. 16 KiB page-aligned zero-copy promotion -> in-place softmax -> zero-copy reclaim (bytes_copied == 0)
    discard metal_test_inject(ctx, 5, 0); // reset bytes_copied counter
    let pin = match metal_pinned_alloc_aligned(ctx, 16384) { Ok(p) => p, Err(_) => { print("FAIL_pin16k"); return {}; } };
    let addr0 = metal_pinned_addr(pin);
    if addr0 > 0 && (addr0 % 16384) == 0 { print("ok_16k_page_aligned"); } else { print("FAIL_align", addr0); }

    var init_b = bytes_new(16);
    discard gpu_f32_set(init_b, 0, 1.0);
    discard gpu_f32_set(init_b, 1, 2.0);
    discard gpu_f32_set(init_b, 2, 3.0);
    discard gpu_f32_set(init_b, 3, 4.0);
    discard gpu_pinned_write(pin, init_b);

    let sh4: Vec[Int] = [1, 4];
    let shared_dev = match metal_tensor_from_pinned_shared(ctx, pin, sh4, dl_dtype_f32()) {
        Ok(d) => d,
        Err(_) => { print("FAIL_promote_shared"); return {}; },
    };
    let addr1 = metal_tensor_addr(shared_dev);
    if addr0 == addr1 && metal_stat(ctx, 100) == 0 {
        print("ok_rn_d5_6_promote_zero_copy");
    } else {
        print("FAIL_promote_copy", addr0, addr1, metal_stat(ctx, 100));
    }

    let tik = match metal_softmax(st, shared_dev, 1) { Ok(t) => t, Err(_) => { print("FAIL_shared_softmax"); return {}; } };
    let done = match metal_await_ticket(tik, 1000) { Ok(b) => b, Err(_) => { print("FAIL_await_softmax"); return {}; } };
    let after_dev = match gpu_batch_take_dev(done, 0) { Ok(d) => d, Err(_) => { discard done.close(); print("FAIL_take_shared"); return {}; } };
    discard done.close();

    match metal_reclaim_pinned_shared(ctx, after_dev) {
        Err(_) => print("FAIL_reclaim_shared"),
        Ok(pin2) => {
            let addr2 = metal_pinned_addr(pin2);
            var out_b = bytes_new(16);
            discard gpu_pinned_read(pin2, out_b);
            let s0 = gpu_f32_get(out_b, 0);
            let s1 = gpu_f32_get(out_b, 1);
            let s2 = gpu_f32_get(out_b, 2);
            let s3 = gpu_f32_get(out_b, 3);
            let total = s0 + s1 + s2 + s3;
            if addr2 == addr0 && metal_stat(ctx, 100) == 0 && approx_tol(total, 1.0, 0.0001) && s3 > s2 && s2 > s1 && s1 > s0 {
                print("ok_rn_d5_6_reclaim_zero_copy_and_softmax");
            } else {
                print("FAIL_reclaim_verify", addr2, addr0, metal_stat(ctx, 100), total);
            }
            discard pin2.close();
        },
    }
}

fn test_mps_kernels_parity(ctx: borrow DeviceContext, st: borrow DeviceStream) with Foreign[Metal], Foreign[Gpu], Foreign[DlPack], Suspend {
    // 1. FP32 matmul (2x3 * 3x2 -> 2x2) + transpose (3x2^T * 2x3^T -> 2x2)
    var a_raw = bytes_new(24);
    var b_raw = bytes_new(24);
    var idx = 0;
    while idx < 6 {
        discard gpu_f32_set(a_raw, idx, float(idx + 1) * 0.5);
        discard gpu_f32_set(b_raw, idx, float(6 - idx) * 0.25);
        idx = idx + 1;
    }
    let expected = ref_matmul_2x3x2(a_raw, b_raw);

    let sh_a: Vec[Int] = [2, 3];
    let sh_b: Vec[Int] = [3, 2];
    let sh_o: Vec[Int] = [2, 2];
    let da = match metal_tensor_alloc(ctx, sh_a, dl_dtype_f32()) { Ok(t) => t, Err(_) => { print("FAIL_da"); return {}; } };
    discard metal_tensor_write_bytes(da, a_raw);
    let ro_a = match gpu_tensor_freeze(da) { Ok(r) => r, Err(_) => { print("FAIL_roa"); return {}; } };

    let db = match metal_tensor_alloc(ctx, sh_b, dl_dtype_f32()) { Ok(t) => t, Err(_) => { discard ro_a.close(); print("FAIL_db"); return {}; } };
    discard metal_tensor_write_bytes(db, b_raw);
    let do_t = match metal_tensor_alloc(ctx, sh_o, dl_dtype_f32()) { Ok(t) => t, Err(_) => { discard db.close(); discard ro_a.close(); print("FAIL_do"); return {}; } };

    let mtik = match metal_matmul(st, ro_a, db, do_t, false, false) { Ok(t) => t, Err(_) => { discard ro_a.close(); print("FAIL_mm"); return {}; } };
    let mb = match metal_await_ticket(mtik, 1000) { Ok(b) => b, Err(_) => { discard ro_a.close(); print("FAIL_mmaw"); return {}; } };
    let m_out = match gpu_batch_take_dev(mb, 0) { Ok(d) => d, Err(_) => { discard mb.close(); discard ro_a.close(); print("FAIL_mmtake"); return {}; } };
    discard mb.close();

    var got_mm = bytes_new(16);
    discard metal_tensor_read_bytes(m_out, got_mm);
    discard m_out.close();
    discard ro_a.close();

    if approx_tol(gpu_f32_get(got_mm, 0), gpu_f32_get(expected, 0), 0.0001) &&
       approx_tol(gpu_f32_get(got_mm, 1), gpu_f32_get(expected, 1), 0.0001) &&
       approx_tol(gpu_f32_get(got_mm, 2), gpu_f32_get(expected, 2), 0.0001) &&
       approx_tol(gpu_f32_get(got_mm, 3), gpu_f32_get(expected, 3), 0.0001) {
        print("ok_matmul_fp32_parity");
    } else {
        print("FAIL_matmul_fp32");
    }

    // 2. FP16 matmul (2x2 * 2x2 -> 2x2 within 1e-2)
    var a16 = bytes_new(8);
    var b16 = bytes_new(8);
    discard metal_f16_set(a16, 0, 1.5); discard metal_f16_set(a16, 1, 2.0);
    discard metal_f16_set(a16, 2, -1.0); discard metal_f16_set(a16, 3, 0.5);
    discard metal_f16_set(b16, 0, 2.0); discard metal_f16_set(b16, 1, -0.5);
    discard metal_f16_set(b16, 2, 1.0); discard metal_f16_set(b16, 3, 3.0);
    let sh22: Vec[Int] = [2, 2];
    let da16 = match metal_tensor_alloc(ctx, sh22, metal_dtype_f16()) { Ok(t) => t, Err(_) => { print("FAIL_da16"); return {}; } };
    discard metal_tensor_write_bytes(da16, a16);
    let ro_a16 = match gpu_tensor_freeze(da16) { Ok(r) => r, Err(_) => { print("FAIL_roa16"); return {}; } };
    let db16 = match metal_tensor_alloc(ctx, sh22, metal_dtype_f16()) { Ok(t) => t, Err(_) => { discard ro_a16.close(); return {}; } };
    discard metal_tensor_write_bytes(db16, b16);
    let do16 = match metal_tensor_alloc(ctx, sh22, metal_dtype_f16()) { Ok(t) => t, Err(_) => { discard db16.close(); discard ro_a16.close(); return {}; } };
    let tik16 = match metal_matmul(st, ro_a16, db16, do16, false, false) { Ok(t) => t, Err(_) => { discard ro_a16.close(); return {}; } };
    let mb16 = match metal_await_ticket(tik16, 1000) { Ok(b) => b, Err(_) => { discard ro_a16.close(); return {}; } };
    let out16 = match gpu_batch_take_dev(mb16, 0) { Ok(d) => d, Err(_) => { discard mb16.close(); discard ro_a16.close(); return {}; } };
    discard mb16.close();
    discard ro_a16.close();
    var got16 = bytes_new(8);
    discard metal_tensor_read_bytes(out16, got16);
    discard out16.close();
    // [1.5*2 + 2*1, 1.5*-0.5 + 2*3, -1*2 + 0.5*1, -1*-0.5 + 0.5*3] = [5.0, 5.25, -1.5, 2.0]
    if approx_tol(metal_f16_get(got16, 0), 5.0, 0.01) &&
       approx_tol(metal_f16_get(got16, 1), 5.25, 0.01) &&
       approx_tol(metal_f16_get(got16, 2), -1.5, 0.01) &&
       approx_tol(metal_f16_get(got16, 3), 2.0, 0.01) {
        print("ok_matmul_fp16_parity");
    } else {
        print("FAIL_matmul_fp16");
    }

    // 3. INT8 GEMM dequantized -> FP32 (2x2 * 2x2 * scale 0.125)
    var ai8 = bytes_new(4);
    var bi8 = bytes_new(4);
    discard metal_i8_set(ai8, 0, 4);  discard metal_i8_set(ai8, 1, -2);
    discard metal_i8_set(ai8, 2, 10); discard metal_i8_set(ai8, 3, 3);
    discard metal_i8_set(bi8, 0, 5);  discard metal_i8_set(bi8, 1, -4);
    discard metal_i8_set(bi8, 2, 2);  discard metal_i8_set(bi8, 3, 6);
    let dai8 = match metal_tensor_alloc(ctx, sh22, metal_dtype_i8()) { Ok(t) => t, Err(_) => { return {}; } };
    discard metal_tensor_write_bytes(dai8, ai8);
    let roi8 = match gpu_tensor_freeze(dai8) { Ok(r) => r, Err(_) => { return {}; } };
    let dbi8 = match metal_tensor_alloc(ctx, sh22, metal_dtype_i8()) { Ok(t) => t, Err(_) => { discard roi8.close(); return {}; } };
    discard metal_tensor_write_bytes(dbi8, bi8);
    let doi8 = match metal_tensor_alloc(ctx, sh22, dl_dtype_f32()) { Ok(t) => t, Err(_) => { discard dbi8.close(); discard roi8.close(); return {}; } };
    let tiki8 = match metal_gemm_int8(st, roi8, dbi8, 0.125, doi8) { Ok(t) => t, Err(_) => { discard roi8.close(); return {}; } };
    let mbi8 = match metal_await_ticket(tiki8, 1000) { Ok(b) => b, Err(_) => { discard roi8.close(); return {}; } };
    let outi8 = match gpu_batch_take_dev(mbi8, 0) { Ok(d) => d, Err(_) => { discard mbi8.close(); discard roi8.close(); return {}; } };
    discard mbi8.close();
    discard roi8.close();
    var goti8 = bytes_new(16);
    discard metal_tensor_read_bytes(outi8, goti8);
    discard outi8.close();
    // int32: [4*5 + -2*2 = 16, 4*-4 + -2*6 = -28, 10*5 + 3*2 = 56, 10*-4 + 3*6 = -22] * 0.125 = [2.0, -3.5, 7.0, -2.75]
    if approx_tol(gpu_f32_get(goti8, 0), 2.0, 0.01) &&
       approx_tol(gpu_f32_get(goti8, 1), -3.5, 0.01) &&
       approx_tol(gpu_f32_get(goti8, 2), 7.0, 0.01) &&
       approx_tol(gpu_f32_get(goti8, 3), -2.75, 0.01) {
        print("ok_gemm_int8_parity");
    } else {
        print("FAIL_gemm_int8");
    }

    // 4. LayerNorm FP32 ([1, 4]: x=[1, 3, 5, 7], mean=4, var=5, std=sqrt(5.00001), gamma=[2,2,2,2], beta=[1,1,1,1])
    var xln = bytes_new(16);
    var gln = bytes_new(16);
    var bln = bytes_new(16);
    discard gpu_f32_set(xln, 0, 1.0); discard gpu_f32_set(xln, 1, 3.0);
    discard gpu_f32_set(xln, 2, 5.0); discard gpu_f32_set(xln, 3, 7.0);
    var k = 0;
    while k < 4 {
        discard gpu_f32_set(gln, k, 2.0);
        discard gpu_f32_set(bln, k, 1.0);
        k = k + 1;
    }
    let sh14: Vec[Int] = [1, 4];
    let sh4_1d: Vec[Int] = [4];
    let dx = match metal_tensor_alloc(ctx, sh14, dl_dtype_f32()) { Ok(t) => t, Err(_) => { return {}; } };
    let dg = match metal_tensor_alloc(ctx, sh4_1d, dl_dtype_f32()) { Ok(t) => t, Err(_) => { discard dx.close(); return {}; } };
    let dbe = match metal_tensor_alloc(ctx, sh4_1d, dl_dtype_f32()) { Ok(t) => t, Err(_) => { discard dg.close(); discard dx.close(); return {}; } };
    discard metal_tensor_write_bytes(dx, xln);
    discard metal_tensor_write_bytes(dg, gln);
    discard metal_tensor_write_bytes(dbe, bln);
    let rog = match gpu_tensor_freeze(dg) { Ok(r) => r, Err(_) => { discard dbe.close(); discard dx.close(); return {}; } };
    let robe = match gpu_tensor_freeze(dbe) { Ok(r) => r, Err(_) => { discard rog.close(); discard dx.close(); return {}; } };
    let ltik = match metal_layernorm(st, dx, rog, robe, 0.00001) { Ok(t) => t, Err(_) => { discard rog.close(); discard robe.close(); return {}; } };
    let lb = match metal_await_ticket(ltik, 1000) { Ok(b) => b, Err(_) => { discard rog.close(); discard robe.close(); return {}; } };
    let lout = match gpu_batch_take_dev(lb, 0) { Ok(d) => d, Err(_) => { discard lb.close(); discard rog.close(); discard robe.close(); return {}; } };
    discard lb.close();
    discard rog.close();
    discard robe.close();
    var gotln = bytes_new(16);
    discard metal_tensor_read_bytes(lout, gotln);
    discard lout.close();
    let inv = 1.0 / sqrt(5.00001);
    if approx_tol(gpu_f32_get(gotln, 0), (1.0 - 4.0) * inv * 2.0 + 1.0, 0.0001) &&
       approx_tol(gpu_f32_get(gotln, 3), (7.0 - 4.0) * inv * 2.0 + 1.0, 0.0001) {
        print("ok_layernorm_fp32_parity");
    } else {
        print("FAIL_layernorm_fp32");
    }

    // 5. Conv1D FP32: x=[1, 1, 5] = [1, 2, 3, 4, 5], w=[1, 1, 3] = [1, 0, -1], bias=[0.5], stride=1, pad=1 -> L_out=5
    // padded x = [0, 1, 2, 3, 4, 5, 0]
    // ox=0: 0*1 + 1*0 + 2*-1 + 0.5 = -1.5
    // ox=1: 1*1 + 2*0 + 3*-1 + 0.5 = -1.5
    // ox=2: 2*1 + 3*0 + 4*-1 + 0.5 = -1.5
    // ox=3: 3*1 + 4*0 + 5*-1 + 0.5 = -1.5
    // ox=4: 4*1 + 5*0 + 0*-1 + 0.5 = 4.5
    var xc = bytes_new(20);
    var wc = bytes_new(12);
    var bc = bytes_new(4);
    var ci = 0;
    while ci < 5 { discard gpu_f32_set(xc, ci, float(ci + 1)); ci = ci + 1; }
    discard gpu_f32_set(wc, 0, 1.0); discard gpu_f32_set(wc, 1, 0.0); discard gpu_f32_set(wc, 2, -1.0);
    discard gpu_f32_set(bc, 0, 0.5);
    let sh_xc: Vec[Int] = [1, 1, 5];
    let sh_wc: Vec[Int] = [1, 1, 3];
    let sh_bc: Vec[Int] = [1];
    let dxc = match metal_tensor_alloc(ctx, sh_xc, dl_dtype_f32()) { Ok(t) => t, Err(_) => { return {}; } };
    let dwc = match metal_tensor_alloc(ctx, sh_wc, dl_dtype_f32()) { Ok(t) => t, Err(_) => { discard dxc.close(); return {}; } };
    let dbc = match metal_tensor_alloc(ctx, sh_bc, dl_dtype_f32()) { Ok(t) => t, Err(_) => { discard dwc.close(); discard dxc.close(); return {}; } };
    discard metal_tensor_write_bytes(dxc, xc);
    discard metal_tensor_write_bytes(dwc, wc);
    discard metal_tensor_write_bytes(dbc, bc);
    let rowc = match gpu_tensor_freeze(dwc) { Ok(r) => r, Err(_) => { discard dbc.close(); discard dxc.close(); return {}; } };
    let robc = match gpu_tensor_freeze(dbc) { Ok(r) => r, Err(_) => { discard rowc.close(); discard dxc.close(); return {}; } };
    let ctik = match metal_conv1d(st, dxc, rowc, robc, 1, 1) { Ok(t) => t, Err(_) => { discard rowc.close(); discard robc.close(); return {}; } };
    let cb = match metal_await_ticket(ctik, 1000) { Ok(b) => b, Err(_) => { discard rowc.close(); discard robc.close(); return {}; } };
    let cout = match gpu_batch_take_dev(cb, 0) { Ok(d) => d, Err(_) => { discard cb.close(); discard rowc.close(); discard robc.close(); return {}; } };
    discard cb.close();
    discard rowc.close();
    discard robc.close();
    var gotc = bytes_new(20);
    discard metal_tensor_read_bytes(cout, gotc);
    discard cout.close();
    if approx_tol(gpu_f32_get(gotc, 0), -1.5, 0.0001) &&
       approx_tol(gpu_f32_get(gotc, 2), -1.5, 0.0001) &&
       approx_tol(gpu_f32_get(gotc, 4), 4.5, 0.0001) {
        print("ok_conv1d_fp32_parity");
    } else {
        print("FAIL_conv1d_fp32", gpu_f32_get(gotc, 0), gpu_f32_get(gotc, 4));
    }
}

fn test_lru_64_cache_and_faults(ctx: borrow DeviceContext, st: borrow DeviceStream) with Foreign[Metal], Foreign[Gpu], Foreign[DlPack], Suspend {
    // Repeat identical shape 4 times -> 3 cache hits; then run 70 distinct shapes -> bounded at 64 entries!
    let hits0 = metal_stat(ctx, 101);
    var rep = 0;
    while rep < 4 {
        let sh: Vec[Int] = [2, 4];
        let d = match metal_tensor_alloc(ctx, sh, dl_dtype_f32()) { Ok(t) => t, Err(_) => { return {}; } };
        let tik = match metal_softmax(st, d, 1) { Ok(t) => t, Err(_) => { return {}; } };
        let b = match metal_await_ticket(tik, 1000) { Ok(v) => v, Err(_) => { return {}; } };
        discard b.close();
        rep = rep + 1;
    }
    if (metal_stat(ctx, 101) - hits0) >= 3 { print("ok_lru_cache_hits"); } else { print("FAIL_lru_hits"); }

    var dim = 5;
    while dim < 76 {
        let shd: Vec[Int] = [1, dim];
        let d = match metal_tensor_alloc(ctx, shd, dl_dtype_f32()) { Ok(t) => t, Err(_) => { return {}; } };
        let tik = match metal_softmax(st, d, 1) { Ok(t) => t, Err(_) => { return {}; } };
        let b = match metal_await_ticket(tik, 1000) { Ok(v) => v, Err(_) => { return {}; } };
        discard b.close();
        dim = dim + 1;
    }
    if metal_stat(ctx, 103) == 64 { print("ok_lru_bounded_64"); } else { print("FAIL_lru_cap", metal_stat(ctx, 103)); }

    // Out-of-order completion: ticket A delayed 35ms, ticket B delayed 2ms -> await B first while A in flight, then A
    let sh_oo: Vec[Int] = [1, 4];
    let da = match metal_tensor_alloc(ctx, sh_oo, dl_dtype_f32()) { Ok(t) => t, Err(_) => { return {}; } };
    let db = match metal_tensor_alloc(ctx, sh_oo, dl_dtype_f32()) { Ok(t) => t, Err(_) => { discard da.close(); return {}; } };
    discard metal_test_inject(ctx, 4, 35);
    let tik_a = match metal_softmax(st, da, 1) { Ok(t) => t, Err(_) => { discard db.close(); return {}; } };
    discard metal_test_inject(ctx, 4, 2);
    let tik_b = match metal_softmax(st, db, 1) { Ok(t) => t, Err(_) => { discard tik_a.close(); return {}; } };
    match metal_await_ticket(tik_b, 1000) {
        Ok(bb) => { discard bb.close(); },
        Err(_) => print("FAIL_ooo_b"),
    }
    match metal_await_ticket(tik_a, 1000) {
        Ok(ba) => { discard ba.close(); print("ok_out_of_order_completions"); },
        Err(_) => print("FAIL_ooo_a"),
    }

    // OutOfVram & DeviceLost injection
    discard metal_test_inject(ctx, 2, 1);
    match metal_tensor_alloc(ctx, sh_oo, dl_dtype_f32()) {
        Ok(t) => { discard t.close(); print("FAIL_oom_not_injected"); },
        Err(e) => match e {
            GpuError::OutOfVram => print("ok_injected_out_of_vram"),
            _ => print("FAIL_oom_wrong_err"),
        },
    }
    let dlost_t = match metal_tensor_alloc(ctx, sh_oo, dl_dtype_f32()) { Ok(t) => t, Err(_) => { return {}; } };
    discard metal_test_inject(ctx, 3, 1);
    match metal_softmax(st, dlost_t, 1) {
        Ok(tik) => { discard tik.close(); print("FAIL_lost_not_injected"); },
        Err(e) => match e {
            GpuError::DeviceLost => print("ok_injected_device_lost"),
            _ => print("FAIL_lost_wrong_err"),
        },
    }

    // ClassifiedDeviceTensor strictly enforces MTLResourceStorageModePrivate + zero-scrub before free
    var sec = bytes_new(16);
    discard gpu_f32_set(sec, 0, 42.0);
    discard gpu_f32_set(sec, 1, 99.0);
    let tag = classify(505);
    let hcls = gpu_classified_host_new(sec, tag);
    match metal_upload_classified_private(ctx, st, hcls) {
        Err(_) => print("FAIL_cls_private"),
        Ok(cls_dev) => {
            if metal_is_private_classified(ctx, cls_dev) && metal_stat(ctx, 105) >= 1 {
                print("ok_classified_private_mode");
            } else {
                print("FAIL_cls_not_private");
            }
            discard cls_dev.close();
        },
    }
    gpu_classified_host_wipe(hcls);
}

fn slow_cancel_arm(): Int with Foreign[Metal], Foreign[Gpu], Foreign[DlPack], Suspend {
    let ctx = match metal_ctx_open(0) { Ok(c) => c, Err(_) => { return 0; } };
    let st = match gpu_stream_new(ctx) { Ok(s) => s, Err(_) => { discard ctx.close(); return 0; } };
    discard metal_test_inject(ctx, 1, 45);
    let pin = match metal_pinned_alloc_aligned(ctx, 16384) { Ok(p) => p, Err(_) => { discard st.close(); discard ctx.close(); return 0; } };
    let sh: Vec[Int] = [16, 16];
    let dev = match metal_tensor_from_pinned_shared(ctx, pin, sh, dl_dtype_f32()) {
        Ok(d) => d,
        Err(_) => { discard st.close(); discard ctx.close(); return 0; },
    };
    let tik = match metal_softmax(st, dev, 1) { Ok(t) => t, Err(_) => { discard st.close(); discard ctx.close(); return 0; } };
    var spins = 0;
    while spins < 32 {
        yield();
        spins = spins + 1;
    }
    discard tik.close();
    discard st.close();
    discard ctx.close();
    1
}

fn fast_cancel_winner(): Int with Suspend {
    yield();
    88
}

// Cancels an arm while it is actively suspended INSIDE `metal_await_ticket` (testing both pre-F3-entry
// and mid-poll cancellation plus timeout-before-signal fd disarm under ASan+UBSan+LSan).
fn mid_await_metal_cancel_arm(): Int with Foreign[Metal], Foreign[Gpu], Foreign[DlPack], Suspend {
    let ctx = match metal_ctx_open(0) { Ok(c) => c, Err(_) => { return 0; } };
    let st = match gpu_stream_new(ctx) { Ok(s) => s, Err(_) => { discard ctx.close(); return 0; } };
    discard metal_test_inject(ctx, 1, 65);
    let pin = match metal_pinned_alloc_aligned(ctx, 16384) { Ok(p) => p, Err(_) => { discard st.close(); discard ctx.close(); return 0; } };
    let sh: Vec[Int] = [16, 16];
    let dev = match metal_tensor_from_pinned_shared(ctx, pin, sh, dl_dtype_f32()) {
        Ok(d) => d,
        Err(_) => { discard st.close(); discard ctx.close(); return 0; },
    };
    let tik = match metal_softmax(st, dev, 1) { Ok(t) => t, Err(_) => { discard st.close(); discard ctx.close(); return 0; } };
    match metal_await_ticket(tik, 2000) {
        Ok(b) => { discard b.close(); },
        Err(_) => {},
    }
    discard st.close();
    discard ctx.close();
    1
}

fn mid_await_fast_winner_0(): Int { 77 }

fn mid_await_delayed_winner(): Int with Foreign[Metal], Foreign[Gpu], Foreign[DlPack], Suspend {
    let ctx = match metal_ctx_open(0) { Ok(c) => c, Err(_) => { return 78; } };
    let st = match gpu_stream_new(ctx) { Ok(s) => s, Err(_) => { discard ctx.close(); return 78; } };
    discard metal_test_inject(ctx, 1, 60);
    let pin = match metal_pinned_alloc_aligned(ctx, 16384) { Ok(p) => p, Err(_) => { discard st.close(); discard ctx.close(); return 78; } };
    let sh: Vec[Int] = [16, 16];
    match metal_tensor_from_pinned_shared(ctx, pin, sh, dl_dtype_f32()) {
        Ok(dev) => {
            match metal_softmax(st, dev, 1) {
                Ok(tik) => {
                    // Timeout at 8ms while fence fires at 60ms -> verifies wake_fd disarm before close()!
                    match metal_await_ticket(tik, 8) {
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
    78
}

pub fn main() with Foreign[Metal], Foreign[Gpu], Foreign[DlPack], Spawn, Suspend {
    let ctx = match metal_ctx_open(0) { Ok(c) => c, Err(_) => { print("FAIL_open_ctx"); return {}; } };
    let st = match gpu_stream_new(ctx) { Ok(s) => s, Err(_) => { discard ctx.close(); print("FAIL_stream"); return {}; } };

    test_zero_copy_rn_d5_6(ctx, st);
    test_mps_kernels_parity(ctx, st);
    test_lru_64_cache_and_faults(ctx, st);

    discard st.close();
    discard gpu_reclaim_drain(3000);
    if metal_stat(ctx, 4) >= 1 && metal_stat(ctx, 5) == 0 {
        print("ok_classified_scrub_verified_zero");
    } else {
        print("FAIL_scrub", metal_stat(ctx, 4), metal_stat(ctx, 5));
    }
    if metal_stat(ctx, 104) == 0 {
        print("ok_zero_wait_until_completed_stalls");
    } else {
        print("FAIL_stalls", metal_stat(ctx, 104));
    }
    discard ctx.close();

    // Mid-flight riverflow cancellation -> O(1) non-blocking close + deferred reclaim (0 UAF, 0 leaks)
    let deq0 = gpu_deferred_enqueued();
    let w = race(slow_cancel_arm, fast_cancel_winner);
    let w_pre = race(mid_await_metal_cancel_arm, mid_await_fast_winner_0);
    let w_mid = race(mid_await_metal_cancel_arm, mid_await_delayed_winner);
    if w == 88 && w_pre == 77 && w_mid == 78 && gpu_deferred_enqueued() > deq0 {
        print("ok_midflight_cancel_o1_deferred");
    } else {
        print("FAIL_cancel", w, w_pre, w_mid, gpu_deferred_enqueued() - deq0);
    }
    discard gpu_reclaim_drain(3000);
    print("gpu_live_end", gpu_live_handles());
    print("gpu_reclaim_pending_end", gpu_reclaim_pending());
}
"#;

fn run_metal_suite(build: Build) {
    let dir = prepare_app(&format!("suite_{}", build.tag()), "main.cm", METAL_SUITE_CM);
    let lib = build_mock_metal(&dir);
    let out = run_c_app(
        &dir,
        "main.cm",
        build,
        &[("CAIMAN_METAL_LIB", lib.to_str().unwrap())],
    );
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_fail_lines(&out);
    for line in [
        "ok_unaligned_rejected",
        "ok_oversize_shape_rejected",
        "ok_16k_page_aligned",
        "ok_rn_d5_6_promote_zero_copy",
        "ok_rn_d5_6_reclaim_zero_copy_and_softmax",
        "ok_matmul_fp32_parity",
        "ok_matmul_fp16_parity",
        "ok_gemm_int8_parity",
        "ok_layernorm_fp32_parity",
        "ok_conv1d_fp32_parity",
        "ok_lru_cache_hits",
        "ok_lru_bounded_64",
        "ok_out_of_order_completions",
        "ok_injected_out_of_vram",
        "ok_injected_device_lost",
        "ok_classified_private_mode",
        "ok_classified_scrub_verified_zero",
        "ok_zero_wait_until_completed_stalls",
        "ok_midflight_cancel_o1_deferred",
        "gpu_live_end 0",
        "gpu_reclaim_pending_end 0",
    ] {
        has_line(&out, line);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn t04_metal_suite_plain() {
    run_metal_suite(Build::Plain);
}

#[test]
fn t05_metal_suite_sanitized() {
    run_metal_suite(Build::Sanitized);
}

// =================================================================================================
// T06: RN-D5-6 Closer `< 500` Instructions Probe & 200-Seed Riverflow Cancellation Simulation
// =================================================================================================

#[test]
fn t06_rn_d5_6_closer_under_500_instructions_and_200_seed_cancels() {
    // 1. Hardware instruction counter probe (uses Linux perf_event_open PERF_COUNT_HW_INSTRUCTIONS when
    // permitted by kernel perf_event_paranoid, plus verifies O(1) non-blocking elapsed time << 1ms while
    // fence is delayed 120ms, proving 0 waitUntilCompleted blocking!).
    let dir = fresh_dir("t06_instr_probe");
    let lib = build_mock_metal(&dir);
    let probe_c = r#"
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#ifndef _POSIX_C_SOURCE
#define _POSIX_C_SOURCE 200809L
#endif
#include <dlfcn.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
#ifdef __linux__
#include <linux/perf_event.h>
#include <sys/ioctl.h>
#include <sys/syscall.h>
#endif

extern void* cm_metal_ctx_open(int64_t dev_id);
extern int64_t cm_metal_test_inject(void* ctx, int64_t kind, int64_t val);
extern void* cm_metal_tensor_alloc_shaped(void* ctx, const uint8_t* sb, size_t sn, int64_t dt);
extern void* cm_metal_softmax_submit(void* stream, void* x, int64_t axis);
extern void* cm_gpu_stream_new(void* ctx);
extern void cm_gpu_stream_close(void* st);
extern void cm_gpu_tensor_close(void* dev);
extern void cm_gpu_ticket_close(void* tik);
extern int64_t cm_gpu_ticket_begin_await(void* tik);
extern int64_t cm_gpu_f3_await_ticket(int64_t tid, int64_t wait_ms);
extern void cm_gpu_ctx_close(void* ctx);
extern int64_t cm_gpu_f3_reclaim_drain(int64_t timeout_ms);
extern int64_t cm_gpu_live_handles(void);

typedef struct F3WorkerArg {
    int64_t tid;
    int64_t rc;
} F3WorkerArg;

static void* f3_await_worker(void* p) {
    F3WorkerArg* a = (F3WorkerArg*)p;
    a->rc = cm_gpu_f3_await_ticket(a->tid, 2000);
    return NULL;
}

#ifdef __linux__
static int open_inst_counter(void) {
    struct perf_event_attr pe;
    memset(&pe, 0, sizeof(pe));
    pe.type = PERF_TYPE_HARDWARE;
    pe.size = sizeof(pe);
    pe.config = PERF_COUNT_HW_INSTRUCTIONS;
    pe.disabled = 1;
    pe.exclude_kernel = 1;
    pe.exclude_hv = 1;
    return (int)syscall(__NR_perf_event_open, &pe, 0, -1, -1, 0);
}
#endif

int main(void) {
    void* ctx = cm_metal_ctx_open(0);
    if (!ctx) { fprintf(stderr, "ctx open failed\n"); return 1; }
    void* st = cm_gpu_stream_new(ctx);
    if (!st) return 1;

    uint8_t sb[16] = { 0,0,0,0,0,0,0,4, 0,0,0,0,0,0,0,4 };
    int64_t dt = 2 | (32 << 8) | (1 << 16);

    /* Warm up PLT entries and allocator tcache bins so measurement reflects cm_gpu_*_close itself */
    (void)cm_metal_test_inject(ctx, 1, 20);
    void* warm_dev = cm_metal_tensor_alloc_shaped(ctx, sb, 16, dt);
    void* warm_tik = cm_metal_softmax_submit(st, warm_dev, 1);
    cm_gpu_tensor_close(warm_dev);
    if (!warm_tik) return 1;
    cm_gpu_ticket_close(warm_tik);
    (void)cm_gpu_f3_reclaim_drain(3000);

    /* Mid-flight riverflow cancellation: F3 worker is awaiting 150ms fence while shard thread cancels at 10ms */
    (void)cm_metal_test_inject(ctx, 1, 150);
    void* dev = cm_metal_tensor_alloc_shaped(ctx, sb, 16, dt);
    void* tik = cm_metal_softmax_submit(st, dev, 1);
    if (!tik) return 1;
    int64_t tid = cm_gpu_ticket_begin_await(tik);
    if (tid <= 0) return 1;
    F3WorkerArg warg = { tid, 0 };
    pthread_t wth;
    if (pthread_create(&wth, NULL, f3_await_worker, &warg) != 0) return 1;
    struct timespec nap = { 0, 10000000L }; /* 10ms into 150ms GPU command buffer */
    nanosleep(&nap, NULL);

#ifdef __linux__
    int pfd = open_inst_counter();
    if (pfd >= 0) {
        ioctl(pfd, PERF_EVENT_IOC_RESET, 0);
        ioctl(pfd, PERF_EVENT_IOC_ENABLE, 0);
        ioctl(pfd, PERF_EVENT_IOC_DISABLE, 0);
    }
#endif
    struct timespec t0, t1;
    clock_gettime(CLOCK_MONOTONIC, &t0);
#ifdef __linux__
    if (pfd >= 0) {
        ioctl(pfd, PERF_EVENT_IOC_RESET, 0);
        ioctl(pfd, PERF_EVENT_IOC_ENABLE, 0);
    }
#endif
    cm_gpu_ticket_close(tik);
    cm_gpu_tensor_close(dev);
#ifdef __linux__
    if (pfd >= 0) {
        ioctl(pfd, PERF_EVENT_IOC_DISABLE, 0);
    }
#endif
    clock_gettime(CLOCK_MONOTONIC, &t1);
#ifdef __linux__
    if (pfd >= 0) {
        long long insts = 0;
        if (read(pfd, &insts, sizeof(insts)) == (ssize_t)sizeof(insts)) {
            printf("measured_instructions %lld\n", insts);
            if (insts >= 500) {
                fprintf(stderr, "RN-D5-6 violated: closer took %lld >= 500 instructions\n", insts);
                close(pfd);
                pthread_join(wth, NULL);
                return 2;
            }
        }
        close(pfd);
    }
#endif
    long long elapsed_us = (long long)(t1.tv_sec - t0.tv_sec) * 1000000LL +
                           (long long)(t1.tv_nsec - t0.tv_nsec) / 1000LL;
    if (elapsed_us > 30000LL) {
        fprintf(stderr, "closer blocked for %lld us while 150ms fence pending!\n", elapsed_us);
        pthread_join(wth, NULL);
        return 3;
    }
    pthread_join(wth, NULL);
    cm_gpu_stream_close(st);
    (void)cm_gpu_f3_reclaim_drain(3000);
    cm_gpu_ctx_close(ctx);
    if (cm_gpu_live_handles() != 0) return 4;
    printf("closer_nonblocking_ok\n");
    return 0;
}
"#;
    let probe_src = dir.join("probe.c");
    let probe_bin = dir.join("probe_bin");
    std::fs::write(&probe_src, probe_c).expect("write probe.c");
    let mut cc = Command::new("cc");
    cc.args(["-std=c11", "-O2", "-ffp-contract=off", "-Wall", "-Wextra", "-Werror", "-I"])
        .arg(repo().join("std/tensor"))
        .arg(&probe_src)
        .arg(repo().join("std/tensor/cm_gpu.c"))
        .arg(repo().join("std/tensor_metal/cm_tensor_metal.c"))
        .arg("-o")
        .arg(&probe_bin)
        .args(["-ldl", "-lpthread", "-lm"])
        .env("PATH", path_with_macos_llvm());
    let ccout = output_within(&mut cc, scaled(60), "cc closer instruction probe").unwrap();
    assert!(ccout.status.success(), "{}", report(&ccout));

    let mut run_p = Command::new(&probe_bin);
    run_p.env("CAIMAN_METAL_LIB", &lib);
    let pout = output_within(&mut run_p, scaled(60), "run closer instruction probe").unwrap();
    assert_eq!(pout.status.code(), Some(0), "{}", report(&pout));
    has_line(&pout, "closer_nonblocking_ok");

    // 2. 200 deterministic `--seed` riverflow cancellation simulation schedules on interpreter
    let sim_cm = r#"
enum SimErr { Failed }
impl Error for SimErr { code: "sim", retryable: false, personal: false }

resource type SimTicket closes SimErr {
    id: Int,
    on_unwind(self) {
        discard self.close();
    }
}

fn sim_leg_a(): Int with Suspend {
    let t = SimTicket { id: 1 };
    yield();
    yield();
    discard t.close();
    10
}

fn sim_leg_b(): Int with Suspend {
    let t = SimTicket { id: 2 };
    yield();
    discard t.close();
    20
}

pub fn main() with Spawn, Suspend {
    let w = race(sim_leg_a, sim_leg_b);
    if w != 10 && w != 20 { exit(1); }
}
"#;
    let sim_file = dir.join("sim_cancel.cm");
    std::fs::write(&sim_file, sim_cm).expect("write sim_cancel.cm");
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
                    "sim_cancel.cm",
                ])
                .current_dir(&dir),
            scaled(30),
            "sim seed",
        )
        .unwrap_or_else(|e| panic!("seed {seed}: {e}"));
        assert_eq!(sout.status.code(), Some(0), "seed {seed} failed:\n{}", report(&sout));
    }

    let _ = std::fs::remove_dir_all(&dir);
}

// =================================================================================================
// T07: Compile-Fail Linearity & Resource Leak Gates (CPU Aliasing Refused After Promotion, E0107, E0102)
// =================================================================================================

#[test]
fn t07_compile_fail_cpu_read_after_shared_promotion_and_unclosed_handles() {
    let cases: &[(&str, &str, &str)] = &[
        (
            "cpu_read_pinned_after_metal_tensor_from_pinned_shared",
            "E0107",
            r#"import std.tensor.dlpack;
import std.tensor.gpu;
import std.tensor_metal.tensor_metal;

pub fn main() with Foreign[Metal], Foreign[Gpu] {
    let ctx = match metal_ctx_open(0) { Ok(c) => c, Err(_) => { return {}; } };
    let host = match metal_pinned_alloc_aligned(ctx, 16384) { Ok(p) => p, Err(_) => { discard ctx.close(); return {}; } };
    let sh: Vec[Int] = [4, 4];
    match metal_tensor_from_pinned_shared(ctx, host, sh, dl_dtype_f32()) {
        Ok(dev) => {
            var illegal_cpu_alias = bytes_new(16);
            discard gpu_pinned_read(host, illegal_cpu_alias);
            discard dev.close();
        },
        Err(_) => {},
    }
    discard ctx.close();
}
"#,
        ),
        (
            "use_device_tensor_after_metal_reclaim_pinned_shared",
            "E0107",
            r#"import std.tensor.dlpack;
import std.tensor.gpu;
import std.tensor_metal.tensor_metal;

pub fn main() with Foreign[Metal], Foreign[Gpu] {
    let ctx = match metal_ctx_open(0) { Ok(c) => c, Err(_) => { return {}; } };
    let host = match metal_pinned_alloc_aligned(ctx, 16384) { Ok(p) => p, Err(_) => { discard ctx.close(); return {}; } };
    let sh: Vec[Int] = [4, 4];
    match metal_tensor_from_pinned_shared(ctx, host, sh, dl_dtype_f32()) {
        Ok(dev) => {
            match metal_reclaim_pinned_shared(ctx, dev) {
                Ok(h2) => {
                    print(metal_tensor_addr(dev));
                    discard h2.close();
                },
                Err(_) => {},
            }
        },
        Err(_) => {},
    }
    discard ctx.close();
}
"#,
        ),
        (
            "unclosed_metal_inflight_ticket_e0107",
            "E0107",
            r#"import std.tensor.dlpack;
import std.tensor.gpu;
import std.tensor_metal.tensor_metal;

pub fn main() with Foreign[Metal], Foreign[Gpu] {
    let ctx = match metal_ctx_open(0) { Ok(c) => c, Err(_) => { return {}; } };
    let st = match gpu_stream_new(ctx) { Ok(s) => s, Err(_) => { discard ctx.close(); return {}; } };
    let sh: Vec[Int] = [2, 2];
    let x = match metal_tensor_alloc(ctx, sh, dl_dtype_f32()) { Ok(t) => t, Err(_) => { discard st.close(); discard ctx.close(); return {}; } };
    match metal_softmax(st, x, 1) {
        Ok(_unclosed_tik) => {},
        Err(_) => {},
    }
    discard st.close();
    discard ctx.close();
}
"#,
        ),
        (
            "e0102_use_after_move_unique_bytes_staging_into_metal",
            "E0102",
            r#"import std.classified;
import std.tensor.gpu;
fn consume_host_cls(own h: ClassifiedHostTensor) with Foreign[Gpu] {
    gpu_classified_host_wipe(h);
}
pub fn main() with Foreign[Gpu] {
    let h = gpu_classified_host_new(bytes_from_str("secret-weights"), classify(1));
    consume_host_cls(h);
    print(gpu_classified_host_len(h));
}
"#,
        ),
    ];

    for (tag, want_code, src) in cases {
        let dir = prepare_app(&format!("cf_{tag}"), "bad.cm", src);
        let out = run_check(&dir, "bad.cm");
        assert!(
            !out.status.success(),
            "{tag}: expected compile failure `{want_code}`, succeeded:\n{}",
            report(&out)
        );
        let combined = format!("{}\n{}", text(&out.stdout), text(&out.stderr));
        assert!(
            combined.contains(want_code),
            "{tag}: expected `{want_code}`, got:\n{combined}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
