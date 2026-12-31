//! Lane 545 leak checks (lane 518 goal writer FINDING 2): a counted `Str` taken with `own` and given to a reader or a keeper in C.
//! `tests/programs/leak545_lNN.cm` is one shape of `own(x)` in a loop; `leak545_lNN_ctl.cm` is its control (the same shape without
//! `own`). Each program is emitted as C, built with `gcc -O2 -Wall -Werror`, run with `CAIMAN_STATS=1` and `CAIMAN_TRACE=on`, and
//! the live blocks at exit are read at n=200 and n=400 (`live_`); the stdout of the C is compared with the interpreter's at both sizes.
//! `san_` runs every leak545 and c545 program under ASan and UBSan at -O0 and -O2 against the interpreter. `pin_` holds the
//! holders of `own(s)` that stay pinned (a pin is "no worse than the base", checked by number against the numbers measured on the base).
//! The `_late_` tests (T63 interaction fix) hold `own` of a late-typed `var` slot: pinned where the statement may assign it, a borrow
//! where it cannot or where a keeper retains it.
//!
//! Generated files go to `scratch/leak_545/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";

fn proto() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = proto().join("../scratch/leak_545");
    fs::create_dir_all(&dir).expect("create scratch/leak_545");
    dir
}

fn src(program: &str) -> PathBuf {
    proto().join("tests/programs").join(format!("{program}.cm"))
}

/// Emits the program with its count set to `n`; returns the .cm and .c paths.
fn emit(program: &str, n: u32) -> (PathBuf, PathBuf) {
    let text = fs::read_to_string(src(program)).expect("read the program");
    let dir = scratch();
    let prog = dir.join(format!("{program}_{n}.cm"));
    let text = if text.contains(COUNT_LINE) { text.replace(COUNT_LINE, &format!("let n = {};", n)) } else { text };
    fs::write(&prog, text).expect("write the program");
    let c = dir.join(format!("{program}_{n}.c"));
    let e = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().expect("emit");
    assert!(e.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&e.stderr));
    (prog, c)
}

fn build(c: &Path, flags: &[&str]) -> PathBuf {
    let bin = c.with_extension("");
    let cc = Command::new("gcc").args(flags).arg("-Wall").arg("-Werror").arg("-o").arg(&bin).arg(c).arg("-lm").output().expect("gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    bin
}

/// Live blocks at exit (gcc -O2), and the program's stdout.
fn live(program: &str, n: u32) -> u64 {
    let (prog, c) = emit(program, n);
    let bin = build(&c, &["-O2"]);
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run");
    assert!(out.status.success(), "{program} at n={n} failed: {}", String::from_utf8_lossy(&out.stderr));
    // The program's lines: the C binary run without the trace (the trace goes to stdout) against the interpreter's.
    let plain = Command::new(&bin).output().expect("run without the trace");
    let interp = Command::new(BIN).arg(&prog).output().expect("interpreter");
    assert_eq!(String::from_utf8_lossy(&interp.stdout), String::from_utf8_lossy(&plain.stdout), "{program} at n={n}: interpreter and C differ");
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    let line = err.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let v = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    v.parse().expect("number")
}

/// The program runs under ASan and UBSan with leak detection on, at -O0 and -O2: no report, the interpreter's stdout.
fn clean_under_asan(program: &str) {
    let (prog, c) = emit(program, 200);
    let interp = Command::new(BIN).arg(&prog).output().expect("interpreter");
    for opt in ["-O0", "-O2"] {
        let bin = build(&c, &[opt, "-g", "-DRT_FRAME_POISON", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"]);
        let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && !err.contains("ERROR:") && !err.contains("runtime error:"), "{program} {opt}: sanitizer report: {err}");
        assert_eq!(String::from_utf8_lossy(&interp.stdout), String::from_utf8_lossy(&out.stdout), "{program} {opt}: interpreter and C differ");
    }
}

/// C1: the live blocks of `program` at n=200 and n=400 equal its control's at each size; unless `grows`, the two sizes are equal.
fn like_control(program: &str, grows: bool) {
    let ctl = format!("{program}_ctl");
    let (s, l) = (live(program, 200), live(program, 400));
    let (cs, cl) = (live(&ctl, 200), live(&ctl, 400));
    eprintln!("{program}: n=200 live={s}; n=400 live={l}; control n=200 live={cs}; n=400 live={cl}");
    assert_eq!((s, l), (cs, cl), "{program}: live blocks differ from the control's (n=200: {s} against {cs}, n=400: {l} against {cl})");
    if !grows {
        assert_eq!(s, l, "{program}: live blocks grew with the iteration count (n=200: {s}, n=400: {l})");
    }
}

/// C2: no more live blocks than the base measured, at both sizes.
fn no_worse_than_base(program: &str, base200: u64, base400: u64) {
    let (s, l) = (live(program, 200), live(program, 400));
    eprintln!("{program}: n=200 live={s} (base {base200}); n=400 live={l} (base {base400})");
    assert!(s <= base200 && l <= base400, "{program}: more live blocks than the base (n=200: {s} against {base200}, n=400: {l} against {base400})");
    clean_under_asan(program);
}

#[test]
fn live_l01_a_name_given_to_a_borrow_parameter_is_freed() {
    like_control("leak545_l01", false);
}

#[test]
fn live_l02_the_borrow_of_a_name_given_to_a_borrow_parameter_is_freed() {
    like_control("leak545_l02", false);
}

#[test]
fn live_l03_a_binding_of_own_is_freed() {
    like_control("leak545_l03", false);
}

#[test]
fn live_l04_a_by_value_parameter_given_own_is_freed() {
    like_control("leak545_l04", false);
}

#[test]
fn live_l05_a_reader_of_own_is_freed() {
    like_control("leak545_l05", false);
}

#[test]
fn live_l06a_a_producer_inside_own_is_freed() {
    like_control("leak545_l06a", false);
}

#[test]
fn live_l06b_a_concatenation_inside_own_is_freed() {
    like_control("leak545_l06b", false);
}

#[test]
fn live_l07_the_copy_of_a_name_given_own_is_freed() {
    like_control("leak545_l07", false);
}

#[test]
fn live_l08_a_bound_borrow_of_own_is_freed() {
    like_control("leak545_l08", false);
}

#[test]
fn live_l09_keep_own_of_a_borrow_parameter_bound_by_let_is_freed() {
    like_control("leak545_l09_keep", false);
}

#[test]
fn live_l09_pass_own_of_a_borrow_parameter_given_to_a_by_value_parameter_is_freed() {
    like_control("leak545_l09_pass", false);
}

#[test]
fn live_l09_peek_own_of_a_borrow_parameter_read_by_len_is_freed() {
    like_control("leak545_l09_peek", false);
}

#[test]
fn san_every_leak545_and_c545_program_matches_the_interpreter_under_asan_and_ubsan() {
    let mut names: Vec<String> = fs::read_dir(proto().join("tests/programs"))
        .expect("read tests/programs")
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().to_str().map(|s| s.to_string()))
        .filter(|n| (n.starts_with("leak545_") || n.starts_with("c545_")) && n.ends_with(".cm"))
        .map(|n| n.trim_end_matches(".cm").to_string())
        .collect();
    names.sort();
    assert!(names.len() >= 30, "expected at least 30 lane 545 programs, found {}", names.len());
    for n in names {
        clean_under_asan(&n);
    }
}

// The holders of `own(s)` that stay pinned (D1, F2). The numbers are the live blocks the base measured at n=200 and n=400.

#[test]
fn pin_k01_own_lent_for_a_call_while_a_later_argument_assigns_the_root_and_a_bound_own_before_a_reassignment() {
    // Three forms in one program; the values are the interpreter's (`clean_under_asan` compares them) and the base's blocks are 9 and 9.
    no_worse_than_base("c545_k01", 9, 9);
}

#[test]
fn pin_h01_own_kept_by_a_vec_of_str_stays_pinned() {
    no_worse_than_base("c545_h01", 206, 406);
}

#[test]
fn pin_h02_own_kept_by_a_struct_field_stays_pinned_or_counted_not_freed_early() {
    no_worse_than_base("c545_h02", 206, 406);
}

#[test]
fn pin_own_sent_on_a_channel_stays_pinned() {
    no_worse_than_base("c545_pin_channel", 206, 406);
}

#[test]
fn pin_own_given_to_spawn_stays_pinned() {
    no_worse_than_base("c545_pin_spawn", 206, 406);
}

#[test]
fn pin_own_as_the_field_of_a_plain_record_built_in_the_call() {
    no_worse_than_base("c545_pin_record", 206, 406);
}

#[test]
fn pin_own_as_the_field_of_a_unique_record_that_holds_a_str() {
    // Lane 540 D2: a `unique type` that holds a `Str` keeps pinning it; `own` must not unpin it.
    no_worse_than_base("c545_pin_unique", 206, 406);
}

#[test]
fn pin_own_stored_in_a_cell_stays_pinned() {
    no_worse_than_base("c545_pin_cell", 206, 406);
}

#[test]
fn own_given_to_a_lowered_self_tail_call_is_freed() {
    // Lane 927 (B-2209): the Str that a lowered self tail call receives is released by its `tco_i` slot; this pin was 406/806 before
    // lane 927 (the count the call handed on was pinned for the rest of the run) and is flat at 6 (the bound twin's count) now.
    no_worse_than_base("c545_pin_tail", 6, 6);
}

// T63 interaction fix (the T63 review's F1, DECISIONS 117.545): `own(o)` of a late-typed `var o = None` (or `var r = Err(..)`) whose counted
// kind has no `T` (an `Option[Str]`, a `Result[_, Str]`), read where the statement may assign a `var`, is pinned as on main. `var_rc` neither
// retains nor registers such a slot (B-1530), so the borrow that the lane's grant made of it was freed under its reader when a later `var`
// argument's callee overwrote the slot (heap-use-after-free on 7563ed39). Each program prints the payload's bytes and its callee allocates
// after its release, so the use after free also shows as wrong bytes in the plain build, whose lines `live` compares with the interpreter's.
// The numbers are main's (ffecb056) live blocks at n=200 and n=400: the pin keeps main's leak of one block a round (B-1530).

/// The live blocks at n=200 and n=400 are at most main's, and the C prints the interpreter's lines at both sizes (`live` compares them).
fn no_more_than_main(program: &str, main200: u64, main400: u64) {
    let (s, l) = (live(program, 200), live(program, 400));
    eprintln!("{program}: n=200 live={s} (main {main200}); n=400 live={l} (main {main400})");
    assert!(s <= main200 && l <= main400, "{program}: more live blocks than main (n=200: {s} against {main200}, n=400: {l} against {main400})");
}

#[test]
fn san_late_own_read_by_a_call_while_a_later_var_argument_overwrites_the_slot() {
    clean_under_asan("leak545_late_reader");
}

#[test]
fn san_late_own_printed_while_a_later_var_argument_overwrites_the_slot() {
    clean_under_asan("leak545_late_print");
}

#[test]
fn san_late_own_of_a_result_read_while_a_later_var_argument_overwrites_the_slot() {
    clean_under_asan("leak545_late_result");
}

#[test]
fn san_late_own_as_a_match_scrutinee_while_an_arm_overwrites_the_slot() {
    clean_under_asan("leak545_late_match");
}

#[test]
fn san_late_own_printed_once_while_a_later_var_argument_overwrites_the_slot() {
    // The review's smallest program (m01).
    clean_under_asan("c545_late_print_once");
}

#[test]
fn san_late_own_printed_once_while_the_callee_reuses_the_freed_block() {
    // The review's m02.
    clean_under_asan("c545_late_print_reused");
}

#[test]
fn live_late_own_read_by_a_call_prints_its_bytes_and_leaks_no_more_than_main() {
    no_more_than_main("leak545_late_reader", 207, 407);
}

#[test]
fn live_late_own_printed_prints_its_bytes_and_leaks_no_more_than_main() {
    no_more_than_main("leak545_late_print", 207, 407);
}

#[test]
fn live_late_own_of_a_result_prints_its_bytes_and_leaks_no_more_than_main() {
    no_more_than_main("leak545_late_result", 207, 407);
}

#[test]
fn live_late_own_as_a_match_scrutinee_prints_its_bytes_and_leaks_no_more_than_main() {
    no_more_than_main("leak545_late_match", 207, 407);
}

#[test]
fn live_late_own_printed_once_prints_its_bytes_while_the_callee_reuses_the_freed_block() {
    // 7563ed39's plain C printed `Some(`, 13 NUL bytes and `) 13`; main 8 live blocks (no loop: one size).
    let s = live("c545_late_print_reused", 200);
    eprintln!("c545_late_print_reused: live={s} (main 8)");
    assert!(s <= 8, "c545_late_print_reused: more live blocks than main ({s} against 8)");
}

// Pins of the lane's borrow where it stays safe (they pass on 7563ed39 and on the fix; main has 207 and 407, the controls 7 and 7): a keeper
// retains what it binds before any later argument runs, and a statement that cannot assign a `var` (`stmt_pure`) ends the borrow first.

#[test]
fn live_late_own_bound_by_let_keeps_the_borrow_of_lane_545() {
    // The review's g07.
    like_control("leak545_late_keeper", false);
}

#[test]
fn live_late_own_read_in_a_statement_that_cannot_assign_it_keeps_the_borrow_of_lane_545() {
    like_control("leak545_late_pure", false);
}
