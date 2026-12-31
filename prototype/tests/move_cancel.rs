//! Lane 038: a cancelled riverflow frees every Bytes it owns through a `Result` (a bound payload, an unbound one, a
//! named Result across a suspension, a Result parameter, a catch-all arm). The growth view: live blocks at exit
//! must equal the same program without Bytes, at 200 and at 2000 cancelled workers.
//!
//! Generated files go to `scratch/move_cancel/` (git-ignored).

use std::fs;
use std::path::PathBuf;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn live_blocks(src: &PathBuf, name: &str, n: u32) -> u64 {
    let dir = root().join("../scratch/move_cancel");
    fs::create_dir_all(&dir).unwrap();
    let text = fs::read_to_string(src).unwrap().replace("let n = 200;", &format!("let n = {};", n));
    let prog = dir.join(format!("{name}_{n}.cm"));
    fs::write(&prog, text).unwrap();
    let c = dir.join(format!("{name}_{n}.c"));
    let emit = Command::new(BIN).arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().unwrap();
    assert!(emit.status.success(), "{}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(format!("{name}_{n}"));
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().unwrap();
    assert!(cc.status.success(), "{}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin).env("CAIMAN_STATS", "1").output().unwrap();
    assert!(out.status.success());
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    let line = err.lines().find(|l| l.starts_with("stats:")).unwrap();
    line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).unwrap().parse().unwrap()
}

fn assert_no_growth(program: &str, name: &str) {
    let dir = root().join("tests/programs");
    for n in [200, 2000] {
        let with = live_blocks(&dir.join(program), name, n);
        let base = live_blocks(&dir.join("cancel_bytes_0_ok_baseline_no_bytes.cm"), &format!("base_{name}"), n);
        assert_eq!(with, base, "n={n}: {program} leaked blocks when its riverflow was cancelled");
    }
}

#[test]
fn a_bound_payload_is_freed_on_cancel() {
    assert_no_growth("mv38_5_ok_cancel_with_a_bound_payload.cm", "bound");
}

#[test]
fn an_unbound_payload_is_freed_on_cancel() {
    assert_no_growth("mv38_10_ok_cancel_unbound_payload_in_an_arm.cm", "unbound");
}

#[test]
fn a_named_result_across_a_suspension_is_freed_on_cancel() {
    assert_no_growth("mv38_11_ok_cancel_named_result_across_a_suspension.cm", "named");
}

#[test]
fn a_catch_all_arm_frees_the_payload_on_cancel() {
    assert_no_growth("mv38_12_ok_cancel_catch_all_arm.cm", "catchall");
}

#[test]
fn a_result_parameter_is_freed_on_cancel() {
    assert_no_growth("mv38_14_ok_cancel_result_parameter.cm", "param");
}

/// The runtime's own blocks (tasks, channels) grew with the worker count (one channel left per pass), so the tests above compare against
/// them. Lane 492 frees that channel when its last hold is gone (the `let` of `main` and the worker's spawn argument), so the baseline
/// no longer grows: the tests above compare against a flat figure, and this one holds the two sizes equal.
#[test]
fn the_baseline_grows_with_the_worker_count_only() {
    let dir = root().join("tests/programs");
    let a = live_blocks(&dir.join("cancel_bytes_0_ok_baseline_no_bytes.cm"), "base_a", 200);
    let b = live_blocks(&dir.join("cancel_bytes_0_ok_baseline_no_bytes.cm"), "base_b", 2000);
    assert_eq!(a, b, "{a} {b}");
}

/// A loop with no riverflows: dropped, passed, returned and discarded Results free their Bytes once, so the live
/// blocks at exit do not depend on the iteration count.
fn assert_flat(program: &str, name: &str) {
    let dir = root().join("tests/programs");
    let a = live_blocks(&dir.join(program), name, 200);
    let b = live_blocks(&dir.join(program), name, 2000);
    assert_eq!(a, b, "{program}: live blocks grow with the loop count ({a} at 200, {b} at 2000)");
}

#[test]
fn dropped_and_discarded_results_are_freed_once() {
    assert_flat("mv38_17_ok_dropped_results_are_freed_once.cm", "dropped");
}

#[test]
fn a_failed_question_mark_inside_an_arm_frees_the_payload() {
    assert_flat("mv38_15_ok_question_mark_exit_inside_an_arm.cm", "qm");
}
