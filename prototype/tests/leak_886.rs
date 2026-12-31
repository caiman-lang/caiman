//! Lane 886 output, sanitizer, debug-heap, live-block and pin checks (B-1974, B-1929, B-2046 and B-1554; checks C1, C3 and C5 of the goal).
//!
//! A temporary that a `borrow` argument made and nobody names (B-2046, B-1974, B-1929: `prototype/src/cgen.rs` `call`, `call_user`)
//! and a holder in a match arm (B-1554) are pinned by `tests/programs/c886_*.cm`. Each program runs its shapes in a loop of `n`
//! rounds (`let n = 200;`):
//! - `out_`: the C built at -O0 and -O2 with diff_c's flags (`-DRT_FRAME_POISON -fsanitize=undefined,address -Wall -Werror`) and run
//!   prints the interpreter's lines;
//! - `san_`: the same builds exit 0 and write no sanitizer report;
//! - `heap_`: the `--emit-c --debug-heap` build at -O0 exits 0, writes no `not live` line and prints the interpreter's lines;
//! - `live_`: the C built with `cc -O2 -Wall -Werror` and run with `CAIMAN_STATS=1` at n=200 and n=400 prints the interpreter's
//!   lines at each count and leaves equal live blocks at both counts, equal to the control `c886_c1_bound_literal_then_question`'s;
//! - `pin_`: the controls `c886_c1` to `c886_c4` print the interpreter's lines from
//!   C at -O0 and -O2 with no sanitizer report, and from the debug-heap build with no `not live` line.
//! Leak detection is on on every host (lane 924, B-2271): the run needs Homebrew clang first on PATH (tools/macos/bin); with Apple's clang
//! `common::sanitizer_setup_error` stops the test with a setup message. A leak LeakSanitizer cannot see (every Caiman block stays on
//! `rt_blocks` until exit) is measured by `live_`.
//! Generated files go to `scratch/leak_886/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[allow(dead_code)]
mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const CONTROL: &str = "c886_c1_bound_literal_then_question";
const SAN_FLAGS: [&str; 6] = ["-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-fno-sanitize-recover=all", "-Wall", "-Werror", "-g"];
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];

fn leak_detection() -> &'static str {
    "detect_leaks=1"
}

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_886");
    fs::create_dir_all(&dir).expect("create scratch/leak_886");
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

macro_rules! shapes {
    ($($out:ident, $san:ident, $heap:ident, $live:ident, $name:expr;)*) => {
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
        )*
    };
}

// ---- B-2046, B-1974, B-1929 (cancel inside a suspending callee, a `?` or `return` after a lent temporary) and B-1554 (a holder in a match arm) ----
shapes! {
    out_01_cancel_in_callee_literal_borrow, san_01_cancel_in_callee_literal_borrow, heap_01_cancel_in_callee_literal_borrow, live_01_cancel_in_callee_literal_borrow, "c886_01_cancel_in_callee_literal_borrow";
    out_02_cancel_in_callee_holder_call_temp, san_02_cancel_in_callee_holder_call_temp, heap_02_cancel_in_callee_holder_call_temp, live_02_cancel_in_callee_holder_call_temp, "c886_02_cancel_in_callee_holder_call_temp";
    out_03_cancel_in_callee_bytes_call_temp, san_03_cancel_in_callee_bytes_call_temp, heap_03_cancel_in_callee_bytes_call_temp, live_03_cancel_in_callee_bytes_call_temp, "c886_03_cancel_in_callee_bytes_call_temp";
    out_04_cancel_in_callee_vec_and_result_temps, san_04_cancel_in_callee_vec_and_result_temps, heap_04_cancel_in_callee_vec_and_result_temps, live_04_cancel_in_callee_vec_and_result_temps, "c886_04_cancel_in_callee_vec_and_result_temps";
    out_05_question_after_literal, san_05_question_after_literal, heap_05_question_after_literal, live_05_question_after_literal, "c886_05_question_after_literal";
    out_06_question_after_literal_receiver, san_06_question_after_literal_receiver, heap_06_question_after_literal_receiver, live_06_question_after_literal_receiver, "c886_06_question_after_literal_receiver";
    out_07_return_block_after_literal, san_07_return_block_after_literal, heap_07_return_block_after_literal, live_07_return_block_after_literal, "c886_07_return_block_after_literal";
    out_08_question_after_bytes_call, san_08_question_after_bytes_call, heap_08_question_after_bytes_call, live_08_question_after_bytes_call, "c886_08_question_after_bytes_call";
    out_09_question_after_record_call, san_09_question_after_record_call, heap_09_question_after_record_call, live_09_question_after_record_call, "c886_09_question_after_record_call";
    out_10_question_after_vec_and_result_calls, san_10_question_after_vec_and_result_calls, heap_10_question_after_vec_and_result_calls, live_10_question_after_vec_and_result_calls, "c886_10_question_after_vec_and_result_calls";
    out_20_holder_arm_cancel, san_20_holder_arm_cancel, heap_20_holder_arm_cancel, live_20_holder_arm_cancel, "c886_20_holder_arm_cancel";
    out_21_holder_arm_question, san_21_holder_arm_question, heap_21_holder_arm_question, live_21_holder_arm_question, "c886_21_holder_arm_question";
    out_22_option_holder_arm_cancel_recv, san_22_option_holder_arm_cancel_recv, heap_22_option_holder_arm_cancel_recv, live_22_option_holder_arm_cancel_recv, "c886_22_option_holder_arm_cancel_recv";
    out_23_option_holder_arm_question, san_23_option_holder_arm_question, heap_23_option_holder_arm_question, live_23_option_holder_arm_question, "c886_23_option_holder_arm_question";
    out_24_result_holder_arm_cancel_recv, san_24_result_holder_arm_cancel_recv, heap_24_result_holder_arm_cancel_recv, live_24_result_holder_arm_cancel_recv, "c886_24_result_holder_arm_cancel_recv";
    out_25_enum_holder_arm_cancel, san_25_enum_holder_arm_cancel, heap_25_enum_holder_arm_cancel, live_25_enum_holder_arm_cancel, "c886_25_enum_holder_arm_cancel";
    out_26_enum_holder_arm_question, san_26_enum_holder_arm_question, heap_26_enum_holder_arm_question, live_26_enum_holder_arm_question, "c886_26_enum_holder_arm_question";
}

// ---- the controls: a bound literal then `?` (CONTROL, live_ above), a bound holder cancelled, a lent call result cancelled after the call, and a joined worker ----
#[test]
fn pin_c1_bound_literal_then_question() {
    pinned(CONTROL);
}

#[test]
fn pin_c2_cancel_bound_holder() {
    pinned("c886_c2_cancel_bound_holder");
}

#[test]
fn pin_c3_cancel_after_the_call() {
    pinned("c886_c3_cancel_after_the_call");
}

#[test]
fn pin_c4_joined_after_the_call() {
    pinned("c886_c4_joined_after_the_call");
}
