//! Lane 590 (B-2043, B-1026; ruling 118.48 (4)): a cancelled or failed riverflow's frame drop leaves every counted field of a
//! resource that `rt_begin_unwind` queued to the queued copy, so C unwinds a resource whose field is a counted node held bare, in a
//! `Result` or in an `Option` (through its arm or `is` binder too), and ruling 118.48 (3)'s exception in `opt_res_of` is lifted.
//! Before the lane the frame's drop released the node with the counted-release helper under the queued copy, and the queued
//! `on_unwind` then retained and released a freed node (base bug BK1: a heap-use-after-free under ASan, a not-live free in the
//! debug heap, SIGSEGV or SIGABRT at plain -O2), and C left a node-holding `Option` unregistered (the 118.48 stopgap: none of its
//! `on_unwind` lines).
//!
//! One test per program of `tests/unwind_590/`: the 59 programs of the T66 combination check and its re-check (copied from
//! lanes/queue/590-data, byte for byte) and the lane's u590 shapes (u590_01, u590_06 and u590_07 are `with` places, whose count
//! the place's value temporary holds: the drop leaves that temporary's count to the queued copy). The test names start with the
//! prefix of their family, so a cargo filter (which matches substrings) selects one: `bk1_` (x07, x13, p20, p58: base bug BK1),
//! `stop_` (the 47 programs of the stopgap set), `ctl_` (the 8 controls: no node in the registered payload, no cancel, a closed or
//! destructured payload) and `new_` (the lane's shapes). No name holds another family's prefix.
//!
//! Each program runs the legs of unwind_533.rs's `node_legs`: the interpreter (the reference), `--run-mir` at OPT 0 and 1 (not for
//! the three `Vec` forms, which the MIR lowering refuses), C at -O0 and -O2 under ASan and UBSan with `detect_leaks=1`, the debug
//! heap at -O2, and plain C at -O2 with the loop count at 200 and at 400 (`CAIMAN_STATS=1`). Every C leg prints the interpreter's
//! stdout and exits as it does, with no sanitizer report and no `not live` line; the loops print the interpreter's `uw` line count
//! at both counts, and their live blocks are at most the program's bound (`case`). Each program also verifies under `--mir-stats`
//! and lowers at OPT 1 (`--emit-mir`), or names the `Vec` form that is not lowered yet. Checks run in that order, so a test fails
//! on the base on the first leg that differs: a sanitizer report for `bk1_`, the `uw` line count for `stop_`.
//!
//! Programs are copied to a private directory under `scratch/unwind_590/` (git-ignored), where their C and binaries are built.
//! `CAIMAN_590_BIN` names another compiler binary (the base binary, to show a test failing on the base).

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;

const HEAD_BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const LIMIT_SECS: u64 = 120;
const SAN: [&str; 4] = ["-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=all", "-fno-omit-frame-pointer"];
const REPORTS: [&str; 3] = ["runtime error: ", "AddressSanitizer", "LeakSanitizer"];
/// The loop count line of every program here; the n=200 and n=400 legs rewrite it.
const N5: &str = "    let n = 5;";

/// The compiler under test: this build, or the binary `CAIMAN_590_BIN` names.
fn bin() -> String {
    std::env::var("CAIMAN_590_BIN").unwrap_or_else(|_| HEAD_BIN.to_string())
}

fn scratch() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/unwind_590"), "run"))
}

fn output(cmd: &mut Command, what: &str) -> Output {
    common::output_within(cmd, common::scaled(LIMIT_SECS), what).unwrap_or_else(|m| panic!("{m}"))
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).to_string()
}

/// The count of `uw` lines (each `on_unwind` here prints one line that starts with `uw`).
fn uw(out: &str) -> usize {
    out.lines().filter(|l| l.starts_with("uw")).count()
}

/// The first line of a sanitizer report in `err`, if there is one.
fn report(err: &str) -> Option<String> {
    err.lines().find(|l| REPORTS.iter().any(|r| l.contains(r))).map(|l| l.trim().to_string())
}

/// The live count of the stats line (`CAIMAN_STATS=1`), if the run printed one (a run killed by a signal prints none).
fn live(stderr: &[u8]) -> Option<u64> {
    let t = text(stderr);
    let line = t.lines().find(|l| l.starts_with("stats:"))?;
    line.split(" live=").nth(1)?.split(' ').next()?.parse().ok()
}

/// The program `name` of `tests/unwind_590/` with its loop count set to n, written to the scratch directory; the path.
fn program(name: &str, n: u32) -> PathBuf {
    let src = fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/unwind_590").join(format!("{name}.cm"))).expect("read the program");
    assert_eq!(src.matches(N5).count(), 1, "{name} has no single `{N5}` line");
    let path = scratch().join(format!("{name}_n{n}.cm"));
    fs::write(&path, src.replacen(N5, &format!("    let n = {n};"), 1)).expect("write the program");
    path
}

fn interp(path: &Path, opt: Option<u8>) -> Output {
    let mut cmd = Command::new(bin());
    if let Some(o) = opt {
        cmd.env("CAIMAN_MIR_OPT", o.to_string()).arg("--run-mir");
    }
    output(cmd.arg(path), &format!("{} (MIR {opt:?})", path.display()))
}

/// `src` emitted as C (`--debug-heap` with `dh`) and built by gcc with `flags` (plus `-Wall -Werror` unless `dh`); the binary.
fn build(src: &Path, tag: &str, flags: &[&str], dh: bool) -> PathBuf {
    let c = src.with_extension(format!("{tag}.c"));
    let mut emit = Command::new(bin());
    emit.arg("--emit-c");
    if dh {
        emit.arg("--debug-heap");
    }
    let e = output(emit.arg(src).arg("-o").arg(&c), "--emit-c");
    assert!(e.status.success(), "{}: --emit-c failed: {}", src.display(), text(&e.stderr));
    let exe = src.with_extension(tag);
    let mut gcc = Command::new("gcc");
    gcc.args(flags);
    if !dh {
        gcc.args(["-Wall", "-Werror"]);
    }
    let g = output(gcc.arg("-o").arg(&exe).arg(&c).arg("-lm"), "gcc");
    assert!(g.status.success(), "{}: gcc {flags:?} failed: {}", src.display(), text(&g.stderr));
    exe
}

/// One leg of C: stdout and exit status equal to the interpreter's, no sanitizer report, and the interpreter's `uw` line count.
fn same_as_interp(what: &str, o: &Output, want: &Output) {
    let (out, w) = (text(&o.stdout), text(&want.stdout));
    if let Some(r) = report(&text(&o.stderr)) {
        panic!("{what}: sanitizer report: {r}");
    }
    assert_eq!(uw(&out), uw(&w), "{what}: C prints {} `uw` lines, the interpreter {}", uw(&out), uw(&w));
    assert_eq!(out, w, "{what}: C prints other lines than the interpreter");
    assert_eq!(o.status.code(), want.status.code(), "{what}: C exits otherwise than the interpreter: {}", text(&o.stderr));
}

/// The plain -O2 run of `name` at loop count n: the interpreter's `uw` line count and exit status; returns the live blocks.
fn loop_live(name: &str, n: u32) -> u64 {
    let path = program(name, n);
    let i = interp(&path, None);
    let exe = build(&path, "o2", &["-O2"], false);
    let o = output(Command::new(&exe).env("CAIMAN_STATS", "1"), "the C program");
    let (out, w) = (text(&o.stdout), text(&i.stdout));
    assert_eq!(uw(&out), uw(&w), "{name} n={n}: C prints {} `uw` lines, the interpreter {}", uw(&out), uw(&w));
    assert_eq!(o.status.code(), i.status.code(), "{name} n={n}: C exits otherwise than the interpreter: {}", text(&o.stderr));
    live(&o.stderr).unwrap_or_else(|| panic!("{name} n={n}: no live count: {}", text(&o.stderr)))
}

/// One program: every leg as the module comment says; `mir` is false for the three `Vec` forms. `bound` is the most live blocks its
/// n=200 and n=400 runs may leave (DECISIONS 117.590, check C2): the base's own counts where the base run exits as the interpreter's
/// does with no report, else the goal's bound for a program the base cannot run (x07: n01's on the base; x13, p20, p58 and the lane's
/// shapes: x04's on the base, the runtime's own 6 blocks).
fn case(name: &str, mir: bool, bound: (u64, u64)) {
    let path = program(name, 5);
    let want = interp(&path, None);
    // MIR: the program verifies, lowers at OPT 1 (or names the `Vec` form that is not lowered yet) and runs as the interpreter.
    let st = output(Command::new(bin()).arg("--mir-stats").arg(&path), "--mir-stats");
    let st = format!("{}{}", text(&st.stdout), text(&st.stderr));
    assert!(st.contains("verify_errors=0"), "{name}: --mir-stats prints no verify_errors=0:\n{st}");
    let em = output(Command::new(bin()).env("CAIMAN_MIR_OPT", "1").arg("--emit-mir").arg(&path), "--emit-mir");
    if mir {
        assert_eq!(em.status.code(), Some(0), "{name}: CAIMAN_MIR_OPT=1 --emit-mir: {}", text(&em.stderr));
        for opt in [0, 1] {
            let m = interp(&path, Some(opt));
            assert_eq!(text(&m.stdout), text(&want.stdout), "{name}: --run-mir at OPT {opt} prints other lines than the interpreter");
            assert_eq!(m.status.code(), want.status.code(), "{name}: --run-mir at OPT {opt} exits otherwise than the interpreter");
        }
    } else {
        let e = format!("{}{}", text(&em.stdout), text(&em.stderr));
        assert!(em.status.code() == Some(2) && e.contains("is not lowered to MIR yet"), "{name}: the `Vec` form lowers to MIR now: {e}");
    }
    // C at -O0 and -O2 under ASan and UBSan.
    for (opt, tag) in [("-O0", "s0"), ("-O2", "s2")] {
        let mut flags = vec![opt];
        flags.extend(SAN);
        let exe = build(&path, tag, &flags, false);
        let o = output(Command::new(&exe).env("ASAN_OPTIONS", "detect_leaks=1"), "the sanitizer build");
        same_as_interp(&format!("{name} {opt} ASan+UBSan"), &o, &want);
    }
    // The debug heap at -O2: no block freed twice or freed while not live.
    let exe = build(&path, "dh", &["-O2"], true);
    let d = output(
        Command::new(&exe)
            .current_dir(scratch())
            .env("CAIMAN_HEAP_DUMP", path.with_extension("dump.jsonl"))
            .env("CAIMAN_ALLOC_REPORT", path.with_extension("report.json")),
        "the debug-heap build",
    );
    let all = format!("{}{}", text(&d.stderr), text(&d.stdout));
    if let Some(l) = all.lines().find(|l| l.contains("not live")) {
        panic!("{name}: the debug heap: {l}");
    }
    same_as_interp(&format!("{name} debug heap"), &d, &want);
    // The loops at n=200 and n=400.
    let got = (loop_live(name, 200), loop_live(name, 400));
    eprintln!("{name}: live blocks {} and {} at n=200 and n=400", got.0, got.1);
    let (a, b) = bound;
    assert!(got.0 <= a && got.1 <= b, "{name}: live blocks {} and {} at n=200 and n=400, more than the bound {a} and {b}", got.0, got.1);
}

// ----- bk1_: base bug BK1, a heap-use-after-free on the base (bare, `Result`, the `Some(x)` arm and the `is` binder) -----

#[test]
fn bk1_p20_node_payload_binder_cancelled_inside_the_arm_n() {
    case("p20_node_payload_binder_cancelled_inside_the_arm_n", true, (6, 6)); // live bound: x04's on the base (C2)
}

#[test]
fn bk1_p58_node_option_is_binding_cancel_inside_the_branch_n() {
    case("p58_node_option_is_binding_cancel_inside_the_branch_n", true, (6, 6)); // live bound: x04's on the base (C2)
}

#[test]
fn bk1_x07_bare_control_node_payload() {
    case("x07_bare_control_node_payload", true, (206, 406)); // live bound: n01's on the base (C2)
}

#[test]
fn bk1_x13_result_node_payload_cancelled_control() {
    case("x13_result_node_payload_cancelled_control", true, (6, 6)); // live bound: x04's on the base (C2)
}

// ----- stop_: ruling 118.48's stopgap set; on the base C prints none of the node-holding `Option`'s `on_unwind` lines -----

#[test]
fn stop_b08_bare_bytes_resource_beside_node_option_cancel_n() {
    case("b08_bare_bytes_resource_beside_node_option_cancel_n", true, (206, 406)); // live bound: the base's
}

#[test]
fn stop_b09_bare_bytes_resource_beside_node_option_fail_n() {
    case("b09_bare_bytes_resource_beside_node_option_fail_n", true, (206, 406)); // live bound: the base's
}

#[test]
fn stop_b63_bare_str_resource_beside_node_option_cancel_n() {
    case("b63_bare_str_resource_beside_node_option_cancel_n", true, (206, 406)); // live bound: the base's
}

#[test]
fn stop_b64_bare_vec_str_resource_beside_node_option_fail_n() {
    case("b64_bare_vec_str_resource_beside_node_option_fail_n", true, (406, 806)); // live bound: the base's
}

#[test]
fn stop_b71_bare_bytes_resource_beside_node_option_held_by_the_race_loser_n() {
    case("b71_bare_bytes_resource_beside_node_option_held_by_the_race_loser_n", true, (208, 408)); // live bound: the base's
}

#[test]
fn stop_n01_option_resource_holding_a_node_cancelled_n() {
    case("n01_option_resource_holding_a_node_cancelled_n", true, (206, 406)); // live bound: the base's
}

#[test]
fn stop_p01_node_str_only_fields_read_on_unwind_n() {
    case("p01_node_str_only_fields_read_on_unwind_n", true, (206, 406)); // live bound: the base's
}

#[test]
fn stop_p02_node_holding_vec_int_n() {
    case("p02_node_holding_vec_int_n", true, (6, 6)); // live bound: the base's
}

#[test]
fn stop_p03_node_two_level_nested_records_plus_bytes_n() {
    case("p03_node_two_level_nested_records_plus_bytes_n", true, (206, 406)); // live bound: the base's
}

#[test]
fn stop_p04_node_option_field_and_bytes_outside_n() {
    case("p04_node_option_field_and_bytes_outside_n", true, (206, 406)); // live bound: the base's
}

#[test]
fn stop_p05_node_result_field_err_live_for_odd_n() {
    case("p05_node_result_field_err_live_for_odd_n", true, (6, 6)); // live bound: the base's
}

#[test]
fn stop_p06_node_enum_variant_other_variant_live_for_odd_n() {
    case("p06_node_enum_variant_other_variant_live_for_odd_n", true, (106, 206)); // live bound: the base's
}

#[test]
fn stop_p07_node_resource_in_option_field_of_outer_resource_n() {
    case("p07_node_resource_in_option_field_of_outer_resource_n", true, (6, 6)); // live bound: the base's
}

#[test]
fn stop_p08_node_option_and_bytes_option_same_frame_cancel_n() {
    case("p08_node_option_and_bytes_option_same_frame_cancel_n", true, (206, 406)); // live bound: the base's
}

#[test]
fn stop_p09_node_option_and_bytes_option_same_frame_fail_n() {
    case("p09_node_option_and_bytes_option_same_frame_fail_n", true, (206, 406)); // live bound: the base's
}

#[test]
fn stop_p10_node_option_moved_to_another_binding_between_yields_n() {
    case("p10_node_option_moved_to_new_binding_between_yields_n", true, (6, 6)); // live bound: the base's
}

#[test]
fn stop_p11_node_option_moved_into_outer_resource_field_n() {
    case("p11_node_option_moved_into_outer_resource_field_n", true, (6, 6)); // live bound: the base's
}

#[test]
fn stop_p12_node_option_held_by_suspending_callee_cancelled_inside_n() {
    case("p12_node_option_held_by_suspending_callee_cancelled_inside_n", true, (6, 6)); // live bound: the base's
}

#[test]
fn stop_p13_node_option_catch_all_binder_cancel_in_arm_n() {
    case("p13_node_option_catch_all_binder_cancel_in_arm_n", true, (6, 6)); // live bound: the base's
}

#[test]
fn stop_p14_node_option_bound_by_destructuring_let_n() {
    case("p14_node_option_bound_by_destructuring_let_n", true, (6, 6)); // live bound: the base's
}

#[test]
fn stop_p15_node_mutually_recursive_types_n() {
    case("p15_node_mutually_recursive_types_n", true, (6, 6)); // live bound: the base's
}

#[test]
fn stop_p16_node_option_reopened_in_loop_cancel_mid_loop_n() {
    case("p16_node_option_reopened_in_loop_cancel_mid_loop_n", true, (6, 6)); // live bound: the base's
}

#[test]
fn stop_p17_node_option_built_from_question_mark_result_n() {
    case("p17_node_option_built_from_question_mark_result_n", true, (6, 6)); // live bound: the base's
}

#[test]
fn stop_p18_node_option_param_cancelled_before_first_step_n() {
    case("p18_node_option_param_cancelled_before_first_step_n", true, (6, 6)); // live bound: the base's
}

#[test]
fn stop_p21_node_option_param_of_generic_suspending_callee_n() {
    case("p21_node_option_param_of_generic_suspending_callee_n", true, (6, 6)); // live bound: the base's
}

#[test]
fn stop_p22_node_option_failure_in_suspending_callee_n() {
    case("p22_node_option_failure_in_suspending_callee_n", true, (6, 6)); // live bound: the base's
}

#[test]
fn stop_p56_node_type_declared_after_the_resource_n() {
    case("p56_node_type_declared_after_the_resource_n", true, (6, 6)); // live bound: the base's
}

#[test]
fn stop_p57_node_option_returned_by_a_plain_call_n() {
    case("p57_node_option_returned_by_a_plain_call_n", true, (6, 6)); // live bound: the base's
}

#[test]
fn stop_p60_node_option_received_by_a_cancelled_consumer_n() {
    case("p60_node_option_received_by_a_cancelled_consumer_n", true, (408, 808)); // live bound: the base's
}

#[test]
fn stop_p63_node_option_and_str_option_same_frame_cancel_n() {
    case("p63_node_option_and_str_option_same_frame_cancel_n", true, (206, 406)); // live bound: the base's
}

#[test]
fn stop_p64_node_option_and_vec_str_option_same_frame_fail_n() {
    case("p64_node_option_and_vec_str_option_same_frame_fail_n", true, (406, 806)); // live bound: the base's
}

#[test]
fn stop_p65_node_option_held_while_callee_uses_question_mark_and_yields_n() {
    case("p65_node_option_held_while_callee_uses_question_mark_and_yields_n", true, (6, 6)); // live bound: the base's
}

#[test]
fn stop_p68_node_resource_field_of_outer_bare_inner_cancel_n() {
    case("p68_node_resource_field_of_outer_bare_inner_cancel_n", true, (206, 406)); // live bound: the base's
}

#[test]
fn stop_p69_node_option_held_by_the_race_loser_n() {
    case("p69_node_option_held_by_the_race_loser_n", true, (8, 8)); // live bound: the base's
}

#[test]
fn stop_p71_node_and_bytes_options_held_by_the_race_loser_n() {
    case("p71_node_and_bytes_options_held_by_the_race_loser_n", true, (208, 408)); // live bound: the base's
}

#[test]
fn stop_q01_nested_record_holds_node() {
    case("q01_nested_record_holds_node", true, (6, 6)); // live bound: the base's
}

#[test]
fn stop_q02_result_field_holds_node() {
    case("q02_result_field_holds_node", true, (6, 6)); // live bound: the base's
}

#[test]
fn stop_q05_enum_variant_holds_node() {
    case("q05_enum_variant_holds_node", true, (6, 6)); // live bound: the base's
}

#[test]
fn stop_q06_resource_field_resource_holds_node() {
    case("q06_resource_field_resource_holds_node", true, (6, 6)); // live bound: the base's
}

#[test]
fn stop_q07_option_of_record_holding_node() {
    case("q07_option_of_record_holding_node", true, (6, 6)); // live bound: the base's
}

#[test]
fn stop_q08_node_and_bytes_outside_node() {
    case("q08_node_and_bytes_outside_node", true, (206, 406)); // live bound: the base's
}

#[test]
fn stop_x01_node_payload_on_unwind_reads_fields() {
    case("x01_node_payload_on_unwind_reads_fields", true, (206, 406)); // live bound: the base's
}

#[test]
fn stop_x02_node_payload_on_unwind_reads_nothing() {
    case("x02_node_payload_on_unwind_reads_nothing", true, (206, 406)); // live bound: the base's
}

#[test]
fn stop_x04_unique_node_bytes_only_on_unwind_reads_nothing() {
    case("x04_unique_node_bytes_only_on_unwind_reads_nothing", true, (6, 6)); // live bound: the base's
}

#[test]
fn stop_x09_node_payload_riverflow_fails() {
    case("x09_node_payload_riverflow_fails", true, (6, 6)); // live bound: the base's
}

#[test]
fn stop_x10_option_node_field_in_payload_cancelled() {
    case("x10_option_node_field_in_payload_cancelled", true, (6, 6)); // live bound: the base's
}

#[test]
fn stop_x11_option_param_node_payload_cancelled() {
    case("x11_option_param_node_payload_cancelled", true, (6, 6)); // live bound: the base's
}

// ----- ctl_: the controls (no node in a registered payload, no cancel, a payload closed or destructured first) -----

#[test]
fn ctl_n02_option_resource_node_field_take_out_after_destructure_n() {
    case("n02_option_resource_node_field_take_out_after_destructure_n", true, (206, 406)); // live bound: the base's
}

#[test]
fn ctl_p19_node_option_normal_end_no_cancel_control_n() {
    case("p19_node_option_normal_end_no_cancel_control_n", true, (6, 6)); // live bound: the base's
}

#[test]
fn ctl_p23_node_option_closed_then_cancel_while_node_local_live_n() {
    case("p23_node_option_closed_then_cancel_while_node_local_live_n", true, (6, 6)); // live bound: the base's
}

#[test]
fn ctl_p62_node_payload_destructured_in_the_pattern_cancel_in_arm_n() {
    case("p62_node_payload_destructured_in_the_pattern_cancel_in_arm_n", true, (6, 6)); // live bound: the base's
}

#[test]
fn ctl_q09_unrelated_node_type_in_program_ctl() {
    case("q09_unrelated_node_type_in_program_ctl", true, (206, 406)); // live bound: the base's
}

#[test]
fn ctl_x03_unique_record_payload_on_unwind_reads_nothing() {
    case("x03_unique_record_payload_on_unwind_reads_nothing", true, (206, 406)); // live bound: the base's
}

#[test]
fn ctl_x05_unique_record_with_str_on_unwind_reads_nothing() {
    case("x05_unique_record_with_str_on_unwind_reads_nothing", true, (206, 406)); // live bound: the base's
}

#[test]
fn ctl_x06_bare_control_unique_record_payload() {
    case("x06_bare_control_unique_record_payload", true, (206, 406)); // live bound: the base's
}

// ----- new_: the lane's shapes (goal D4) -----

#[test]
fn new_u590_01_with_place_holds_a_node_resource_cancelled_in_the_body() {
    case("u590_01_with_place_holds_a_node_resource_cancelled_in_the_body", true, (6, 6)); // live bound: x04's on the base
}

#[test]
fn new_u590_02_handler_past_its_deadline_while_its_copy_holds_the_node() {
    case("u590_02_handler_past_its_deadline_while_its_copy_holds_the_node", true, (6, 6)); // live bound: x04's on the base
}

#[test]
fn new_u590_03_option_local_still_named_after_the_arm_that_binds_its_payload() {
    case("u590_03_option_local_still_named_after_the_arm_that_binds_its_payload", true, (6, 6)); // live bound: x04's on the base
}

#[test]
fn new_u590_04_node_resource_moved_from_a_bare_binding_into_an_option() {
    case("u590_04_node_resource_moved_from_a_bare_binding_into_an_option", true, (6, 6)); // live bound: x04's on the base
}

#[test]
fn new_u590_05_failure_inside_a_suspending_callee_holding_a_result_parameter() {
    case("u590_05_failure_inside_a_suspending_callee_holding_a_result_parameter", true, (6, 6)); // live bound: x04's on the base
}

#[test]
fn new_u590_06_with_place_given_a_resource_literal_cancelled_in_the_body() {
    case("u590_06_with_place_given_a_resource_literal_cancelled_in_the_body", true, (6, 6)); // live bound: x04's on the base
}

#[test]
fn new_u590_07_with_place_given_a_named_binding_cancelled_in_the_body() {
    case("u590_07_with_place_given_a_named_binding_cancelled_in_the_body", true, (6, 6)); // live bound: x04's on the base
}
