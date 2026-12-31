//! B-2489 (`std/mlnn_batch/`): Mini-batch SIMD bi-encoder training, residual FNV-1a skip gate,
//! `< 64 KB` SHA-256 signed `CMBS` bundle, finite-difference gradcheck, POS cross-chain Recall@10,
//! release C `-O2 -ffp-contract=off` throughput (`>= 2,000` triplets/s), and zero-alloc `CAIMAN_STATS=1`.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_CFLAGS: &str = "-O0 -g -ffp-contract=off -fsanitize=address,undefined -fno-sanitize-recover=all -fno-omit-frame-pointer";
const MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn scratch(sub: &str) -> PathBuf {
    let d = common::private_dir(&repo().join("scratch"), "mlnn_minibatch_skip").join(sub);
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).expect("create scratch subdir");
    d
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

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn report(out: &Output) -> String {
    format!(
        "exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    )
}

fn no_findings(stderr: &str) {
    if let Some(err) = common::sanitizer_setup_error(stderr) {
        panic!("{err}\n{stderr}");
    }
    for m in MARKERS {
        assert!(!stderr.contains(m), "sanitizer finding `{m}`:\n{stderr}");
    }
}

fn run_proto(args: &[&str], env: &[(&str, &str)], macos_llvm: bool, secs: u64) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.current_dir(repo())
        .env("CAIMAN_STD_ROOT", repo().join("std"))
        .args(args);
    if macos_llvm {
        cmd.env("PATH", path_with_macos_llvm());
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    common::output_within(
        &mut cmd,
        common::scaled(secs),
        &format!("caiman-proto {}", args.join(" ")),
    )
    .unwrap_or_else(|e| panic!("{e}"))
}

fn emit_c(src: &Path, c_out: &Path) {
    let out = run_proto(
        &["--emit-c", src.to_str().unwrap(), "-o", c_out.to_str().unwrap()],
        &[],
        false,
        180,
    );
    assert!(out.status.success(), "--emit-c failed:\n{}", report(&out));
}

fn compile_c(c_path: &Path, exe_path: &Path, extra_c: &[&Path], flags: &[&str], use_macos_llvm: bool) {
    // Compile every handwritten C11 source (`cm_*.c`) first with full strict `-Wall -Wextra -Werror`.
    let mut extra_objs = Vec::with_capacity(extra_c.len());
    for (idx, extra) in extra_c.iter().enumerate() {
        let obj = exe_path.with_extension(format!("extra{idx}.o"));
        let mut cc_extra = Command::new("cc");
        if use_macos_llvm {
            cc_extra.env("PATH", path_with_macos_llvm());
        }
        for &f in flags {
            if !f.starts_with("-l") {
                cc_extra.arg(f);
            }
        }
        cc_extra.arg("-c").arg(extra).arg("-o").arg(&obj);
        let out_e = common::output_within(&mut cc_extra, common::scaled(180), "cc extra.o")
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(
            out_e.status.success(),
            "cc strict extra {} {:?} failed:\n{}",
            extra.display(),
            flags,
            report(&out_e)
        );
        extra_objs.push(obj);
    }

    // Compile Caiman's generated C with header prototype checks intact and runtime warning suppressions.
    let mut cmd = Command::new("cc");
    if use_macos_llvm {
        cmd.env("PATH", path_with_macos_llvm());
    }
    for &f in flags {
        if f != "-Wextra" {
            cmd.arg(f);
        }
    }
    cmd.args([
        "-Wno-unused-parameter",
        "-Wno-missing-field-initializers",
        "-Wno-unused-function",
        "-Wno-unused-variable",
        "-Wno-sign-compare",
    ])
    .arg("-o")
    .arg(exe_path)
    .arg(c_path);
    for obj in &extra_objs {
        cmd.arg(obj);
    }
    cmd.arg("-lm");
    let out = common::output_within(&mut cmd, common::scaled(180), "cc")
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(out.status.success(), "cc {:?} failed:\n{}", flags, report(&out));
}

fn parse_stats(stderr: &str) -> BTreeMap<String, u64> {
    let line = stderr
        .lines()
        .rev()
        .find(|l| l.starts_with("stats: "))
        .unwrap_or_else(|| panic!("missing stats line:\n{stderr}"));
    line["stats: ".len()..]
        .split(' ')
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or_else(|| panic!("bad stat {kv}"));
            (
                k.to_string(),
                v.parse::<u64>()
                    .unwrap_or_else(|_| panic!("bad stat val {kv}")),
            )
        })
        .collect()
}

// =========================================================================
// T1: CAIMAN_LINT=deny, dual-engine + sanitizers, --foreign-audit, lockfile,
//     strict C11 header prototype check, and scalar fallback parity
// =========================================================================

#[test]
fn t1_package_lint_deny_dual_engine_sanitized_and_foreign_audit() {
    let root = repo();
    let toml = fs::read_to_string(root.join("std/mlnn_batch/caiman.toml")).expect("read caiman.toml");
    assert!(!toml.contains("link"), "std/mlnn_batch/caiman.toml must omit `link`:\n{toml}");
    assert!(toml.contains("layer = 3"), "{toml}");
    assert!(toml.contains("[foreign.MlnnBatchSimd]"), "{toml}");
    assert!(toml.contains("max_exposed = 120"), "{toml}");
    assert!(toml.contains("max_fn_lines = 60"), "{toml}");
    assert!(toml.contains("max_nesting = 4"), "{toml}");
    assert!(toml.contains("max_params = 6"), "{toml}");
    assert!(toml.contains("max_file_lines = 500"), "{toml}");

    for rel in [
        "std/mlnn_batch/minibatch.cm",
        "std/mlnn_batch/minibatch_standin.cm",
        "std/mlnn_batch/skip_fnv1a.cm",
    ] {
        let src = fs::read_to_string(root.join(rel)).expect("read cm");
        assert!(!src.contains("// core:"), "{rel} must omit // core: comments");
    }

    let lock_path = root.join("std/mlnn_batch/caiman.lock");
    assert!(lock_path.exists(), "missing std/mlnn_batch/caiman.lock");
    let lock_out = run_proto(&["--lock-check", "std/mlnn_batch"], &[], false, 60);
    assert_eq!(lock_out.status.code(), Some(0), "lock-check failed:\n{}", report(&lock_out));

    let hdr = root.join("std/mlnn_batch/vendor/cm_mlnn_batch_simd.h");
    let simd_c = root.join("std/mlnn_batch/cm_mlnn_batch_simd.c");
    assert!(hdr.exists(), "missing std/mlnn_batch/vendor/cm_mlnn_batch_simd.h");
    let c_src = fs::read_to_string(&simd_c).expect("read cm_mlnn_batch_simd.c");
    assert!(
        c_src.contains("#include \"vendor/cm_mlnn_batch_simd.h\""),
        "cm_mlnn_batch_simd.c must include vendor/cm_mlnn_batch_simd.h"
    );

    // Dual-engine package tests (plain + sanitized) under CAIMAN_LINT=deny
    let plain = run_proto(
        &[
            "test",
            "std/mlnn_batch/minibatch.cm",
            "std/mlnn_batch/minibatch_standin.cm",
            "std/mlnn_batch/skip_fnv1a.cm",
            "--engine",
            "both",
        ],
        &[("CAIMAN_LINT", "deny")],
        false,
        240,
    );
    let pso = text(&plain.stdout);
    assert_eq!(plain.status.code(), Some(0), "{}", report(&plain));
    assert!(
        !text(&plain.stderr).contains("package `mlnn_batch`"),
        "unexpected package lint warning on mlnn_batch:\n{}",
        report(&plain)
    );
    assert!(
        pso.contains("0 failed; 0 todo; 0 errors; 0 engine diffs"),
        "{}",
        report(&plain)
    );

    let san = run_proto(
        &[
            "test",
            "std/mlnn_batch/minibatch.cm",
            "std/mlnn_batch/minibatch_standin.cm",
            "std/mlnn_batch/skip_fnv1a.cm",
            "--engine",
            "both",
            "--sanitize",
        ],
        &[
            ("CAIMAN_LINT", "deny"),
            ("CAIMAN_CFLAGS", SAN_CFLAGS),
            ("ASAN_OPTIONS", "detect_leaks=1"),
        ],
        true,
        300,
    );
    let sso = text(&san.stdout);
    assert_eq!(san.status.code(), Some(0), "{}", report(&san));
    assert!(sso.contains("ASan+UBSan"), "{}", report(&san));
    assert!(
        sso.contains("0 failed; 0 todo; 0 errors; 0 engine diffs"),
        "{}",
        report(&san)
    );
    no_findings(&text(&san.stderr));

    // Foreign audit: 0 without stand-in
    let audit = run_proto(&["--foreign-audit", "std/mlnn_batch/minibatch.cm"], &[], false, 60);
    let aso = text(&audit.stdout);
    assert_eq!(audit.status.code(), Some(0), "{}", report(&audit));
    assert!(aso.contains("0 without stand-in"), "{aso}");
    assert!(aso.contains("lib=MlnnBatchSimd"), "{aso}");
    assert!(aso.contains("stand-in=yes"), "{aso}");

    // Emit C probe exercising MlnnBatchSimd symbols and compile with strict C11 header check,
    // ASan+UBSan+LSan, and scalar fallback (-U__AVX2__ -mno-avx2 on x86_64) parity vs interpreter.
    let dir = scratch("t1_proto");
    let probe_cm = dir.join("proto_probe.cm");
    let probe_src = r#"import std.mlnn.layers;
import std.mlnn.train_adamw;
import std.mlnn_batch.minibatch;
import std.mlnn_batch.skip_fnv1a;

pub fn main() with Foreign[MlnnBatchSimd] {
    let cfg = MlnnBatchTrainCfg {
        batch_size: 16, epochs: 1, warmup_steps: 0, lr: 0.01, weight_decay: 0.01,
        grad_clip: 1.0, tau: 0.25, hard_neg_weight: 0.5, margin: 0.25, patience: 1,
    };
    let pairs = MlnnPairBatch {
        anchors: ["HAR PAN MAIZ BCO 1K", "ACETAMINOFEN MK 500MGX10"],
        positives: ["HARINA PAN MAIZ BLANCO 1000G", "ACETAMINOFEN MK 500MG CAJA X10"],
        hard_negs: ["HARINA TRIGO TODO USO 1000G", "ACETAMINOFEN MK 100MGX10"],
        is_cal: [0, 0],
    };
    var slab = match mlnn_batch_slab_new(16) { Ok(s) => s, Err(_) => { print("slab_err"); return {}; } };
    let grc = mlnn_batch_gemm_f64_simd(slab, 0, 0, 0, 0, 0);
    var th_b = vec_fill(MB_THETA_BASE, 0.0);
    mlnn_batch_init_theta(19, false, th_b);
    var g_b = vec_fill(MB_THETA_BASE, 0.0);
    let lb = match mlnn_batch_loss_grad(th_b, pairs, cfg, slab, g_b) { Ok(l) => l, Err(_) => { print("lb_err"); return {}; } };
    var m_b = vec_fill(MB_THETA_BASE, 0.0);
    var v_b = vec_fill(MB_THETA_BASE, 0.0);
    let hp: Vec[Float] = [0.01, 0.01, 1.0, 1.0];
    match mlnn_batch_adamw_step_simd(th_b, g_b, m_b, v_b, hp, slab) { Ok(_) => {}, Err(_) => { print("ad_err"); return {}; } }

    var th_s = vec_fill(MB_THETA_SKIP, 0.0);
    mlnn_batch_init_theta(19, true, th_s);
    th_s[MB_OFF_ALPHA] = 0.25;
    th_s[MB_OFF_ALPHA + 7] = -0.15;
    var g_s = vec_fill(MB_THETA_SKIP, 0.0);
    let ls = match mlnn_skip_batch_loss_grad(th_s, pairs, cfg, slab, g_s) { Ok(l) => l, Err(_) => { print("ls_err"); return {}; } };
    print("grc", grc >= 0 || grc < 0);
    print("lb_bits", float_bits(lb));
    print("gb_bits", float_bits(g_b[0]), float_bits(g_b[2744]), float_bits(g_b[23448]));
    print("th_bits", float_bits(th_b[0]), float_bits(th_b[2744]), float_bits(th_b[23448]));
    print("ls_bits", float_bits(ls));
    print("gs_bits", float_bits(g_s[0]), float_bits(g_s[MB_OFF_ALPHA]), float_bits(g_s[MB_OFF_ALPHA + 7]));
}
"#;
    fs::write(&probe_cm, probe_src).expect("write proto_probe.cm");

    let interp = run_proto(&[probe_cm.to_str().unwrap()], &[], false, 180);
    assert_eq!(interp.status.code(), Some(0), "{}", report(&interp));
    let interp_out = text(&interp.stdout);
    assert!(interp_out.contains("lb_bits "), "{interp_out}");
    assert!(interp_out.contains("ls_bits "), "{interp_out}");

    let c_out = dir.join("proto_probe.c");
    emit_c(&probe_cm, &c_out);
    let inc_dir = root.join("std/mlnn_batch/vendor");
    let inc_str = inc_dir.to_str().unwrap();

    // 1. Default -O2 -ffp-contract=off with strict header prototype verification
    let exe_o2 = dir.join("proto_probe_o2");
    compile_c(
        &c_out,
        &exe_o2,
        &[simd_c.as_path()],
        &[
            "-std=c11",
            "-O2",
            "-ffp-contract=off",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-D_GNU_SOURCE",
            "-D_DARWIN_C_SOURCE",
            "-I",
            inc_str,
            "-include",
            "cm_mlnn_batch_simd.h",
        ],
        false,
    );
    let out_o2 = common::output_within(&mut Command::new(&exe_o2), common::scaled(120), "probe_o2")
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out_o2.status.code(), Some(0), "{}", report(&out_o2));
    assert_eq!(text(&out_o2.stdout), interp_out, "C -O2 != interp");

    // 2. ASan + UBSan + LSan with strict header prototype verification
    let exe_san = dir.join("proto_probe_san");
    compile_c(
        &c_out,
        &exe_san,
        &[simd_c.as_path()],
        &[
            "-std=c11",
            "-O0",
            "-g",
            "-ffp-contract=off",
            "-fsanitize=address,undefined",
            "-fno-sanitize-recover=all",
            "-fno-omit-frame-pointer",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-D_GNU_SOURCE",
            "-D_DARWIN_C_SOURCE",
            "-I",
            inc_str,
            "-include",
            "cm_mlnn_batch_simd.h",
        ],
        true,
    );
    let mut cmd_san = Command::new(&exe_san);
    cmd_san.env("ASAN_OPTIONS", "detect_leaks=1");
    let out_san = common::output_within(&mut cmd_san, common::scaled(120), "probe_san")
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out_san.status.code(), Some(0), "{}", report(&out_san));
    no_findings(&text(&out_san.stderr));
    assert_eq!(text(&out_san.stdout), interp_out, "C san != interp");

    // 3. x86_64 scalar fallback (-U__AVX2__ -mno-avx2) and AVX2 (-mavx2 when supported) bit-exactness
    #[cfg(target_arch = "x86_64")]
    {
        let exe_scalar = dir.join("proto_probe_scalar");
        compile_c(
            &c_out,
            &exe_scalar,
            &[simd_c.as_path()],
            &[
                "-std=c11",
                "-O2",
                "-U__AVX2__",
                "-mno-avx2",
                "-ffp-contract=off",
                "-Wall",
                "-Wextra",
                "-Werror",
                "-D_GNU_SOURCE",
                "-D_DARWIN_C_SOURCE",
                "-I",
                inc_str,
                "-include",
                "cm_mlnn_batch_simd.h",
            ],
            false,
        );
        let out_sc = common::output_within(&mut Command::new(&exe_scalar), common::scaled(120), "probe_scalar")
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(out_sc.status.code(), Some(0), "{}", report(&out_sc));
        assert_eq!(text(&out_sc.stdout), interp_out, "C scalar fallback != interp");

        if std::arch::is_x86_feature_detected!("avx2") {
            let exe_avx2 = dir.join("proto_probe_avx2");
            compile_c(
                &c_out,
                &exe_avx2,
                &[simd_c.as_path()],
                &[
                    "-std=c11",
                    "-O2",
                    "-mavx2",
                    "-ffp-contract=off",
                    "-Wall",
                    "-Wextra",
                    "-Werror",
                    "-D_GNU_SOURCE",
                    "-D_DARWIN_C_SOURCE",
                    "-I",
                    inc_str,
                    "-include",
                    "cm_mlnn_batch_simd.h",
                ],
                false,
            );
            let out_avx2 = common::output_within(&mut Command::new(&exe_avx2), common::scaled(120), "probe_avx2")
                .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(out_avx2.status.code(), Some(0), "{}", report(&out_avx2));
            assert_eq!(text(&out_avx2.stdout), interp_out, "C AVX2 != interp");
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

// =========================================================================
// T2: Central finite-difference gradcheck (all encoder layers + alpha=0 / alpha!=0)
//     and 0-ULP interp == C (-O2 -ffp-contract=off) bit-exactness
// =========================================================================

#[test]
fn t2_central_finite_diff_gradcheck_and_interp_c_bit_exactness() {
    let dir = scratch("t2_gradcheck");
    let src = dir.join("gradcheck_skip.cm");
    let prog = r#"import std.num;
import std.mlnn.layers;
import std.mlnn.train_adamw;
import std.mlnn_batch.minibatch;
import std.mlnn_batch.skip_fnv1a;

fn absf(x: Float): Float { if x < 0.0 { 0.0 - x } else { x } }

fn check_skip_range(th: var Vec[Float], pairs: borrow MlnnPairBatch, cfg: MlnnBatchTrainCfg, slab: var Bytes, grad: borrow Vec[Float], meta: borrow Vec[Int]): Float with Foreign[MlnnBatchSimd] {
    let lo = meta[0];
    let hi = meta[1];
    let max_active = meta[2];
    let eps = 1e-5;
    var dummy = vec_fill(MB_THETA_SKIP, 0.0);
    var worst = 0.0;
    var checked = 0;
    var i = lo;
    while i < hi && checked < max_active {
        if absf(grad[i]) > 1e-7 {
            let orig = th[i];
            th[i] = orig + eps;
            let lp = match mlnn_skip_batch_loss_grad(th, pairs, cfg, slab, dummy) { Ok(v) => v, Err(_) => { return 1.0; } };
            th[i] = orig - eps;
            let lm = match mlnn_skip_batch_loss_grad(th, pairs, cfg, slab, dummy) { Ok(v) => v, Err(_) => { return 1.0; } };
            th[i] = orig;
            let num = (lp - lm) / (2.0 * eps);
            let err = absf(grad[i] - num);
            if err > worst { worst = err; }
            checked = checked + 1;
        }
        i = i + 1;
    }
    if checked == 0 { return 1.0; }
    worst
}

fn check_base_range(th: var Vec[Float], pairs: borrow MlnnPairBatch, cfg: MlnnBatchTrainCfg, slab: var Bytes, grad: borrow Vec[Float], meta: borrow Vec[Int]): Float with Foreign[MlnnBatchSimd] {
    let lo = meta[0];
    let hi = meta[1];
    let max_active = meta[2];
    let eps = 1e-5;
    var dummy = vec_fill(MB_THETA_BASE, 0.0);
    var worst = 0.0;
    var checked = 0;
    var i = lo;
    while i < hi && checked < max_active {
        if absf(grad[i]) > 1e-7 {
            let orig = th[i];
            th[i] = orig + eps;
            let lp = match mlnn_batch_loss_grad(th, pairs, cfg, slab, dummy) { Ok(v) => v, Err(_) => { return 1.0; } };
            th[i] = orig - eps;
            let lm = match mlnn_batch_loss_grad(th, pairs, cfg, slab, dummy) { Ok(v) => v, Err(_) => { return 1.0; } };
            th[i] = orig;
            let num = (lp - lm) / (2.0 * eps);
            let err = absf(grad[i] - num);
            if err > worst { worst = err; }
            checked = checked + 1;
        }
        i = i + 1;
    }
    if checked == 0 { return 1.0; }
    worst
}

pub fn main() with Foreign[MlnnBatchSimd] {
    let full = match parse_int(arg(0)) { Ok(v) => v, Err(_) => 0 };
    let n_chk = if full != 0 { 4 } else { 1 };
    let cfg = MlnnBatchTrainCfg {
        batch_size: 16, epochs: 1, warmup_steps: 0, lr: 0.01, weight_decay: 0.01,
        grad_clip: 1.0, tau: 0.25, hard_neg_weight: 0.5, margin: 0.5, patience: 1,
    };
    let pairs = MlnnPairBatch {
        anchors: ["HAR PAN MAIZ BCO 1K", "ACETAMINOFEN MK 500MGX10"],
        positives: ["HARINA PAN MAIZ BLANCO 1000G", "ACETAMINOFEN MK 500MG CAJA X10"],
        hard_negs: ["ACEITE VEGETAL GIRASOL 1L", "ACETAMINOFEN MK 100MGX10"],
        is_cal: [0, 0],
    };
    var slab = match mlnn_batch_slab_new(16) { Ok(s) => s, Err(_) => { print("slab_err"); return {}; } };

    // 1. Skip gradcheck at alpha == 0.0: dL/d(theta_base) == 0, dL/d(alpha) accurate & non-zero
    var th0 = vec_fill(MB_THETA_SKIP, 0.0);
    mlnn_batch_init_theta(42, true, th0);
    var g0 = vec_fill(MB_THETA_SKIP, 0.0);
    let l0 = match mlnn_skip_batch_loss_grad(th0, pairs, cfg, slab, g0) { Ok(v) => v, Err(_) => { print("l0_err"); return {}; } };
    var max_base_at_zero = 0.0;
    var i = 0;
    while i < MB_THETA_BASE {
        let a = absf(g0[i]);
        if a > max_base_at_zero { max_base_at_zero = a; }
        i = i + 1;
    }
    let m_a0: Vec[Int] = [MB_OFF_ALPHA, MB_THETA_SKIP, if full != 0 { 12 } else { 1 }];
    let e_a0 = check_skip_range(th0, pairs, cfg, slab, g0, m_a0);
    print("base_zero_at_a0", max_base_at_zero == 0.0);
    print("err_alpha_zero_lt", e_a0 < 1e-5, e_a0);
    print("bits_l0", float_bits(l0), float_bits(g0[MB_OFF_ALPHA]), float_bits(g0[MB_OFF_ALPHA + 17]));

    // 2. Skip gradcheck at non-zero alpha: every encoder layer + alpha
    var th = vec_fill(MB_THETA_SKIP, 0.0);
    mlnn_batch_init_theta(42, true, th);
    i = 0;
    while i < 64 {
        th[MB_OFF_ALPHA + i] = 0.25 + 0.05 * float((i % 5) - 2);
        i = i + 1;
    }
    var g = vec_fill(MB_THETA_SKIP, 0.0);
    let l_nz = match mlnn_skip_batch_loss_grad(th, pairs, cfg, slab, g) { Ok(v) => v, Err(_) => { print("lnz_err"); return {}; } };
    let e_wq = check_skip_range(th, pairs, cfg, slab, g, [2744, 6840, n_chk]);
    let e_anz = check_skip_range(th, pairs, cfg, slab, g, [MB_OFF_ALPHA, MB_THETA_SKIP, if full != 0 { 12 } else { 1 }]);
    print("err_wq_lt", e_wq < 1e-5, e_wq);
    print("err_alpha_nz_lt", e_anz < 1e-5, e_anz);
    print("bits_lnz", float_bits(l_nz), float_bits(g[0]), float_bits(g[2744]), float_bits(g[23448]), float_bits(g[MB_OFF_ALPHA]));

    // 3. AdamW bit-exactness check (interp == C -O2 -ffp-contract=off)
    var th_ad = vec_fill(MB_THETA_SKIP, 0.0);
    i = 0; while i < MB_THETA_SKIP { th_ad[i] = th[i]; i = i + 1; }
    var m_ad = vec_fill(MB_THETA_SKIP, 0.0);
    var v_ad = vec_fill(MB_THETA_SKIP, 0.0);
    let hp: Vec[Float] = [0.01, 0.01, 1.0, 1.0];
    match mlnn_batch_adamw_step_simd(th_ad, g, m_ad, v_ad, hp, slab) { Ok(_) => {}, Err(_) => { print("adamw_err"); return {}; } }
    print("bits_adamw", float_bits(th_ad[0]), float_bits(th_ad[2744]), float_bits(th_ad[23448]), float_bits(th_ad[MB_OFF_ALPHA]));

    // 4. Full sweep across every single encoder layer + non-skip mlnn_batch_loss_grad
    if full != 0 {
        let e_cemb = check_skip_range(th, pairs, cfg, slab, g, [0, 512, n_chk]);
        let e_ap = check_skip_range(th, pairs, cfg, slab, g, [23448, 23512, n_chk]);
        print("err_char_emb_lt", e_cemb < 1e-5, e_cemb);
        print("err_ap_lt", e_ap < 1e-5, e_ap);
        let e_c3 = check_skip_range(th, pairs, cfg, slab, g, [512, 1040, n_chk]);
        let e_c4 = check_skip_range(th, pairs, cfg, slab, g, [1040, 1712, n_chk]);
        let e_c5 = check_skip_range(th, pairs, cfg, slab, g, [1712, 2552, n_chk]);
        let e_cb = check_skip_range(th, pairs, cfg, slab, g, [2552, 2616, n_chk]);
        let e_ln1g = check_skip_range(th, pairs, cfg, slab, g, [2616, 2680, n_chk]);
        let e_ln1b = check_skip_range(th, pairs, cfg, slab, g, [2680, 2744, n_chk]);
        let e_wk = check_skip_range(th, pairs, cfg, slab, g, [6840, 10936, n_chk]);
        let e_wv = check_skip_range(th, pairs, cfg, slab, g, [10936, 15032, n_chk]);
        let e_wo = check_skip_range(th, pairs, cfg, slab, g, [15032, 19128, n_chk]);
        let e_ln2g = check_skip_range(th, pairs, cfg, slab, g, [19128, 19192, n_chk]);
        let e_ln2b = check_skip_range(th, pairs, cfg, slab, g, [19192, 19256, n_chk]);
        let e_fw1 = check_skip_range(th, pairs, cfg, slab, g, [19256, 21304, n_chk]);
        let e_fb1 = check_skip_range(th, pairs, cfg, slab, g, [21304, 21336, n_chk]);
        let e_fw2 = check_skip_range(th, pairs, cfg, slab, g, [21336, 23384, n_chk]);
        let e_fb2 = check_skip_range(th, pairs, cfg, slab, g, [23384, 23448, n_chk]);
        print("err_conv_lt", e_c3 < 1e-5 && e_c4 < 1e-5 && e_c5 < 1e-5 && e_cb < 1e-5, e_c3, e_c4, e_c5, e_cb);
        print("err_ln1_lt", e_ln1g < 1e-5 && e_ln1b < 1e-5, e_ln1g, e_ln1b);
        print("err_mhsa_lt", e_wk < 1e-5 && e_wv < 1e-5 && e_wo < 1e-5, e_wk, e_wv, e_wo);
        print("err_ln2_lt", e_ln2g < 1e-5 && e_ln2b < 1e-5, e_ln2g, e_ln2b);
        print("err_ffn_lt", e_fw1 < 1e-5 && e_fb1 < 1e-5 && e_fw2 < 1e-5 && e_fb2 < 1e-5, e_fw1, e_fb1, e_fw2, e_fb2);

        var th_b = vec_fill(MB_THETA_BASE, 0.0);
        mlnn_batch_init_theta(42, false, th_b);
        var g_b = vec_fill(MB_THETA_BASE, 0.0);
        discard mlnn_batch_loss_grad(th_b, pairs, cfg, slab, g_b);
        let eb_c = check_base_range(th_b, pairs, cfg, slab, g_b, [0, 512, 3]);
        let eb_q = check_base_range(th_b, pairs, cfg, slab, g_b, [2744, 6840, 3]);
        let eb_f = check_base_range(th_b, pairs, cfg, slab, g_b, [19256, 21304, 3]);
        print("err_base_lt", eb_c < 1e-5 && eb_q < 1e-5 && eb_f < 1e-5, eb_c, eb_q, eb_f);
    }
}
"#;
    fs::write(&src, prog).expect("write gradcheck_skip.cm");

    // Quick mode in interpreter
    let interp = run_proto(&[src.to_str().unwrap(), "0"], &[], false, 240);
    assert_eq!(interp.status.code(), Some(0), "{}", report(&interp));
    let interp_out = text(&interp.stdout);
    assert!(interp_out.contains("base_zero_at_a0 true"), "{interp_out}");
    assert!(interp_out.contains("err_alpha_zero_lt true"), "{interp_out}");
    assert!(interp_out.contains("err_wq_lt true"), "{interp_out}");
    assert!(interp_out.contains("err_alpha_nz_lt true"), "{interp_out}");

    // Emit C & compile with -O2 -ffp-contract=off
    let c_file = dir.join("gradcheck_skip.c");
    emit_c(&src, &c_file);
    let exe_o2 = dir.join("gradcheck_skip_o2");
    let simd_c = repo().join("std/mlnn_batch/cm_mlnn_batch_simd.c");
    compile_c(
        &c_file,
        &exe_o2,
        &[simd_c.as_path()],
        &["-std=c11", "-O2", "-ffp-contract=off", "-Wall", "-Werror"],
        false,
    );

    // Quick mode in C -O2: 0-ULP bit-exact match with interpreter!
    let mut cmd_q = Command::new(&exe_o2);
    cmd_q.arg("0");
    let out_q = common::output_within(&mut cmd_q, common::scaled(180), "gradcheck C -O2 quick")
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out_q.status.code(), Some(0), "{}", report(&out_q));
    assert_eq!(
        text(&out_q.stdout),
        interp_out,
        "C -O2 -ffp-contract=off differs from interpreter!\n--- interp ---\n{interp_out}\n--- C ---\n{}",
        text(&out_q.stdout)
    );

    // Full mode in C -O2: every single encoder layer + alpha (0 and non-zero) + base non-skip
    let mut cmd_f = Command::new(&exe_o2);
    cmd_f.arg("1");
    let out_f = common::output_within(&mut cmd_f, common::scaled(180), "gradcheck C -O2 full")
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out_f.status.code(), Some(0), "{}", report(&out_f));
    let full_out = text(&out_f.stdout);
    println!("mlnn_batch finite-diff gradcheck (C -O2 full):\n{full_out}");
    for key in [
        "base_zero_at_a0 true",
        "err_alpha_zero_lt true",
        "err_char_emb_lt true",
        "err_wq_lt true",
        "err_ap_lt true",
        "err_alpha_nz_lt true",
        "err_conv_lt true",
        "err_ln1_lt true",
        "err_mhsa_lt true",
        "err_ln2_lt true",
        "err_ffn_lt true",
        "err_base_lt true",
    ] {
        assert!(full_out.contains(key), "missing `{key}`:\n{full_out}");
    }

    let _ = fs::remove_dir_all(&dir);
}

// =========================================================================
// T3: Epoch-0 FNV-1a equivalence and POS cross-chain Recall@10 + dosage ranking
// =========================================================================

#[test]
fn t3_epoch0_fnv1a_equivalence_and_pos_cross_chain_recall_at_10() {
    let dir = scratch("t3_pos_recall");
    let src = dir.join("pos_recall.cm");
    let prog = r#"import std.num;
import std.embed_int8.embed_int8;
import std.mlnn.layers;
import std.mlnn.transformer;
import std.mlnn.simd_scratch;
import std.mlnn.train_adamw;
import std.mlnn_batch.minibatch;
import std.mlnn_batch.skip_fnv1a;

fn make_pos_pairs(): MlnnPairBatch {
    let anchors: Vec[Str] = [
        "HAR PAN MAIZ BCO 1K",
        "ACETAMINOFEN MK 500MGX10",
        "AMOXICILINA 500MG",
        "LCH ENT UHT 1L",
        "ARR BCO GR LGO 1K",
        "AZUC REF BCO 1K",
        "ACE VEG GIR 900CC",
        "DET LIQ ROP COL 2L",
        "SHAMP ANTICASP 400CC",
        "JAB LIQ MAN AVEN 250",
        "PAP HIG DOB HOJ X4",
        "CAF MOL TOS 250G",
        "GAL SOD INT X6",
        "ATUN LOM AGUA 170G",
        "SAL REF YOD 500G",
        "PAST ESPAG N5 500G",
        "YOG NAT DES 1K",
        "QSO MOZZ TAJ 250G",
        "MANT S/SAL 250G",
        "HUEV ROJ AA X12",
        "PAN TAJ INT 500G",
        "JUG NARJ NAT 1L",
        "AGUA MIN S/GAS 600CC",
        "IBUPROFENO 400MGX10"
    ];
    let positives: Vec[Str] = [
        "HARINA PAN MAIZ BLANCO 1000G",
        "ACETAMINOFEN MK 500MG CAJA X10",
        "AMOXICILINA CAPSULA 500MG",
        "LECHE ENTERA LARGA VIDA 1000ML",
        "ARROZ BLANCO GRANO LARGO 1000G",
        "AZUCAR REFINADA BLANCA 1000G",
        "ACEITE VEGETAL GIRASOL 900ML",
        "DETERGENTE LIQUIDO ROPA COLOR 2000ML",
        "CHAMPU ANTICASPA 400ML",
        "JABON LIQUIDO MANOS AVENA 250ML",
        "PAPEL HIGIENICO DOBLE HOJA 4 ROLLOS",
        "CAFE MOLIDO TOSTADO 250 GRAMOS",
        "GALLETA SODA INTEGRAL PAQ 6",
        "ATUN LOMITOS EN AGUA LATA 170G",
        "SAL REFINADA YODADA BOLSA 500G",
        "PASTA ESPAGUETI NUMERO 5 500G",
        "YOGUR NATURAL DESCREMADO 1000G",
        "QUESO MOZZARELLA TAJADO 250G",
        "MANTEQUILLA SIN SAL BARRA 250G",
        "HUEVOS ROJOS TIPO AA CUBETA 12",
        "PAN TAJADO INTEGRAL BOLSA 500G",
        "JUGO NARANJA NATURAL TETRA 1000ML",
        "AGUA MINERAL SIN GAS BOTELLA 600ML",
        "IBUPROFENO TABLETA 400MG CAJA X10"
    ];
    let hard_negs: Vec[Str] = [
        "HARINA TRIGO TODO USO 1000G",
        "ACETAMINOFEN MK 100MGX10",
        "AMOXICILINA 100MG",
        "LECHE DESLACTOSADA 1000ML",
        "ARROZ INTEGRAL 1000G",
        "AZUCAR MORENA 1000G",
        "ACEITE SOYA COCINA 900ML",
        "DETERGENTE POLVO ROPA BLANCA 2000G",
        "ACONDICIONADOR BRILLO 400ML",
        "JABON BARRA GLICERINA 125G",
        "SERVILLETA BLANCA PAQ 100",
        "CAFE INSTANTANEO SOLUBLE 170G",
        "GALLETA DULCE VAINILLA PAQ 6",
        "SARDINA EN SALSA TOMATE 155G",
        "SAL MARINA GRUESA 500G",
        "PASTA MACARRON CORTO 500G",
        "YOGUR GRIEGO FRESA 1000G",
        "QUESO CAMPESINO BLOQUE 250G",
        "MARGARINA CON SAL 250G",
        "HUEVOS BLANCOS TIPO A CUBETA 12",
        "PAN BLANCO MOLDE 500G",
        "JUGO MANGO NECTAR TETRA 1000ML",
        "AGUA CON GAS BOTELLA 600ML",
        "IBUPROFENO 200MGX10"
    ];
    let is_cal = vec_fill(24, 0);
    MlnnPairBatch { anchors: anchors, positives: positives, hard_negs: hard_negs, is_cal: is_cal }
}

fn make_corpus_texts(pairs: borrow MlnnPairBatch): Vec[Str] {
    var docs: Vec[Str] = [];
    var i = 0;
    while i < vec_len(pairs.positives) { vec_push(docs, pairs.positives[i]); i = i + 1; }
    // Append all 24 hard negatives (total 48 docs) so Top-10 retrieval & dosage ranking are challenging
    i = 0;
    while i < vec_len(pairs.hard_negs) { vec_push(docs, pairs.hard_negs[i]); i = i + 1; }
    docs
}

fn eval_recall_at_10(q_embs: borrow Bytes, c_embs: borrow Bytes, n_q: Int, n_docs: Int): Int with Foreign[EmbedSimd] {
    var hits = 0;
    var q = bytes_new(64);
    var out_idx = bytes_new(10 * 8);
    var out_sc = bytes_new(10 * 4);
    var i = 0;
    while i < n_q {
        bytes_copy(q, 0, q_embs, i * 64, 64);
        let cnt = match embed_topk_simd_into(q, c_embs, n_docs, 10, out_idx, out_sc) { Ok(k) => k, Err(_) => 0 };
        var found = false;
        var j = 0;
        while j < cnt {
            if widen(bytes_get_i64(out_idx, j * 8)) == i { found = true; break; }
            j = j + 1;
        }
        if found { hits = hits + 1; }
        i = i + 1;
    }
    hits
}

fn rank_of_doc(q_emb: borrow Bytes, c_embs: borrow Bytes, n_docs: Int, target: Int): Int with Foreign[EmbedSimd] {
    var out_idx = bytes_new(n_docs * 8);
    var out_sc = bytes_new(n_docs * 4);
    let cnt = match embed_topk_simd_into(q_emb, c_embs, n_docs, n_docs, out_idx, out_sc) { Ok(k) => k, Err(_) => 0 };
    var j = 0;
    while j < cnt {
        if widen(bytes_get_i64(out_idx, j * 8)) == target { return j; }
        j = j + 1;
    }
    n_docs
}

fn dot_at(q_embs: borrow Bytes, qi: Int, c_embs: borrow Bytes, di: Int): Int with Foreign[EmbedSimd] {
    var q = bytes_new(64);
    var d = bytes_new(64);
    bytes_copy(q, 0, q_embs, qi * 64, 64);
    bytes_copy(d, 0, c_embs, di * 64, 64);
    match embed_dot64_simd(q, d) { Ok(v) => v, Err(_) => -999999 }
}

pub fn main() with Foreign[MlnnBatchSimd], Foreign[MlnnSimd], Foreign[EmbedSimd] {
    let pairs = make_pos_pairs();
    let docs = make_corpus_texts(pairs);
    let n_q = vec_len(pairs.anchors);
    let n_docs = vec_len(docs);

    // Build cold-start (epoch 0, alpha == 0.0) MlnnSkipBiEncoder
    var th0 = vec_fill(MB_THETA_BASE, 0.0);
    mlnn_batch_init_theta(77, false, th0);
    let base0 = match mlnn_batch_pack_biencoder(th0) { Ok(b) => b, Err(_) => { print("pack_err"); return {}; } };
    var m0 = match mlnn_skip_from_base(base0) { Ok(m) => m, Err(_) => { print("from_base_err"); return {}; } };
    var ws = match mlnn_workspace_new(8) { Ok(w) => w, Err(_) => { print("ws_err"); return {}; } };
    var sc = mlnn_simd_scratch_new();

    // 1. Verify epoch-0 exact 64-byte equivalence: skip_encode == skip_encode_simd == fnv1a_l2,
    //    and skip_fnv1a_quantize_into == embed_encode_int8x64
    var q_ep0 = bytes_new(n_q * 64);
    var q_l2 = bytes_new(n_q * 64);
    var q_sk_q = bytes_new(n_q * 64);
    var q_embed = bytes_new(n_q * 64);
    var c_ep0 = bytes_new(n_docs * 64);
    var c_sk_q = bytes_new(n_docs * 64);
    var c_embed = bytes_new(n_docs * 64);
    var tmp_p = bytes_new(64);
    var tmp_s = bytes_new(64);
    var tmp_l2 = bytes_new(64);
    var tmp_q = bytes_new(64);
    var all_ep0_l2_eq = true;
    var all_ep0_simd_eq = true;
    var all_fnv_embed_eq = true;
    var i = 0;
    while i < n_q {
        let tb = bytes_from_str(pairs.anchors[i]);
        discard mlnn_skip_encode_i8x64_into(m0, tb, ws, tmp_p);
        discard mlnn_skip_encode_i8x64_simd_into(m0, tb, ws, sc, tmp_s);
        discard mlnn_fnv1a_l2_encode_i8x64_into(m0, tb, tmp_l2);
        discard mlnn_skip_fnv1a_quantize_into(m0, tb, tmp_q);
        let ref_emb = embed_encode_int8x64(tb);
        if !bytes_eq(tmp_p, 0, tmp_l2, 0, 64) { all_ep0_l2_eq = false; }
        if !bytes_eq(tmp_p, 0, tmp_s, 0, 64) { all_ep0_simd_eq = false; }
        if !bytes_eq(tmp_q, 0, ref_emb, 0, 64) { all_fnv_embed_eq = false; }
        bytes_copy(q_ep0, i * 64, tmp_p, 0, 64);
        bytes_copy(q_l2, i * 64, tmp_l2, 0, 64);
        bytes_copy(q_sk_q, i * 64, tmp_q, 0, 64);
        bytes_copy(q_embed, i * 64, ref_emb, 0, 64);
        i = i + 1;
    }
    i = 0;
    while i < n_docs {
        let db = bytes_from_str(docs[i]);
        discard mlnn_skip_encode_i8x64_into(m0, db, ws, tmp_p);
        discard mlnn_fnv1a_l2_encode_i8x64_into(m0, db, tmp_l2);
        discard mlnn_skip_fnv1a_quantize_into(m0, db, tmp_q);
        let ref_d = embed_encode_int8x64(db);
        if !bytes_eq(tmp_p, 0, tmp_l2, 0, 64) { all_ep0_l2_eq = false; }
        if !bytes_eq(tmp_q, 0, ref_d, 0, 64) { all_fnv_embed_eq = false; }
        bytes_copy(c_ep0, i * 64, tmp_p, 0, 64);
        bytes_copy(c_sk_q, i * 64, tmp_q, 0, 64);
        bytes_copy(c_embed, i * 64, ref_d, 0, 64);
        i = i + 1;
    }
    let rec_ep0 = eval_recall_at_10(q_ep0, c_ep0, n_q, n_docs);
    let rec_l2 = eval_recall_at_10(q_l2, c_ep0, n_q, n_docs);
    let rec_sk_q = eval_recall_at_10(q_sk_q, c_sk_q, n_q, n_docs);
    let rec_embed = eval_recall_at_10(q_embed, c_embed, n_q, n_docs);
    print("ep0_l2_eq", all_ep0_l2_eq);
    print("ep0_simd_eq", all_ep0_simd_eq);
    print("fnv_embed_eq", all_fnv_embed_eq);
    print("rec_ep0", rec_ep0, "rec_l2", rec_l2, "rec_sk_q", rec_sk_q, "rec_embed", rec_embed);

    // 2. Train MlnnSkipBiEncoder via mini-batch AdamW (batch_size = 16)
    let cfg = MlnnBatchTrainCfg {
        batch_size: 16, epochs: 20, warmup_steps: 2, lr: 0.03, weight_decay: 0.001,
        grad_clip: 1.0, tau: 0.2, hard_neg_weight: 1.0, margin: 0.25, patience: 20,
    };
    var trained = match mlnn_batch_train_skip_biencoder_adamw(cfg, pairs, 42) {
        Ok(m) => m,
        Err(_) => { print("train_err"); return {}; },
    };
    var max_alpha = 0.0;
    var d = 0;
    while d < 64 {
        let a = if trained.alpha[d] < 0.0 { 0.0 - trained.alpha[d] } else { trained.alpha[d] };
        if a > max_alpha { max_alpha = a; }
        d = d + 1;
    }

    var q_tr = bytes_new(n_q * 64);
    var c_tr = bytes_new(n_docs * 64);
    i = 0;
    while i < n_q {
        discard mlnn_skip_encode_i8x64_simd_into(trained, bytes_from_str(pairs.anchors[i]), ws, sc, tmp_s);
        bytes_copy(q_tr, i * 64, tmp_s, 0, 64);
        i = i + 1;
    }
    i = 0;
    while i < n_docs {
        discard mlnn_skip_encode_i8x64_simd_into(trained, bytes_from_str(docs[i]), ws, sc, tmp_s);
        bytes_copy(c_tr, i * 64, tmp_s, 0, 64);
        i = i + 1;
    }
    let rec_tr = eval_recall_at_10(q_tr, c_tr, n_q, n_docs);
    var q_har = bytes_new(64);
    bytes_copy(q_har, 0, q_tr, 0, 64);
    let har_rank = rank_of_doc(q_har, c_tr, n_docs, 0);

    // Dosage hard-negative discrimination: 500MG strictly outranks 100MG
    let acet_pos = dot_at(q_tr, 1, c_tr, 1);
    let acet_neg = dot_at(q_tr, 1, c_tr, 24 + 1);
    let amox_pos = dot_at(q_tr, 2, c_tr, 2);
    let amox_neg = dot_at(q_tr, 2, c_tr, 24 + 2);
    let har_pos = dot_at(q_tr, 0, c_tr, 0);
    let har_neg = dot_at(q_tr, 0, c_tr, 24 + 0);

    print("max_alpha_pos", max_alpha > 0.0, max_alpha);
    print("rec_trained", rec_tr, "n_q", n_q);
    print("har_rank", har_rank, "har_pos_gt_neg", har_pos > har_neg, har_pos, har_neg);
    print("acet_500_gt_100", acet_pos > acet_neg, acet_pos, acet_neg);
    print("amox_500_gt_100", amox_pos > amox_neg, amox_pos, amox_neg);
}
"#;
    fs::write(&src, prog).expect("write pos_recall.cm");

    let c_file = dir.join("pos_recall.c");
    emit_c(&src, &c_file);
    let exe = dir.join("pos_recall_o2");
    let root = repo();
    let batch_c = root.join("std/mlnn_batch/cm_mlnn_batch_simd.c");
    let mlnn_c = root.join("std/mlnn/cm_mlnn_simd.c");
    let embed_c = root.join("std/embed_int8/cm_embed_simd.c");
    compile_c(
        &c_file,
        &exe,
        &[batch_c.as_path(), mlnn_c.as_path(), embed_c.as_path()],
        &["-std=c11", "-O2", "-ffp-contract=off", "-Wall", "-Werror"],
        false,
    );

    let out = common::output_within(&mut Command::new(&exe), common::scaled(180), "pos_recall_o2")
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    let so = text(&out.stdout);
    println!("POS cross-chain Recall@10 results:\n{so}");

    assert!(so.contains("ep0_l2_eq true"), "{so}");
    assert!(so.contains("ep0_simd_eq true"), "{so}");
    assert!(so.contains("fnv_embed_eq true"), "{so}");
    assert!(so.contains("max_alpha_pos true"), "{so}");
    assert!(so.contains("har_pos_gt_neg true"), "{so}");
    assert!(so.contains("acet_500_gt_100 true"), "{so}");
    assert!(so.contains("amox_500_gt_100 true"), "{so}");

    let rec_line = so.lines().find(|l| l.starts_with("rec_ep0 ")).expect("rec_ep0 line");
    let toks: Vec<&str> = rec_line.split_whitespace().collect();
    let rec_ep0: usize = toks[1].parse().expect("rec_ep0");
    let rec_l2: usize = toks[3].parse().expect("rec_l2");
    let rec_sk_q: usize = toks[5].parse().expect("rec_sk_q");
    let rec_embed: usize = toks[7].parse().expect("rec_embed");
    assert_eq!(rec_ep0, rec_l2, "epoch-0 Recall@10 must equal pure FNV-1a L2 Recall@10");
    assert_eq!(rec_sk_q, rec_embed, "skip_fnv1a_quantize_into Recall@10 must equal std/embed_int8 Recall@10");
    assert!(rec_ep0 >= rec_embed, "epoch-0 L2 FNV-1a Recall@10 ({rec_ep0}) must be >= embed_int8 ({rec_embed})");

    let tr_line = so.lines().find(|l| l.starts_with("rec_trained ")).expect("rec_trained line");
    let tr_toks: Vec<&str> = tr_line.split_whitespace().collect();
    let rec_tr: usize = tr_toks[1].parse().expect("rec_trained");
    let n_q: usize = tr_toks[3].parse().expect("n_q");
    assert!(
        rec_tr >= rec_ep0 && rec_tr >= rec_embed,
        "trained Recall@10 ({rec_tr}/{n_q}) must be >= epoch-0 ({rec_ep0}/{n_q}) and embed_int8 ({rec_embed}/{n_q})"
    );
    assert!(
        rec_tr > rec_ep0 || rec_tr == n_q,
        "trained Recall@10 ({rec_tr}/{n_q}) must improve over FNV-1a ({rec_ep0}/{n_q}) or achieve 100%"
    );

    let har_rank: usize = so
        .lines()
        .find(|l| l.starts_with("har_rank "))
        .expect("har_rank")
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    assert!(har_rank < 10, "HAR PAN MAIZ BCO 1K must match HARINA PAN MAIZ BLANCO 1000G in Top-10 (rank={har_rank})");

    let _ = fs::remove_dir_all(&dir);
}

// =========================================================================
// T4: < 64 KB (49,824 B) CMBS bundle round-trip, 1-byte tamper -> BadHash,
//     and validation errors cleanly under ASan+UBSan+LSan
// =========================================================================

#[test]
fn t4_bundle_under_64kb_badhash_tamper_and_validation_errors() {
    let dir = scratch("t4_bundle_val");
    let src = dir.join("bundle_validation.cm");
    let prog = r#"import std.num;
import std.mlnn.layers;
import std.mlnn.transformer;
import std.mlnn.simd_scratch;
import std.mlnn.train_adamw;
import std.mlnn.export;
import std.mlnn_batch.minibatch;
import std.mlnn_batch.skip_fnv1a;

fn etag(e: MlnnError): Str {
    match e {
        MlnnError::InvalidShape => "InvalidShape",
        MlnnError::InvalidParam => "InvalidParam",
        MlnnError::NonFinite => "NonFinite",
        MlnnError::EmptyInput => "EmptyInput",
        MlnnError::BadHash => "BadHash",
        MlnnError::SizeLimit => "SizeLimit",
        MlnnError::BufferTooSmall => "BufferTooSmall",
    }
}

fn tamper_err(blob: borrow Bytes, pos: Int): Str {
    var b = bytes_new(bytes_len(blob));
    bytes_copy(b, 0, blob, 0, bytes_len(blob));
    bytes_put_be(b, pos, 1, (widen(bytes_get(b, pos)) ^ 1) & 255);
    match mlnn_skip_load_bundle(b) { Ok(_) => "OK", Err(e) => etag(e) }
}

fn resign_bundle(blob: borrow Bytes, pos: Int, val: Int, width: Int): Bytes {
    var body = bytes_new(49792);
    bytes_copy(body, 0, blob, 0, 49792);
    bytes_put_be(body, pos, width, val);
    let dig = mlnn_sha256(body);
    var out = bytes_new(49824);
    bytes_copy(out, 0, body, 0, 49792);
    bytes_copy(out, 49792, dig, 0, 32);
    out
}

pub fn main() with Foreign[MlnnBatchSimd], Foreign[MlnnSimd] {
    let full = match parse_int(arg(0)) { Ok(v) => v, Err(_) => 1 };
    var th = vec_fill(MB_THETA_BASE, 0.0);
    mlnn_batch_init_theta(123, false, th);
    let base = match mlnn_batch_pack_biencoder(th) { Ok(b) => b, Err(_) => { print("pack_err"); return {}; } };
    var model = match mlnn_skip_from_base(base) { Ok(m) => m, Err(_) => { print("wrap_err"); return {}; } };
    var d = 0;
    while d < 64 { model.alpha[d] = 0.15 * float((d % 5) - 2); d = d + 1; }

    let blob = match mlnn_skip_export_bundle(model) { Ok(b) => b, Err(e) => { print("exp_err", etag(e)); return {}; } };
    print("bundle_len", bytes_len(blob), bytes_len(blob) < 65536);

    var loaded = match mlnn_skip_load_bundle(blob) { Ok(m) => m, Err(e) => { print("load_err", etag(e)); return {}; } };
    var ws = match mlnn_workspace_new(4) { Ok(w) => w, Err(_) => { return {}; } };
    var sc = mlnn_simd_scratch_new();
    let tok = bytes_from_str("HAR PAN MAIZ BCO 1K");
    var o1 = bytes_new(64); var o2 = bytes_new(64); var o3 = bytes_new(64);
    discard mlnn_skip_encode_i8x64_into(model, tok, ws, o1);
    discard mlnn_skip_encode_i8x64_into(loaded, tok, ws, o2);
    discard mlnn_skip_encode_i8x64_simd_into(loaded, tok, ws, sc, o3);
    print("roundtrip_eq", bytes_eq(o1, 0, o2, 0, 64) && bytes_eq(o1, 0, o3, 0, 64));

    // 1-byte tamper in header, weights, alpha, and SHA-256 digest -> BadHash
    print("tamper_4reg", tamper_err(blob, 0), tamper_err(blob, 16), tamper_err(blob, 49280), tamper_err(blob, 49792));
    if full != 0 {
        print("tamper_hdr", tamper_err(blob, 0), tamper_err(blob, 7), tamper_err(blob, 15));
        print("tamper_wt", tamper_err(blob, 16), tamper_err(blob, 6000), tamper_err(blob, 47000));
        print("tamper_alpha", tamper_err(blob, 49280), tamper_err(blob, 49791));
        print("tamper_dig", tamper_err(blob, 49792), tamper_err(blob, 49823));

        // Re-signed malformed header / non-finite payloads
        let bad_ver = resign_bundle(blob, 4, 2, 4);
        let bad_dim = resign_bundle(blob, 8, 32, 4);
        let bad_gelu = resign_bundle(blob, 12, 2, 4);
        let bad_nan = resign_bundle(blob, 49280, float_bits(0.0 / 0.0), 8);
        let bad_inf = resign_bundle(blob, 46720, float_bits(1.0 / 0.0), 8);
        print("forged_ver", match mlnn_skip_load_bundle(bad_ver) { Ok(_) => "OK", Err(e) => etag(e) });
        print("forged_dim", match mlnn_skip_load_bundle(bad_dim) { Ok(_) => "OK", Err(e) => etag(e) });
        print("forged_gelu", match mlnn_skip_load_bundle(bad_gelu) { Ok(_) => "OK", Err(e) => etag(e) });
        print("forged_nan", match mlnn_skip_load_bundle(bad_nan) { Ok(_) => "OK", Err(e) => etag(e) });
        print("forged_inf", match mlnn_skip_load_bundle(bad_inf) { Ok(_) => "OK", Err(e) => etag(e) });
    }
    print("bad_len", match mlnn_skip_load_bundle(bytes_new(100)) { Ok(_) => "OK", Err(e) => etag(e) });

    // Invalid batch_size (15, 65) and NaN/Inf configs
    let pairs = MlnnPairBatch { anchors: ["A B"], positives: ["A B"], hard_negs: ["C D"], is_cal: [0] };
    let cfg15 = MlnnBatchTrainCfg { batch_size: 15, epochs: 1, warmup_steps: 0, lr: 0.01, weight_decay: 0.0, grad_clip: 1.0, tau: 0.2, hard_neg_weight: 0.5, margin: 0.2, patience: 1 };
    let cfg65 = MlnnBatchTrainCfg { batch_size: 65, epochs: 1, warmup_steps: 0, lr: 0.01, weight_decay: 0.0, grad_clip: 1.0, tau: 0.2, hard_neg_weight: 0.5, margin: 0.2, patience: 1 };
    let cfg_nan = MlnnBatchTrainCfg { batch_size: 16, epochs: 1, warmup_steps: 0, lr: 0.0 / 0.0, weight_decay: 0.0, grad_clip: 1.0, tau: 0.2, hard_neg_weight: 0.5, margin: 0.2, patience: 1 };
    let cfg_inf = MlnnBatchTrainCfg { batch_size: 16, epochs: 1, warmup_steps: 0, lr: 0.01, weight_decay: 0.0, grad_clip: 1.0, tau: 1.0 / 0.0, hard_neg_weight: 0.5, margin: 0.2, patience: 1 };
    print("bs15", match mlnn_batch_train_skip_biencoder_adamw(cfg15, pairs, 1) { Ok(_) => "OK", Err(e) => etag(e) });
    print("bs65", match mlnn_batch_train_skip_biencoder_adamw(cfg65, pairs, 1) { Ok(_) => "OK", Err(e) => etag(e) });
    print("cfg_nan", match mlnn_batch_cfg_check(cfg_nan) { Ok(_) => "OK", Err(e) => etag(e) });
    print("cfg_inf", match mlnn_batch_cfg_check(cfg_inf) { Ok(_) => "OK", Err(e) => etag(e) });

    // Empty inputs & short buffers
    var short_out = bytes_new(32);
    var short_sc = bytes_new(64);
    print("empty_pure", match mlnn_skip_encode_i8x64_into(loaded, bytes_from_str("   \n\t"), ws, o1) { Ok(_) => "OK", Err(e) => etag(e) });
    print("empty_simd", match mlnn_skip_encode_i8x64_simd_into(loaded, bytes_new(0), ws, sc, o1) { Ok(_) => "OK", Err(e) => etag(e) });
    print("short_out", match mlnn_skip_encode_i8x64_into(loaded, tok, ws, short_out) { Ok(_) => "OK", Err(e) => etag(e) });
    print("short_sc", match mlnn_skip_encode_i8x64_simd_into(loaded, tok, ws, short_sc, o1) { Ok(_) => "OK", Err(e) => etag(e) });
    let cfg_ok = MlnnBatchTrainCfg { batch_size: 16, epochs: 1, warmup_steps: 0, lr: 0.01, weight_decay: 0.0, grad_clip: 1.0, tau: 0.2, hard_neg_weight: 0.5, margin: 0.2, patience: 1 };
    let empty_pairs = MlnnPairBatch { anchors: ["  "], positives: ["A B"], hard_negs: ["C D"], is_cal: [0] };
    var th_s = vec_fill(MB_THETA_SKIP, 0.0);
    mlnn_batch_init_theta(1, true, th_s);
    var g_s = vec_fill(MB_THETA_SKIP, 0.0);
    var slab = match mlnn_batch_slab_new(16) { Ok(s) => s, Err(_) => { return {}; } };
    var short_slab = bytes_new(64);
    print("empty_pair", match mlnn_skip_batch_loss_grad(th_s, empty_pairs, cfg_ok, slab, g_s) { Ok(_) => "OK", Err(e) => etag(e) });
    print("short_slab", match mlnn_skip_batch_loss_grad(th_s, pairs, cfg_ok, short_slab, g_s) { Ok(_) => "OK", Err(e) => etag(e) });

    // NonFinite weights in model
    loaded.alpha[0] = 0.0 / 0.0;
    print("nan_alpha_exp", match mlnn_skip_export_bundle(loaded) { Ok(_) => "OK", Err(e) => etag(e) });
    print("nan_alpha_enc", match mlnn_skip_encode_i8x64_into(loaded, tok, ws, o1) { Ok(_) => "OK", Err(e) => etag(e) });
    loaded.alpha[0] = 1.0 / 0.0;
    print("inf_alpha_enc", match mlnn_skip_encode_i8x64_simd_into(loaded, tok, ws, sc, o1) { Ok(_) => "OK", Err(e) => etag(e) });
    loaded.alpha[0] = 1e200;
    print("huge_alpha_enc", match mlnn_skip_encode_i8x64_into(loaded, tok, ws, o1) { Ok(_) => "OK", Err(e) => etag(e) });

    // Gate 2 Adversarial Challenger regressions (B1, B2, B3)
    let cfg_ep_big = MlnnBatchTrainCfg { batch_size: 16, epochs: 1099511627776, warmup_steps: 0, lr: 0.01, weight_decay: 0.0, grad_clip: 1.0, tau: 0.2, hard_neg_weight: 0.5, margin: 0.2, patience: 1 };
    let cfg_ep_max = MlnnBatchTrainCfg { batch_size: 16, epochs: 9223372036854775807, warmup_steps: 0, lr: 0.01, weight_decay: 0.0, grad_clip: 1.0, tau: 0.2, hard_neg_weight: 0.5, margin: 0.2, patience: 1 };
    print("b1_ep_big", match mlnn_batch_train_biencoder_adamw(cfg_ep_big, pairs, 1) { Ok(_) => "OK", Err(e) => etag(e) });
    print("b1_ep_max", match mlnn_batch_train_biencoder_adamw(cfg_ep_max, pairs, 1) { Ok(_) => "OK", Err(e) => etag(e) });
    print("b1_ws_max", match mlnn_batch_workspace_new(16, 1048576) { Ok(_) => "OK", Err(e) => etag(e) });
    var a_th = vec_fill(4, 1.0); var a_gr = vec_fill(4, 0.5); var a_m = vec_fill(4, 0.0); var a_vneg = vec_fill(4, -1.0);
    print("b2_neg_v", match mlnn_batch_adamw_step_simd(a_th, a_gr, a_m, a_vneg, [0.01, 0.01, 1.0, 1.0], slab) { Ok(_) => "OK", Err(e) => etag(e) });
    var a_v0 = vec_fill(4, 0.0);
    print("b2_decay_ovf", match mlnn_batch_adamw_step_simd(a_th, a_gr, a_m, a_v0, [1e200, 1e200, 1.0, 1.0], slab) { Ok(_) => "OK", Err(e) => etag(e) });
    var a_th_big = vec_fill(4, 1e308); var a_gr_neg = vec_fill(4, -1.0);
    print("b2_step_ovf", match mlnn_batch_adamw_step_simd(a_th_big, a_gr_neg, a_m, a_v0, [1e308, 0.0, 0.0, 1.0], slab) { Ok(_) => "OK", Err(e) => etag(e) });
    let cfg_ovf = MlnnBatchTrainCfg { batch_size: 16, epochs: 1, warmup_steps: 1, lr: 1e200, weight_decay: 1e200, grad_clip: 1.0, tau: 0.2, hard_neg_weight: 0.5, margin: 0.2, patience: 1 };
    print("b2_train_ovf", match mlnn_batch_train_biencoder_adamw(cfg_ovf, pairs, 1) { Ok(_) => "OK", Err(e) => etag(e) });
    var th_imax = vec_fill(MB_THETA_BASE, 0.0);
    mlnn_batch_init_theta(9223372036854775807, false, th_imax);
    print("b3_seed_max", match mlnn_batch_train_biencoder_adamw(cfg_ok, pairs, 9223372036854775807) { Ok(_) => "OK", Err(e) => etag(e) });
}
"#;
    fs::write(&src, prog).expect("write bundle_validation.cm");

    let interp = run_proto(&[src.to_str().unwrap(), "0"], &[], false, 180);
    assert_eq!(interp.status.code(), Some(0), "{}", report(&interp));
    let interp_out = text(&interp.stdout);
    for expected in [
        "bundle_len 49824 true",
        "roundtrip_eq true",
        "tamper_4reg BadHash BadHash BadHash BadHash",
        "bad_len InvalidShape",
        "bs15 InvalidParam",
        "bs65 InvalidParam",
        "empty_pure EmptyInput",
        "empty_simd EmptyInput",
        "short_out BufferTooSmall",
        "short_sc BufferTooSmall",
        "empty_pair EmptyInput",
        "short_slab BufferTooSmall",
        "nan_alpha_exp NonFinite",
        "nan_alpha_enc NonFinite",
        "inf_alpha_enc NonFinite",
        "huge_alpha_enc NonFinite",
        "b1_ep_big InvalidParam",
        "b1_ep_max InvalidParam",
        "b1_ws_max InvalidParam",
        "b2_neg_v InvalidParam",
        "b2_decay_ovf NonFinite",
        "b2_step_ovf NonFinite",
        "b2_train_ovf NonFinite",
        "b3_seed_max OK",
    ] {
        assert!(interp_out.contains(expected), "missing `{expected}`:\n{interp_out}");
    }
    assert!(
        interp_out.contains("cfg_nan NonFinite") || interp_out.contains("cfg_nan InvalidParam"),
        "{interp_out}"
    );
    assert!(
        interp_out.contains("cfg_inf NonFinite") || interp_out.contains("cfg_inf InvalidParam"),
        "{interp_out}"
    );

    let c_file = dir.join("bundle_validation.c");
    emit_c(&src, &c_file);
    let root = repo();
    let batch_c = root.join("std/mlnn_batch/cm_mlnn_batch_simd.c");
    let mlnn_c = root.join("std/mlnn/cm_mlnn_simd.c");

    // Verify C -O2 and ASan+UBSan+LSan match interpreter (quick mode) AND pass full tamper/forged suite
    let exe_o2 = dir.join("bundle_val_o2");
    compile_c(
        &c_file,
        &exe_o2,
        &[batch_c.as_path(), mlnn_c.as_path()],
        &["-std=c11", "-O2", "-ffp-contract=off", "-Wall", "-Werror"],
        false,
    );
    let mut cmd_o2_q = Command::new(&exe_o2);
    cmd_o2_q.arg("0");
    let out_o2_q = common::output_within(&mut cmd_o2_q, common::scaled(120), "bundle_val_o2_q")
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out_o2_q.status.code(), Some(0), "{}", report(&out_o2_q));
    assert_eq!(text(&out_o2_q.stdout), interp_out, "C -O2 != interp");

    let mut cmd_o2_f = Command::new(&exe_o2);
    cmd_o2_f.arg("1");
    let out_o2_f = common::output_within(&mut cmd_o2_f, common::scaled(120), "bundle_val_o2_f")
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out_o2_f.status.code(), Some(0), "{}", report(&out_o2_f));
    let full_o2 = text(&out_o2_f.stdout);
    for expected in [
        "tamper_hdr BadHash BadHash BadHash",
        "tamper_wt BadHash BadHash BadHash",
        "tamper_alpha BadHash BadHash",
        "tamper_dig BadHash BadHash",
        "forged_ver InvalidShape",
        "forged_dim InvalidShape",
        "forged_gelu InvalidShape",
        "forged_nan NonFinite",
        "forged_inf NonFinite",
    ] {
        assert!(full_o2.contains(expected), "missing `{expected}`:\n{full_o2}");
    }

    let exe_san = dir.join("bundle_val_san");
    compile_c(
        &c_file,
        &exe_san,
        &[batch_c.as_path(), mlnn_c.as_path()],
        &[
            "-std=c11",
            "-O0",
            "-g",
            "-ffp-contract=off",
            "-fsanitize=address,undefined",
            "-fno-sanitize-recover=all",
            "-fno-omit-frame-pointer",
            "-Wall",
            "-Werror",
        ],
        true,
    );
    let mut cmd_san = Command::new(&exe_san);
    cmd_san.arg("1").env("ASAN_OPTIONS", "detect_leaks=1");
    let out_san = common::output_within(&mut cmd_san, common::scaled(120), "bundle_val_san")
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out_san.status.code(), Some(0), "{}", report(&out_san));
    no_findings(&text(&out_san.stderr));
    assert_eq!(text(&out_san.stdout), full_o2, "C san != C -O2");

    let _ = fs::remove_dir_all(&dir);
}

// =========================================================================
// T5: Release C -O2 training throughput (>= 2,000 triplets/s at batch_size=32)
//     and steady-state zero-alloc CAIMAN_STATS=1 (alloc_grow == 0)
// =========================================================================

#[test]
fn t5_release_o2_throughput_over_2000_triplets_per_sec_and_zero_alloc_grow() {
    let dir = scratch("t5_perf_stats");
    let root = repo();
    let batch_c = root.join("std/mlnn_batch/cm_mlnn_batch_simd.c");
    let mlnn_c = root.join("std/mlnn/cm_mlnn_simd.c");
    let embed_c = root.join("std/embed_int8/cm_embed_simd.c");

    // Part A: Steady-state zero-alloc CAIMAN_STATS=1 for pure & SIMD skip encode (+ Top-K bridge)
    let stat_src = dir.join("skip_zero_alloc.cm");
    let stat_prog = r#"import std.num;
import std.mlnn.layers;
import std.mlnn.transformer;
import std.mlnn.simd_scratch;
import std.mlnn_batch.minibatch;
import std.mlnn_batch.skip_fnv1a;

fn parse_arg(idx: Int): Int { match parse_int(arg(idx)) { Ok(v) => v, Err(_) => 0 } }

pub fn main() with Foreign[MlnnSimd], Foreign[EmbedSimd] {
    let n = parse_arg(0);
    let mode = parse_arg(1);
    var th = vec_fill(MB_THETA_BASE, 0.0);
    mlnn_batch_init_theta(7, false, th);
    let base = match mlnn_batch_pack_biencoder(th) { Ok(b) => b, Err(_) => { return {}; } };
    var model = match mlnn_skip_from_base(base) { Ok(m) => m, Err(_) => { return {}; } };
    var d = 0; while d < 64 { model.alpha[d] = 0.25; d = d + 1; }
    var ws = match mlnn_workspace_new(4) { Ok(w) => w, Err(_) => { return {}; } };
    var sc = mlnn_simd_scratch_new();
    let tok = bytes_from_str("HAR PAN MAIZ BCO 1K");
    var out_i8 = bytes_new(64);
    var corpus = bytes_new(128);
    discard mlnn_skip_encode_i8x64_simd_into(model, tok, ws, sc, out_i8);
    bytes_copy(corpus, 0, out_i8, 0, 64);
    bytes_copy(corpus, 64, out_i8, 0, 64);
    var out_idx = bytes_new(16);
    var out_sc = bytes_new(8);

    var acc = 0;
    var i = 0;
    while i < n {
        if mode == 0 {
            discard mlnn_skip_encode_i8x64_into(model, tok, ws, out_i8);
        } else if mode == 1 {
            discard mlnn_skip_encode_i8x64_simd_into(model, tok, ws, sc, out_i8);
        } else {
            discard mlnn_skip_encode_i8x64_simd_into(model, tok, ws, sc, out_i8);
            discard mlnn_skip_topk_simd_into(out_i8, corpus, 2, 2, out_idx, out_sc);
        }
        acc = acc + widen(bytes_get_i8(out_i8, 0));
        i = i + 1;
    }
    print("done", acc);
}
"#;
    fs::write(&stat_src, stat_prog).expect("write skip_zero_alloc.cm");
    let stat_c = dir.join("skip_zero_alloc.c");
    emit_c(&stat_src, &stat_c);
    let stat_exe = dir.join("skip_zero_alloc_o2");
    compile_c(
        &stat_c,
        &stat_exe,
        &[mlnn_c.as_path(), embed_c.as_path()],
        &["-std=c11", "-O2", "-ffp-contract=off", "-Wall", "-Werror"],
        false,
    );

    let run_nm = |n: &str, mode: &str| -> BTreeMap<String, u64> {
        let mut cmd = Command::new(&stat_exe);
        cmd.args([n, mode]).env("CAIMAN_STATS", "1");
        let out = common::output_within(&mut cmd, common::scaled(120), "skip_zero_alloc")
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(out.status.code(), Some(0), "{}", report(&out));
        parse_stats(&text(&out.stderr))
    };

    for (mode, label) in [
        ("0", "skip_encode_i8x64_into"),
        ("1", "skip_encode_i8x64_simd_into"),
        ("2", "skip_encode_simd+topk_simd_into"),
    ] {
        let st5 = run_nm("5", mode);
        let st2000 = run_nm("2000", mode);
        println!(
            "{label} n=5: allocs={} live={} peak_live_bytes={} alloc_grow={} | n=2000: allocs={} live={} peak_live_bytes={} alloc_grow={}",
            st5["allocs"], st5["live"], st5["peak_live_bytes"], st5["alloc_grow"],
            st2000["allocs"], st2000["live"], st2000["peak_live_bytes"], st2000["alloc_grow"]
        );
        assert_eq!(st2000["alloc_grow"], 0, "{label}: alloc_grow must be 0");
        assert_eq!(st5["allocs"], st2000["allocs"], "{label}: allocs grew after init");
        assert_eq!(st5["live"], st2000["live"], "{label}: live blocks grew after init");
        assert_eq!(st5["peak_live_bytes"], st2000["peak_live_bytes"], "{label}: peak_live_bytes grew after init");
        assert_eq!(st5["alloc_grow"], st2000["alloc_grow"], "{label}: alloc_grow grew after init");
    }

    // Part B: Release C -O2 -ffp-contract=off mini-batch training throughput (batch_size = 32)
    let perf_src = dir.join("batch_throughput.cm");
    let perf_prog = r#"import std.num;
import std.mlnn.layers;
import std.mlnn.train_adamw;
import std.mlnn_batch.minibatch;

fn make_batch32(): MlnnPairBatch {
    let base_a: Vec[Str] = [
        "HAR PAN MAIZ BCO 1K", "ACETAMINOFEN MK 500MGX10", "AMOXICILINA 500MG", "LCH ENT UHT 1L",
        "ARR BCO GR LGO 1K", "AZUC REF BCO 1K", "ACE VEG GIR 900CC", "DET LIQ ROP COL 2L"
    ];
    let base_p: Vec[Str] = [
        "HARINA PAN MAIZ BLANCO 1000G", "ACETAMINOFEN MK 500MG CAJA X10", "AMOXICILINA CAPSULA 500MG", "LECHE ENTERA LARGA VIDA 1000ML",
        "ARROZ BLANCO GRANO LARGO 1000G", "AZUCAR REFINADA BLANCA 1000G", "ACEITE VEGETAL GIRASOL 900ML", "DETERGENTE LIQUIDO ROPA COLOR 2000ML"
    ];
    let base_n: Vec[Str] = [
        "HARINA TRIGO TODO USO 1000G", "ACETAMINOFEN MK 100MGX10", "AMOXICILINA 100MG", "LECHE DESLACTOSADA 1000ML",
        "ARROZ INTEGRAL 1000G", "AZUCAR MORENA 1000G", "ACEITE SOYA COCINA 900ML", "DETERGENTE POLVO ROPA BLANCA 2000G"
    ];
    var aa: Vec[Str] = []; var pp: Vec[Str] = []; var nn: Vec[Str] = []; var cc: Vec[Int] = [];
    var i = 0;
    while i < 32 {
        let k = i % 8;
        vec_push(aa, base_a[k]); vec_push(pp, base_p[k]); vec_push(nn, base_n[k]); vec_push(cc, 0);
        i = i + 1;
    }
    MlnnPairBatch { anchors: aa, positives: pp, hard_negs: nn, is_cal: cc }
}

pub fn main() with Clock, Foreign[MlnnBatchSimd] {
    let cfg = MlnnBatchTrainCfg {
        batch_size: 32, epochs: 1, warmup_steps: 0, lr: 0.01, weight_decay: 0.01,
        grad_clip: 1.0, tau: 0.2, hard_neg_weight: 0.5, margin: 0.2, patience: 1,
    };
    let pairs = make_batch32();
    var slab = match mlnn_batch_slab_new(32) { Ok(s) => s, Err(_) => { return {}; } };
    var th = vec_fill(MB_THETA_BASE, 0.0);
    mlnn_batch_init_theta(42, false, th);
    var grad = vec_fill(MB_THETA_BASE, 0.0);
    var m = vec_fill(MB_THETA_BASE, 0.0);
    var v = vec_fill(MB_THETA_BASE, 0.0);
    var hp: Vec[Float] = [0.01, 0.01, 1.0, 1.0];

    // Warmup 1 step outside timing
    discard mlnn_batch_loss_grad(th, pairs, cfg, slab, grad);
    discard mlnn_batch_adamw_step_simd(th, grad, m, v, hp, slab);

    let t0 = monotonic_ms();
    var steps = 0;
    var last_loss = 0.0;
    while steps < 8 || (monotonic_ms() - t0 < 100 && steps < 200) {
        steps = steps + 1;
        last_loss = match mlnn_batch_loss_grad(th, pairs, cfg, slab, grad) { Ok(l) => l, Err(_) => -1.0 };
        hp[3] = float(steps + 1);
        discard mlnn_batch_adamw_step_simd(th, grad, m, v, hp, slab);
    }
    let dt_ms = monotonic_ms() - t0;
    let total_triplets = steps * 32;
    print("triplets", total_triplets, "dt_ms", dt_ms, "loss_fin", last_loss - last_loss == 0.0 && last_loss > 0.0);
}
"#;
    fs::write(&perf_src, perf_prog).expect("write batch_throughput.cm");
    let perf_c = dir.join("batch_throughput.c");
    emit_c(&perf_src, &perf_c);
    let perf_exe = dir.join("batch_throughput_o2");
    let perf_flags: Vec<&str> = {
        let base = vec!["-std=c11", "-O2", "-ffp-contract=off", "-Wall", "-Werror"];
        #[cfg(target_arch = "x86_64")]
        {
            let mut v = base;
            if std::arch::is_x86_feature_detected!("avx2") {
                v.push("-mavx2");
            }
            v
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            base
        }
    };
    compile_c(&perf_c, &perf_exe, &[batch_c.as_path()], &perf_flags, false);

    let perf_out = common::output_within(&mut Command::new(&perf_exe), common::scaled(180), "batch_throughput_o2")
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(perf_out.status.code(), Some(0), "{}", report(&perf_out));
    let pso = text(&perf_out.stdout);
    assert!(pso.contains("loss_fin true"), "{pso}");
    let line = pso.lines().find(|l| l.starts_with("triplets ")).expect("triplets line");
    let toks: Vec<&str> = line.split_whitespace().collect();
    let total_triplets: f64 = toks[1].parse().expect("total_triplets");
    let dt_ms: f64 = toks[3].parse().expect("dt_ms");
    let eff_ms = if dt_ms < 1.0 { 1.0 } else { dt_ms };
    let tps = total_triplets * 1000.0 / eff_ms;
    println!("mlnn_batch C -O2 throughput (batch_size=32): {tps:.1} triplets/s ({total_triplets:.0} triplets in {dt_ms:.0} ms)");
    assert!(total_triplets >= 256.0, "must benchmark >= 256 triplets, got {total_triplets}");
    assert!(
        tps >= 2000.0,
        "release C -O2 training throughput {tps:.1} triplets/s < 2000.0 triplets/s"
    );

    let _ = fs::remove_dir_all(&dir);
}
