//! Lane 495 leak and sanitizer checks (lane 471 FINDING 7): the leak_471.rs method at n=200 and n=400, with a control.
//!
//! A `let` of a field of node type read off a call result (`let t2 = mknn(i).inn;`) holds a count of the node; the checker types the
//! binding a borrow, so a copy `let b2 = t2;` is allowed and the next read of `t2` must still see the node (`copy_`). The base emptied
//! `t2` when it was copied, so the next read was a null member access in C. Each loop program `tests/programs/leak495_*.cm` is emitted
//! as C, built with `gcc -O2 -Wall -Werror`, run with `CAIMAN_STATS=1`, and its live blocks at exit must be equal for the two counts and
//! equal to its control's (`live_`); the pins (`owned_`) are the shapes that must keep their answer: a copy of an owned value still
//! moves. The sanitizer functions build the C of the `c495_*` and `leak495_*` programs with `-fsanitize=address,undefined` at `-O0`
//! and `-O2`, run it with leak detection, and compare stdout with the interpreter's: no report, no difference.
//!
//! Generated files go to `scratch/leak_495/` (git-ignored).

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
    let dir = repo_prototype().join("../scratch/leak_495");
    fs::create_dir_all(&dir).expect("create scratch/leak_495");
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

/// The live blocks of `name` at n=200 and n=400 equal the control's at both sizes, whatever they are: for a shape whose control leaks
/// a block a turn that this lane leaves out (lane 471 FINDING 8, the plain-record chain), the copy must add nothing to that leak.
fn check_adds_nothing(tag: &str, name: &str, control: &str) {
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

// ---- copy_ (C1): the copy of a node field binding of a call result (lane 471 FINDING 7) ----

/// The loop form's stdout (the C run with `CAIMAN_TRACE=on`) holds the interpreter's line.
fn prints(tag: &str, name: &str, line: &str) {
    let (out, _) = run(&program(name), tag, name, 200);
    assert!(out.contains(line), "{name}: {out}: expected `{line}` (the interpreter's line; the base stopped at a null member access)");
}

#[test]
fn copy_call_result_node_field_is_still_read_after_a_copy() {
    let tag = "copy_call_result_node_field_is_still_read_after_a_copy";
    sanitized_both(tag, &["c495_01_call_result_copy", "leak495_01_call_result_copy"]);
    prints(tag, "leak495_01_call_result_copy", "prints: 200 20700");
}

#[test]
fn copy_chain_of_two_copies_of_a_call_result_node_field() {
    let tag = "copy_chain_of_two_copies_of_a_call_result_node_field";
    sanitized_both(tag, &["c495_02_chain_of_two_copies", "leak495_02_chain_of_two_copies"]);
    prints(tag, "leak495_02_chain_of_two_copies", "prints: 200 62100");
}

#[test]
fn copy_picked_by_an_if_or_a_match_is_still_read() {
    let tag = "copy_picked_by_an_if_or_a_match_is_still_read";
    sanitized_both(tag, &["c495_03_if_picks_a_copy", "leak495_03_if_picks_a_copy", "c495_04_match_picks_a_copy", "leak495_04_match_picks_a_copy"]);
    prints(tag, "leak495_03_if_picks_a_copy", "prints: 200 41400");
    prints(tag, "leak495_04_match_picks_a_copy", "prints: 200 41400");
}

#[test]
fn copy_whole_repro_of_lane_471_finding_7() {
    let tag = "copy_whole_repro_of_lane_471_finding_7";
    sanitized_both(tag, &["c495_05_whole_repro", "leak495_05_whole_repro"]);
    prints(tag, "leak495_05_whole_repro", "prints: 200 62100");
}

#[test]
fn copy_node_field_of_a_block_that_yields_a_call_result() {
    let tag = "copy_node_field_of_a_block_that_yields_a_call_result";
    sanitized_both(tag, &["c495_06_block_base", "leak495_06_block_base"]);
    prints(tag, "leak495_06_block_base", "prints: 200 20700");
}

#[test]
fn copy_node_reached_through_a_plain_record_call_result() {
    let tag = "copy_node_reached_through_a_plain_record_call_result";
    sanitized_both(tag, &["c495_07_plain_record_root_chain", "leak495_07_plain_record_root_chain"]);
    prints(tag, "leak495_07_plain_record_root_chain", "prints: 200 41400");
}

#[test]
fn copy_node_field_of_a_plain_record_that_holds_a_node() {
    let tag = "copy_node_field_of_a_plain_record_that_holds_a_node";
    sanitized_both(tag, &["c495_08_record_holding_a_node", "leak495_08_record_holding_a_node"]);
    prints(tag, "leak495_08_record_holding_a_node", "prints: 200 41400");
}

#[test]
fn copy_node_reached_through_a_counted_node_that_holds_a_node() {
    let tag = "copy_node_reached_through_a_counted_node_that_holds_a_node";
    sanitized_both(tag, &["c495_09_node_chain_over_a_node", "leak495_09_node_chain_over_a_node"]);
    prints(tag, "leak495_09_node_chain_over_a_node", "prints: 200 41400");
}

#[test]
fn copy_binding_of_an_if_with_a_call_result_node_field_in_each_arm() {
    let tag = "copy_binding_of_an_if_with_a_call_result_node_field_in_each_arm";
    sanitized_both(tag, &["c495_10_if_with_two_call_arms", "leak495_10_if_with_two_call_arms"]);
    prints(tag, "leak495_10_if_with_two_call_arms", "prints: 200 41408");
}

#[test]
fn copy_node_field_of_the_ok_payload_of_a_question_mark_over_a_plain_record() {
    sanitized_both("copy_node_field_of_the_ok_payload_of_a_question_mark_over_a_plain_record", &["c495_11_node_field_of_a_question_mark_payload"]);
}

/// Opus validator BLOCKING 1: an outer call-result binding copied inside a block or an `if` whose value is the copy's buffer, and the
/// outer binding read after it (the node outlives the block: the buffer is read in place, not taken out).
#[test]
fn copy_outer_binding_copied_inside_a_block_or_an_if_tail() {
    let tag = "copy_outer_binding_copied_inside_a_block_or_an_if_tail";
    sanitized_both(
        tag,
        &[
            "c495_30_outer_binding_copied_in_a_block",
            "leak495_30_outer_binding_copied_in_a_block",
            "c495_31_outer_binding_copy_chain_in_a_block",
            "leak495_31_outer_binding_copy_chain_in_a_block",
            "c495_32_outer_binding_copied_in_an_if_tail",
            "leak495_32_outer_binding_copied_in_an_if_tail",
        ],
    );
    prints(tag, "leak495_30_outer_binding_copied_in_a_block", "prints: 200 41400");
    prints(tag, "leak495_31_outer_binding_copy_chain_in_a_block", "prints: 200 41400");
}

// ---- live_ (C2): live blocks at n=200 and n=400, equal to each other and to the control ----

#[test]
fn live_call_result_copy_loop_leaves_the_live_blocks_of_its_control() {
    check("live_call_result_copy_loop_leaves_the_live_blocks_of_its_control", "leak495_01_call_result_copy", "leak495_20_control_call");
}

#[test]
fn live_chain_of_two_copies_loop_leaves_the_live_blocks_of_its_control() {
    check("live_chain_of_two_copies_loop_leaves_the_live_blocks_of_its_control", "leak495_02_chain_of_two_copies", "leak495_20_control_call");
}

#[test]
fn live_if_pick_loop_leaves_the_live_blocks_of_its_control() {
    check("live_if_pick_loop_leaves_the_live_blocks_of_its_control", "leak495_03_if_picks_a_copy", "leak495_20_control_call");
}

#[test]
fn live_match_pick_loop_leaves_the_live_blocks_of_its_control() {
    check("live_match_pick_loop_leaves_the_live_blocks_of_its_control", "leak495_04_match_picks_a_copy", "leak495_20_control_call");
}

#[test]
fn live_whole_repro_loop_leaves_the_live_blocks_of_its_control() {
    check("live_whole_repro_loop_leaves_the_live_blocks_of_its_control", "leak495_05_whole_repro", "leak495_20_control_call");
}

#[test]
fn live_block_base_loop_leaves_the_live_blocks_of_its_control() {
    check("live_block_base_loop_leaves_the_live_blocks_of_its_control", "leak495_06_block_base", "leak495_20_control_call");
}

/// The plain-record chain: the control has the F6 leak (lane 471 FINDING 8, a block a turn, left out of this lane); the copy must not add to it.
#[test]
fn live_plain_record_chain_loop_adds_nothing_to_its_control() {
    check_adds_nothing("live_plain_record_chain_loop_adds_nothing_to_its_control", "leak495_07_plain_record_root_chain", "leak495_23_control_record_root_nocopy");
}

#[test]
fn live_record_holding_a_node_loop_leaves_the_live_blocks_of_its_control() {
    check("live_record_holding_a_node_loop_leaves_the_live_blocks_of_its_control", "leak495_08_record_holding_a_node", "leak495_24_control_record_holding_a_node");
}

#[test]
fn live_node_chain_over_a_node_loop_leaves_the_live_blocks_of_its_control() {
    check("live_node_chain_over_a_node_loop_leaves_the_live_blocks_of_its_control", "leak495_09_node_chain_over_a_node", "leak495_25_control_node_chain");
}

#[test]
fn live_if_with_two_call_arms_loop_leaves_the_live_blocks_of_its_control() {
    check("live_if_with_two_call_arms_loop_leaves_the_live_blocks_of_its_control", "leak495_10_if_with_two_call_arms", "leak495_20_control_call");
}

#[test]
fn live_outer_binding_copied_inside_a_block_loops_leave_the_live_blocks_of_their_control() {
    let tag = "live_outer_binding_copied_inside_a_block_loops_leave_the_live_blocks_of_their_control";
    check(tag, "leak495_30_outer_binding_copied_in_a_block", "leak495_20_control_call");
    check(tag, "leak495_31_outer_binding_copy_chain_in_a_block", "leak495_20_control_call");
    check(tag, "leak495_32_outer_binding_copied_in_an_if_tail", "leak495_20_control_call");
}

// ---- owned_ (C2): the pins; each passes on the base and keeps its answer ----

#[test]
fn owned_named_owner_copy_keeps_its_answer() {
    let tag = "owned_named_owner_copy_keeps_its_answer";
    sanitized_both(tag, &["leak495_10_pin_named_owner_copy"]);
    check(tag, "leak495_10_pin_named_owner_copy", "leak495_21_control_named_owner");
}

#[test]
fn owned_copy_only_read_keeps_its_answer() {
    let tag = "owned_copy_only_read_keeps_its_answer";
    sanitized_both(tag, &["leak495_11_pin_copy_only_read"]);
    check(tag, "leak495_11_pin_copy_only_read", "leak495_20_control_call");
}

#[test]
fn owned_source_read_before_the_copy_keeps_its_answer() {
    let tag = "owned_source_read_before_the_copy_keeps_its_answer";
    sanitized_both(tag, &["leak495_12_pin_source_read_before_copy"]);
    check(tag, "leak495_12_pin_source_read_before_copy", "leak495_20_control_call");
}

#[test]
fn owned_copy_of_an_owned_whole_node_still_moves() {
    let tag = "owned_copy_of_an_owned_whole_node_still_moves";
    sanitized_both(tag, &["leak495_13_pin_owned_whole_node_moves"]);
    check(tag, "leak495_13_pin_owned_whole_node_moves", "leak495_22_control_owned_node");
}

#[test]
fn owned_bytes_twin_of_the_copy_keeps_its_answer() {
    let tag = "owned_bytes_twin_of_the_copy_keeps_its_answer";
    sanitized_both(tag, &["leak495_14_pin_bytes_twin_copy"]);
    check(tag, "leak495_14_pin_bytes_twin_copy", "leak495_26_control_bytes_twin");
}

#[test]
fn owned_node_field_of_a_borrow_call_keeps_its_answer() {
    let tag = "owned_node_field_of_a_borrow_call_keeps_its_answer";
    sanitized_both(tag, &["leak495_15_pin_borrow_call_field_copy"]);
    check(tag, "leak495_15_pin_borrow_call_field_copy", "leak495_27_control_borrow_call_field");
}

/// Opus validator BLOCKING 1: a block-local call-result binding whose buffer is the value of a block, an `if`, an `arena` or a call
/// argument stays a take-out (the outer binding owns the buffer); the first fix recorded the binding lent and the outer binding freed
/// nothing, so the buffer was read after the node was released (heap-use-after-free on the head, clean on the base).
#[test]
fn owned_block_local_binding_whose_buffer_is_the_block_value_keeps_its_answer() {
    let tag = "owned_block_local_binding_whose_buffer_is_the_block_value_keeps_its_answer";
    sanitized_both(
        tag,
        &[
            "leak495_16_pin_block_local_tail_buf",
            "leak495_17_pin_copy_then_tail_buf",
            "leak495_18_pin_if_arms_tail_buf",
            "leak495_19_pin_arena_tail_buf",
            "leak495_29_pin_block_passed_to_a_call",
            "c495_33_copy_picked_into_a_block_tail",
            "leak495_33_copy_picked_into_a_block_tail",
            "leak495_34_pin_if_picks_outer_or_fresh_in_a_block",
            "leak495_35_pin_if_picks_a_fresh_field_in_a_block",
        ],
    );
    for (name, control) in [
        ("leak495_16_pin_block_local_tail_buf", "leak495_20_control_call"),
        ("leak495_17_pin_copy_then_tail_buf", "leak495_20_control_call"),
        ("leak495_18_pin_if_arms_tail_buf", "leak495_20_control_call"),
        ("leak495_19_pin_arena_tail_buf", "leak495_20_control_call"),
        ("leak495_33_copy_picked_into_a_block_tail", "leak495_20_control_call"),
        ("leak495_34_pin_if_picks_outer_or_fresh_in_a_block", "leak495_20_control_call"),
        ("leak495_35_pin_if_picks_a_fresh_field_in_a_block", "leak495_20_control_call"),
    ] {
        check(tag, name, control);
    }
}
