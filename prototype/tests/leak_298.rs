//! Lane 298 leak checks (DECISIONS 117.298, check C3): the leak_290.rs method at n=200 and n=400.
//!
//! The C backend frees, drops or owns the value of an expression only when it does not yield a borrow, and a tag test reads
//! a field or borrowed scrutinee in place. Each program `tests/programs/leak298_*.cm` runs one shape in a loop: nine fresh
//! temporaries that must still be freed (01 to 09), the call-argument shapes of G1 (10 to 13), the `discard` of G4 (14), the
//! tag tests of G2 (15, and 16 whose scrutinee mixes a field arm and a fresh arm) and the `Cell` `get` of G3 (17). Each is
//! emitted as C, built with `gcc -O2 -Wall -Werror`, run with `CAIMAN_STATS=1`, and must exit 0 with equal live blocks at
//! exit for the two counts (a freed borrow aborts with a glibc double free or underflows `live`).
//!
//! Generated files go to `scratch/leak_298/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_298");
    fs::create_dir_all(&dir).expect("create scratch/leak_298");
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
    assert!(out.status.success(), "{name} at n={n} failed: {}", String::from_utf8_lossy(&out.stderr));
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    (String::from_utf8_lossy(&out.stdout).to_string(), live.parse().expect("live is a number"))
}

fn check(program: &str) {
    let src = repo_prototype().join("tests/programs").join(format!("{program}.cm"));
    let (out_small, live_small) = run(&src, program, 200);
    let (out_large, live_large) = run(&src, program, 400);
    eprintln!("{program}: n=200 live={live_small}; n=400 live={live_large}");
    assert_ne!(out_small, out_large, "the two runs must differ in their count (the program ran with the new count)");
    assert_eq!(live_small, live_large, "{program}: live blocks grew with the iteration count (n=200: {live_small}, n=400: {live_large})");
}

#[test]
fn a_fresh_bytes_temporary_passed_to_a_borrow_parameter_is_freed() {
    check("leak298_01_fresh_peek");
}

#[test]
fn a_fresh_bytes_temporary_passed_to_a_builtin_is_freed() {
    check("leak298_02_fresh_bytes_len");
}

#[test]
fn a_fresh_unique_struct_passed_to_a_borrow_parameter_is_freed() {
    check("leak298_03_fresh_size");
}

#[test]
fn a_fresh_result_passed_to_a_borrow_parameter_is_freed() {
    check("leak298_04_fresh_has");
}

#[test]
fn a_let_of_a_fresh_result_is_freed() {
    check("leak298_05_fresh_let_has");
}

#[test]
fn a_discarded_fresh_result_is_freed() {
    check("leak298_06_fresh_discard_res");
}

#[test]
fn a_discarded_fresh_unique_struct_is_freed() {
    check("leak298_07_fresh_discard_r2");
}

#[test]
fn a_tag_test_on_a_fresh_result_frees_it() {
    check("leak298_08_fresh_tag_test");
}

#[test]
fn a_tag_test_on_fresh_match_arms_frees_them() {
    check("leak298_09_fresh_mixed_arms");
}

#[test]
fn a_borrow_call_passed_to_a_borrow_parameter_frees_nothing() {
    check("leak298_10_g1_peek_head");
}

#[test]
fn a_borrow_call_passed_to_a_builtin_frees_nothing() {
    check("leak298_11_g1_bytes_len_head");
}

#[test]
fn a_borrow_call_of_a_unique_struct_frees_nothing() {
    check("leak298_12_g1_size_lendf");
}

#[test]
fn a_borrow_call_of_a_result_frees_nothing() {
    check("leak298_13_g1_has_idr");
}

#[test]
fn a_discarded_borrow_call_drops_nothing() {
    check("leak298_14_g4_discard_idr");
}

#[test]
fn a_tag_test_on_a_field_frees_nothing_of_its_owner() {
    check("leak298_15_g2_field_tag_test");
}

#[test]
fn a_tag_test_on_a_mixed_scrutinee_frees_only_the_fresh_arm() {
    check("leak298_16_g2_mixed_tag_test");
}

#[test]
fn a_cell_get_frees_nothing_of_the_cell() {
    check("leak298_17_g3_cell_get");
}

#[test]
fn a_let_of_a_block_yielding_its_own_borrow_frees_nothing() {
    check("leak298_18_block_local_let");
}

#[test]
fn a_discarded_block_yielding_its_own_borrow_drops_nothing() {
    check("leak298_19_block_local_discard");
}
