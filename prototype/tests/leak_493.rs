//! Lane 493 leak and sanitizer checks (lane 471a FINDING 4, lane 471 FINDING 2): the leak_486.rs method at n=200 and n=400, with a control.
//!
//! A field of a plain (non-node) record call result that is read where nothing consumes it, such as the argument of a `borrow`
//! parameter (an `if` or `while` condition, a `let` of a call, a nested call and a chain are the same position), was handed on by `field`
//! with nobody to free it: its buffer leaked one block per read (`unbound_`). The checker refuses every consuming read of a unique field
//! (E0110), so the only reader that owns a field is a `let` (a binding that is also a borrow, lane 471) and a destructuring `let`
//! (`pin_`: these pass on the base and on the head). Each loop program `tests/programs/leak493_*.cm` is emitted as C, built with
//! `gcc -O2 -Wall -Werror`, run with `CAIMAN_STATS=1`, and its live blocks at exit must be equal for the two counts and equal to its
//! control's. The sanitizer functions build the C of the `c493_*` and `leak493_*` programs with `-fsanitize=address,undefined` at `-O0`
//! and `-O2` and compare stdout with the interpreter's: no report, no difference. LeakSanitizer does not see this family (lane 443e), so
//! the live-block counter is the evidence of the free.
//!
//! Generated files go to `scratch/leak_493/` (git-ignored).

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
    let dir = repo_prototype().join("../scratch/leak_493");
    fs::create_dir_all(&dir).expect("create scratch/leak_493");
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

// ---- C1: the unbound reads (base: one or more live blocks per turn above the control's) ----
const CTL: &str = "leak493_20_control_let";

#[test]
fn unbound_ln_of_a_call_result_field() {
    let t = "unbound_ln_of_a_call_result_field";
    sanitized_both(t, &["c493_01_ln_mkr", "leak493_01_ln_mkr_loop"]);
    check(t, "leak493_01_ln_mkr_loop", CTL);
}

#[test]
fn unbound_chain_of_two_fields() {
    let t = "unbound_chain_of_two_fields";
    sanitized_both(t, &["c493_02_chain", "leak493_02_chain_loop"]);
    check(t, "leak493_02_chain_loop", CTL);
}

#[test]
fn unbound_two_reads_in_one_expression_471a_finding_4() {
    let t = "unbound_two_reads_in_one_expression_471a_finding_4";
    sanitized_both(t, &["c493_03_two_reads", "leak493_03_two_reads_loop"]);
    check(t, "leak493_03_two_reads_loop", CTL);
}

#[test]
fn unbound_three_reads_of_one_chain() {
    let t = "unbound_three_reads_of_one_chain";
    sanitized_both(t, &["c493_04_three_reads", "leak493_04_three_reads_loop"]);
    check(t, "leak493_04_three_reads_loop", CTL);
}

#[test]
fn unbound_if_condition() {
    let t = "unbound_if_condition";
    sanitized_both(t, &["c493_05_if_condition", "leak493_05_if_condition_loop"]);
    check(t, "leak493_05_if_condition_loop", CTL);
}

#[test]
fn unbound_let_of_a_call_over_a_read() {
    let t = "unbound_let_of_a_call_over_a_read";
    sanitized_both(t, &["c493_06_let_of_call", "leak493_06_let_of_call_loop"]);
    check(t, "leak493_06_let_of_call_loop", CTL);
}

#[test]
fn unbound_record_with_two_bytes_fields_frees_each_buffer_once() {
    let t = "unbound_record_with_two_bytes_fields_frees_each_buffer_once";
    sanitized_both(t, &["c493_07_siblings_two_bytes", "leak493_07_siblings_loop"]);
    check(t, "leak493_07_siblings_loop", CTL);
}

#[test]
fn unbound_chain_of_three_levels_with_siblings() {
    let t = "unbound_chain_of_three_levels_with_siblings";
    sanitized_both(t, &["c493_08_three_levels", "leak493_08_three_levels_loop"]);
    check(t, "leak493_08_three_levels_loop", CTL);
}

#[test]
fn unbound_vec_field() {
    let t = "unbound_vec_field";
    sanitized_both(t, &["c493_09_vec_field", "leak493_09_vec_loop"]);
    check(t, "leak493_09_vec_loop", "leak493_23_control_vec");
}

#[test]
fn unbound_while_condition() {
    let t = "unbound_while_condition";
    sanitized_both(t, &["c493_12_while_condition", "leak493_10_while_condition_loop"]);
    check(t, "leak493_10_while_condition_loop", "leak493_22_control_while");
}

#[test]
fn unbound_two_arguments_of_one_call() {
    let t = "unbound_two_arguments_of_one_call";
    sanitized_both(t, &["c493_11_two_arguments", "leak493_11_two_arguments_loop"]);
    check(t, "leak493_11_two_arguments_loop", "leak493_24_control_two_args");
}

#[test]
fn unbound_generic_function_with_a_borrow_parameter() {
    let t = "unbound_generic_function_with_a_borrow_parameter";
    sanitized_both(t, &["c493_10_generic_borrow", "leak493_16_generic_loop"]);
    check(t, "leak493_16_generic_loop", CTL);
}

#[test]
fn unbound_nested_call() {
    let t = "unbound_nested_call";
    sanitized_both(t, &["c493_13_nested_call", "leak493_17_nested_call_loop"]);
    check(t, "leak493_17_nested_call_loop", "leak493_26_control_nested");
}

#[test]
fn unbound_node_and_record_in_one_expression() {
    let t = "unbound_node_and_record_in_one_expression";
    sanitized_both(t, &["c493_14_node_and_record", "leak493_12_node_and_record_loop"]);
    check(t, "leak493_12_node_and_record_loop", CTL);
}

#[test]
fn unbound_read_followed_by_break_and_continue() {
    let t = "unbound_read_followed_by_break_and_continue";
    sanitized_both(t, &["c493_15_break_continue", "leak493_13_break_continue_loop"]);
    check(t, "leak493_13_break_continue_loop", "leak493_25_control_inner_loop");
}

#[test]
fn unbound_field_of_a_block_whose_tail_is_a_call() {
    let t = "unbound_field_of_a_block_whose_tail_is_a_call";
    sanitized_both(t, &["c493_16_block_base", "leak493_14_block_base_loop"]);
    check(t, "leak493_14_block_base_loop", CTL);
}


// ---- C2: pins (they pass on the base and on the head): a reader that owns the field, the block form of lane 486, a Bytes call result ----
#[test]
fn pin_let_binding_of_a_field_frees_it_once() {
    let t = "pin_let_binding_of_a_field_frees_it_once";
    sanitized_both(t, &["c493_20_pin_let_field"]);
    check(t, CTL, "leak493_21_control_bytes");
}

#[test]
fn pin_let_of_a_chain_frees_the_sibling_and_the_field_once() {
    let t = "pin_let_of_a_chain_frees_the_sibling_and_the_field_once";
    sanitized_both(t, &["c493_21_pin_let_chain", "leak493_26_pin_sibling_let_loop"]);
    check(t, "leak493_26_pin_sibling_let_loop", "leak493_21_control_bytes");
}

#[test]
fn pin_named_record_read_twice() {
    sanitized_both("pin_named_record_read_twice", &["c493_22_pin_let_record"]);
}

#[test]
fn pin_node_root_read_twice_is_freed_by_the_counted_temporary() {
    sanitized_both("pin_node_root_read_twice_is_freed_by_the_counted_temporary", &["c493_23_pin_node_root"]);
}

#[test]
fn pin_bytes_call_result_in_the_same_positions() {
    let t = "pin_bytes_call_result_in_the_same_positions";
    sanitized_both(t, &["c493_24_pin_bytes_call"]);
    check(t, "leak493_21_control_bytes", CTL);
}

#[test]
fn pin_block_argument_takes_the_field_out_lane_486() {
    let t = "pin_block_argument_takes_the_field_out_lane_486";
    sanitized_both(t, &["c493_25_pin_block_arg", "leak493_15_pin_block_arg_loop"]);
    check(t, "leak493_15_pin_block_arg_loop", "leak493_21_control_bytes");
}

#[test]
fn pin_match_arm_yielded_into_a_call_keeps_one_free_lane_486() {
    let t = "pin_match_arm_yielded_into_a_call_keeps_one_free_lane_486";
    sanitized_both(t, &["c493_17_match_arm_yield", "leak493_28_pin_match_arm_loop"]);
    check(t, "leak493_28_pin_match_arm_loop", "leak493_21_control_bytes");
}

#[test]
fn pin_let_copy_of_a_call_result_field_lane_471() {
    sanitized_both("pin_let_copy_of_a_call_result_field_lane_471", &["c493_26_pin_let_copy"]);
}

#[test]
fn pin_destructuring_let_moves_the_field_to_an_owned_parameter() {
    let t = "pin_destructuring_let_moves_the_field_to_an_owned_parameter";
    sanitized_both(t, &["c493_27_pin_destructure", "leak493_27_pin_destructure_loop"]);
    check(t, "leak493_27_pin_destructure_loop", "leak493_21_control_bytes");
}

/// The checker refuses a consuming read of a field of a unique call result (E0110; a `return` of it is E0103, a borrow that escapes), so cgen never sees an owned parameter, a struct
/// field initialiser or a `return` over such a field: the D1 positions that consume are not reachable.
fn refused(tag: &str, code: &str, decls: &str, body: &str) {
    let dir = scratch();
    let p = dir.join(format!("{tag}.cm"));
    let text = format!(
        "unique type R {{ buf: Bytes }}\nunique type W {{ b: Bytes }}\nfn mkr(i: Int): R {{ R {{ buf: bytes_new(4 + i) }} }}\nfn take(b: unique Bytes): Int {{ bytes_len(b) }}\n{decls}\npub fn main() {{\n    var s = 0;\n    {body}\n    print(s);\n}}\n"
    );
    fs::write(&p, text).expect("write the program");
    let out = Command::new(BIN).arg("--emit-c").arg(&p).arg("-o").arg(dir.join(format!("{tag}.c"))).output().expect("run --emit-c");
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(!out.status.success() && err.contains(code), "{tag}: the checker must refuse the consuming read with {code}: {err}");
}

#[test]
fn pin_checker_refuses_an_owned_parameter_over_a_call_result_field() {
    refused("pin_owned_parameter", "E0110", "", "s = s + take(mkr(1).buf);");
}

#[test]
fn pin_checker_refuses_a_struct_field_initialiser_over_a_call_result_field() {
    refused("pin_struct_field", "E0110", "", "let w = W { b: mkr(1).buf }; s = s + bytes_len(w.b);");
}

#[test]
fn pin_checker_refuses_a_return_of_a_call_result_field() {
    refused("pin_return", "E0103", "fn give(i: Int): Bytes { mkr(i).buf }", "s = s + bytes_len(give(1));");
}

#[test]
fn b1889_try_ok_payload_to_borrow_param_cmp_and_bytes_call_are_flat() {
    let tag = "b1889_try_ok_payload_to_borrow_param_cmp_and_bytes_call_are_flat";
    let dir = scratch();
    let src200 = dir.join(format!("{tag}_200.cm"));
    let src400 = dir.join(format!("{tag}_400.cm"));
    let body = "\
unique type R { buf: Bytes }
impl Error for String { code: \"E_STR\", retryable: false, personal: false }
fn mkr(i: Int): R { R { buf: bytes_new(4 + (i % 3)) } }
fn mkqb(i: Int): Result[String, Bytes] {
    if i % 3 == 0 { Err(\"no\") } else { Ok(bytes_new(4 + (i % 3))) }
}
fn mkq(i: Int): Result[String, R] {
    if i % 3 == 0 { Err(\"no\") } else { Ok(R { buf: bytes_new(4 + (i % 3)) }) }
}
fn twice(a: borrow Bytes, b: borrow Bytes): Int { bytes_len(a) + bytes_len(b) }
fn rlen(r: borrow R): Int { bytes_len(r.buf) }
fn step_a(i: Int): Result[String, Int] { Ok(twice(mkqb(i)?, mkr(i).buf)) }
fn step_b(i: Int): Result[String, Int] { Ok(twice(mkr(i).buf, mkqb(i)?)) }
fn step_c(i: Int): Result[String, Int] { Ok(twice(mkqb(i)?, mkqb(i + 1)?)) }
fn step_d(i: Int): Result[String, Int] { try { Ok(twice(mkqb(i)?, mkqb(i + 1)?)) } }
fn step_e(i: Int): Result[String, Int] { Ok(rlen(mkq(i)?)) }
fn step_f(i: Int): Result[String, Int] {
    let eq = if mkqb(i)? == bytes_new(4) { 1 } else { 0 };
    Ok(eq + bytes_len(mkqb(i)?))
}
pub fn main() {
    let n = 200;
    var i = 0;
    var total = 0;
    while i < n {
        match step_a(i) { Ok(v) => { total = total + v; } Err(_) => {} }
        match step_b(i) { Ok(v) => { total = total + v; } Err(_) => {} }
        match step_c(i) { Ok(v) => { total = total + v; } Err(_) => {} }
        match step_d(i) { Ok(v) => { total = total + v; } Err(_) => {} }
        match step_e(i) { Ok(v) => { total = total + v; } Err(_) => {} }
        match step_f(i) { Ok(v) => { total = total + v; } Err(_) => {} }
        i = i + 1;
    }
    print(total);
}
";
    fs::write(&src200, body).expect("write b1889 200");
    let _ = &src400;
    for opt in ["-O0", "-O2"] {
        sanitized_at(tag, tag, &src200, opt);
    }
    let (out200, live200) = run(&src200, tag, tag, 200);
    let (out400, live400) = run(&src200, tag, tag, 400);
    let (_, ctl200) = run(&program("leak493_21_control_bytes"), tag, "leak493_21_control_bytes", 200);
    let (_, ctl400) = run(&program("leak493_21_control_bytes"), tag, "leak493_21_control_bytes", 400);
    assert_ne!(out200, out400);
    assert_eq!((live200, live400), (ctl200, ctl400), "b1889 live blocks must equal control (6/6)");
}
