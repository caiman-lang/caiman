//! B-974 (FFI stage F3; DECISIONS 116.183, 117.316): end-to-end tests for `blocking: true, deadline: ms`
//! foreign declarations on the bounded OS thread pool (`prototype/tests/ffi_blocking/`).

mod common;

use common::{output_within, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_FLAGS: &str = "-O1 -g -fsanitize=address,undefined -fno-omit-frame-pointer";
const MARKERS: [&str; 4] = ["AddressSanitizer", "LeakSanitizer", "runtime error:", "UndefinedBehaviorSanitizer"];

fn run(args: &[&str], env: &[(&str, &str)], limit: Duration) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(env!("CARGO_MANIFEST_DIR"));
    for (k, v) in env {
        cmd.env(k, v);
    }
    output_within(&mut cmd, limit, &format!("caiman-proto {}", args.join(" "))).unwrap_or_else(|e| panic!("{e}"))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn report(out: &Output) -> String {
    format!("exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}", out.status.code(), text(&out.stdout), text(&out.stderr))
}

fn assert_clean_san(out: &Output) {
    let err = text(&out.stderr);
    for marker in MARKERS {
        assert!(!err.contains(marker), "sanitized run reported `{marker}`\n{}", report(out));
    }
}

fn scratch_dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .join("scratch")
        .join("ffi_blocking_tests")
        .join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir {}: {e}", dir.display()));
    dir
}

fn compile_emit_c(cm_rel: &str, name: &str, from_mir: bool, san: bool) -> PathBuf {
    let dir = scratch_dir(name);
    let c_file = dir.join("prog.c");
    let bin_file = dir.join("prog");
    let mut args = vec!["--emit-c"];
    if from_mir {
        args.push("--from-mir");
    }
    args.push(cm_rel);
    args.push("-o");
    args.push(c_file.to_str().expect("utf8"));
    let emit = run(&args, &[], scaled(120));
    assert_eq!(emit.status.code(), Some(0), "emit-c failed:\n{}", report(&emit));

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("repo root");
    let fill_c = root.join("prototype/tests/ffi_blocking/cm_fill.c");
    let mut cc = Command::new("cc");
    if san {
        cc.args(SAN_FLAGS.split_whitespace());
    } else {
        let def = std::fs::read_to_string(root.join("tools/default_cflags.txt")).expect("default_cflags");
        let fp = std::fs::read_to_string(root.join("tools/fp_cflags.txt")).expect("fp_cflags");
        cc.args(def.split_whitespace()).args(fp.split_whitespace());
    }
    cc.arg("-o").arg(&bin_file).arg(&c_file).arg(&fill_c).arg("-pthread");
    let cc_out = output_within(&mut cc, scaled(120), "cc ffi_blocking").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(cc_out.status.code(), Some(0), "cc failed:\n{}", report(&cc_out));
    bin_file
}

fn run_bin(bin: &Path, san: bool, limit: Duration) -> (Output, Duration) {
    let mut cmd = Command::new(bin);
    if san {
        cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    }
    let t0 = Instant::now();
    let out = output_within(&mut cmd, limit, &bin.display().to_string()).unwrap_or_else(|e| panic!("{e}"));
    (out, t0.elapsed())
}

#[test]
fn c2_parallel_riverflows_do_not_stall_and_meet_wall_bound() {
    let want_c = "100000\n200000\n300000\n";
    let want_interp = "300000\n100000\n200000\n";

    let plain = run(&["--run-c", "tests/ffi_blocking/parallel.cm"], &[], scaled(300));
    assert_eq!(plain.status.code(), Some(0), "{}", report(&plain));
    assert_eq!(text(&plain.stdout), want_c, "{}", report(&plain));

    let san = run(
        &["--run-c", "tests/ffi_blocking/parallel.cm"],
        &[("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", "detect_leaks=1")],
        scaled(300),
    );
    assert_eq!(san.status.code(), Some(0), "{}", report(&san));
    assert_eq!(text(&san.stdout), want_c, "{}", report(&san));
    assert_clean_san(&san);

    // Measure plain -O2 binary wall time across 3 runs (median <= 450 ms, loaded host).
    let bin = compile_emit_c("tests/ffi_blocking/parallel.cm", "parallel_opt", false, false);
    let mut times_ms = Vec::new();
    for _ in 0..3 {
        let (out, dt) = run_bin(&bin, false, scaled(60));
        assert_eq!(out.status.code(), Some(0), "{}", report(&out));
        assert_eq!(text(&out.stdout), want_c, "{}", report(&out));
        times_ms.push(dt.as_secs_f64() * 1000.0);
    }
    times_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let median_ms = times_ms[1];
    assert!(median_ms <= 450.0, "parallel median wall time {median_ms:.1} ms exceeded 450 ms ({times_ms:?})");

    // Verify --from-mir parity under ASan+UBSan+LSan as well.
    let mir_bin = compile_emit_c("tests/ffi_blocking/parallel.cm", "parallel_mir_san", true, true);
    let (mir_out, _) = run_bin(&mir_bin, true, scaled(60));
    assert_eq!(mir_out.status.code(), Some(0), "{}", report(&mir_out));
    assert_eq!(text(&mir_out.stdout), want_c, "{}", report(&mir_out));
    assert_clean_san(&mir_out);

    let interp = run(&["tests/ffi_blocking/parallel.cm"], &[], scaled(60));
    assert_eq!(interp.status.code(), Some(0), "{}", report(&interp));
    assert_eq!(text(&interp.stdout), want_interp, "{}", report(&interp));
}

#[test]
fn c2_deadline_expiry_returns_err_in_window() {
    let want_c = "deadline-err\n";

    let plain = run(&["--run-c", "tests/ffi_blocking/deadline.cm"], &[], scaled(300));
    assert_eq!(plain.status.code(), Some(0), "{}", report(&plain));
    assert_eq!(text(&plain.stdout), want_c, "{}", report(&plain));

    let san = run(
        &["--run-c", "tests/ffi_blocking/deadline.cm"],
        &[("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", "detect_leaks=1")],
        scaled(300),
    );
    assert_eq!(san.status.code(), Some(0), "{}", report(&san));
    assert_eq!(text(&san.stdout), want_c, "{}", report(&san));
    assert_clean_san(&san);

    let bin = compile_emit_c("tests/ffi_blocking/deadline.cm", "deadline_opt", false, false);
    let (out, dt) = run_bin(&bin, false, scaled(60));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert_eq!(text(&out.stdout), want_c, "{}", report(&out));
    let ms = dt.as_secs_f64() * 1000.0;
    assert!(ms >= 100.0 && ms < 350.0, "deadline expiry took {ms:.1} ms (expected [100, 350) ms)");

    let interp = run(&["tests/ffi_blocking/deadline.cm"], &[], scaled(60));
    assert_eq!(interp.status.code(), Some(0), "{}", report(&interp));
    assert_eq!(text(&interp.stdout), want_c, "{}", report(&interp));
}

#[test]
fn c2_unique_bytes_roundtrip_and_orphan_leak_free() {
    let want_c = "4096\n1\norphan-err\norphan-err\n";
    let want_interp = "4096\n0\norphan-err\norphan-err\n";

    let plain = run(&["--run-c", "tests/ffi_blocking/bytes_roundtrip.cm"], &[], scaled(300));
    assert_eq!(plain.status.code(), Some(0), "{}", report(&plain));
    assert_eq!(text(&plain.stdout), want_c, "{}", report(&plain));

    let san = run(
        &["--run-c", "tests/ffi_blocking/bytes_roundtrip.cm"],
        &[("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", "detect_leaks=1")],
        scaled(300),
    );
    assert_eq!(san.status.code(), Some(0), "{}", report(&san));
    assert_eq!(text(&san.stdout), want_c, "{}", report(&san));
    assert_clean_san(&san);

    let mir_bin = compile_emit_c("tests/ffi_blocking/bytes_roundtrip.cm", "bytes_mir_san", true, true);
    let (mir_out, _) = run_bin(&mir_bin, true, scaled(60));
    assert_eq!(mir_out.status.code(), Some(0), "{}", report(&mir_out));
    assert_eq!(text(&mir_out.stdout), want_c, "{}", report(&mir_out));
    assert_clean_san(&mir_out);

    let interp = run(&["tests/ffi_blocking/bytes_roundtrip.cm"], &[], scaled(60));
    assert_eq!(interp.status.code(), Some(0), "{}", report(&interp));
    assert_eq!(text(&interp.stdout), want_interp, "{}", report(&interp));
}

#[test]
fn c2_cancel_defers_until_job_completes_then_unwinds() {
    let want_c = "marker\nunwound 1\n";
    let want_interp = "marker\n";

    let plain = run(&["--run-c", "tests/ffi_blocking/cancel.cm"], &[], scaled(300));
    assert_eq!(plain.status.code(), Some(0), "{}", report(&plain));
    assert_eq!(text(&plain.stdout), want_c, "{}", report(&plain));

    let san = run(
        &["--run-c", "tests/ffi_blocking/cancel.cm"],
        &[("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", "detect_leaks=1")],
        scaled(300),
    );
    assert_eq!(san.status.code(), Some(0), "{}", report(&san));
    assert_eq!(text(&san.stdout), want_c, "{}", report(&san));
    assert_clean_san(&san);

    let mir_bin = compile_emit_c("tests/ffi_blocking/cancel.cm", "cancel_mir_san", true, true);
    let (mir_out, _) = run_bin(&mir_bin, true, scaled(60));
    assert_eq!(mir_out.status.code(), Some(0), "{}", report(&mir_out));
    assert_eq!(text(&mir_out.stdout), want_c, "{}", report(&mir_out));
    assert_clean_san(&mir_out);

    let interp = run(&["tests/ffi_blocking/cancel.cm"], &[], scaled(60));
    assert_eq!(interp.status.code(), Some(0), "{}", report(&interp));
    assert_eq!(text(&interp.stdout), want_interp, "{}", report(&interp));
}

#[test]
fn c3_foreign_audit_and_c4_runtime_embedding() {
    let audit = run(&["--foreign-audit", "tests/ffi_blocking/bytes_roundtrip.cm"], &[], scaled(60));
    assert_eq!(audit.status.code(), Some(0), "{}", report(&audit));
    let out = text(&audit.stdout);
    assert!(out.contains("cm_fill_ok") && out.contains("blocking=yes deadline=1000"), "{out}");
    assert!(out.contains("cm_fill_timeout") && out.contains("blocking=yes deadline=10"), "{out}");
    assert!(out.contains("usleep") && out.contains("blocking=yes deadline=5000"), "{out}");

    let ffi_audit = run(&["--foreign-audit", "tests/ffi/ffi.cm"], &[], scaled(60));
    assert_eq!(ffi_audit.status.code(), Some(0), "{}", report(&ffi_audit));
    let ffi_out = text(&ffi_audit.stdout);
    assert!(!ffi_out.contains("blocking="), "{ffi_out}");

    let dir = scratch_dir("embed_check");
    let blk_c = dir.join("blk.c");
    let non_c = dir.join("non.c");
    let r1 = run(&["--emit-c", "tests/ffi_blocking/parallel.cm", "-o", blk_c.to_str().unwrap()], &[], scaled(60));
    assert_eq!(r1.status.code(), Some(0), "{}", report(&r1));
    let r2 = run(&["--emit-c", "tests/ffi/ffi.cm", "-o", non_c.to_str().unwrap()], &[], scaled(60));
    assert_eq!(r2.status.code(), Some(0), "{}", report(&r2));
    let blk_txt = std::fs::read_to_string(&blk_c).unwrap();
    let non_txt = std::fs::read_to_string(&non_c).unwrap();
    assert!(blk_txt.contains("rt_blocking_submit"), "blocking program missing pool text");
    assert!(!non_txt.contains("rt_blocking_submit"), "non-blocking program contains pool text");

    // Verify --emit-c-split with blocking runtime compiles and runs cleanly under ASan+UBSan+LSan.
    let split_dir = scratch_dir("split_san");
    let split_out = run(
        &[
            "--emit-c-split",
            "tests/ffi_blocking/bytes_roundtrip.cm",
            "--out-dir",
            split_dir.to_str().unwrap(),
            "--chunk-fns",
            "1",
        ],
        &[],
        scaled(60),
    );
    assert_eq!(split_out.status.code(), Some(0), "emit-c-split failed:\n{}", report(&split_out));
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("repo root");
    let fill_c = root.join("prototype/tests/ffi_blocking/cm_fill.c");
    let mut c_files: Vec<PathBuf> = std::fs::read_dir(&split_dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("c"))
        .collect();
    c_files.sort();
    let split_bin = split_dir.join("split_prog");
    let mut cc = Command::new("cc");
    cc.args(SAN_FLAGS.split_whitespace())
        .arg("-I")
        .arg(&split_dir)
        .arg("-o")
        .arg(&split_bin)
        .args(&c_files)
        .arg(&fill_c)
        .arg("-pthread");
    let cc_out = output_within(&mut cc, scaled(120), "cc split ffi_blocking").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(cc_out.status.code(), Some(0), "cc split failed:\n{}", report(&cc_out));
    let (s_out, _) = run_bin(&split_bin, true, scaled(60));
    assert_eq!(s_out.status.code(), Some(0), "{}", report(&s_out));
    assert_eq!(text(&s_out.stdout), "4096\n1\norphan-err\norphan-err\n", "{}", report(&s_out));
    assert_clean_san(&s_out);
}
