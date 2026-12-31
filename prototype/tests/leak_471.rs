//! Lane 471 leak and sanitizer checks (BACKLOG B-1690, lane 464 FINDINGS 1 and 4 under B-1601): the leak_464.rs method at n=200 and n=400,
//! with a control.
//!
//! A `let` of a field of a call result (`let t = mkn(i).buf;`) owns the field; the checker types the binding as a borrow, so a copy
//! `let b = t;` is allowed and the next read of `t` must still see the buffer (`copy_`). A chain of fields over a node call result
//! (`mkni(i).inner.buf`), and a block, `if` or `match` whose tail is such a field, free the buffer once (`field_`). Each loop program
//! `tests/programs/leak471_*.cm` is emitted as C, built with `gcc -O2 -Wall -Werror`, run with `CAIMAN_STATS=1`, and its live blocks at
//! exit must be equal for the two counts and equal to its control's (`live_`). The sanitizer functions build the C of the `c471_*` and
//! `leak471_*` programs with `-fsanitize=address,undefined` at `-O0` and `-O2`, run it with leak detection, and compare stdout with the
//! interpreter's: no report, no difference.
//!
//! Generated files go to `scratch/leak_471/` (git-ignored).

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
    let dir = repo_prototype().join("../scratch/leak_471");
    fs::create_dir_all(&dir).expect("create scratch/leak_471");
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

// ---- copy_ (C1): the copy of a call-result field binding (B-1690) ----

#[test]
fn copy_node_field_binding_is_still_read_after_a_copy() {
    sanitized_both("copy_node_field_binding_is_still_read_after_a_copy", &["c471_01_copy_node"]);
}

#[test]
fn copy_plain_record_twin_is_still_read_after_a_copy() {
    sanitized_both("copy_plain_record_twin_is_still_read_after_a_copy", &["c471_02_copy_record"]);
}

#[test]
fn copy_double_copy_pin_b17a_prints_5_5_5() {
    sanitized_both("copy_double_copy_pin_b17a_prints_5_5_5", &["c471_03_double_copy"]);
    let out = Command::new(BIN).arg(program("c471_03_double_copy")).output().expect("run the interpreter");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "5 5 5");
}

#[test]
fn copy_loop_form_prints_what_the_interpreter_prints() {
    let tag = "copy_loop_form_prints_what_the_interpreter_prints";
    sanitized_both(tag, &["leak471_01_copy_node_loop", "leak471_02_copy_record_loop", "leak471_03_double_copy_loop", "c471_04_copy_in_turns"]);
    let (out, _) = run(&program("leak471_01_copy_node_loop"), tag, "leak471_01_copy_node_loop", 200);
    assert!(out.contains("prints: 200 41400"), "{out}: the loop form of B-1690 (the base printed 200 20700 from C)");
}

#[test]
fn copy_vec_field_binding_is_still_read_after_a_copy() {
    sanitized_both("copy_vec_field_binding_is_still_read_after_a_copy", &["c471_05_copy_vec_field", "leak471_11_vec_field_loop"]);
}

#[test]
fn copy_across_break_continue_and_an_early_return() {
    sanitized_both("copy_across_break_continue_and_an_early_return", &["c471_14_early_exits"]);
}

#[test]
fn copy_pins_that_passed_on_the_base() {
    sanitized_both("copy_pins_that_passed_on_the_base", &["c471_13_pins"]);
}

/// Validator NOTE 1: a tail of type Never (`exit(7)`, `Err(..)?`) beside a call-result field arm is neutral for the owner judgement.
#[test]
fn copy_diverging_tail_arms_keep_the_owner_of_a_copied_binding() {
    sanitized_both(
        "copy_diverging_tail_arms_keep_the_owner_of_a_copied_binding",
        &["c471_19_diverging_exit_arm", "c471_20_diverging_try_arm", "c471_21_diverging_match_and_else_block", "leak471_15_diverging_arm_loop", "leak471_16_diverging_try_loop"],
    );
    let tag = "copy_diverging_tail_arms_keep_the_owner_of_a_copied_binding";
    let (out, _) = run(&program("leak471_15_diverging_arm_loop"), tag, "leak471_15_diverging_arm_loop", 200);
    assert!(out.contains("prints: 200 41400"), "{out}: the exit-arm loop (the lane HEAD before the fix printed 200 20700 from C)");
}

/// B-1798: covers the `fx.lent` half of lane 471's fix (`let w = { let t = mkn(i).buf; t }; let v = w;`).
#[test]
fn copy_fx_lent_block_tail_and_copy() {
    let tag = "copy_fx_lent_block_tail_and_copy";
    sanitized_both(tag, &["c471_24_fx_lent_block_tail", "leak471_19_fx_lent_block_tail_loop"]);
    let (out, _) = run(&program("leak471_19_fx_lent_block_tail_loop"), tag, "leak471_19_fx_lent_block_tail_loop", 200);
    assert!(out.contains("prints: 200 41400"), "{out}: expected `prints: 200 41400` from C");
}

// ---- field_ (C2): a chain of fields, and a block, `if` or `match` over a call result (lane 464 FINDINGS 1 and 4) ----

#[test]
fn field_chain_of_two_over_a_node_call_result() {
    sanitized_both("field_chain_of_two_over_a_node_call_result", &["c471_06_chain_two", "leak471_04_chain_two_loop"]);
}

#[test]
fn field_chain_of_three_over_a_node_call_result() {
    sanitized_both("field_chain_of_three_over_a_node_call_result", &["c471_07_chain_three", "leak471_05_chain_three_loop"]);
}

#[test]
fn field_block_tail_is_a_call_result_field() {
    sanitized_both("field_block_tail_is_a_call_result_field", &["c471_08_block_tail", "leak471_06_block_tail_loop"]);
}

#[test]
fn field_if_with_two_call_result_arms() {
    sanitized_both("field_if_with_two_call_result_arms", &["c471_09_if_two_arms", "leak471_07_if_two_arms_loop"]);
}

#[test]
fn field_match_with_two_call_result_arms() {
    sanitized_both("field_match_with_two_call_result_arms", &["c471_10_match_two_arms", "leak471_08_match_two_arms_loop"]);
}

#[test]
fn field_block_with_a_statement_before_the_tail() {
    sanitized_both("field_block_with_a_statement_before_the_tail", &["c471_11_block_with_statement", "leak471_09_block_with_statement_loop"]);
}

#[test]
fn field_block_binding_copied_into_a_call_and_read_again() {
    sanitized_both("field_block_binding_copied_into_a_call_and_read_again", &["c471_12_block_copied", "leak471_10_block_copied_loop"]);
}

#[test]
fn field_chain_over_a_plain_record_call_result_and_an_arena_binding() {
    sanitized_both("field_chain_over_a_plain_record_call_result_and_an_arena_binding", &["c471_15_record_chain", "leak471_12_record_chain_loop", "c471_16_arena_binding"]);
}

// D4 (lane 464 FINDINGS 5 and 6)

#[test]
fn field_record_field_that_holds_a_node_and_a_buffer_of_its_own() {
    sanitized_both("field_record_field_that_holds_a_node_and_a_buffer_of_its_own", &["c471_17_node_record_field", "leak471_13_node_record_field_loop"]);
}

#[test]
fn field_of_the_ok_payload_of_a_call_result_read_through_a_question_mark() {
    sanitized_both("field_of_the_ok_payload_of_a_call_result_read_through_a_question_mark", &["c471_18_try_field", "leak471_14_try_field_loop"]);
}

// Validator NOTE 2: a chain whose intermediate field is a counted node, or a record that holds one.

#[test]
fn field_chain_whose_intermediate_is_a_counted_node() {
    sanitized_both("field_chain_whose_intermediate_is_a_counted_node", &["c471_22_chain_over_a_node_intermediate", "leak471_17_node_intermediate_loop"]);
}

#[test]
fn field_chain_whose_intermediate_is_a_record_that_holds_a_node() {
    sanitized_both("field_chain_whose_intermediate_is_a_record_that_holds_a_node", &["c471_23_chain_over_a_record_with_a_node", "leak471_18_record_with_node_loop"]);
}

// ---- live_ (C3): live blocks at n=200 and n=400, equal to each other and to the control ----

#[test]
fn live_copy_node_loop_leaves_the_live_blocks_of_its_control() {
    check("live_copy_node_loop_leaves_the_live_blocks_of_its_control", "leak471_01_copy_node_loop", "leak471_20_control_node");
}

#[test]
fn live_copy_record_loop_leaves_the_live_blocks_of_its_control() {
    check("live_copy_record_loop_leaves_the_live_blocks_of_its_control", "leak471_02_copy_record_loop", "leak471_21_control_record");
}

#[test]
fn live_double_copy_loop_leaves_the_live_blocks_of_its_control() {
    check("live_double_copy_loop_leaves_the_live_blocks_of_its_control", "leak471_03_double_copy_loop", "leak471_20_control_node");
}

#[test]
fn live_chain_two_loop_leaves_the_live_blocks_of_its_control() {
    check("live_chain_two_loop_leaves_the_live_blocks_of_its_control", "leak471_04_chain_two_loop", "leak471_22_control_inner");
}

#[test]
fn live_chain_three_loop_leaves_the_live_blocks_of_its_control() {
    check("live_chain_three_loop_leaves_the_live_blocks_of_its_control", "leak471_05_chain_three_loop", "leak471_23_control_chain3");
}

#[test]
fn live_block_tail_loop_leaves_the_live_blocks_of_its_control() {
    check("live_block_tail_loop_leaves_the_live_blocks_of_its_control", "leak471_06_block_tail_loop", "leak471_20_control_node");
}

#[test]
fn live_if_two_arms_loop_leaves_the_live_blocks_of_its_control() {
    check("live_if_two_arms_loop_leaves_the_live_blocks_of_its_control", "leak471_07_if_two_arms_loop", "leak471_20_control_node");
}

#[test]
fn live_match_two_arms_loop_leaves_the_live_blocks_of_its_control() {
    check("live_match_two_arms_loop_leaves_the_live_blocks_of_its_control", "leak471_08_match_two_arms_loop", "leak471_20_control_node");
}

#[test]
fn live_block_with_statement_loop_leaves_the_live_blocks_of_its_control() {
    check("live_block_with_statement_loop_leaves_the_live_blocks_of_its_control", "leak471_09_block_with_statement_loop", "leak471_20_control_node");
}

#[test]
fn live_block_copied_loop_leaves_the_live_blocks_of_its_control() {
    check("live_block_copied_loop_leaves_the_live_blocks_of_its_control", "leak471_10_block_copied_loop", "leak471_20_control_node");
}

#[test]
fn live_vec_field_loop_leaves_the_live_blocks_of_its_control() {
    check("live_vec_field_loop_leaves_the_live_blocks_of_its_control", "leak471_11_vec_field_loop", "leak471_24_control_vec");
}

#[test]
fn live_record_chain_loop_leaves_the_live_blocks_of_its_control() {
    check("live_record_chain_loop_leaves_the_live_blocks_of_its_control", "leak471_12_record_chain_loop", "leak471_25_control_record_chain");
}

#[test]
fn live_node_record_field_loop_leaves_the_live_blocks_of_its_control() {
    check("live_node_record_field_loop_leaves_the_live_blocks_of_its_control", "leak471_13_node_record_field_loop", "leak471_26_control_node_record");
}

#[test]
fn live_try_field_loop_leaves_the_live_blocks_of_its_control() {
    check("live_try_field_loop_leaves_the_live_blocks_of_its_control", "leak471_14_try_field_loop", "leak471_27_control_try");
}

#[test]
fn live_diverging_exit_arm_loop_leaves_the_live_blocks_of_its_control() {
    check("live_diverging_exit_arm_loop_leaves_the_live_blocks_of_its_control", "leak471_15_diverging_arm_loop", "leak471_20_control_node");
}

#[test]
fn live_diverging_try_arm_loop_leaves_the_live_blocks_of_its_control() {
    check("live_diverging_try_arm_loop_leaves_the_live_blocks_of_its_control", "leak471_16_diverging_try_loop", "leak471_20_control_node");
}

#[test]
fn live_node_intermediate_loop_leaves_the_live_blocks_of_its_control() {
    check("live_node_intermediate_loop_leaves_the_live_blocks_of_its_control", "leak471_17_node_intermediate_loop", "leak471_28_control_node_intermediate");
}

#[test]
fn live_record_with_node_loop_leaves_the_live_blocks_of_its_control() {
    check("live_record_with_node_loop_leaves_the_live_blocks_of_its_control", "leak471_18_record_with_node_loop", "leak471_29_control_record_with_node");
}

#[test]
fn live_fx_lent_block_tail_loop_leaves_the_live_blocks_of_its_control() {
    let tag = "live_fx_lent_block_tail_loop_leaves_the_live_blocks_of_its_control";
    check(tag, "leak471_19_fx_lent_block_tail_loop", "leak471_20_control_node");
    let (_, live200) = run(&program("leak471_19_fx_lent_block_tail_loop"), tag, "leak471_19_fx_lent_block_tail_loop", 200);
    let (_, live400) = run(&program("leak471_19_fx_lent_block_tail_loop"), tag, "leak471_19_fx_lent_block_tail_loop", 400);
    assert_eq!((live200, live400), (6, 6), "expected live blocks (6, 6), got ({live200}, {live400})");
}
