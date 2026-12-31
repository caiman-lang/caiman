//! Lane 509 leak and sanitizer checks (B-1684, B-1685; lane 444a FINDINGS 2 and 4): the leak_486.rs method at n=200 and n=400, with a
//! control.
//!
//! `opt_`: an `Option[H]` of a record `H { t: Option[T], b: Bytes }` that holds a counted node (`T`, a lane 120 recursive `unique type`) and
//! also a buffer outside it is freed by tag with the node count released once (`dyn_owned`): each loop program's live blocks at exit must be
//! equal for the two counts and equal to its control's, and its output equals the interpreter's. The sanitizer functions build the C with
//! `-fsanitize=address,undefined` at `-O0` and `-O2`, run it with leak detection, and compare stdout with the interpreter's.
//! `chunk_`: a recursive record with a `Result` field (`unique type Chunk { .., next: Result[ConvertError, Chunk] }`) declares one `Result`
//! struct for the pair (`cty`), so gcc accepts the C and it prints the interpreter's lines; the emitted C is grepped for the typedef count.
//! `pin_`: shapes that are right on the base and must stay so.
//!
//! Generated files go to `scratch/leak_509/` (git-ignored).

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
    let dir = repo_prototype().join("../scratch/leak_509");
    fs::create_dir_all(&dir).expect("create scratch/leak_509");
    dir
}

fn program(name: &str) -> PathBuf {
    repo_prototype().join("tests/programs").join(format!("{name}.cm"))
}

/// Runs the program at `src` with its loop count set to `n`; returns its stdout (the compiled program's, not traced) and the live blocks at
/// exit. The stdout must equal the interpreter's. `tag` is the calling test's name: every generated file name carries it, so two tests
/// that run the same program (a shared control) never write or run the same file in parallel (443a B1 and B4).
fn run(src: &Path, tag: &str, name: &str, n: u32) -> (String, u64) {
    let text = fs::read_to_string(src).expect("read the program");
    assert!(text.contains(COUNT_LINE), "{} has no `{}` line to set the count", src.display(), COUNT_LINE);
    let dir = scratch();
    let prog = dir.join(format!("{tag}__{name}_{n}.cm"));
    fs::write(&prog, text.replace(COUNT_LINE, &format!("let n = {};", n))).expect("write the program");
    let interp = Command::new(BIN).arg(&prog).output().expect("run the interpreter");
    assert!(interp.status.success(), "{name}: the interpreter failed: {}", String::from_utf8_lossy(&interp.stderr));
    let c = dir.join(format!("{tag}__{name}_{n}.c"));
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(format!("{tag}__{name}_{n}"));
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let plain = Command::new(&bin).output().expect("run the program");
    assert!(plain.status.success(), "{name} at n={n} failed: {}", String::from_utf8_lossy(&plain.stderr));
    assert_eq!(String::from_utf8_lossy(&plain.stdout), String::from_utf8_lossy(&interp.stdout), "{name} at n={n}: C stdout differs from the interpreter's");
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    assert!(out.status.success(), "{name} at n={n} failed: {}", String::from_utf8_lossy(&out.stderr));
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    (String::from_utf8_lossy(&plain.stdout).to_string(), live.parse().expect("live is a number"))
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

/// Emits the C of `name`, builds it with the sanitizers at `opt`, runs it with leak detection, and checks stdout against the interpreter's.
fn sanitized(tag: &str, name: &str, opt: &str) -> String {
    let dir = scratch();
    let src = program(name);
    let interp = Command::new(BIN).arg(&src).output().expect("run the interpreter");
    assert!(interp.status.success(), "{name}: the interpreter failed: {}", String::from_utf8_lossy(&interp.stderr));
    let c = dir.join(format!("{tag}__{name}_san.c"));
    let emit = Command::new(BIN).arg("--emit-c").arg(&src).arg("-o").arg(&c).output().expect("run --emit-c");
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
    fs::read_to_string(&c).expect("read the emitted C")
}

fn sanitized_both(tag: &str, names: &[&str]) {
    for n in names {
        for opt in ["-O0", "-O2"] {
            sanitized(tag, n, opt);
        }
    }
}

/// The number of `Result` structs of the `Chunk` pair the emitted C declares (a typedef whose `ok` member is the node pointer).
fn chunk_result_typedefs(c: &str) -> usize {
    c.lines().filter(|l| l.starts_with("typedef struct R") && l.contains("S_Chunk* ok;")).count()
}

// ---- Family 1 (C1, B-1684): an `Option[H]` of a record holding a node and a buffer (base: live 206 and 406 for the first body) ----
#[test]
fn opt_some_bound_by_a_let() {
    check("opt_some_bound_by_a_let", "leak509_01_opt_let", "leak509_02_opt_ctl_let");
}

#[test]
fn opt_some_returned_by_a_call_and_matched() {
    check("opt_some_returned_by_a_call_and_matched", "leak509_03_opt_match_call", "leak509_04_opt_ctl_read");
}

#[test]
fn opt_some_of_a_record_whose_node_is_none() {
    check("opt_some_of_a_record_whose_node_is_none", "leak509_05_opt_none_node", "leak509_02_opt_ctl_let");
}

#[test]
fn opt_call_temporary_passed_to_a_function_that_ignores_it() {
    check("opt_call_temporary_passed_to_a_function_that_ignores_it", "leak509_06_opt_eat", "leak509_02_opt_ctl_let");
}

#[test]
fn opt_named_option_read_by_a_match() {
    check("opt_named_option_read_by_a_match", "leak509_07_opt_named_match", "leak509_04_opt_ctl_read");
}

#[test]
fn opt_named_option_moved_into_a_function() {
    check("opt_named_option_moved_into_a_function", "leak509_12_opt_moved_into_fn", "leak509_04_opt_ctl_read");
}

#[test]
fn opt_some_and_none_returned_in_turn_and_matched() {
    check("opt_some_and_none_returned_in_turn_and_matched", "leak509_13_opt_returned_matched", "leak509_04_opt_ctl_read");
}

/// Both channel programs hold what the head frees: the H sent by a call result comes back as an `Option[H]` of `try_recv` (the control
/// leaks on the base too), so the two must agree with each other and not grow.
#[test]
fn opt_sent_over_a_channel_and_received() {
    check("opt_sent_over_a_channel_and_received", "leak509_14_opt_channel", "leak509_15_opt_chan_ctl");
}

#[test]
fn opt_loop_forms_print_what_the_interpreter_prints() {
    sanitized_both(
        "opt_loop_forms_print_what_the_interpreter_prints",
        &[
            "leak509_01_opt_let",
            "leak509_03_opt_match_call",
            "leak509_05_opt_none_node",
            "leak509_06_opt_eat",
            "leak509_07_opt_named_match",
            "leak509_12_opt_moved_into_fn",
            "leak509_13_opt_returned_matched",
            "leak509_14_opt_channel",
        ],
    );
}

// ---- Family 2 (C2, B-1685): a recursive record with a `Result` field (base: gcc "incompatible types when assigning to type 'R1' from type 'R2'") ----
fn chunk(tag: &str, name: &str) {
    for opt in ["-O0", "-O2"] {
        let c = sanitized(tag, name, opt);
        assert_eq!(chunk_result_typedefs(&c), 1, "{name} {opt}: the emitted C must declare one Result struct for (ConvertError, Chunk)");
    }
}

#[test]
fn chunk_built_by_a_let_in_main() {
    chunk("chunk_built_by_a_let_in_main", "c509_01_chunk_let");
}

#[test]
fn chunk_built_in_a_function_called_from_main() {
    chunk("chunk_built_in_a_function_called_from_main", "c509_02_chunk_go");
}

#[test]
fn chunk_built_in_two_functions() {
    chunk("chunk_built_in_two_functions", "c509_03_chunk_ab");
}

#[test]
fn chunk_ok_returned_from_a_function() {
    chunk("chunk_ok_returned_from_a_function", "c509_04_chunk_ok_ret");
}

#[test]
fn chunk_destructured_with_the_result_field_discarded() {
    chunk("chunk_destructured_with_the_result_field_discarded", "c509_05_chunk_destructure");
}

// ---- Family 3 (validator 509a, blocking item 1): a counted holder taken out of a node by a destructuring `let` or a node enum arm and
// moved on to an owner is freed once (head before the fix round: heap-use-after-free of `b`; the base had it for `H` and `Result[E, H]`) ----
#[test]
fn node_holding_an_option_of_a_holder_destructured_and_moved_on() {
    sanitized_both("node_holding_an_option_of_a_holder_destructured_and_moved_on", &["c509_08_node_holds_opt_destructure", "c509_09_node_holds_opt_match"]);
}

#[test]
fn node_enum_variant_holding_an_option_of_a_holder_matched_and_moved_on() {
    sanitized_both("node_enum_variant_holding_an_option_of_a_holder_matched_and_moved_on", &["c509_10_node_enum_variant"]);
}

#[test]
fn node_holding_a_holder_or_a_result_of_one_destructured_and_moved_on() {
    sanitized_both("node_holding_a_holder_or_a_result_of_one_destructured_and_moved_on", &["c509_11_node_holds_h", "c509_12_node_holds_result_h"]);
}

#[test]
fn node_holding_an_option_of_a_holder_in_a_loop() {
    check("node_holding_an_option_of_a_holder_in_a_loop", "leak509_16_node_holds_opt_loop", "leak509_04_opt_ctl_read");
    sanitized_both("node_holding_an_option_of_a_holder_in_a_loop", &["leak509_16_node_holds_opt_loop"]);
}

#[test]
fn node_enum_variant_holding_an_option_of_a_holder_in_a_loop() {
    check("node_enum_variant_holding_an_option_of_a_holder_in_a_loop", "leak509_17_node_enum_variant_loop", "leak509_04_opt_ctl_read");
    sanitized_both("node_enum_variant_holding_an_option_of_a_holder_in_a_loop", &["leak509_17_node_enum_variant_loop"]);
}

// ---- Pins (right on the base, and must stay so) ----
#[test]
fn pin_user_enum_of_the_same_record() {
    check("pin_user_enum_of_the_same_record", "leak509_08_pin_enum", "leak509_04_opt_ctl_read");
}

#[test]
fn pin_result_of_the_same_record() {
    check("pin_result_of_the_same_record", "leak509_09_pin_result", "leak509_04_opt_ctl_read");
}

#[test]
fn pin_option_of_a_record_with_a_plain_record_in_place_of_the_node() {
    check("pin_option_of_a_record_with_a_plain_record_in_place_of_the_node", "leak509_10_pin_plain_record", "leak509_04_opt_ctl_read");
}

#[test]
fn pin_option_chunk_node_niche_twin() {
    sanitized_both("pin_option_chunk_node_niche_twin", &["c509_06_pin_option_chunk"]);
}

#[test]
fn pin_two_recursive_records_share_an_error_type() {
    sanitized_both("pin_two_recursive_records_share_an_error_type", &["c509_07_chunk_two_records"]);
}
