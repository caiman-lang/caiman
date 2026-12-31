//! Lane 299 (A2, B-095; A3, B-087) leak check: a `var` that holds a unique record frees the buffer of the old record on a whole
//! reassignment, a field assignment and at scope exit. LeakSanitizer cannot see this (the runtime keeps every block
//! reachable), so the live-block count at exit is compared for two loop counts.
//!
//! Each program in `tests/std/` is emitted as C, built with
//! `gcc -O2 -Wall -Werror`, and run with `CAIMAN_STATS=1`. The loop count is the literal `let n = 200;` in the program;
//! the test runs it again with a second count and asserts that the live-block count at exit is the same for both. Before
//! lane 299 the old record of every whole reassignment leaked, so live blocks grew with n.
//!
//! Generated files go to `scratch/leak_299/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_299");
    fs::create_dir_all(&dir).expect("create scratch/leak_299");
    dir
}

/// Runs the program at `src` with its loop count set to `n`; returns its stdout and the live blocks at exit.
fn run(src: &Path, name: &str, n: u32) -> (String, u64) {
    let text = fs::read_to_string(src).expect("read the program");
    assert!(text.contains(COUNT_LINE), "{} has no `{}` line to set the count", src.display(), COUNT_LINE);
    let dir = scratch();
    let prog = dir.join(format!("{name}_{n}.cm"));
    fs::write(&prog, text.replace(COUNT_LINE, &format!("let n = {};", n))).expect("write the program");
    let c = dir.join(format!("{name}_{n}.c"));
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(format!("{name}_{n}"));
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    assert!(out.status.success(), "program failed: {}", String::from_utf8_lossy(&out.stderr));
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    (String::from_utf8_lossy(&out.stdout).to_string(), live.parse().expect("live is a number"))
}

fn check(program: &str, small: u32, large: u32) {
    let src = repo_prototype().join("tests/std").join(format!("{program}.cm"));
    let (out_small, live_small) = run(&src, program, small);
    let (out_large, live_large) = run(&src, program, large);
    eprintln!("{program}: n={small} live={live_small}; n={large} live={live_large}");
    assert_ne!(out_small, out_large, "the two runs must differ in their count (the program ran with the new count)");
    assert_eq!(
        live_small, live_large,
        "{program}: live blocks grew with the iteration count (n={small}: {live_small}, n={large}: {live_large})"
    );
}

#[test]
fn var299_whole_reassignment_of_a_record_does_not_leak() {
    check("std299_var_01_ok_loop_reassign", 200, 2000);
}

#[test]
fn var299_field_assignment_of_a_record_does_not_leak() {
    check("std299_var_04_ok_field_assign_frees_old", 200, 2000);
}

#[test]
fn uenum299_dropped_unmatched_variants_do_not_leak() {
    check("std299_uenum_02_ok_dropped_unmatched", 200, 2000);
}

#[test]
fn uenum299_variants_moved_through_a_loop_do_not_leak() {
    check("std299_uenum_04_ok_loop_of_200", 200, 2000);
}

#[test]
fn opt299_some_dropped_unmatched_does_not_leak() {
    check("std299_opt_07_ok_loop_some_dropped", 200, 2000);
}

#[test]
fn opt299_some_vec_dropped_unmatched_does_not_leak() {
    check("std299_opt_08_ok_loop_some_vec_dropped", 200, 2000);
}

#[test]
fn opt299_some_matched_in_a_loop_does_not_leak() {
    check("std299_opt_09_ok_loop_some_matched", 200, 2000);
}
