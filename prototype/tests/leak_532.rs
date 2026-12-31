//! Lane 532 live-block checks (check C3): the leak_318.rs method at n=200 and n=400, built with diff_c's flags.
//!
//! The C of a node field take-out (`{ c.more }`, `return c.more;`, an inner `return`, the `?` shape of lane 494 FINDING 2) must build
//! under `-DRT_FRAME_POISON -fsanitize=undefined,address -Wall -Werror` at -O0 and at -O2 (B-893) and must not change what is freed.
//! Each program `tests/programs/leak532_*.cm` runs one shape in a loop. Each is emitted as C, built at both levels, run with
//! `CAIMAN_TRACE=on`, `CAIMAN_STATS=1` and `ASAN_OPTIONS=detect_leaks=1`, and must exit 0, print the interpreter's line for the count,
//! write no sanitizer report, and leave equal live blocks at exit for the two counts and the two levels.
//!
//! Generated files go to `scratch/leak_532/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const FLAGS: [&str; 5] = ["-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-Wall", "-Werror", "-lm"];

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_532");
    fs::create_dir_all(&dir).expect("create scratch/leak_532");
    dir
}

/// Runs the program at `src` with its loop count set to `n`, built at `opt`; returns its stdout and the live blocks at exit.
fn run(src: &Path, name: &str, n: u32, opt: &str) -> (String, u64) {
    let text = fs::read_to_string(src).expect("read the program");
    assert!(text.contains(COUNT_LINE), "{} has no `{}` line to set the count", src.display(), COUNT_LINE);
    let dir = scratch();
    let tag = format!("{name}_{n}{opt}");
    let prog = dir.join(format!("{tag}.cm"));
    fs::write(&prog, text.replace(COUNT_LINE, &format!("let n = {};", n))).expect("write the program");
    let c = dir.join(format!("{tag}.c"));
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(&tag);
    let cc = Command::new("gcc").arg(opt).args(FLAGS).arg("-o").arg(&bin).arg(&c).output().expect("run gcc");
    assert!(cc.status.success(), "{name} gcc {opt} failed: {}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin)
        .env("CAIMAN_TRACE", "on")
        .env("CAIMAN_STATS", "1")
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .output()
        .expect("run the program");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(out.status.success(), "{name} at n={n} {opt} failed: {stderr}");
    assert!(!stderr.contains("runtime error") && !stderr.contains("Sanitizer"), "{name} at n={n} {opt}: a sanitizer report: {stderr}");
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    let _ = fs::remove_file(&bin);
    (String::from_utf8_lossy(&out.stdout).to_string(), live.parse().expect("live is a number"))
}

/// `expected` is the interpreter's line at n=200 and at n=400.
fn check(program: &str, expected: [&str; 2]) {
    let src = repo_prototype().join("tests/programs").join(format!("{program}.cm"));
    let mut lives = Vec::new();
    for (n, want) in [(200, expected[0]), (400, expected[1])] {
        for opt in ["-O0", "-O2"] {
            let (out, live) = run(&src, program, n, opt);
            // A program with `Suspend` prints a trace line per step with CAIMAN_TRACE=on (`step 402: riverflow 0 prints: 900`): only
            // the program's own lines are compared.
            let own: Vec<&str> = out
                .lines()
                .filter_map(|l| if l.starts_with("step ") { l.split(" prints: ").nth(1) } else if l.starts_with("trace:") { None } else { Some(l) })
                .collect();
            assert_eq!(own.join("\n"), want, "{program} at n={n} {opt}: the output differs from the interpreter's");
            lives.push((n, opt, live));
        }
    }
    eprintln!("{program}: live blocks (n, level, live) {lives:?}");
    let first = lives[0].2;
    assert!(lives.iter().all(|l| l.2 == first), "{program}: live blocks differ between counts or levels: {lives:?}");
}

#[test]
fn live_tail_form_of_a_node_field_take_out() {
    check("leak532_01_tail_form", ["900", "1800"]);
}

#[test]
fn live_return_form_of_a_node_field_take_out() {
    check("leak532_02_return_form", ["900", "1800"]);
}

#[test]
fn live_try_field_take_out_of_a_let() {
    check("leak532_03_try_field", ["1500", "3000"]);
}

#[test]
fn live_inner_return_of_a_node_field_take_out() {
    check("leak532_04_inner_return", ["400", "800"]);
}

#[test]
fn live_return_form_after_a_yield_pin() {
    check("leak532_05_pin_return_after_yield", ["900", "1800"]);
}
