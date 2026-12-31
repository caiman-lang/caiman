//! Lane 582 checks (B-2020, T61 review B1): a counted node stored in an arena record with `T.new_in(a, f: e, ..)` must hold its own
//! count, as it does in a heap record (`struct_lit`, `variant`). The record temporary and the value's own temporary are both released
//! at the end of the statement, so a store with no retain is one count and two releases: a use after free at the next read of `w.t`.
//!
//! - `san_` (c582_01 to c582_16): the C of each program, built at `-O0` and `-O2` with `-DRT_FRAME_POISON -fsanitize=undefined,address
//!   -Wall -Werror` (the flags of `diff_c.rs`) and run with `ASAN_OPTIONS=detect_leaks=1`, prints the interpreter's lines with exit 0 and
//!   no sanitizer report.
//! - `heap_` (c582_01 to c582_16): the `--emit-c --debug-heap` build at `gcc -O0 -g` with no sanitizer (so the debug heap itself sees a
//!   second free) prints the interpreter's lines, exits 0 and prints no `not live` line.
//! - `live_` (leak582_01 to leak582_06): the leak_510.rs method. Each loop program is emitted with `CAIMAN_TRACE=on`, built with
//!   `gcc -O2 -Wall -Werror` and run with `CAIMAN_STATS=1`; its live blocks at exit are equal at n=200 and n=400 and equal to the
//!   control's (`leak582_ctl_*`, the heap record `W { .. }` in the same arena block shape), and its output is the interpreter's.
//! - `pin_` (c582_p1 to c582_p3): the controls clean on the base (a heap record read with `sum(w.t)`, an arena record with scalar fields
//!   only, `own` of a `borrow Tree` returned) under the sanitizers at `-O0` and `-O2`.
//!
//! Generated files go to `scratch/leak_582/` (git-ignored), every name carries the test's tag.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];
const CONTROL: &str = "leak582_ctl_heap_record_in_arena_block";

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_582");
    fs::create_dir_all(&dir).expect("create scratch/leak_582");
    dir
}

fn program(name: &str) -> PathBuf {
    repo_prototype().join("tests/programs").join(format!("{name}.cm"))
}

/// The first `n` bytes of `s` (the whole text when it is shorter or `n` is not a character boundary).
fn head(s: &str, n: usize) -> &str {
    if s.len() > n && s.is_char_boundary(n) {
        &s[..n]
    } else {
        s
    }
}

/// The first line of `text` that holds one of `marks` (what a failing test shows once).
fn first_hit<'a>(text: &'a str, marks: &[&str]) -> &'a str {
    match text.lines().find(|l| marks.iter().any(|m| l.contains(m))) {
        Some(l) => l,
        None => "",
    }
}

/// The interpreter's stdout for `src` (the reference every C run is compared with).
fn interp(src: &Path) -> String {
    let out = Command::new(BIN).arg(src).output().expect("run the interpreter");
    assert!(out.status.success(), "{}: the interpreter failed: {}", src.display(), String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// Emits `prog` as C, builds it with `gcc -O2 -Wall -Werror`, runs it with `CAIMAN_STATS=1`; returns stdout and the live blocks at exit.
/// `tag` is the calling test's name: every generated file name carries it, so two tests that run the same program (the shared control)
/// never write or run the same file in parallel.
fn build_run(prog: &Path, tag: &str, stem: &str) -> (String, u64) {
    let dir = scratch();
    let c = dir.join(format!("{tag}__{stem}.c"));
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(prog).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(format!("{tag}__{stem}"));
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    let _ = fs::remove_file(&bin);
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        out.status.success(),
        "{stem} failed (exit {:?}): {} / {}",
        out.status.code(),
        first_hit(&stderr, &["ERROR:", "runtime error:", "not live"]),
        head(&stderr, 300)
    );
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    (String::from_utf8_lossy(&out.stdout).to_string(), live.parse().expect("live is a number"))
}

/// The values the program printed, one per line, from a run with `CAIMAN_TRACE=on` (which wraps each printed line in a `step` line).
fn printed(trace_out: &str) -> String {
    trace_out.lines().filter_map(|l| l.split(" prints: ").nth(1)).map(|v| format!("{v}\n")).collect()
}

/// Runs the loop program at `src` with its loop count set to `n`; returns its stdout and the live blocks at exit.
fn run(src: &Path, tag: &str, name: &str, n: u32) -> (String, u64) {
    let text = fs::read_to_string(src).expect("read the program");
    assert!(text.contains(COUNT_LINE), "{} has no `{}` line to set the count", src.display(), COUNT_LINE);
    let prog = scratch().join(format!("{tag}__{name}_{n}.cm"));
    fs::write(&prog, text.replace(COUNT_LINE, &format!("let n = {};", n))).expect("write the program");
    build_run(&prog, tag, &format!("{name}_{n}"))
}

/// The live blocks of `name` at n=200 and n=400, which must be equal, and equal to the control's; the outputs equal the interpreter's.
fn check(tag: &str, name: &str, control: &str) {
    let (out_small, live_small) = run(&program(name), tag, name, 200);
    let (out_large, live_large) = run(&program(name), tag, name, 400);
    let (_, ctl_small) = run(&program(control), tag, control, 200);
    let (_, ctl_large) = run(&program(control), tag, control, 400);
    eprintln!("{name}: n=200 live={live_small}; n=400 live={live_large}; control {control}: n=200 live={ctl_small}; n=400 live={ctl_large}");
    assert_ne!(out_small, out_large, "the two runs must differ in their count (the program ran with the new count)");
    assert_eq!(printed(&out_small), interp(&program(name)), "{name}: C output at n=200 differs from the interpreter's");
    assert_eq!(live_small, live_large, "{name}: live blocks grew with the iteration count (n=200: {live_small}, n=400: {live_large})");
    assert_eq!((live_small, live_large), (ctl_small, ctl_large), "{name}: live blocks differ from the control {control}");
}

/// Builds the C of `name` with the sanitizers at `opt`, runs it with leak detection, and checks stdout against the interpreter's.
fn sanitized(tag: &str, name: &str, opt: &str) {
    let src = program(name);
    let want = interp(&src);
    let dir = scratch();
    let c = dir.join(format!("{tag}__{name}_san.c"));
    let emit = Command::new(BIN).arg("--emit-c").arg(&src).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(format!("{tag}__{name}_san{}", opt.trim_start_matches('-')));
    let cc = Command::new("gcc")
        .args([opt, "-g", "-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-fno-sanitize-recover=all", "-Wall", "-Werror", "-o"])
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run the program");
    let _ = fs::remove_file(&bin);
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let report: Vec<&str> = REPORTS.iter().copied().filter(|m| stderr.contains(m)).collect();
    assert!(report.is_empty(), "{name} {opt}: sanitizer report {report:?}: {}", first_hit(&stderr, &REPORTS));
    assert_eq!(String::from_utf8_lossy(&out.stdout), want, "{name} {opt}: C stdout differs from the interpreter's (exit {:?}): {}", out.status.code(), head(&stderr, 500));
    assert!(out.status.success(), "{name} {opt}: exit {:?}: {}", out.status.code(), head(&stderr, 500));
    let _ = fs::remove_file(&c);
}

/// The `--emit-c --debug-heap` build of `name` at `gcc -O0 -g` with no sanitizer, run from the scratch directory (its dump and report
/// go there, never to the current directory): no `not live` line, exit 0, the interpreter's lines.
fn debug_heap(tag: &str, name: &str) {
    let src = program(name);
    let want = interp(&src);
    let dir = scratch();
    let c = dir.join(format!("{tag}__{name}_dh.c"));
    let emit = Command::new(BIN).args(["--emit-c", "--debug-heap"]).arg(&src).arg("-o").arg(&c).output().expect("run --emit-c --debug-heap");
    assert!(emit.status.success(), "--emit-c --debug-heap failed: {}", String::from_utf8_lossy(&emit.stderr));
    let exe = dir.join(format!("{tag}__{name}_dh"));
    let cc = Command::new("gcc").args(["-O0", "-g", "-o"]).arg(&exe).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let dump = dir.join(format!("{tag}__{name}_dh.dump.jsonl"));
    let report = dir.join(format!("{tag}__{name}_dh.report.json"));
    let out = Command::new(&exe).current_dir(&dir).env("CAIMAN_HEAP_DUMP", &dump).env("CAIMAN_ALLOC_REPORT", &report).output().expect("run the debug-heap build");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let _ = fs::remove_file(&exe);
    let _ = fs::remove_file(&dump);
    let _ = fs::remove_file(&report);
    assert!(!stderr.contains("not live"), "{name}: the debug heap: {}", first_hit(&stderr, &["not live"]));
    assert_eq!(out.status.code(), Some(0), "{name}: the debug-heap build exited {:?}: {}", out.status.code(), head(&stderr, 500));
    assert_eq!(String::from_utf8_lossy(&out.stdout), want, "{name}: the debug-heap build prints other lines than the interpreter");
    let _ = fs::remove_file(&c);
}

/// A sanitizer test: the program at -O0 and at -O2.
macro_rules! san {
    ($test:ident, $name:expr) => {
        #[test]
        fn $test() {
            sanitized(stringify!($test), $name, "-O0");
            sanitized(stringify!($test), $name, "-O2");
        }
    };
}

/// A debug-heap test.
macro_rules! heap {
    ($test:ident, $name:expr) => {
        #[test]
        fn $test() {
            debug_heap(stringify!($test), $name);
        }
    };
}

/// A live-blocks test against the control.
macro_rules! live {
    ($test:ident, $name:expr) => {
        #[test]
        fn $test() {
            check(stringify!($test), $name, CONTROL);
        }
    };
}

// ---- the sanitizer tests: c582_01 to c582_06 are the six of the T61 review (F1), c582_07 to c582_16 the routes of D4 ----
san!(san_c582_01_bb1_new_in_node_read, "c582_01_bb1_new_in_node_read");
san!(san_c582_02_g03t_own_of_borrow_field, "c582_02_g03t_own_of_borrow_field");
san!(san_c582_03_g03u_own_of_field_as_block_value, "c582_03_g03u_own_of_field_as_block_value");
san!(san_c582_04_g03w_sum_of_field, "c582_04_g03w_sum_of_field");
san!(san_c582_05_g03v_whole_binder_read, "c582_05_g03v_whole_binder_read");
san!(san_c582_06_g03_whole_binder_returned, "c582_06_g03_whole_binder_returned");
san!(san_c582_07_named_node_read_via_record_and_name, "c582_07_named_node_read_via_record_and_name");
san!(san_c582_08_option_field_read_by_match, "c582_08_option_field_read_by_match");
san!(san_c582_09_record_holding_a_record_holding_a_node, "c582_09_record_holding_a_record_holding_a_node");
san!(san_c582_10_two_records_one_named_node, "c582_10_two_records_one_named_node");
san!(san_c582_11_record_to_by_value_param, "c582_11_record_to_by_value_param");
san!(san_c582_12_return_inside_the_block, "c582_12_return_inside_the_block");
san!(san_c582_13_record_built_in_a_riverflow_that_yields, "c582_13_record_built_in_a_riverflow_that_yields");
san!(san_c582_14_ten_records_in_one_arena, "c582_14_ten_records_in_one_arena");
san!(san_c582_15_match_on_the_field, "c582_15_match_on_the_field");
san!(san_c582_16_node_record_and_str_record_one_arena, "c582_16_node_record_and_str_record_one_arena");

// ---- the debug-heap tests (a second free is a `not live` line) ----
heap!(heap_c582_01_bb1_new_in_node_read, "c582_01_bb1_new_in_node_read");
heap!(heap_c582_02_g03t_own_of_borrow_field, "c582_02_g03t_own_of_borrow_field");
heap!(heap_c582_03_g03u_own_of_field_as_block_value, "c582_03_g03u_own_of_field_as_block_value");
heap!(heap_c582_04_g03w_sum_of_field, "c582_04_g03w_sum_of_field");
heap!(heap_c582_05_g03v_whole_binder_read, "c582_05_g03v_whole_binder_read");
heap!(heap_c582_06_g03_whole_binder_returned, "c582_06_g03_whole_binder_returned");
heap!(heap_c582_07_named_node_read_via_record_and_name, "c582_07_named_node_read_via_record_and_name");
heap!(heap_c582_08_option_field_read_by_match, "c582_08_option_field_read_by_match");
heap!(heap_c582_09_record_holding_a_record_holding_a_node, "c582_09_record_holding_a_record_holding_a_node");
heap!(heap_c582_10_two_records_one_named_node, "c582_10_two_records_one_named_node");
heap!(heap_c582_11_record_to_by_value_param, "c582_11_record_to_by_value_param");
heap!(heap_c582_12_return_inside_the_block, "c582_12_return_inside_the_block");
heap!(heap_c582_13_record_built_in_a_riverflow_that_yields, "c582_13_record_built_in_a_riverflow_that_yields");
heap!(heap_c582_14_ten_records_in_one_arena, "c582_14_ten_records_in_one_arena");
heap!(heap_c582_15_match_on_the_field, "c582_15_match_on_the_field");
heap!(heap_c582_16_node_record_and_str_record_one_arena, "c582_16_node_record_and_str_record_one_arena");

// ---- the loops: live blocks equal at n=200 and n=400 and equal to the control's ----
live!(live_leak582_01_bb1_loop, "leak582_01_bb1_loop");
live!(live_leak582_02_g03t_loop, "leak582_02_g03t_loop");
live!(live_leak582_03_g03u_loop, "leak582_03_g03u_loop");
live!(live_leak582_04_g03w_loop, "leak582_04_g03w_loop");
live!(live_leak582_05_named_node_loop, "leak582_05_named_node_loop");
live!(live_leak582_06_ten_records_loop, "leak582_06_ten_records_loop");

// ---- the pins: clean on the base and on the head ----
san!(pin_c582_p1_heaprec_read, "c582_p1_heap_record_read");
san!(pin_c582_p2_arena_record_scalar_fields, "c582_p2_arena_record_scalar_fields");
san!(pin_c582_p3_own_of_borrow_tree_returned, "c582_p3_own_of_borrow_tree_returned");
