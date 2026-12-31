//! Lane 508 leak and sanitizer checks (B-1683, B-1551; lane 444a FINDING 1, lane 445v FINDING 4): the leak_486.rs method at n=200 and n=400,
//! with a control.
//!
//! A destructuring `let` with a rest pattern (`let Q { k, .. } = q;`) consumes the record; the fields it leaves unbound (a `Bytes`, a record
//! that owns a `Bytes`, a `Vec`, an `Option` or `Result` that holds a buffer) are freed at the end of the scope like a bound field (`rest_`
//! tests, each failing on the base). The `owned_` tests are pins that pass on the base and on the head: a node owner keeps its answer, an
//! Int-only record has nothing to free, a bound field that moves on is freed once. Each loop program `tests/programs/leak508_*.cm` is
//! emitted as C, built with `gcc -O2 -Wall -Werror`, run with `CAIMAN_STATS=1`, and its live blocks at exit must be equal for the two counts
//! and equal to its control's (`check`; the cancel form, whose runtime blocks grow with the count, is compared with its control at each count,
//! `check_same`). The `san_` functions build the C of the `c508_*` and `leak508_*` programs with `-fsanitize=address,undefined` at `-O0` and
//! `-O2`, run it with leak detection, and compare stdout with the interpreter's: no report, no difference.
//!
//! Generated files go to `scratch/leak_508/` (git-ignored).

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
    let dir = repo_prototype().join("../scratch/leak_508");
    fs::create_dir_all(&dir).expect("create scratch/leak_508");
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

/// The live blocks of `name` and `control` at n=200 and n=400, equal pairwise (for a form whose runtime blocks grow with the count).
fn check_same(tag: &str, name: &str, control: &str) {
    let mut pairs = Vec::new();
    for n in [200, 400] {
        let (out, live) = run(&program(name), tag, name, n);
        let (_, ctl) = run(&program(control), tag, control, n);
        eprintln!("{name}: n={n} live={live}; control {control}: n={n} live={ctl}");
        pairs.push((out, live, ctl));
    }
    assert_ne!(pairs[0].0, pairs[1].0, "the two runs must differ in their count");
    for (i, n) in [200, 400].iter().enumerate() {
        assert_eq!(pairs[i].1, pairs[i].2, "{name}: n={n}: live blocks {} differ from the control {control}'s {}", pairs[i].1, pairs[i].2);
    }
}

// ---- C1: a rest pattern leaves no block a turn (each fails on the base with live blocks above the control's) ----
#[test]
fn rest_q_with_k_kept_frees_the_unbound_fields() {
    check("rest_q_with_k_kept_frees_the_unbound_fields", "leak508_01_q_k_kept", "leak508_00_q_ctl");
}

#[test]
fn rest_q_with_t_kept_frees_the_unbound_bytes() {
    check("rest_q_with_t_kept_frees_the_unbound_bytes", "leak508_02_q_t_kept", "leak508_00_q_ctl");
}

#[test]
fn rest_of_a_call_result_frees_the_unbound_fields() {
    check("rest_of_a_call_result_frees_the_unbound_fields", "leak508_03_q_call_result", "leak508_00_q_ctl");
}

#[test]
fn rest_of_a_parameter_frees_the_unbound_fields() {
    check("rest_of_a_parameter_frees_the_unbound_fields", "leak508_04_q_param", "leak508_00_q_ctl");
}

#[test]
fn rest_keeping_nothing_frees_every_field() {
    check("rest_keeping_nothing_frees_every_field", "leak508_05_q_nothing_kept", "leak508_00_q_ctl");
}

#[test]
fn rest_then_continue_frees_the_unbound_fields() {
    check("rest_then_continue_frees_the_unbound_fields", "leak508_06_q_continue", "leak508_00_q_ctl");
}

#[test]
fn rest_of_the_holder_of_b1551_frees_the_unbound_bytes() {
    check("rest_of_the_holder_of_b1551_frees_the_unbound_bytes", "leak508_07_h_holder", "leak508_07c_h_ctl");
}

#[test]
fn rest_leaving_a_vec_unbound_frees_it() {
    check("rest_leaving_a_vec_unbound_frees_it", "leak508_08_v_vec_unbound", "leak508_08c_v_ctl");
}

#[test]
fn rest_leaving_an_option_and_a_result_unbound_frees_them() {
    check("rest_leaving_an_option_and_a_result_unbound_frees_them", "leak508_09_w_opt_res_unbound", "leak508_09c_w_ctl");
}

#[test]
fn rest_leaving_a_counted_holder_unbound_frees_its_buffers() {
    check("rest_leaving_a_counted_holder_unbound_frees_its_buffers", "leak508_11_r4_counted_holder", "leak508_11c_r4_holder_ctl");
}

#[test]
fn rest_in_a_cancelled_riverflow_is_freed_by_the_frame_drop() {
    check_same("rest_in_a_cancelled_riverflow_is_freed_by_the_frame_drop", "leak508_10_q_cancel_rest", "leak508_10c_q_cancel_ctl");
}

// ---- C2: pins that pass on the base and on the head (a node owner keeps its answer; nothing is freed twice) ----
#[test]
fn owned_node_with_rest_keeps_its_answer() {
    check("owned_node_with_rest_keeps_its_answer", "leak508_p1_node_rest", "leak508_p1c_chunk_ctl");
    sanitized_both("owned_node_with_rest_keeps_its_answer", &["leak508_p1_node_rest"]);
}

#[test]
fn owned_int_only_record_with_rest_has_nothing_to_free() {
    check("owned_int_only_record_with_rest_has_nothing_to_free", "leak508_p2_int_only", "leak508_p2c_int_ctl");
    sanitized_both("owned_int_only_record_with_rest_has_nothing_to_free", &["leak508_p2_int_only"]);
}

#[test]
fn owned_record_with_every_field_bound_is_freed_once() {
    check("owned_record_with_every_field_bound_is_freed_once", "leak508_00_q_ctl", "leak508_p2c_int_ctl");
    sanitized_both("owned_record_with_every_field_bound_is_freed_once", &["leak508_00_q_ctl", "leak508_07c_h_ctl", "leak508_08c_v_ctl", "leak508_09c_w_ctl"]);
}

#[test]
fn owned_kept_field_moved_into_an_owning_function_is_freed_once() {
    check("owned_kept_field_moved_into_an_owning_function_is_freed_once", "leak508_p3_moved_on", "leak508_00_q_ctl");
    sanitized_both("owned_kept_field_moved_into_an_owning_function_is_freed_once", &["leak508_p3_moved_on", "c508_08_rest_kept_field_moved_on"]);
}

// ---- sanitizers at -O0 and -O2 against the interpreter ----
#[test]
fn san_c508_if_and_match_arms() {
    sanitized_both("san_c508_if_and_match_arms", &["c508_01_rest_in_if_and_match"]);
}

#[test]
fn san_c508_loop_exits() {
    sanitized_both("san_c508_loop_exits", &["c508_02_rest_break_continue", "c508_03_rest_early_return"]);
}

#[test]
fn san_c508_try_err_and_generic() {
    sanitized_both("san_c508_try_err_and_generic", &["c508_04_rest_try_err", "c508_05_rest_generic"]);
}

#[test]
fn san_c508_var_local_and_owned_kinds() {
    sanitized_both("san_c508_var_local_and_owned_kinds", &["c508_06_rest_var_local", "c508_07_rest_owned_kinds"]);
}

#[test]
fn san_leak508_q_forms() {
    sanitized_both(
        "san_leak508_q_forms",
        &[
            "leak508_01_q_k_kept",
            "leak508_02_q_t_kept",
            "leak508_03_q_call_result",
            "leak508_04_q_param",
            "leak508_05_q_nothing_kept",
            "leak508_06_q_continue",
        ],
    );
}

#[test]
fn san_leak508_holder_vec_option_result_and_cancel() {
    sanitized_both(
        "san_leak508_holder_vec_option_result_and_cancel",
        &["leak508_07_h_holder", "leak508_08_v_vec_unbound", "leak508_09_w_opt_res_unbound", "leak508_10_q_cancel_rest", "leak508_10c_q_cancel_ctl", "leak508_11_r4_counted_holder", "leak508_11c_r4_holder_ctl"],
    );
}
