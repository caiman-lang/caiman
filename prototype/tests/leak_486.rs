//! Lane 486 leak and sanitizer checks (B-1749, lane 465a FINDING 3 and lane 465 FINDING 6; lane 471a FINDINGS 2 and 3): the leak_471.rs
//! method at n=200 and n=400, with a control.
//!
//! An `arena` block bound by a `let`, or a block whose tail is a `with` block, reads a field of a node that outlives the `let` in place
//! (`arena_`, `with_`); its tail of a call-result field frees the field once (`callres_`). A field of a block, `if` or `match` whose tails
//! are call results is taken out of the call result the block hands on (`fieldof_`). A call-result field passed through a block, `if` or
//! `match` straight into a `borrow` argument is freed after the call, once (`argpos_`). The `pin_` tests pass on the base and on the head.
//! Each loop program `tests/programs/leak486_*.cm` is emitted as C, built with `gcc -O2 -Wall -Werror`, run with `CAIMAN_STATS=1`, and its
//! live blocks at exit must be equal for the two counts and equal to its control's (`live_arena_`, `live_call_`). The sanitizer functions
//! build the C of the `c486_*` and `leak486_*` programs with `-fsanitize=address,undefined` at `-O0` and `-O2`, run it with leak
//! detection, and compare stdout with the interpreter's: no report, no difference.
//!
//! Generated files go to `scratch/leak_486/` (git-ignored).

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
    let dir = repo_prototype().join("../scratch/leak_486");
    fs::create_dir_all(&dir).expect("create scratch/leak_486");
    dir
}

fn program(name: &str) -> PathBuf {
    repo_prototype().join("tests/programs").join(format!("{name}.cm"))
}

/// Runs the program at `src` with its loop count set to `n`; returns its stdout and the live blocks at exit.
/// `tag` is the calling test's name: every generated file name carries it, so two tests that run the same program (a shared control)
/// never write or run the same file in parallel (443a B1 and B4: one gcc read a half-written C file, one run hit "Text file busy").
fn run(src: &Path, tag: &str, name: &str, n: u32) -> (String, u64) {
    run_env(src, tag, name, n, &[])
}

/// `run` with extra environment variables for the emit and the run (`CAIMAN_CLOSE_FAIL=Doc`: every close of `Doc` fails).
fn run_env(src: &Path, tag: &str, name: &str, n: u32, env: &[(&str, &str)]) -> (String, u64) {
    let text = fs::read_to_string(src).expect("read the program");
    assert!(text.contains(COUNT_LINE), "{} has no `{}` line to set the count", src.display(), COUNT_LINE);
    let dir = scratch();
    let prog = dir.join(format!("{tag}__{name}_{n}.cm"));
    fs::write(&prog, text.replace(COUNT_LINE, &format!("let n = {};", n))).expect("write the program");
    let c = dir.join(format!("{tag}__{name}_{n}.c"));
    let emit = Command::new(BIN).envs(env.iter().copied()).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(format!("{tag}__{name}_{n}"));
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin).envs(env.iter().copied()).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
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

// ---- Family A (C1, B-1749): an `arena` block, or a block whose tail is a `with` block, bound by a `let` or passed to a `borrow`
// argument (base: `bytes index out of range`; the `pin_` tests of D4 pass on the base) ----
#[test]
fn arena_match_tail_reads_the_outer_node_field_in_place() {
    sanitized_both("arena_match_tail_reads_the_outer_node_field_in_place", &["c486_01_arena_match"]);
}


#[test]
fn arena_if_tail_reads_the_outer_node_field_in_place() {
    sanitized_both("arena_if_tail_reads_the_outer_node_field_in_place", &["c486_02_arena_if"]);
}


#[test]
fn arena_plain_field_tail_reads_the_outer_node_field_in_place() {
    sanitized_both("arena_plain_field_tail_reads_the_outer_node_field_in_place", &["c486_03_arena_plain"]);
}


#[test]
fn arena_nested_node_field_tail_reads_in_place() {
    sanitized_both("arena_nested_node_field_tail_reads_in_place", &["c486_04_arena_nested"]);
}


#[test]
fn arena_bound_by_a_let_copied_and_passed_to_peek() {
    sanitized_both("arena_bound_by_a_let_copied_and_passed_to_peek", &["c486_05_arena_let_copy"]);
}


#[test]
fn arena_passed_straight_into_a_borrow_argument() {
    sanitized_both("arena_passed_straight_into_a_borrow_argument", &["c486_06_arena_arg"]);
}


#[test]
fn arena_early_return_inside_the_arena_and_a_block_argument() {
    sanitized_both("arena_early_return_inside_the_arena_and_a_block_argument", &["c486_31_arena_early_return"]);
}

#[test]
fn arena_nested_inside_an_arena() {
    sanitized_both("arena_nested_inside_an_arena", &["c486_32_arena_nested_arena"]);
}

#[test]
fn arena_break_and_continue_before_the_tail_in_a_loop() {
    sanitized_both("arena_break_and_continue_before_the_tail_in_a_loop", &["leak486_12_arena_break_continue_loop"]);
}

#[test]
fn live_arena_break_continue_loop_leaves_the_live_blocks_of_its_control() {
    let tag = "live_arena_break_continue_loop_leaves_the_live_blocks_of_its_control";
    check(tag, "leak486_12_arena_break_continue_loop", "leak486_20_control_node");
    let (_, live200) = run(&program("leak486_12_arena_break_continue_loop"), tag, "leak486_12_arena_break_continue_loop", 200);
    let (_, live400) = run(&program("leak486_12_arena_break_continue_loop"), tag, "leak486_12_arena_break_continue_loop", 400);
    assert_eq!((live200, live400), (6, 6), "expected flat (6, 6) live blocks, got ({live200}, {live400})");
}

#[test]
fn arena_loop_forms_print_what_the_interpreter_prints() {
    sanitized_both("arena_loop_forms_print_what_the_interpreter_prints", &["leak486_01_arena_plain_loop", "leak486_02_arena_match_loop"]);
}


#[test]
fn with_match_tail_reads_the_outer_node_field_in_place() {
    sanitized_both("with_match_tail_reads_the_outer_node_field_in_place", &["c486_09_with_match"]);
}


#[test]
fn with_if_tail_reads_the_outer_node_field_in_place() {
    sanitized_both("with_if_tail_reads_the_outer_node_field_in_place", &["c486_10_with_if"]);
}


#[test]
fn with_plain_field_tail_reads_the_outer_node_field_in_place() {
    sanitized_both("with_plain_field_tail_reads_the_outer_node_field_in_place", &["c486_11_with_plain"]);
}


#[test]
fn with_nested_node_field_tail_reads_in_place() {
    sanitized_both("with_nested_node_field_tail_reads_in_place", &["c486_12_with_nested"]);
}


#[test]
fn with_bound_by_a_let_copied_and_passed_to_peek() {
    sanitized_both("with_bound_by_a_let_copied_and_passed_to_peek", &["c486_13_with_let_copy"]);
}


#[test]
fn with_passed_straight_into_a_borrow_argument() {
    sanitized_both("with_passed_straight_into_a_borrow_argument", &["c486_14_with_arg"]);
}


#[test]
fn with_question_mark_inside_the_with_on_ok_and_err() {
    sanitized_both("with_question_mark_inside_the_with_on_ok_and_err", &["c486_33_with_try"]);
}

#[test]
fn with_close_error_frees_the_taken_out_call_result_field() {
    let tag = "with_close_error_frees_the_taken_out_call_result_field";
    sanitized_both(tag, &["leak486_13_with_close_error_loop"]);
    check(tag, "leak486_13_with_close_error_loop", "leak486_21_control_with");
    let cf = [("CAIMAN_CLOSE_FAIL", "Doc")];
    let p = program("leak486_13_with_close_error_loop");
    let (out_small, small) = run_env(&p, tag, "cf_leak486_13", 200, &cf);
    let (out_large, large) = run_env(&p, tag, "cf_leak486_13", 400, &cf);
    let (_, ctl) = run(&program("leak486_21_control_with"), tag, "leak486_21_control_with", 200);
    eprintln!("leak486_13 with CAIMAN_CLOSE_FAIL=Doc: n=200 live={small}; n=400 live={large}; control live={ctl}");
    assert!(out_small.contains("prints: 200 0 600") && out_large.contains("prints: 400 0 1200"), "every close fails: {out_small} {out_large}");
    assert_eq!((small, large), (ctl, ctl), "a `with` whose close fails leaks the field it took out of a call result");
}

#[test]
fn with_loop_form_prints_what_the_interpreter_prints() {
    sanitized_both("with_loop_form_prints_what_the_interpreter_prints", &["leak486_03_with_plain_loop"]);
}


#[test]
fn callres_arena_tail_is_a_call_result_field() {
    sanitized_both("callres_arena_tail_is_a_call_result_field", &["c486_08_arena_callres", "leak486_04_arena_callres_loop"]);
}


#[test]
fn callres_with_tail_is_a_call_result_field() {
    sanitized_both("callres_with_tail_is_a_call_result_field", &["c486_16_with_callres"]);
}


#[test]
fn live_arena_plain_loop_leaves_the_live_blocks_of_its_control() {
    check("live_arena_plain_loop_leaves_the_live_blocks_of_its_control", "leak486_01_arena_plain_loop", "leak486_20_control_node");
}


#[test]
fn live_arena_match_loop_leaves_the_live_blocks_of_its_control() {
    check("live_arena_match_loop_leaves_the_live_blocks_of_its_control", "leak486_02_arena_match_loop", "leak486_20_control_node");
}


#[test]
fn live_arena_with_loop_leaves_the_live_blocks_of_its_control() {
    check("live_arena_with_loop_leaves_the_live_blocks_of_its_control", "leak486_03_with_plain_loop", "leak486_21_control_with");
}


#[test]
fn live_arena_callres_loop_leaves_the_live_blocks_of_its_control() {
    check("live_arena_callres_loop_leaves_the_live_blocks_of_its_control", "leak486_04_arena_callres_loop", "leak486_20_control_node");
}


#[test]
fn pin_arena_owned_buffer_and_inner_binding_tails() {
    sanitized_both("pin_arena_owned_buffer_and_inner_binding_tails", &["c486_07_arena_owned_pin", "leak486_05_arena_owned_pin_loop"]);
    check("pin_arena_owned_buffer_and_inner_binding_tails", "leak486_05_arena_owned_pin_loop", "leak486_20_control_node");
}


#[test]
fn pin_with_owned_buffer_and_inner_binding_tails() {
    sanitized_both("pin_with_owned_buffer_and_inner_binding_tails", &["c486_15_with_owned_pin"]);
}

// ---- Family B (C2, 471a FINDING 2): a field of a block, `if` or `match` over a call result (base: use after free or `5 0`) ----
#[test]
fn fieldof_block_of_a_call_result_bound_and_copied() {
    sanitized_both("fieldof_block_of_a_call_result_bound_and_copied", &["c486_17_fieldof_block"]);
}


#[test]
fn fieldof_if_of_call_results_bound_and_copied() {
    sanitized_both("fieldof_if_of_call_results_bound_and_copied", &["c486_18_fieldof_if"]);
}


#[test]
fn fieldof_match_of_call_results_bound_and_copied() {
    sanitized_both("fieldof_match_of_call_results_bound_and_copied", &["c486_19_fieldof_match"]);
}


#[test]
fn fieldof_block_with_a_statement_before_the_call() {
    sanitized_both("fieldof_block_with_a_statement_before_the_call", &["c486_20_fieldof_statement"]);
}


#[test]
fn fieldof_plain_record_and_record_inside_a_node() {
    sanitized_both("fieldof_plain_record_and_record_inside_a_node", &["c486_21_fieldof_record"]);
}


#[test]
fn fieldof_two_bindings_each_read_twice() {
    sanitized_both("fieldof_two_bindings_each_read_twice", &["c486_22_fieldof_two"]);
}


#[test]
fn fieldof_loop_forms_print_what_the_interpreter_prints() {
    sanitized_both("fieldof_loop_forms_print_what_the_interpreter_prints", &["leak486_06_fieldof_block_loop", "leak486_07_fieldof_if_loop", "leak486_08_fieldof_match_loop"]);
    let (out, _) = run(&program("leak486_06_fieldof_block_loop"), "fieldof_loop_forms_print_what_the_interpreter_prints", "leak486_06_fieldof_block_loop", 200);
    assert!(out.contains("prints: 200 41400"), "{out}: the loop form of 471a FINDING 2 (the base printed 200 20700 from C)");
}


#[test]
fn live_call_fieldof_block_loop_leaves_the_live_blocks_of_its_control() {
    check("live_call_fieldof_block_loop_leaves_the_live_blocks_of_its_control", "leak486_06_fieldof_block_loop", "leak486_20_control_node");
}


#[test]
fn live_call_fieldof_if_loop_leaves_the_live_blocks_of_its_control() {
    check("live_call_fieldof_if_loop_leaves_the_live_blocks_of_its_control", "leak486_07_fieldof_if_loop", "leak486_20_control_node");
}


#[test]
fn live_call_fieldof_match_loop_leaves_the_live_blocks_of_its_control() {
    check("live_call_fieldof_match_loop_leaves_the_live_blocks_of_its_control", "leak486_08_fieldof_match_loop", "leak486_20_control_node");
}


// ---- Family C (C2, 471a FINDING 3): a call-result field through a block, `if` or `match` into a `borrow` argument (base: use after
// free; the live counts already equal the control's there, the fault shows under the sanitizers only) ----
#[test]
fn argpos_block_into_a_borrow_argument() {
    sanitized_both("argpos_block_into_a_borrow_argument", &["c486_23_argpos_block"]);
}


#[test]
fn argpos_if_into_a_borrow_argument() {
    sanitized_both("argpos_if_into_a_borrow_argument", &["c486_24_argpos_if"]);
}


#[test]
fn argpos_match_into_a_borrow_argument() {
    sanitized_both("argpos_match_into_a_borrow_argument", &["c486_25_argpos_match"]);
}


#[test]
fn argpos_two_argument_print_of_471a_finding_3() {
    sanitized_both("argpos_two_argument_print_of_471a_finding_3", &["c486_26_argpos_two_args"]);
}


#[test]
fn argpos_if_with_a_diverging_arena_arm_bound_and_passed() {
    sanitized_both("argpos_if_with_a_diverging_arena_arm_bound_and_passed", &["c486_29_argpos_diverging_arena_arm"]);
}

#[test]
fn argpos_vec_field_through_a_block_and_an_if() {
    sanitized_both("argpos_vec_field_through_a_block_and_an_if", &["c486_30_argpos_vec_field"]);
}

#[test]
fn argpos_loop_forms_print_what_the_interpreter_prints() {
    sanitized_both("argpos_loop_forms_print_what_the_interpreter_prints", &["leak486_09_argpos_block_loop", "leak486_10_argpos_if_loop"]);
}


#[test]
fn live_call_argpos_block_loop_leaves_the_live_blocks_of_its_control() {
    check("live_call_argpos_block_loop_leaves_the_live_blocks_of_its_control", "leak486_09_argpos_block_loop", "leak486_20_control_node");
}


#[test]
fn live_call_argpos_if_loop_leaves_the_live_blocks_of_its_control() {
    check("live_call_argpos_if_loop_leaves_the_live_blocks_of_its_control", "leak486_10_argpos_if_loop", "leak486_20_control_node");
}


// ---- Pins (C2, D): shapes lane 471 fixed or that were clean on the base; they pass on the base and on the head ----
#[test]
fn pin_block_tail_of_a_call_result_field_with_and_without_a_copy() {
    sanitized_both("pin_block_tail_of_a_call_result_field_with_and_without_a_copy", &["c486_27_pin_block_tail"]);
}


#[test]
fn pin_inner_let_of_a_call_result_field_in_a_loop_471a_finding_1() {
    sanitized_both("pin_inner_let_of_a_call_result_field_in_a_loop_471a_finding_1", &["leak486_11_pin_inner_let_loop"]);
    check("pin_inner_let_of_a_call_result_field_in_a_loop_471a_finding_1", "leak486_11_pin_inner_let_loop", "leak486_20_control_node");
}


#[test]
fn pin_unwrapped_call_result_field_argument() {
    sanitized_both("pin_unwrapped_call_result_field_argument", &["c486_28_pin_unwrapped"]);
}

#[test]
fn pin_arena_tag_test_scrutinee_reads_or_scrubs_the_node_field() {
    sanitized_both("pin_arena_tag_test_scrutinee_reads_or_scrubs_the_node_field", &["c486_34_pin_arena_tag_scrutinee", "c486_35_pin_arena_tag_scrutinee_opt_bytes"]);
}

/// B-1815: second test exercising both the `With` and `Arena` wrapper arms of `all_read` and `read_tails`
/// (pure node-field tail, two-branch `if`, and mixed `if` with `None`), so lane 486 mutant (b) fails on multiple tests.
#[test]
fn pin_with_and_arena_wrapper_tag_test_scrutinee() {
    let tag = "pin_with_and_arena_wrapper_tag_test_scrutinee";
    let src = scratch().join(format!("{tag}.cm"));
    fs::write(
        &src,
        r#"unique type NO { ob: Option[Bytes], next: Option[NO] }
resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }
impl Error for AppError { code: "E_IO", retryable: false, personal: false }
enum AppError { Refused }
fn mk(n: Int): Result[AppError, Doc] { Ok(Doc { fd: n }) }
fn run(c: Int): Result[AppError, Int] {
    let r1 = NO { ob: Some(bytes_new(3)), next: None };
    let w1 = match { with d = mk(1)? { r1.ob } } { Some(_) => 1, None => 0 };
    let r2 = NO { ob: Some(bytes_new(3)), next: None };
    let w2 = match { with d = mk(2)? { if c > 0 { r2.ob } else { r2.ob } } } { Some(_) => 10, None => 20 };
    let r3 = NO { ob: Some(bytes_new(3)), next: None };
    let w3 = match { with d = mk(3)? { if c > 0 { r3.ob } else { None } } } { Some(_) => 100, None => 200 };
    let r4 = NO { ob: Some(bytes_new(3)), next: None };
    let a1 = match arena ar budget 1000 { with d = mk(4)? { if c > 0 { r4.ob } else { None } } } { Some(_) => 1000, None => 2000 };
    let r5 = NO { ob: Some(bytes_new(3)), next: None };
    let a2 = match arena ar budget 1000 { r5.ob } { Some(_) => 10000, None => 20000 };
    Ok(w1 + w2 + w3 + a1 + a2)
}
pub fn main() {
    match run(1) { Ok(v) => print(v), Err(_) => print("err") }
}
"#,
    )
    .expect("write generated test");
    for opt in ["-O0", "-O2"] {
        sanitized_at(tag, "pin_with_and_arena_wrapper_tag_test_scrutinee", &src, opt);
    }
    let _ = fs::remove_file(&src);
}
