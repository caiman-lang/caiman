//! Lane 494 leak and sanitizer checks (lane 490a FINDING 1, lane 490 FINDING 6): the leak_471.rs method at n=200 and n=400, with a control.
//!
//! A `let` of a field of the `Ok` payload that `?` yields from a call returning a plain-record `Result`
//! (`let t = mkq(n)?.buf;`) owns the field; the checker types the binding a borrow, so a copy `let c = t;` is allowed and the next
//! read of `t` must still see the buffer (`copy_`). Each loop program `tests/programs/leak494_*.cm` is emitted as C, built with
//! `gcc -O2 -Wall -Werror`, run with `CAIMAN_STATS=1`, and its live blocks at exit must be equal for the two counts and equal to its
//! control's (`live_`, and `owned_` for the shapes that keep their answer). The sanitizer functions build the C of the `c494_*` and
//! `leak494_*` programs with `-fsanitize=address,undefined` at `-O0` and `-O2`, run it with leak detection, and compare stdout with the
//! interpreter's: no report, no difference.
//!
//! Generated files go to `scratch/leak_494/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_494");
    fs::create_dir_all(&dir).expect("create scratch/leak_494");
    dir
}

fn program(name: &str) -> PathBuf {
    repo_prototype().join("tests/programs").join(format!("{name}.cm"))
}

/// Runs the program at `src` with its loop count set to `n`; returns its stdout and the live blocks at exit.
/// `tag` is the calling test's name: every generated file name carries it, so two tests that run the same program (a shared control)
/// never write or run the same file in parallel (443a B1 and B4: one gcc read a half-written C file, one run hit "Text file busy").
fn run(src: &Path, tag: &str, name: &str, n: u32) -> (String, u64) {
    let text = fs::read_to_string(src).expect("read the program");
    assert!(text.contains(COUNT_LINE), "{} has no `{}` line to set the count", src.display(), COUNT_LINE);
    let dir = scratch();
    let prog = dir.join(format!("{tag}__{name}_{n}.cm"));
    fs::write(&prog, text.replace(COUNT_LINE, &format!("let n = {};", n))).expect("write the program");
    let c = dir.join(format!("{tag}__{name}_{n}.c"));
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(format!("{tag}__{name}_{n}"));
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    assert!(out.status.success(), "{name} at n={n} failed: {}", String::from_utf8_lossy(&out.stderr));
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    (String::from_utf8_lossy(&out.stdout).to_string(), live.parse().expect("live is a number"))
}

/// The live blocks of `name` at n=200 and n=400, which must be equal, and equal to the control's.
fn check(tag: &str, name: &str, control: &str) {
    let (out_small, live_small) = run(&program(name), tag, name, 200);
    let (out_large, live_large) = run(&program(name), tag, name, 400);
    let (_, ctl_small) = run(&program(control), tag, control, 200);
    let (_, ctl_large) = run(&program(control), tag, control, 400);
    eprintln!("{name}: n=200 live={live_small}; n=400 live={live_large}; control {control}: n=200 live={ctl_small}; n=400 live={ctl_large}");
    assert_ne!(out_small, out_large, "the two runs must differ in their count (the program ran with the new count)");
    assert_eq!(live_small, live_large, "{name}: live blocks grew with the iteration count (n=200: {live_small}, n=400: {live_large})");
    assert_eq!((live_small, live_large), (ctl_small, ctl_large), "{name}: live blocks differ from the control {control}");
}

/// Builds the C of `name` with the sanitizers at `opt`, runs it with leak detection, and checks stdout against the interpreter's.
fn sanitized(tag: &str, name: &str, opt: &str) {
    sanitized_at(tag, name, &program(name), opt);
}

/// `sanitized` for the program at `src` (a generated one, for the table of arm kinds).
fn sanitized_at(tag: &str, name: &str, src: &Path, opt: &str) {
    let dir = scratch();
    let interp = Command::new(BIN).arg(src).output().expect("run the interpreter");
    assert!(interp.status.success(), "{name}: the interpreter failed: {}", String::from_utf8_lossy(&interp.stderr));
    let c = dir.join(format!("{tag}__{name}_san.c"));
    let emit = Command::new(BIN).arg("--emit-c").arg(src).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(format!("{tag}__{name}_san{}", opt.trim_start_matches('-')));
    let cc = Command::new("gcc")
        .args([opt, "-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=all", "-o"])
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run the program");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let report: Vec<&str> = REPORTS.iter().copied().filter(|m| stderr.contains(m)).collect();
    assert!(report.is_empty(), "{name} {opt}: sanitizer report {report:?}: {}", &stderr[..stderr.len().min(1500)]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&interp.stdout),
        "{name} {opt}: C stdout differs from the interpreter's (exit {:?}): {}",
        out.status.code(),
        &stderr[..stderr.len().min(500)]
    );
    assert!(out.status.success(), "{name} {opt}: exit {:?}: {}", out.status.code(), &stderr[..stderr.len().min(500)]);
}

fn sanitized_both(tag: &str, names: &[&str]) {
    for n in names {
        for opt in ["-O0", "-O2"] {
            sanitized(tag, n, opt);
        }
    }
}

// ---- copy_ (C1): the copy of a `?` field binding of a plain-record Result ----

#[test]
fn copy_repro_d01_prints_what_the_interpreter_prints() {
    sanitized_both("copy_repro_d01_prints_what_the_interpreter_prints", &["c494_01_repro"]);
    let out = Command::new(BIN).arg(program("c494_01_repro")).output().expect("run the interpreter");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "10\n14\n-1");
}

#[test]
fn copy_chain_of_two_copies() {
    sanitized_both("copy_chain_of_two_copies", &["c494_02_chain_two"]);
}

#[test]
fn copy_field_of_a_field_of_the_ok_payload() {
    sanitized_both("copy_field_of_a_field_of_the_ok_payload", &["c494_03_field_of_field"]);
}

#[test]
fn copy_block_form_of_the_binding() {
    sanitized_both("copy_block_form_of_the_binding", &["c494_04_block_form"]);
}

#[test]
fn copy_picked_by_an_if() {
    sanitized_both("copy_picked_by_an_if", &["c494_05_if_picks_copy"]);
}

#[test]
fn copy_picked_by_a_match() {
    sanitized_both("copy_picked_by_a_match", &["c494_06_match_picks_copy"]);
}

#[test]
fn copy_only_read_leaves_the_source_readable() {
    sanitized_both("copy_only_read_leaves_the_source_readable", &["c494_07_copy_only_read"]);
}

#[test]
fn copy_record_with_two_owned_fields() {
    sanitized_both("copy_record_with_two_owned_fields", &["c494_11_two_owned_fields"]);
}

#[test]
fn copy_loop_forms_print_what_the_interpreter_prints() {
    let tag = "copy_loop_forms_print_what_the_interpreter_prints";
    sanitized_both(tag, &["leak494_01_copy_loop", "leak494_02_copy_mkw_loop", "leak494_03_copy_continue_loop", "leak494_04_two_owned_fields_loop"]);
    let (out, _) = run(&program("leak494_01_copy_loop"), tag, "leak494_01_copy_loop", 200);
    assert!(out.contains("prints: 39800"), "{out}");
    let (out, _) = run(&program("leak494_01_copy_loop"), tag, "leak494_01_copy_loop", 400);
    assert!(out.contains("prints: 159600"), "{out}");
}

// ---- live_ (C2): live blocks at n=200 and n=400, equal to each other and to the control ----

#[test]
fn live_copy_loop_leaves_the_live_blocks_of_its_control() {
    check("live_copy_loop_leaves_the_live_blocks_of_its_control", "leak494_01_copy_loop", "leak494_21_control_field");
    let tag = "live_copy_loop_leaves_the_live_blocks_of_its_control";
    let (out, _) = run(&program("leak494_01_copy_loop"), tag, "leak494_01_copy_loop", 200);
    assert!(out.contains("prints: 39800"), "{out}");
    let (out, _) = run(&program("leak494_01_copy_loop"), tag, "leak494_01_copy_loop", 400);
    assert!(out.contains("prints: 159600"), "{out}");
}

#[test]
fn live_copy_mkw_loop_leaves_the_live_blocks_of_its_control() {
    check("live_copy_mkw_loop_leaves_the_live_blocks_of_its_control", "leak494_02_copy_mkw_loop", "leak494_22_control_field_of_field");
    let tag = "live_copy_mkw_loop_leaves_the_live_blocks_of_its_control";
    let (out, _) = run(&program("leak494_02_copy_mkw_loop"), tag, "leak494_02_copy_mkw_loop", 200);
    assert!(out.contains("prints: 39800"), "{out}");
}

#[test]
fn live_copy_continue_loop_leaves_the_live_blocks_of_its_control() {
    check("live_copy_continue_loop_leaves_the_live_blocks_of_its_control", "leak494_03_copy_continue_loop", "leak494_23_control_continue");
    let tag = "live_copy_continue_loop_leaves_the_live_blocks_of_its_control";
    let (out, _) = run(&program("leak494_03_copy_continue_loop"), tag, "leak494_03_copy_continue_loop", 200);
    assert!(out.contains("prints: 10100"), "{out}");
}

#[test]
fn live_two_owned_fields_loop_leaves_the_live_blocks_of_its_control() {
    check("live_two_owned_fields_loop_leaves_the_live_blocks_of_its_control", "leak494_04_two_owned_fields_loop", "leak494_24_control_two_owned_fields");
}

// ---- owned_ (C2 pins): shapes that keep their answer, with live blocks equal to their control ----

#[test]
fn owned_whole_question_mark_result_bound_then_copied() {
    sanitized_both("owned_whole_question_mark_result_bound_then_copied", &["c494_08_pin_whole_result", "leak494_05_pin_whole_result_loop"]);
    check("owned_whole_question_mark_result_bound_then_copied", "leak494_05_pin_whole_result_loop", "leak494_25_control_whole_result");
}

#[test]
fn owned_question_mark_payload_moved_into_an_owning_function() {
    sanitized_both("owned_question_mark_payload_moved_into_an_owning_function", &["c494_09_pin_consumed_payload", "leak494_07_pin_consumed_payload_loop"]);
    check("owned_question_mark_payload_moved_into_an_owning_function", "leak494_07_pin_consumed_payload_loop", "leak494_27_control_consumed_payload");
}

#[test]
fn owned_node_twin_of_lane_471() {
    sanitized_both("owned_node_twin_of_lane_471", &["c494_10_pin_node_twin", "leak494_06_pin_node_twin_loop", "c471_18_try_field"]);
    check("owned_node_twin_of_lane_471", "leak494_06_pin_node_twin_loop", "leak494_26_control_node");
}

#[test]
fn owned_record_with_two_owned_fields_frees_the_second_field_once() {
    sanitized_both("owned_record_with_two_owned_fields_frees_the_second_field_once", &["c494_11_two_owned_fields", "leak494_04_two_owned_fields_loop"]);
    check("owned_record_with_two_owned_fields_frees_the_second_field_once", "leak494_04_two_owned_fields_loop", "leak494_24_control_two_owned_fields");
}

#[test]
fn owned_pins_that_passed_on_the_base() {
    sanitized_both("owned_pins_that_passed_on_the_base", &["c494_12_pins_unchanged"]);
}
