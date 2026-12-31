//! Lane 511 leak and sanitizer checks (B-1611, B-1612; lane 452a N1): the leak_511.rs method at n=200 and n=400, with a control.
//!
//! A Vec that an expression reads from a temporary nothing else names, a field of a call result (`bag(k).items[0]`,
//! `vec_len(bag(k).items)`, `mko(i).inner.items[1]`) or the result of `h.join()`, is freed by the read (`field_`, `join_`). The Vec of
//! a named record or a `borrow` parameter is read in place and never freed by the read, and a Vec that a call returns is freed once
//! (`pin_`; they pass on the base). Each loop program `tests/programs/leak511_*.cm` is emitted as C, built with `gcc -O2 -Wall -Werror`,
//! run with `CAIMAN_STATS=1`, and its live blocks at exit must be equal for the two counts and equal to its control's (a control binds the
//! temporary by a `let`). The sanitizer functions build the C of the `c511_*` programs (vec_fill and vec_len only, so the MIR executor runs them too: `tools/engines_agree.py` says AGREE) and of the `leak511_*` programs (the index reads, which the MIR executor does not lower) with
//! `-fsanitize=address,undefined` at `-O0` and `-O2`, run it with leak detection, and compare stdout with the interpreter's: no report,
//! no difference. LeakSanitizer does not see this family (lane 443e), so the live-block counts are the evidence.
//!
//! Generated files go to `scratch/leak_511/` (git-ignored).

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
    let dir = repo_prototype().join("../scratch/leak_511");
    fs::create_dir_all(&dir).expect("create scratch/leak_511");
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

/// `check` for a Vec[Str] program: lane 452 pins every Str stored in a Vec (one block a turn, B-1614), so the live blocks grow with the count
/// in the program and in its control alike. They must be equal to the control's at both sizes (206 and 406), and no more.
fn check_like_control(tag: &str, name: &str, control: &str) {
    let (out_small, live_small) = run(&program(name), tag, name, 200);
    let (out_large, live_large) = run(&program(name), tag, name, 400);
    let (_, ctl_small) = run(&program(control), tag, control, 200);
    let (_, ctl_large) = run(&program(control), tag, control, 400);
    eprintln!("{name}: n=200 live={live_small}; n=400 live={live_large}; control {control}: n=200 live={ctl_small}; n=400 live={ctl_large}");
    assert_ne!(out_small, out_large, "the two runs must differ in their count (the program ran with the new count)");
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

// ---- C1: the field forms (base: the live blocks are above the control's) ----
#[test]
fn field_two_evaluations_a_turn_leave_the_live_blocks_of_the_control() {
    let t = "field_two_evaluations_a_turn_leave_the_live_blocks_of_the_control";
    sanitized_both(t, &["leak511_01_field_two_eval"]);
    check(t, "leak511_01_field_two_eval", "leak511_20_control_let");
}

#[test]
fn field_one_evaluation_vec_len_leaves_the_live_blocks_of_the_control() {
    let t = "field_one_evaluation_vec_len_leaves_the_live_blocks_of_the_control";
    sanitized_both(t, &["leak511_02_field_one_eval"]);
    check(t, "leak511_02_field_one_eval", "leak511_20_control_let");
}

#[test]
fn field_of_a_field_leaves_the_live_blocks_of_the_control() {
    let t = "field_of_a_field_leaves_the_live_blocks_of_the_control";
    sanitized_both(t, &["leak511_03_field_of_field"]);
    check(t, "leak511_03_field_of_field", "leak511_21_control_field_of_field");
}

#[test]
fn field_if_yield_into_an_index_read_leaves_the_live_blocks_of_the_control() {
    let t = "field_if_yield_into_an_index_read_leaves_the_live_blocks_of_the_control";
    sanitized_both(t, &["leak511_04_if_field"]);
    check(t, "leak511_04_if_field", "leak511_20_control_let");
}

#[test]
fn field_vec_str_leaves_the_live_blocks_of_the_let_control() {
    let t = "field_vec_str_leaves_the_live_blocks_of_the_let_control";
    sanitized_both(t, &["leak511_05_str_field"]);
    check_like_control(t, "leak511_05_str_field", "leak511_22_control_str_let");
}

#[test]
fn field_shapes_print_what_the_interpreter_prints() {
    sanitized_both("field_shapes_print_what_the_interpreter_prints", &["c511_01_field_len", "c511_04_control_flow", "c511_05_str_len", "leak511_41_idx_field_reads", "leak511_42_idx_str_field", "leak511_45_idx_control_flow"]);
}

// ---- C2: the join forms (base: 206 and 406 against the control's 6 and 6) ----
#[test]
fn join_index_leaves_the_live_blocks_of_the_control() {
    let t = "join_index_leaves_the_live_blocks_of_the_control";
    sanitized_both(t, &["leak511_06_join_index"]);
    check(t, "leak511_06_join_index", "leak511_23_control_join_let");
}

#[test]
fn join_vec_len_leaves_the_live_blocks_of_the_control() {
    let t = "join_vec_len_leaves_the_live_blocks_of_the_control";
    sanitized_both(t, &["leak511_07_join_len"]);
    check(t, "leak511_07_join_len", "leak511_23_control_join_let");
}

#[test]
fn join_vec_str_leaves_the_live_blocks_of_the_let_control() {
    let t = "join_vec_str_leaves_the_live_blocks_of_the_let_control";
    sanitized_both(t, &["leak511_08_join_str"]);
    check_like_control(t, "leak511_08_join_str", "leak511_24_control_join_str_let");
}

#[test]
fn join_shapes_print_what_the_interpreter_prints() {
    sanitized_both("join_shapes_print_what_the_interpreter_prints", &["c511_02_join_len", "leak511_43_idx_join"]);
}

// ---- Pins: pass on the base and on the head; the Vec of a name is read in place and a call's Vec is freed once ----
#[test]
fn pin_tag_only_read_of_a_call_result() {
    let t = "pin_tag_only_read_of_a_call_result";
    sanitized_both(t, &["leak511_30_pin_tag_only"]);
    check(t, "leak511_30_pin_tag_only", "leak511_20_control_let");
}

#[test]
fn pin_call_that_returns_a_vec_read_twice() {
    let t = "pin_call_that_returns_a_vec_read_twice";
    sanitized_both(t, &["leak511_31_pin_call_vec"]);
    check(t, "leak511_31_pin_call_vec", "leak511_20_control_let");
}

#[test]
fn pin_named_record_vec_read_three_times_in_place() {
    let t = "pin_named_record_vec_read_three_times_in_place";
    sanitized_both(t, &["leak511_32_pin_named_three_reads"]);
    check(t, "leak511_32_pin_named_three_reads", "leak511_20_control_let");
}

#[test]
fn pin_join_bound_by_a_let_is_unchanged() {
    let t = "pin_join_bound_by_a_let_is_unchanged";
    sanitized_both(t, &["leak511_33_pin_join_let"]);
    check(t, "leak511_33_pin_join_let", "leak511_23_control_join_let");
}

#[test]
fn pin_borrow_parameter_vec_field_is_read_in_place() {
    let t = "pin_borrow_parameter_vec_field_is_read_in_place";
    sanitized_both(t, &["leak511_34_pin_borrow_param"]);
    check(t, "leak511_34_pin_borrow_param", "leak511_20_control_let");
}

#[test]
fn pin_reads_that_must_not_free_print_what_the_interpreter_prints() {
    sanitized_both("pin_reads_that_must_not_free_print_what_the_interpreter_prints", &["c511_03_pins", "leak511_44_idx_pins"]);
}

#[test]
fn b1933_block_moved_let_record_field_is_flat() {
    let tag = "b1933_block_moved_let_record_field_is_flat";
    let dir = scratch();
    let src = dir.join(format!("{tag}.cm"));
    let body = "\
unique type Inner { items: Vec[Int] }
unique type Bag { items: Vec[Int], inner: Inner, other: Bytes, tag: Int }
fn bag(k: Int): Bag {
    Bag { items: [k, 2, 3], inner: Inner { items: [k + 1, 4] }, other: bytes_new(4), tag: k }
}
fn lenb(v: borrow Vec[Int]): Int { vec_len(v) }
fn run(n: Int): Int {
    var i = 0;
    var s = 0;
    while i < n {
        let b1 = bag(i);
        let b2 = bag(i + 1);
        let b3 = bag(i + 2);
        let b4 = bag(i + 3);
        s = s + { b1 }.items[0] + vec_len({ b2 }.items) + lenb({ b3 }.inner.items);
        s = s + (if i % 2 == 0 { b4 } else { bag(i + 4) }).items[0];
        i = i + 1;
    }
    s
}
pub fn main() {
    let n = 200;
    print(run(n));
}
";
    fs::write(&src, body).expect("write b1933 program");
    for opt in ["-O0", "-O2"] {
        sanitized_at(tag, tag, &src, opt);
    }
    let (out_small, live_small) = run(&src, tag, tag, 200);
    let (out_large, live_large) = run(&src, tag, tag, 400);
    let (_, ctl_small) = run(&program("leak511_20_control_let"), tag, "leak511_20_control_let", 200);
    let (_, ctl_large) = run(&program("leak511_20_control_let"), tag, "leak511_20_control_let", 400);
    assert_ne!(out_small, out_large);
    assert_eq!((live_small, live_large), (ctl_small, ctl_large), "b1933 live blocks must equal control (6/6)");
}
