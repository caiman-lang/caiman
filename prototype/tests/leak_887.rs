//! Lane 887 output, sanitizer, debug-heap, live-block, `--run-mir` and refusal checks (B-1915, B-1550; checks C1, C3 and C4 of the goal).
//!
//! A `Cell` that holds owned content (`Cell[Bytes]`, a `Cell[U]` whose U holds a Bytes, `Cell[Option[Bytes]]`) in a unique holder
//! is freed by the C backend when it is set again and at the end of its block (`tests/programs/c887_*.cm`). Each program runs its
//! shapes in a loop of `n` rounds (`let n = 200;`):
//! - `out_`: the C built at -O0 and -O2 with diff_c's flags (`-DRT_FRAME_POISON -fsanitize=undefined,address -Wall -Werror`) and run
//!   prints the interpreter's lines;
//! - `san_`: the same builds exit 0 and write no sanitizer report;
//! - `heap_`: the `--emit-c --debug-heap` build at -O0 exits 0, writes no `not live` line and prints the interpreter's lines;
//! - `live_`: the C built with `cc -O2 -Wall -Werror` and run with `CAIMAN_STATS=1` at n=200 and n=400 prints the interpreter's
//!   lines at each count and leaves equal live blocks at both counts, equal to the control `c887_c1_cell_int_set_loop`'s;
//! - `mir_`: `--run-mir` prints the interpreter's lines;
//! - `pin_`: the controls `c887_c1` to `c887_c4` print the interpreter's lines from C at -O0 and -O2 with no sanitizer report,
//!   and from the debug-heap build with no `not live` line;
//! - `refused_`: the three `e0118_887_*` programs are refused by the checker (lanes 325 and 504 stay): a non-zero exit and
//!   `error[E0118]` in stderr.
//! Leak detection is on on every host (lane 924, B-2271): the run needs Homebrew clang first on PATH (tools/macos/bin); with Apple's clang
//! `common::sanitizer_setup_error` stops the test with a setup message. A leak LeakSanitizer cannot see (every Caiman block stays on
//! `rt_blocks` until exit) is measured by `live_`.
//! Generated files go to `scratch/leak_887/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[allow(dead_code)]
mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const CONTROL: &str = "c887_c1_cell_int_set_loop";
const SAN_FLAGS: [&str; 6] = ["-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-fno-sanitize-recover=all", "-Wall", "-Werror", "-g"];
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];

fn leak_detection() -> &'static str {
    "detect_leaks=1"
}

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_887");
    fs::create_dir_all(&dir).expect("create scratch/leak_887");
    dir
}

fn program(name: &str) -> PathBuf {
    repo_prototype().join("tests/programs").join(format!("{name}.cm"))
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).to_string()
}

fn head(s: &str, n: usize) -> &str {
    // The core map reads every identifier of a test file as a std name (tools/core_map.py), so this file avoids the names of std functions.
    let mut k = if s.len() < n { s.len() } else { n };
    while !s.is_char_boundary(k) {
        k -= 1;
    }
    &s[..k]
}

/// The interpreter's stdout for `src` (the reference every C run is compared with).
fn interp(src: &Path) -> String {
    let out = Command::new(BIN).arg(src).output().expect("run the interpreter");
    assert!(out.status.success(), "{}: the interpreter failed: {}", src.display(), text(&out.stderr));
    text(&out.stdout)
}

fn emit(src: &Path, c: &Path, flags: &[&str], trace: bool) {
    let mut cmd = Command::new(BIN);
    if trace {
        cmd.env("CAIMAN_TRACE", "on");
    }
    let out = cmd.arg("--emit-c").args(flags).arg(src).arg("-o").arg(c).output().expect("run --emit-c");
    assert!(out.status.success(), "--emit-c {flags:?} failed for {}: {}", src.display(), text(&out.stderr));
}

fn cc(c: &Path, exe: &Path, flags: &[&str]) {
    let out = Command::new("cc").args(flags).arg("-o").arg(exe).arg(c).arg("-lm").output().expect("run cc");
    assert!(out.status.success(), "cc {flags:?} failed for {}: {}", c.display(), text(&out.stderr));
}

/// One sanitized run of `name` at -O0 and at -O2: (opt, exit status, stdout, stderr) each. `tag` keeps the files of two tests apart.
fn sanitized_runs(tag: &str, name: &str) -> Vec<(&'static str, Option<i32>, String, String)> {
    let src = program(name);
    let dir = scratch();
    let c = dir.join(format!("{tag}__{name}.c"));
    emit(&src, &c, &[], false);
    let mut runs = Vec::new();
    for opt in ["-O0", "-O2"] {
        let exe = dir.join(format!("{tag}__{name}{opt}"));
        let mut flags = vec![opt];
        flags.extend(SAN_FLAGS);
        cc(&c, &exe, &flags);
        let out = Command::new(&exe).env("ASAN_OPTIONS", leak_detection()).output().expect("run the program");
        if let Some(msg) = common::sanitizer_setup_error(&text(&out.stderr)) {
            panic!("{name} {opt}: {msg}");
        }
        let _ = fs::remove_file(&exe);
        runs.push((opt, out.status.code(), text(&out.stdout), text(&out.stderr)));
    }
    runs
}

/// `out_`: the C of `name` built at -O0 and -O2 with the sanitizers prints the interpreter's lines.
fn same_output(name: &str) {
    let want = interp(&program(name));
    for (opt, _, stdout, _) in sanitized_runs("out", name) {
        let first = stdout.lines().zip(want.lines()).find(|(a, b)| a != b);
        assert_eq!(stdout, want, "{name} {opt}: C prints other lines than the interpreter (first differing line, C then interpreter: {first:?})");
    }
}

/// `san_`: the C of `name` built at -O0 and -O2 with the sanitizers exits 0 and writes no report.
fn no_report(name: &str) {
    for (opt, code, _, err) in sanitized_runs("san", name) {
        let first = err.lines().find(|l| REPORTS.iter().any(|m| l.contains(m)));
        if let Some(line) = first {
            panic!("{name} {opt}: a sanitizer report: {line}\n{}", head(&err, 1500));
        }
        assert_eq!(code, Some(0), "{name} {opt}: exit {code:?}: {}", head(&err, 800));
    }
}

/// `heap_`: the `--debug-heap` build of `name` at -O0 frees no block that is not live, exits 0 and prints the interpreter's lines.
fn debug_heap(name: &str) {
    let src = program(name);
    let want = interp(&src);
    let dir = scratch();
    let c = dir.join(format!("heap__{name}.c"));
    emit(&src, &c, &["--debug-heap"], false);
    let exe = dir.join(format!("heap__{name}"));
    cc(&c, &exe, &["-O0", "-g", "-Wall", "-Werror"]);
    // The dump and the report a debug-heap run writes at exit go to the scratch directory, never to the current directory.
    let out = Command::new(&exe)
        .current_dir(&dir)
        .env("CAIMAN_HEAP_DUMP", dir.join(format!("heap__{name}.dump.jsonl")))
        .env("CAIMAN_ALLOC_REPORT", dir.join(format!("heap__{name}.report.json")))
        .output()
        .expect("run the debug-heap build");
    let _ = fs::remove_file(&exe);
    let err = text(&out.stderr);
    let not_live = err.lines().find(|l| l.contains("not live"));
    if let Some(line) = not_live {
        panic!("{name}: the debug heap: {line}");
    }
    assert!(out.status.success(), "{name}: the debug-heap build exits {:?}: {}", out.status.code(), head(&err, 800));
    assert_eq!(text(&out.stdout), want, "{name}: the debug-heap build prints other lines than the interpreter");
}

/// The values the program printed, one per line, from a run with `CAIMAN_TRACE=on` (which wraps each printed line in a `step` line).
fn printed(trace_out: &str) -> String {
    trace_out.lines().filter_map(|l| l.split(" prints: ").nth(1)).map(|v| format!("{v}\n")).collect()
}

/// Runs `name` with its loop count set to `n`: the C is built with `cc -O2 -Wall -Werror` and run with `CAIMAN_STATS=1`; the printed
/// lines must equal the interpreter's at that count. Returns the live blocks at exit. `tag` (the calling test's name) is in every
/// generated file name, so two tests that run the same program (the control) never write or run the same file in parallel.
fn live_at(tag: &str, name: &str, n: u32) -> u64 {
    let body = fs::read_to_string(program(name)).expect("read the program");
    assert!(body.contains(COUNT_LINE), "{name} has no `{COUNT_LINE}` line to set the count");
    let dir = scratch();
    let src = dir.join(format!("{tag}__{name}_{n}.cm"));
    fs::write(&src, body.replace(COUNT_LINE, &format!("let n = {n};"))).expect("write the program");
    let c = dir.join(format!("{tag}__{name}_{n}.c"));
    emit(&src, &c, &[], true);
    let exe = dir.join(format!("{tag}__{name}_{n}"));
    cc(&c, &exe, &["-O2", "-Wall", "-Werror"]);
    let out = Command::new(&exe).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    let _ = fs::remove_file(&exe);
    let err = text(&out.stderr);
    assert!(out.status.success(), "{name} at n={n}: exit {:?}: {}", out.status.code(), head(&err, 800));
    assert_eq!(printed(&text(&out.stdout)), interp(&src), "{name} at n={n}: C prints other lines than the interpreter");
    let line = err.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    live.parse().expect("live is a number")
}

/// The live blocks of `name` at n=200 and n=400.
fn lives(tag: &str, name: &str) -> (u64, u64) {
    (live_at(tag, name, 200), live_at(tag, name, 400))
}

/// `live_`: equal live blocks at both counts, equal to the control's.
fn live_like(tag: &str, name: &str, reference: &str) {
    let (small, large) = lives(tag, name);
    let (ref_small, ref_large) = lives(tag, reference);
    eprintln!("{name}: n=200 live={small}; n=400 live={large}; reference {reference}: n=200 live={ref_small}; n=400 live={ref_large}");
    assert_eq!(small, large, "{name}: live blocks grew with the count (n=200: {small}, n=400: {large})");
    assert_eq!((small, large), (ref_small, ref_large), "{name}: live blocks differ from the reference {reference}");
}

/// `pin_`: a control is right from C (the interpreter's lines, no sanitizer report) and from the debug-heap build.
fn pinned(name: &str) {
    same_output(name);
    no_report(name);
    debug_heap(name);
}


/// The `--run-mir` stdout for `src`, compared with the interpreter's.
fn mir_lines(name: &str) {
    let src = program(name);
    let want = interp(&src);
    let out = Command::new(BIN).arg("--run-mir").arg(&src).output().expect("run --run-mir");
    assert!(out.status.success(), "{name}: --run-mir failed: {}", text(&out.stderr));
    assert_eq!(text(&out.stdout), want, "{name}: --run-mir prints other lines than the interpreter");
}

/// `refused_`: the checker refuses `name` with E0118 (the guard of lanes 325 and 504 stays).
fn refused(name: &str) {
    let out = Command::new(BIN).arg(program(name)).output().expect("run the interpreter");
    let err = text(&out.stderr);
    assert!(!out.status.success(), "{name}: the program ran, it must be refused");
    assert!(err.contains("error[E0118]"), "{name}: no error[E0118] in stderr: {}", head(&err, 800));
}

macro_rules! shapes {
    ($($out:ident, $san:ident, $heap:ident, $live:ident, $mir:ident, $name:expr;)*) => {
        $(
            #[test]
            fn $out() {
                same_output($name);
            }

            #[test]
            fn $san() {
                no_report($name);
            }

            #[test]
            fn $heap() {
                debug_heap($name);
            }

            #[test]
            fn $live() {
                live_like(stringify!($live), $name, CONTROL);
            }

            #[test]
            fn $mir() {
                mir_lines($name);
            }
        )*
    };
}

// ---- B-1915 and B-1550: a `set` of a Cell with owned content, the content given at `new_in`, and the end of the holder's block ----
shapes! {
    out_01_cell_bytes_set_loop, san_01_cell_bytes_set_loop, heap_01_cell_bytes_set_loop, live_01_cell_bytes_set_loop, mir_01_cell_bytes_set_loop, "c887_01_cell_bytes_set_loop";
    out_02_cell_record_with_bytes_given_at_new_in, san_02_cell_record_with_bytes_given_at_new_in, heap_02_cell_record_with_bytes_given_at_new_in, live_02_cell_record_with_bytes_given_at_new_in, mir_02_cell_record_with_bytes_given_at_new_in, "c887_02_cell_record_with_bytes_given_at_new_in";
    out_03_cell_set_through_borrow_param, san_03_cell_set_through_borrow_param, heap_03_cell_set_through_borrow_param, live_03_cell_set_through_borrow_param, mir_03_cell_set_through_borrow_param, "c887_03_cell_set_through_borrow_param";
    out_04_cell_given_bytes_at_new_in_then_set, san_04_cell_given_bytes_at_new_in_then_set, heap_04_cell_given_bytes_at_new_in_then_set, live_04_cell_given_bytes_at_new_in_then_set, mir_04_cell_given_bytes_at_new_in_then_set, "c887_04_cell_given_bytes_at_new_in_then_set";
    out_05_cell_option_bytes_set, san_05_cell_option_bytes_set, heap_05_cell_option_bytes_set, live_05_cell_option_bytes_set, mir_05_cell_option_bytes_set, "c887_05_cell_option_bytes_set";
    out_06_two_cells_and_a_str_cell, san_06_two_cells_and_a_str_cell, heap_06_two_cells_and_a_str_cell, live_06_two_cells_and_a_str_cell, mir_06_two_cells_and_a_str_cell, "c887_06_two_cells_and_a_str_cell";
    out_07_question_leaves_the_arena_with_a_cell, san_07_question_leaves_the_arena_with_a_cell, heap_07_question_leaves_the_arena_with_a_cell, live_07_question_leaves_the_arena_with_a_cell, mir_07_question_leaves_the_arena_with_a_cell, "c887_07_question_leaves_the_arena_with_a_cell";
    out_08_return_in_a_loop_with_a_cell, san_08_return_in_a_loop_with_a_cell, heap_08_return_in_a_loop_with_a_cell, live_08_return_in_a_loop_with_a_cell, mir_08_return_in_a_loop_with_a_cell, "c887_08_return_in_a_loop_with_a_cell";
    out_09_break_with_a_cell, san_09_break_with_a_cell, heap_09_break_with_a_cell, live_09_break_with_a_cell, mir_09_break_with_a_cell, "c887_09_break_with_a_cell";
    out_10_cancel_with_cell_content, san_10_cancel_with_cell_content, heap_10_cancel_with_cell_content, live_10_cancel_with_cell_content, mir_10_cancel_with_cell_content, "c887_10_cancel_with_cell_content";
    out_11_cell_of_a_holder_with_a_cell, san_11_cell_of_a_holder_with_a_cell, heap_11_cell_of_a_holder_with_a_cell, live_11_cell_of_a_holder_with_a_cell, mir_11_cell_of_a_holder_with_a_cell, "c887_11_cell_of_a_holder_with_a_cell";
    out_12_cell_of_record_set_loop, san_12_cell_of_record_set_loop, heap_12_cell_of_record_set_loop, live_12_cell_of_record_set_loop, mir_12_cell_of_record_set_loop, "c887_12_cell_of_record_set_loop";
    out_13_get_in_call_then_set, san_13_get_in_call_then_set, heap_13_get_in_call_then_set, live_13_get_in_call_then_set, mir_13_get_in_call_then_set, "c887_13_get_in_call_then_set";
    out_14_rest_pattern_unbound_cell, san_14_rest_pattern_unbound_cell, heap_14_rest_pattern_unbound_cell, live_14_rest_pattern_unbound_cell, mir_14_rest_pattern_unbound_cell, "c887_14_rest_pattern_unbound_cell";
    out_15_destructure_bound_cell_read, san_15_destructure_bound_cell_read, heap_15_destructure_bound_cell_read, live_15_destructure_bound_cell_read, mir_15_destructure_bound_cell_read, "c887_15_destructure_bound_cell_read";
    out_16_two_holders_early_return, san_16_two_holders_early_return, heap_16_two_holders_early_return, live_16_two_holders_early_return, mir_16_two_holders_early_return, "c887_16_two_holders_early_return";
    out_17_cancel_inside_a_callee_that_sets, san_17_cancel_inside_a_callee_that_sets, heap_17_cancel_inside_a_callee_that_sets, live_17_cancel_inside_a_callee_that_sets, mir_17_cancel_inside_a_callee_that_sets, "c887_17_cancel_inside_a_callee_that_sets";
    out_18_cell_of_option_unique_set, san_18_cell_of_option_unique_set, heap_18_cell_of_option_unique_set, live_18_cell_of_option_unique_set, mir_18_cell_of_option_unique_set, "c887_18_cell_of_option_unique_set";
    out_19_bytes_from_a_call_and_a_branch, san_19_bytes_from_a_call_and_a_branch, heap_19_bytes_from_a_call_and_a_branch, live_19_bytes_from_a_call_and_a_branch, mir_19_bytes_from_a_call_and_a_branch, "c887_19_bytes_from_a_call_and_a_branch";
    out_20_worker_runs_to_the_end_with_cell_content, san_20_worker_runs_to_the_end_with_cell_content, heap_20_worker_runs_to_the_end_with_cell_content, live_20_worker_runs_to_the_end_with_cell_content, mir_20_worker_runs_to_the_end_with_cell_content, "c887_20_worker_runs_to_the_end_with_cell_content";
}

// ---- the controls: a Cell[Int] set loop (CONTROL, live_ above), a plain record in a holder, a cell never set, a cancel before any set ----
#[test]
fn pin_c1_cell_int_set_loop() {
    pinned(CONTROL);
}

#[test]
fn pin_c2_plain_record_in_a_holder() {
    pinned("c887_c2_plain_record_in_a_holder");
}

#[test]
fn pin_c3_cell_unset_dropped() {
    pinned("c887_c3_cell_unset_dropped");
}

#[test]
fn pin_c4_cancel_before_any_set() {
    pinned("c887_c4_cancel_before_any_set");
}

// ---- C2: the E0118 guard of lanes 325 and 504 refuses a set under a live view ----
#[test]
fn refused_01_set_in_another_argument_of_the_call() {
    refused("e0118_887_01_set_in_another_argument_of_the_call");
}

#[test]
fn refused_02_set_under_a_let_view() {
    refused("e0118_887_02_set_under_a_let_view");
}

#[test]
fn refused_03_set_by_a_callee_beside_a_borrow_argument() {
    refused("e0118_887_03_set_by_a_callee_beside_a_borrow_argument");
}
