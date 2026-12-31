//! Regression suite for the MIR `HoldMap` OOM fix (`cgen_mir.rs` / `mir_lower.rs` / `mir_opt.rs`)
//! and the deterministic per-function MIR complexity guard (`mir_verify::MAX_MIR_LOCALS`,
//! `MAX_MIR_BLOCKS`, `MAX_MIR_STATE_CELLS`).

mod common;

use common::{output_within, private_dir, sanitizer_setup_error, scaled};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn scratch(sub: &str) -> PathBuf {
    let d = private_dir(&repo().join("scratch"), "mir_oom_guard").join(sub);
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
        "exit={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    )
}

fn run_proto(args: &[&str], env: &[(&str, &str)], secs: u64) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.current_dir(repo()).args(args);
    cmd.env("CAIMAN_STD_ROOT", repo().join("std"));
    cmd.env("PATH", path_with_macos_llvm());
    for (k, v) in env {
        cmd.env(k, v);
    }
    output_within(&mut cmd, scaled(secs), &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn large_vec_literal_6000_elems_compiles_under_mir_without_oom() {
    let dir = scratch("large_vec_6000");
    let cm_path = dir.join("large_vec.cm");

    // 6,000-element `Vec[Int]` with negative unary ops + `i64::MIN` expression, plus
    // 1,500-element `Vec[Float]` with `float_from_bits(...)` calls in single functions:
    // previously allocated `O(k * n^2)` > 200 GiB in `cgen_mir::block_rc_liveness`.
    let mut src = String::with_capacity(192 * 1024);
    src.push_str("fn big_ivec(): Vec[Int] {\n    [");
    for i in 0..6000_i64 {
        if i > 0 {
            src.push(',');
            if i % 32 == 0 {
                src.push_str("\n     ");
            }
        }
        if i == 0 {
            src.push_str("(-9223372036854775807 - 1)");
        } else if i % 2 == 1 {
            let _ = write!(src, "-{}", i);
        } else {
            let _ = write!(src, "{}", i);
        }
    }
    src.push_str("]\n}\n\nfn big_fvec(): Vec[Float] {\n    [");
    for i in 0..1500_u64 {
        if i > 0 {
            src.push(',');
            if i % 16 == 0 {
                src.push_str("\n     ");
            }
        }
        let bits = ((i as f64) * 0.25 - 100.0).to_bits() as i64;
        let _ = write!(src, "float_from_bits({})", bits);
    }
    src.push_str(
        "]\n}\n\npub fn main() {\n    let iv = big_ivec();\n    let fv = big_fvec();\n    print(vec_len(iv), iv[0] == (-9223372036854775807 - 1), iv[1], iv[5999], vec_len(fv), fv[0], fv[1499]);\n}\n",
    );
    fs::write(&cm_path, &src).expect("write large_vec.cm");

    let interp = run_proto(&[cm_path.to_str().unwrap()], &[], 60);
    assert_eq!(interp.status.code(), Some(0), "interp failed:\n{}", report(&interp));
    let want = text(&interp.stdout);
    assert!(
        want.contains("6000 true -1 -5999 1500 -100"),
        "unexpected interp output: {want}"
    );

    for opt in ["0", "1"] {
        let c_path = dir.join(format!("large_vec_o{opt}.c"));
        let emit = run_proto(
            &["--emit-c", "--from-mir", cm_path.to_str().unwrap(), "-o", c_path.to_str().unwrap()],
            &[("CAIMAN_MIR_OPT", opt)],
            60,
        );
        assert!(
            emit.status.success(),
            "--emit-c --from-mir (CAIMAN_MIR_OPT={opt}) failed:\n{}",
            report(&emit)
        );

        let exe = dir.join(format!("large_vec_o{opt}"));
        let mut cc = Command::new("cc");
        cc.env("PATH", path_with_macos_llvm()).args([
            "-std=c11",
            "-O1",
            "-ffp-contract=off",
            "-Wno-unused-parameter",
            "-Wno-missing-field-initializers",
            "-Wno-unused-function",
            "-Wno-unused-variable",
            "-Wno-sign-compare",
            "-o",
            exe.to_str().unwrap(),
            c_path.to_str().unwrap(),
            "-lm",
        ]);
        let cc_out = output_within(&mut cc, scaled(120), "cc large_vec").unwrap();
        assert!(cc_out.status.success(), "cc failed:\n{}", report(&cc_out));

        let mut run = Command::new(&exe);
        let run_out = output_within(&mut run, scaled(60), "run large_vec").unwrap();
        assert_eq!(run_out.status.code(), Some(0), "exe failed:\n{}", report(&run_out));
        assert_eq!(text(&run_out.stdout), want, "MIR opt={opt} parity mismatch");
    }

    // Sanitized run (ASan + UBSan + LSan) on MIR-emitted C:
    let exe_san = dir.join("large_vec_san");
    let c_o1 = dir.join("large_vec_o1.c");
    let mut cc_san = Command::new("cc");
    cc_san.env("PATH", path_with_macos_llvm()).args([
        "-std=c11",
        "-O0",
        "-g",
        "-ffp-contract=off",
        "-fsanitize=address,undefined",
        "-fno-sanitize-recover=undefined",
        "-fno-omit-frame-pointer",
        "-Wno-unused-parameter",
        "-Wno-missing-field-initializers",
        "-Wno-unused-function",
        "-Wno-unused-variable",
        "-Wno-sign-compare",
        "-o",
        exe_san.to_str().unwrap(),
        c_o1.to_str().unwrap(),
        "-lm",
    ]);
    let cc_san_out = output_within(&mut cc_san, scaled(120), "cc large_vec san").unwrap();
    assert!(cc_san_out.status.success(), "cc san failed:\n{}", report(&cc_san_out));

    let mut run_san = Command::new(&exe_san);
    run_san.env("ASAN_OPTIONS", "detect_leaks=1:halt_on_error=1");
    run_san.env("UBSAN_OPTIONS", "print_stacktrace=1:halt_on_error=1");
    let san_out = output_within(&mut run_san, scaled(60), "run large_vec san").unwrap();
    assert_eq!(san_out.status.code(), Some(0), "san exe failed:\n{}", report(&san_out));
    let san_err = text(&san_out.stderr);
    if let Some(err) = sanitizer_setup_error(&san_err) {
        panic!("{err}\n{san_err}");
    }
    for m in ["AddressSanitizer", "LeakSanitizer", "runtime error:", "UndefinedBehaviorSanitizer"] {
        assert!(!san_err.contains(m), "sanitizer finding `{m}`:\n{san_err}");
    }
    assert_eq!(text(&san_out.stdout), want);
}

#[test]
fn mir_complexity_guard_rejects_runaway_function_cleanly_without_oom() {
    let dir = scratch("runaway_guard");

    // Case 1: 66,000 non-constant VecLit elements in a single function exceeds `MAX_MIR_LOCALS` (65,536).
    let cm_locals = dir.join("runaway_locals.cm");
    let c_locals = dir.join("runaway_locals.c");
    let mut src1 = String::with_capacity(1400 * 1024);
    src1.push_str("fn runaway_vec(): Vec[Float] {\n    [");
    for i in 0..66_000_usize {
        if i > 0 {
            src1.push(',');
        }
        let _ = write!(src1, "float_from_bits({i})");
    }
    src1.push_str("]\n}\npub fn main() { print(vec_len(runaway_vec())); }\n");
    fs::write(&cm_locals, &src1).expect("write runaway_locals.cm");

    let emit1 = run_proto(
        &["--emit-c", "--from-mir", cm_locals.to_str().unwrap(), "-o", c_locals.to_str().unwrap()],
        &[],
        30,
    );
    assert!(
        !emit1.status.success(),
        "expected MIR complexity guard to reject runaway locals function, got:\n{}",
        report(&emit1)
    );
    assert!(
        text(&emit1.stderr).contains("MIR complexity guard"),
        "expected deterministic MIR complexity guard message on stderr, got:\n{}",
        report(&emit1)
    );
    assert!(!c_locals.exists(), "refused compilation must not write output C file");

    // Case 2: 6,000 sequential `if` branches in one function exceeds `MAX_MIR_STATE_CELLS` (32,000,000).
    let cm_cells = dir.join("runaway_cells.cm");
    let c_cells = dir.join("runaway_cells.c");
    let mut src2 = String::with_capacity(320 * 1024);
    src2.push_str("fn runaway_blocks(seed: Int): Int {\n    var acc = seed;\n");
    for _ in 0..6_000_usize {
        src2.push_str("    if acc > 0 { acc = wrapping_add(acc, 1); }\n");
    }
    src2.push_str("    acc\n}\npub fn main() { print(runaway_blocks(1)); }\n");
    fs::write(&cm_cells, &src2).expect("write runaway_cells.cm");

    let emit2 = run_proto(
        &["--emit-c", "--from-mir", cm_cells.to_str().unwrap(), "-o", c_cells.to_str().unwrap()],
        &[],
        30,
    );
    assert!(
        !emit2.status.success(),
        "expected MIR complexity guard to reject runaway state-cells function, got:\n{}",
        report(&emit2)
    );
    assert!(
        text(&emit2.stderr).contains("MIR complexity guard"),
        "expected deterministic MIR complexity guard message on stderr, got:\n{}",
        report(&emit2)
    );
    assert!(!c_cells.exists(), "refused compilation must not write output C file");
}
