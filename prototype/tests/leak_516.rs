//! Lane 516 leak and sanitizer checks (lane 505x FINDING 1, lane 505 FINDING 1): the leak_486.rs method at n=200 and n=400, with a control.
//!
//! A struct literal or an enum variant constructor given to a `borrow` parameter, so the temporary receiver of a `borrow self` method
//! (`R { buf: bytes_new(8), n: 1 }.tot()`), was read, passed and never released by the AST C emitter: the live blocks at exit grew with the
//! call count (`live_`). Each loop program `tests/programs/leak516_*.cm` is emitted as C, built with `gcc -O2 -Wall -Werror`, run with
//! `CAIMAN_STATS=1`, and its live blocks at exit must be equal for the two counts and equal to its control's (the same literal bound by a
//! `let`). The `san_` functions build the C of the `c516_*` and `leak516_*` programs with `-fsanitize=address,undefined` at `-O0` and `-O2`,
//! run it with leak detection, and compare stdout with the interpreter's: no report, no difference (the family is invisible to LeakSanitizer,
//! so the `live_` tests carry the evidence). The `pin_` tests pass on the base and on the head.
//!
//! Generated files go to `scratch/leak_516/` (git-ignored).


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
    let dir = repo_prototype().join("../scratch/leak_516");
    fs::create_dir_all(&dir).expect("create scratch/leak_516");
    dir
}

fn program(name: &str) -> PathBuf {
    repo_prototype().join("tests/programs").join(format!("{name}.cm"))
}

/// The tracked repro of lane 292 whose receiver is a literal after a `recv` (F1 l11).
fn p11() -> PathBuf {
    repo_prototype().join("tests/repros_292/p11_ok.cm")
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
    // n = 0: a program with no loop count (the p11 shape): run as it is.
    assert!(n == 0 || text.contains(COUNT_LINE), "{} has no `{}` line to set the count", src.display(), COUNT_LINE);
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
    // C1: the output at this count is the interpreter's (the trace lines `step ...` of CAIMAN_TRACE=on are not program output).
    let interp = Command::new(BIN).arg(&prog).output().expect("run the interpreter");
    assert!(interp.status.success(), "{name} at n={n}: the interpreter failed: {}", String::from_utf8_lossy(&interp.stderr));
    // With the trace on, a `print` appears as `step N: riverflow 0 prints: <text>`; the other `step` lines are the trace's own.
    let c_lines: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| if l.starts_with("step ") { l.split_once(" prints: ").map(|(_, t)| t.to_string()) } else { Some(l.to_string()) })
        .collect();
    let i_lines: Vec<String> = String::from_utf8_lossy(&interp.stdout).lines().map(str::to_string).collect();
    assert_eq!(c_lines, i_lines, "{name} at n={n}: C stdout differs from the interpreter's");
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


/// The live blocks of the program at `src` run as it is (it has no loop count) against its twin's.
fn check_fixed(tag: &str, src: &Path, name: &str, control: &str) -> (u64, u64) {
    let (out, live) = run(src, tag, name, 0);
    let (_, ctl) = run(&program(control), tag, control, 0);
    eprintln!("{name}: live={live}; control {control}: live={ctl} (stdout {out:?})");
    assert_eq!(live, ctl, "{name}: live blocks differ from the control {control}");
    (live, ctl)
}

// ---- Live blocks (C1): the loop forms of F1; each fails on the base with 206 and 406 (406 and 806 for two owned fields) ----
#[test]
fn live_01_struct_literal_receiver_of_a_borrow_self_method() {
    check("live_01_struct_literal_receiver_of_a_borrow_self_method", "leak516_01_receiver", "leak516_01_control_receiver");
}

#[test]
fn live_02_enum_variant_receiver() {
    check("live_02_enum_variant_receiver", "leak516_02_variant", "leak516_02_control_variant");
}

#[test]
fn live_03_literal_receiver_in_the_loop_body_of_main() {
    check("live_03_literal_receiver_in_the_loop_body_of_main", "leak516_03_loop_body", "leak516_03_control_loop_body");
}

#[test]
fn live_04_literal_receiver_is_an_operand_of_another_call() {
    check("live_04_literal_receiver_is_an_operand_of_another_call", "leak516_04_operand", "leak516_04_control_operand");
}

#[test]
fn live_05_two_owned_fields() {
    check("live_05_two_owned_fields", "leak516_05_two_fields", "leak516_05_control_two_fields");
}

#[test]
fn live_06_literal_that_moves_a_bound_name_in() {
    check("live_06_literal_that_moves_a_bound_name_in", "leak516_06_moved_name", "leak516_06_control_moved_name");
}

#[test]
fn live_07_nested_record_in_the_literal() {
    check("live_07_nested_record_in_the_literal", "leak516_07_nested", "leak516_07_control_nested");
}

#[test]
fn live_08_vec_field() {
    check("live_08_vec_field", "leak516_08_vec_field", "leak516_08_control_vec_field");
}

#[test]
fn live_09_option_bytes_field_next_to_a_bytes() {
    check("live_09_option_bytes_field_next_to_a_bytes", "leak516_09_option_field", "leak516_09_control_option_field");
}

#[test]
fn live_10_plain_function_with_a_borrow_parameter() {
    check("live_10_plain_function_with_a_borrow_parameter", "leak516_10_plain_borrow_fn", "leak516_10_control_plain_borrow_fn");
}

#[test]
fn live_11_generic_function_with_a_borrow_t_parameter() {
    check("live_11_generic_function_with_a_borrow_t_parameter", "leak516_11_generic", "leak516_11_control_generic");
}

#[test]
fn live_12_p11_ok_shape_leaves_the_live_blocks_of_its_twin() {
    let (live, _) = check_fixed("live_12_p11_ok_shape_leaves_the_live_blocks_of_its_twin", &p11(), "p11_ok", "leak516_12_control_p11_twin");
    assert_eq!(live, 6, "p11_ok: 6 live blocks matching twin after B-473 freed the channel");
}

// ---- Values and sanitizers (C2): the C of each program prints the interpreter's lines under ASan and UBSan at -O0 and -O2 ----
#[test]
fn san_c516_all_shapes_of_f1_once() {
    sanitized_both("san_c516_all_shapes_of_f1_once", &["c516_01_shapes"]);
}

#[test]
fn san_c516_moved_name_and_two_borrow_parameters() {
    sanitized_both("san_c516_moved_name_and_two_borrow_parameters", &["c516_03_moved_name", "c516_04_two_borrow_params"]);
}

#[test]
fn san_leak516_loop_forms_receiver_variant_operand_plain_generic() {
    sanitized_both(
        "san_leak516_loop_forms_receiver_variant_operand_plain_generic",
        &["leak516_01_receiver", "leak516_02_variant", "leak516_03_loop_body", "leak516_04_operand", "leak516_10_plain_borrow_fn", "leak516_11_generic"],
    );
}

#[test]
fn san_leak516_loop_forms_owned_parts_and_moved_name() {
    sanitized_both(
        "san_leak516_loop_forms_owned_parts_and_moved_name",
        &["leak516_05_two_fields", "leak516_06_moved_name", "leak516_07_nested", "leak516_08_vec_field", "leak516_09_option_field"],
    );
}

#[test]
fn san_p11_ok_literal_receiver_after_a_recv() {
    sanitized_at("san_p11_ok_literal_receiver_after_a_recv", "p11_ok", &p11(), "-O0");
    sanitized_at("san_p11_ok_literal_receiver_after_a_recv", "p11_ok", &p11(), "-O2");
}

// ---- Pins (C2): right on the base, right on the head; a widened rule must not free these twice ----
#[test]
fn pin_record_without_an_owned_part() {
    sanitized_both("pin_record_without_an_owned_part", &["leak516_20_pin_no_owned"]);
    check("pin_record_without_an_owned_part", "leak516_20_pin_no_owned", "leak516_20_control_no_owned");
}

#[test]
fn pin_counted_record() {
    sanitized_both("pin_counted_record", &["leak516_21_pin_counted"]);
    check("pin_counted_record", "leak516_21_pin_counted", "leak516_21_control_counted");
}

#[test]
fn pin_lane_120_node_literal_is_released_by_its_count_once() {
    sanitized_both("pin_lane_120_node_literal_is_released_by_its_count_once", &["leak516_22_pin_node", "c516_02_pins"]);
    check("pin_lane_120_node_literal_is_released_by_its_count_once", "leak516_22_pin_node", "leak516_22_control_node");
}

#[test]
fn pin_bound_twins_leave_six_live_blocks_at_both_sizes() {
    for c in [
        "leak516_01_control_receiver",
        "leak516_02_control_variant",
        "leak516_03_control_loop_body",
        "leak516_04_control_operand",
        "leak516_05_control_two_fields",
        "leak516_06_control_moved_name",
        "leak516_07_control_nested",
        "leak516_08_control_vec_field",
        "leak516_09_control_option_field",
        "leak516_10_control_plain_borrow_fn",
        "leak516_11_control_generic",
    ] {
        let (_, small) = run(&program(c), "pin_bound_twins_leave_six_live_blocks_at_both_sizes", c, 200);
        let (_, large) = run(&program(c), "pin_bound_twins_leave_six_live_blocks_at_both_sizes", c, 400);
        assert_eq!((small, large), (6, 6), "{c}: the bound twin leaves 6 live blocks at both sizes");
    }
}

#[test]
fn pin_bound_name_moved_into_the_literal_is_freed_once_and_never_twice() {
    // The values and the sanitizers (a double free of the moved name reports): they pass on the base. The live blocks of this shape
    // against its control are `live_06_*`: l06 leaks on the base (206 and 406), so that half cannot be a pin.
    sanitized_both("pin_bound_name_moved_into_the_literal_is_freed_once_and_never_twice", &["leak516_06_moved_name", "c516_03_moved_name"]);
}
