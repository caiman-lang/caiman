//! F25 leak check (FINDINGS F25; DECISIONS.md, B2): a Bytes binding moved on one path only, and a Bytes var reassigned
//! from the result of a function that returns its unique parameter, must free every buffer on every path.
//!
//! Each program in `tests/programs/` (f25_one_path.cm, f25_reassign_after_move.cm, f25_outer_reassign.cm) is emitted as C, built with
//! `gcc -O2 -Wall -Werror`, and run with `CAIMAN_STATS=1`. The loop count is the literal `let n = 200;` in the program;
//! the test runs it again with a second count and asserts that the live-block count at exit is the same for both. Before
//! the fix, the buffer of every iteration that moved its name leaked (or was freed twice), so live blocks grew with n.
//!
//! Generated files go to `scratch/leak_f25/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_f25");
    fs::create_dir_all(&dir).expect("create scratch/leak_f25");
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
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    assert!(out.status.success(), "program failed: {}", String::from_utf8_lossy(&out.stderr));
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    (String::from_utf8_lossy(&out.stdout).to_string(), live.parse().expect("live is a number"))
}

fn check(program: &str, small: u32, large: u32) {
    let src = repo_prototype().join("tests/programs").join(format!("{program}.cm"));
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
fn f25_moved_on_one_path_does_not_leak() {
    check("f25_one_path", 200, 2000);
}

#[test]
fn f25_reassign_after_move_does_not_leak() {
    check("f25_reassign_after_move", 200, 2000);
}

#[test]
fn f25_outer_var_moved_and_reassigned_does_not_leak() {
    check("f25_outer_reassign", 200, 2000);
}

/// Lane 010 step 4: field assignment of a Bytes frees the old buffer.
#[test]
fn bytes_field_assignment_frees_the_old_buffer() {
    check("field_bytes_1_ok_assign_frees_old", 200, 2000);
}

/// Lane 010 step 5: a cancelled riverflow frees the Bytes its frames own. Tasks and channels of cancelled riverflows are
/// released only at exit (a runtime hole, not Bytes), so the live count is compared with the same program without Bytes.
#[test]
fn cancellation_unwind_frees_owned_bytes() {
    let dir = repo_prototype().join("tests/programs");
    for n in [200, 2000] {
        let (_, with_bytes) = run(&dir.join("cancel_bytes_1_ok_unwind_frees_owned.cm"), "cancel_bytes_1_ok_unwind_frees_owned", n);
        let (_, baseline) = run(&dir.join("cancel_bytes_0_ok_baseline_no_bytes.cm"), "cancel_bytes_0_ok_baseline_no_bytes", n);
        eprintln!("cancel n={n}: with Bytes live={with_bytes}, baseline live={baseline}");
        assert_eq!(with_bytes, baseline, "n={n}: cancelled riverflows leaked Bytes buffers");
    }
}

/// Lane 129 (B-653, U3): a lowered `unique dyn` whose implementor holds a Bytes frees it at the end of its scope when it is
/// only borrowed, matched with `_`, or dropped by a registry's `None` arm (20 and 200 iterations give the same live count).
#[test]
fn unique_dyn_only_borrowed_does_not_leak() {
    check("dyn_leak_1_ok_borrow_only", 20, 200);
}

#[test]
fn unique_dyn_matched_with_a_wildcard_does_not_leak() {
    check("dyn_leak_2_ok_wildcard_match", 20, 200);
}

#[test]
fn unique_dyn_dropped_by_a_registry_none_arm_does_not_leak() {
    check("dyn_leak_3_ok_registry_none", 20, 200);
}
