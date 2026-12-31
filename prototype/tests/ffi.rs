//! Lane 221 (DECISIONS 116.183, FFI stage F1; checks C1, C3, C5): the `@foreign` test package `tests/ffi/` (libz, libm and
//! a libc shim), run through the binary. C1: `--run-c` prints the three lines and is clean under ASan and UBSan, and the
//! interpreter runs the stand-ins and stops at the body-less function. C3: a declaration that does not match its library's
//! header fails in cc, and a manifest section without `header` is rejected. C5: the default package may not declare a
//! foreign function (E1502). Generated files go to `scratch/ffi_tests/` at the repository root (git-ignored).

mod common;

use common::{output_within, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const TWO_LINES: &str = "3421780262\ncos ok\n";
const THREE_LINES: &str = "3421780262\ncos ok\n16\n";

/// Runs the binary from `prototype/` with `args` and the extra environment, and waits at most `limit` for it.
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

/// The exit code, stdout and stderr of a run, for an assertion message.
fn report(out: &Output) -> String {
    format!("exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}", out.status.code(), text(&out.stdout), text(&out.stderr))
}

/// `scratch/ffi_tests/` at the repository root (the parent of the crate root `prototype/`).
fn scratch_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("the repository root").join("scratch").join("ffi_tests")
}

/// `scratch/ffi_tests/<name>`, emptied first, so a rerun starts from a clean directory.
fn fresh_dir(name: &str) -> PathBuf {
    let dir = scratch_root().join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("cannot create {}: {e}", dir.display()));
    dir
}

/// Writes `contents` to `path`, creating its directory first.
fn write_file(path: &Path, contents: &str) {
    let dir = path.parent().expect("a file path has a parent directory");
    std::fs::create_dir_all(dir).unwrap_or_else(|e| panic!("cannot create {}: {e}", dir.display()));
    std::fs::write(path, contents).unwrap_or_else(|e| panic!("cannot write {}: {e}", path.display()));
}

/// C1: `--run-c` prints the three lines, and the same program built with ASan and UBSan (`CAIMAN_CFLAGS`) prints the same
/// and reports nothing. Each run writes to its own folder, `prototype/scratch/run_c/<pid>/`; the two runs go one after the other in this test.
#[test]
fn c1_run_c_prints_the_three_lines_and_is_clean_under_asan_and_ubsan() {
    let plain = run(&["--run-c", "tests/ffi/ffi.cm"], &[], scaled(300));
    assert_eq!(plain.status.code(), Some(0), "{}", report(&plain));
    assert_eq!(text(&plain.stdout), THREE_LINES, "{}", report(&plain));

    let flags = "-O1 -g -fsanitize=address,undefined -fno-omit-frame-pointer";
    let san = run(&["--run-c", "tests/ffi/ffi.cm"], &[("CAIMAN_CFLAGS", flags)], scaled(300));
    assert_eq!(san.status.code(), Some(0), "{}", report(&san));
    assert_eq!(text(&san.stdout), THREE_LINES, "{}", report(&san));
    let err = text(&san.stderr);
    for marker in ["AddressSanitizer", "LeakSanitizer", "runtime error:", "UndefinedBehaviorSanitizer"] {
        assert!(!err.contains(marker), "the sanitized run reports `{marker}`\n{}", report(&san));
    }
}

/// C1: the interpreter runs the stand-ins of `crc32_z` and `cos` (the variant without the getrandom call).
#[test]
fn c1_interpreter_runs_the_stand_ins() {
    let out = run(&["tests/ffi/ffi_stand_in.cm"], &[], scaled(60));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert_eq!(text(&out.stdout), TWO_LINES, "{}", report(&out));
}

/// C1: the interpreter stops at `getrandom`, which has no stand-in body: the two lines before it print, the stop message
/// names the function, and the exit status is 1.
#[test]
fn c1_interpreter_stops_at_a_foreign_function_without_stand_in() {
    let out = run(&["tests/ffi/ffi.cm"], &[], scaled(60));
    assert_eq!(out.status.code(), Some(1), "{}", report(&out));
    assert_eq!(text(&out.stdout), TWO_LINES, "{}", report(&out));
    let stop = "foreign function `getrandom` has no stand-in body; run it with --run-c";
    assert!(text(&out.stderr).contains(stop), "{}", report(&out));
}

/// C3: a `@foreign` declaration that does not match its library's header fails in cc, and the compiler's own line names
/// the function. `cos` declared with `Int` conflicts with the `double cos(double)` of math.h.
#[test]
fn c3_header_check_rejects_a_mismatched_prototype() {
    let dir = fresh_dir("bad_cos");
    let pkg = dir.join("pkg");
    write_file(
        &pkg.join("caiman.toml"),
        r#"package = "bad_cos"
layer = 2
[foreign.Libm]
link = "m"
header = "math.h"
"#,
    );
    let file = pkg.join("bad_cos.cm");
    write_file(
        &file,
        r#"@foreign(lib: Libm, reason: "pure")
fn cos(x: Int): Int with Foreign[Libm];
fn main() with Foreign[Libm] { print(cos(1)); }
"#,
    );
    let out = run(&["--run-c", file.to_str().expect("a UTF-8 path")], &[], scaled(300));
    let err = text(&out.stderr);
    assert!(!out.status.success(), "{}", report(&out));
    assert!(err.contains("conflicting types"), "{}", report(&out));
    assert!(err.contains("`cos`"), "{}", report(&out));
}

/// C3: a `[foreign.X]` section without `header` is rejected, and the message names the section and the missing key.
#[test]
fn c3_manifest_section_without_header_is_rejected() {
    let dir = fresh_dir("no_header");
    let pkg = dir.join("pkg");
    write_file(
        &pkg.join("caiman.toml"),
        r#"package = "no_header"
layer = 2
[foreign.Libm]
link = "m"
"#,
    );
    let file = pkg.join("no_header.cm");
    write_file(
        &file,
        r#"@foreign(lib: Libm, reason: "pure")
fn cos(x: Float): Float with Foreign[Libm];
fn main() with Foreign[Libm] { print(cos(0.0)); }
"#,
    );
    let out = run(&[file.to_str().expect("a UTF-8 path")], &[], scaled(60));
    let err = text(&out.stderr);
    assert!(!out.status.success(), "{}", report(&out));
    assert!(err.contains("[foreign.Libm]") && err.contains("header"), "{}", report(&out));
}

/// C5 (E1502): the default package, a file with no `caiman.toml` above it, may not declare a foreign function.
#[test]
fn e1502_default_package_cannot_declare_foreign_functions() {
    let dir = fresh_dir("default_pkg");
    let file = dir.join("default_pkg.cm");
    write_file(
        &file,
        r#"@foreign(lib: Libm, reason: "pure")
fn cos(x: Float): Float with Foreign[Libm];
fn main() with Foreign[Libm] { print(cos(0.0)); }
"#,
    );
    let out = run(&[file.to_str().expect("a UTF-8 path")], &[], scaled(60));
    let err = text(&out.stderr);
    assert!(!out.status.success(), "{}", report(&out));
    assert!(err.contains("E1502") && err.contains("default package"), "{}", report(&out));
}

/// Lane 221 (DECISIONS 116.183): the allocation profile walked a `@foreign` stand-in body, whose sites the C build never emits.
#[test]
fn alloc_profile_build_skips_a_foreign_stand_in_body() {
    let dir = fresh_dir("alloc_profile");
    let pkg = dir.join("pkg");
    write_file(
        &pkg.join("caiman.toml"),
        r#"package = "ap"
layer = 2
[foreign.Libm]
link = "m"
header = "math.h"
"#,
    );
    let file = pkg.join("ap.cm");
    write_file(
        &file,
        r#"@foreign(lib: Libm, reason: "pure")
fn cos(x: Float): Float with Foreign[Libm] {
    let tmp = bytes_new(8);
    print(bytes_len(tmp));
    x
}
fn main() with Foreign[Libm] {
    print(cos(0.0));
}
"#,
    );
    let c_file = dir.join("ap.c");
    let c_path = c_file.to_str().expect("a UTF-8 path");
    let src = file.to_str().expect("a UTF-8 path");
    let out = run(&["--emit-c", "--alloc-profile", src, "-o", c_path], &[], scaled(120));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    let c = std::fs::read_to_string(&c_file).unwrap_or_else(|e| panic!("cannot read {}: {e}", c_file.display()));
    assert!(c.contains("cos("), "{}", report(&out));
}
