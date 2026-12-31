//! Lane 290 leak checks (BACKLOG B-806, check C2): the leak_133.rs method at n=200 and n=400.
//!
//! A `let` bound to a field read of a value someone else owns is a borrow in C (R-OWN-11): it frees nothing, so the
//! owner frees its buffer once. Each program `tests/programs/leak290_*.cm` makes a fresh 64-byte owner per iteration
//! and binds a field of it: a local (b806_r01), a borrow parameter (r05), a unique parameter (r06), a unique struct
//! field (r14), `borrow self` (r24) and a `borrow` call (r25). The seventh binds a field of an owned call result (g1):
//! nothing else owns that buffer, so the binding keeps it and frees it. Each is emitted as C, built with
//! `gcc -O2 -Wall -Werror`, run with `CAIMAN_STATS=1`, and the live blocks at exit must be equal for the two counts.
//!
//! Generated files go to `scratch/leak_290/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_290");
    fs::create_dir_all(&dir).expect("create scratch/leak_290");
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
fn field_let_of_a_local_frees_nothing() {
    check("leak290_1_local");
}

#[test]
fn field_let_of_a_borrow_parameter_frees_nothing() {
    check("leak290_2_borrow_parameter");
}

#[test]
fn field_let_of_a_unique_parameter_frees_nothing() {
    check("leak290_3_unique_parameter");
}

#[test]
fn unique_struct_field_let_frees_nothing() {
    check("leak290_4_unique_struct_field");
}

#[test]
fn field_let_of_borrow_self_frees_nothing() {
    check("leak290_5_borrow_self");
}

#[test]
fn field_let_of_a_borrow_call_frees_nothing() {
    check("leak290_6_borrow_call");
}

#[test]
fn field_let_of_an_owned_call_result_is_freed_by_the_binding() {
    check("leak290_7_owned_call_result");
}
