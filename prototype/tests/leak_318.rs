//! Lane 318 leak checks (check C3): the leak_298.rs method at n=200 and n=400.
//!
//! A block, `if` or `match` tail that names a lane 120 node field empties the field only where its value is consumed (D1).
//! Each program `tests/programs/leak318_*.cm` runs one shape in a loop: consumed tails (01), tails only read and then
//! consumed (02), a consuming position inside a read position (03) and a node bound inside the scrutinee of a tag test (04). Each is emitted as C, built with
//! `gcc -O2 -Wall -Werror`, run with `CAIMAN_STATS=1`, and must exit 0 with equal live blocks at exit for the two counts.
//!
//! Generated files go to `scratch/leak_318/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_318");
    fs::create_dir_all(&dir).expect("create scratch/leak_318");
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
fn consumed_block_let_and_match_tails_free_the_field_once() {
    check("leak318_01_consumed_tails");
}

#[test]
fn read_tails_leave_the_field_for_its_later_take_out() {
    check("leak318_02_read_tails");
}

#[test]
fn a_consuming_position_inside_a_read_position_still_empties_the_field() {
    check("leak318_03_consumed_inside_read");
}

#[test]
fn a_node_bound_inside_a_tag_test_scrutinee_is_still_taken_out() {
    check("leak318_04_block_local_scrutinee");
}
