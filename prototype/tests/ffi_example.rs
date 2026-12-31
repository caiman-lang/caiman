//! Lane 302 (check C4; DECISIONS 117.302 D5): the example package `examples/ffi_libm/` (libm bound through `@foreign`, each
//! function with a stand-in). `--run-c` prints `main.expected` and is clean under ASan and UBSan (with leak detection), the
//! interpreter runs the stand-ins to the same bytes, `caiman-proto test` passes on both engines, and the language guide
//! quotes every file of the example verbatim. Each `--run-c` run writes its files to `prototype/scratch/run_c/<pid>/` (git-ignored;
//! its own folder, removed when the run ends; the two C runs happen in one test, one after the other).

mod common;

use common::{output_within, scaled};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const FILES: [&str; 3] = ["caiman.toml", "main.cm", "main.expected"];

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().expect("the repository root").to_path_buf()
}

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

fn expected() -> String {
    std::fs::read_to_string(repo().join("examples/ffi_libm/main.expected")).expect("examples/ffi_libm/main.expected")
}

/// `--run-c` calls libm and prints the expected bytes; the same build under ASan and UBSan with leak detection prints them
/// again and reports nothing.
#[test]
fn run_c_matches_expected_and_is_clean_under_asan_and_ubsan() {
    let plain = run(&["--run-c", "../examples/ffi_libm/main.cm"], &[], scaled(300));
    assert_eq!(plain.status.code(), Some(0), "{}", report(&plain));
    assert_eq!(text(&plain.stdout), expected(), "{}", report(&plain));

    let flags = "-O1 -g -fsanitize=address,undefined -fno-omit-frame-pointer";
    let san = run(&["--run-c", "../examples/ffi_libm/main.cm"], &[("CAIMAN_CFLAGS", flags), ("ASAN_OPTIONS", "detect_leaks=1")], scaled(300));
    assert_eq!(san.status.code(), Some(0), "{}", report(&san));
    assert_eq!(text(&san.stdout), expected(), "{}", report(&san));
    let err = text(&san.stderr);
    for marker in ["AddressSanitizer", "LeakSanitizer", "runtime error:", "UndefinedBehaviorSanitizer"] {
        assert!(!err.contains(marker), "the sanitized run reports `{marker}`\n{}", report(&san));
    }
}

/// The interpreter runs the stand-in bodies and prints the same bytes as the C build that calls libm.
#[test]
fn interpreter_runs_the_stand_ins_to_the_same_bytes() {
    let out = run(&["../examples/ffi_libm/main.cm"], &[], scaled(60));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert_eq!(text(&out.stdout), expected(), "{}", report(&out));
}

/// `caiman-proto test` runs the example's tests and example rows on the interpreter and in C (libm linked by the manifest).
#[test]
fn caiman_test_passes_on_both_engines() {
    let out = run(&["test", "../examples/ffi_libm/main.cm"], &[], scaled(300));
    let so = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert!(so.contains("test result: ok. 7 passed; 0 failed; 0 todo; 0 errors; 0 engine diffs; 7 units, engines interp+c"), "{}", report(&out));
    assert!(!so.contains("did not run this unit"), "{}", report(&out));
}

/// The audit lists the two declarations, both with a stand-in.
#[test]
fn foreign_audit_lists_exp_and_ln() {
    let out = run(&["--foreign-audit", "../examples/ffi_libm/main.cm"], &[], scaled(60));
    let so = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert!(so.contains("foreign: ffi_libm exp lib=Libm symbol=exp header=math.h stand-in=yes"), "{}", report(&out));
    assert!(so.contains("foreign: ffi_libm ln lib=Libm symbol=log header=math.h stand-in=yes"), "{}", report(&out));
    assert!(so.ends_with("foreign: 2 declarations, 0 without stand-in\n"), "{}", report(&out));
}

/// The guide quotes every file of the example verbatim (the shape of section 15: the path in backticks, then a fence).
#[test]
fn guide_quotes_every_file_verbatim() {
    let guide = std::fs::read_to_string(repo().join("docs/spec/LANGUAGE_GUIDE.md")).expect("docs/spec/LANGUAGE_GUIDE.md");
    for f in FILES {
        let body = std::fs::read_to_string(repo().join("examples/ffi_libm").join(f)).unwrap_or_else(|e| panic!("{f}: {e}"));
        let quote = format!("`examples/ffi_libm/{f}`\n\n```\n{body}```");
        assert!(guide.contains(&quote), "LANGUAGE_GUIDE.md does not quote examples/ffi_libm/{f} verbatim");
    }
}
