//! Lane 928 output, sanitizer, debug-heap, live-block and `--run-mir` checks (B-2269, B-2270, B-2272, B-2205; checks C1 and C3 of the goal).
//!
//! The pins `c916_01` to `c916_16` are the reproducers of the five rows (a counted result of a detached riverflow, a race loser's result,
//! a joined temporary read by a borrow, a by-value `Handle` parameter dropped in the callee); the controls `c916_c1` to `c916_c7` are the
//! twins that do not leak. Each program runs its shapes in a loop of `n` rounds (`let n = 200;`):
//! - `out_`: the C built at -O0 and -O2 with diff_c's flags (`-DRT_FRAME_POISON -fsanitize=undefined,address -Wall -Werror`) and run
//!   prints the interpreter's lines;
//! - `san_`: the same builds exit 0 and write no sanitizer report;
//! - `heap_`: the `--emit-c --debug-heap` build at -O0 exits 0, writes no `not live` line and prints the interpreter's lines;
//! - `live_`: the C built with `cc -O2 -Wall -Werror` and run with `CAIMAN_STATS=1` at n=200 and n=400 prints the interpreter's
//!   lines at each count and leaves equal live blocks at both counts, equal to the control `c916_c1_counted_result_joined`'s (the race
//!   pins 03 and 04 to `c916_c2_race_int`'s; the `Handle` parameter pins 15 and 16 are asserted flat: equal at both counts);
//! - `mir_`: `--run-mir` prints the interpreter's lines;
//! - `pin_`: the controls `c916_c1` to `c916_c7` print the interpreter's lines from C at -O0 and -O2 with no sanitizer report, and from
//!   the debug-heap build with no `not live` line.
//! B-2206 has no live count (a stale detach after a join): it is pinned by the emitted C (`<place> = 0;` after `rt_result_copy`, shown
//! on `c916_c4`) and by the grep check C5, not by a program.
//! Leak detection is on on every host (lane 924, B-2271): the run needs Homebrew clang first on PATH (tools/macos/bin); with Apple's clang
//! `common::sanitizer_setup_error` stops the test with a setup message. A leak LeakSanitizer cannot see (every Caiman block stays on
//! `rt_blocks` until exit) is measured by `live_`.
//! Generated files go to `scratch/leak_916/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[allow(dead_code)]
mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const CONTROL: &str = "c916_c1_counted_result_joined";
const SAN_FLAGS: [&str; 6] = ["-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-fno-sanitize-recover=all", "-Wall", "-Werror", "-g"];
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];

fn leak_detection() -> &'static str {
    "detect_leaks=1"
}

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_916");
    fs::create_dir_all(&dir).expect("create scratch/leak_916");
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

/// `live_` of the `Handle` parameter pins 15 and 16: the live blocks are equal at n=200 and n=400 (flat, not 6).
fn live_flat(tag: &str, name: &str) {
    let (small, large) = lives(tag, name);
    eprintln!("{name}: n=200 live={small}; n=400 live={large}");
    assert_eq!(small, large, "{name}: live blocks grew with the count (n=200: {small}, n=400: {large})");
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

macro_rules! shapes {
    ($($out:ident, $san:ident, $heap:ident, $live:ident, $mir:ident, $name:expr, $reference:expr;)*) => {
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
                live_like(stringify!($live), $name, $reference);
            }

            #[test]
            fn $mir() {
                mir_lines($name);
            }
        )*
    };
}

// ---- B-2269: a counted result of a detached riverflow keeps its counted parts; B-2272: a joined Bytes read by a borrow ----
shapes! {
    out_01_counted_result_detached, san_01_counted_result_detached, heap_01_counted_result_detached, live_01_counted_result_detached, mir_01_counted_result_detached, "c916_01_counted_result_detached", CONTROL;
    out_02_counted_result_statement, san_02_counted_result_statement, heap_02_counted_result_statement, live_02_counted_result_statement, mir_02_counted_result_statement, "c916_02_counted_result_statement", CONTROL;
    out_05_join_read_by_builtin_borrow, san_05_join_read_by_builtin_borrow, heap_05_join_read_by_builtin_borrow, live_05_join_read_by_builtin_borrow, mir_05_join_read_by_builtin_borrow, "c916_05_join_read_by_builtin_borrow", CONTROL;
    out_06_join_read_by_user_borrow, san_06_join_read_by_user_borrow, heap_06_join_read_by_user_borrow, live_06_join_read_by_user_borrow, mir_06_join_read_by_user_borrow, "c916_06_join_read_by_user_borrow", CONTROL;
    out_07_join_temp_in_suspending_call, san_07_join_temp_in_suspending_call, heap_07_join_temp_in_suspending_call, live_07_join_temp_in_suspending_call, mir_07_join_temp_in_suspending_call, "c916_07_join_temp_in_suspending_call", CONTROL;
    out_08_join_counted_borrow, san_08_join_counted_borrow, heap_08_join_counted_borrow, live_08_join_counted_borrow, mir_08_join_counted_borrow, "c916_08_join_counted_borrow", CONTROL;
    out_09_handle_param_dropped, san_09_handle_param_dropped, heap_09_handle_param_dropped, live_09_handle_param_dropped, mir_09_handle_param_dropped, "c916_09_handle_param_dropped", CONTROL;
    out_10_handle_param_int_result, san_10_handle_param_int_result, heap_10_handle_param_int_result, live_10_handle_param_int_result, mir_10_handle_param_int_result, "c916_10_handle_param_int_result", CONTROL;
    out_11_handle_param_returned, san_11_handle_param_returned, heap_11_handle_param_returned, live_11_handle_param_returned, mir_11_handle_param_returned, "c916_11_handle_param_returned", CONTROL;
    out_12_handle_borrow_param, san_12_handle_borrow_param, heap_12_handle_borrow_param, live_12_handle_borrow_param, mir_12_handle_borrow_param, "c916_12_handle_borrow_param", CONTROL;
    out_13_handle_param_joiner_cancelled, san_13_handle_param_joiner_cancelled, heap_13_handle_param_joiner_cancelled, live_13_handle_param_joiner_cancelled, mir_13_handle_param_joiner_cancelled, "c916_13_handle_param_joiner_cancelled", CONTROL;
    out_14_handle_param_self_tail, san_14_handle_param_self_tail, heap_14_handle_param_self_tail, live_14_handle_param_self_tail, mir_14_handle_param_self_tail, "c916_14_handle_param_self_tail", CONTROL;
}

// ---- B-2270: a race loser's result and the branches of a cancelled racer are freed (the reference is the race of Int results, c916_c2) ----
shapes! {
    out_03_race_loser_bytes, san_03_race_loser_bytes, heap_03_race_loser_bytes, live_03_race_loser_bytes, mir_03_race_loser_bytes, "c916_03_race_loser_bytes", "c916_c2_race_int";
    out_04_race_counted_result, san_04_race_counted_result, heap_04_race_counted_result, live_04_race_counted_result, mir_04_race_counted_result, "c916_04_race_counted_result", "c916_c2_race_int";
}

// ---- B-2205: a by-value Handle parameter is owned by the callee (a `with Spawn` function and a plain function: flat live counts) ----
#[test]
fn out_15_handle_param_spawn_only_fn() {
    same_output("c916_15_handle_param_spawn_only_fn");
}

#[test]
fn san_15_handle_param_spawn_only_fn() {
    no_report("c916_15_handle_param_spawn_only_fn");
}

#[test]
fn heap_15_handle_param_spawn_only_fn() {
    debug_heap("c916_15_handle_param_spawn_only_fn");
}

#[test]
fn live_15_handle_param_spawn_only_fn() {
    live_flat("live_15", "c916_15_handle_param_spawn_only_fn");
}

#[test]
fn mir_15_handle_param_spawn_only_fn() {
    mir_lines("c916_15_handle_param_spawn_only_fn");
}

#[test]
fn out_16_handle_param_plain_fn() {
    same_output("c916_16_handle_param_plain_fn");
}

#[test]
fn san_16_handle_param_plain_fn() {
    no_report("c916_16_handle_param_plain_fn");
}

#[test]
fn heap_16_handle_param_plain_fn() {
    debug_heap("c916_16_handle_param_plain_fn");
}

#[test]
fn live_16_handle_param_plain_fn() {
    live_flat("live_16", "c916_16_handle_param_plain_fn");
}

#[test]
fn mir_16_handle_param_plain_fn() {
    mir_lines("c916_16_handle_param_plain_fn");
}

// ---- the controls: a counted result joined (CONTROL), a join bound to a name, a handle joined in the callee, a local handle dropped ----
#[test]
fn pin_c1_counted_result_joined() {
    pinned(CONTROL);
}

#[test]
fn pin_c2_race_int() {
    pinned("c916_c2_race_int");
}

#[test]
fn pin_c3_race_late() {
    pinned("c916_c3_race_late");
}

#[test]
fn pin_c4_join_bound() {
    pinned("c916_c4_join_bound");
}

#[test]
fn pin_c5_handle_param_joined() {
    pinned("c916_c5_handle_param_joined");
}

#[test]
fn pin_c6_handle_local_drop() {
    pinned("c916_c6_handle_local_drop");
}

#[test]
fn pin_c7_handle_param_joined_bound() {
    pinned("c916_c7_handle_param_joined_bound");
}
