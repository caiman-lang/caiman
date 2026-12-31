//! Lane 925 output, sanitizer, debug-heap, live-block and `--run-mir` checks (B-2158, B-2286, B-2285, B-2287, B-2246; B-2265 is pinned in
//! leak_903.rs; checks C1 and C3 of the goal).
//!
//! Six rows of one situation: a value nobody else names (a field handed on from a call result and recorded as fresh, or an owned `with`
//! value) reaches a reader that does not consume it: a borrow argument of a call, a `Bytes` comparison, an arena block value, or a
//! suspending callee that is cancelled or joined (`tests/programs/c913_*.cm`). Each program runs its shape in a loop of `n` rounds
//! (`let n = 200;`):
//! - `out_`: the C built at -O0 and -O2 with diff_c's flags (`-DRT_FRAME_POISON -fsanitize=undefined,address -Wall -Werror`) and run
//!   prints the interpreter's lines;
//! - `san_`: the same builds exit 0 and write no sanitizer report;
//! - `heap_`: the `--emit-c --debug-heap` build at -O0 exits 0, writes no `not live` line and prints the interpreter's lines;
//! - `live_`: the C built with `cc -O2 -Wall -Werror` and run with `CAIMAN_STATS=1` at n=200 and n=400 prints the interpreter's
//!   lines at each count and leaves equal live blocks at both counts, equal to the control `c913_c1_bound_twin`'s (6 and 6);
//! - `mir_`: `--run-mir` prints the interpreter's lines (not for c913_08, c913_19 and c913_20: `--run-mir` fails there, B-1701);
//! - `pin_`: the controls `c913_c1` to `c913_c4` print the interpreter's lines from C at -O0 and -O2 with no sanitizer report, and from
//!   the debug-heap build with no `not live` line.
//! Leak detection is on on every host (lane 924, B-2271): the run needs Homebrew clang first on PATH (tools/macos/bin); with Apple's clang
//! `common::sanitizer_setup_error` stops the test with a setup message. A leak LeakSanitizer cannot see (every Caiman block stays on
//! `rt_blocks` until exit) is measured by `live_`.
//! Generated files go to `scratch/leak_913/` (git-ignored).
//! Copied from leak_905.rs (the lane 905 harness) for lane 925.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[allow(dead_code)]
mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const CONTROL: &str = "c913_c1_bound_twin";
const SAN_FLAGS: [&str; 6] = ["-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-fno-sanitize-recover=all", "-Wall", "-Werror", "-g"];
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];

fn leak_detection() -> &'static str {
    "detect_leaks=1"
}

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_913");
    fs::create_dir_all(&dir).expect("create scratch/leak_913");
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

/// The program's stdout from a run with `CAIMAN_TRACE=on`, without the trace: a printed line appears as a `step` line (`step N: ... prints: V`)
/// and is kept as `V`; the other `step` and `trace:` lines are dropped. A `raw_line` writes its line to stdout without a `step` line.
fn printed(trace_out: &str) -> String {
    trace_out
        .lines()
        .filter_map(|l| {
            if let Some((_, v)) = l.split_once(" prints: ") {
                Some(format!("{v}\n"))
            } else if l.starts_with("step ") || l.starts_with("trace:") {
                None
            } else {
                Some(format!("{l}\n"))
            }
        })
        .collect()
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


/// `out_`, `san_`, `heap_`, `live_` and `mir_` tests of one row (the macro is the one of leak_905.rs without `mir_` for the rows where
/// `--run-mir` fails, see `shapes_nomir!`).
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

/// The rows where `--run-mir` fails (B-1701, stream A3): no `mir_` test.
macro_rules! shapes_nomir {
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

// ---- B-2158 (a let-block or if/match-block field read lent to a borrow argument, or an arena-free value), B-2286 (holder and node fields), B-2285 (Bytes ==), B-2287 (arena value, r37 is probe-only), B-2246 (cancelled or joined suspending callee) ----
shapes! {
    out_01_let_block_record_bytes_field, san_01_let_block_record_bytes_field, heap_01_let_block_record_bytes_field, live_01_let_block_record_bytes_field, mir_01_let_block_record_bytes_field, "c913_01_let_block_record_bytes_field";
    out_02_let_rr_inner_borrow_arg, san_02_let_rr_inner_borrow_arg, heap_02_let_rr_inner_borrow_arg, live_02_let_rr_inner_borrow_arg, mir_02_let_rr_inner_borrow_arg, "c913_02_let_rr_inner_borrow_arg";
    out_03_let_block_holder_field, san_03_let_block_holder_field, heap_03_let_block_holder_field, live_03_let_block_holder_field, mir_03_let_block_holder_field, "c913_03_let_block_holder_field";
    out_04_let_block_opt_bytes, san_04_let_block_opt_bytes, heap_04_let_block_opt_bytes, live_04_let_block_opt_bytes, mir_04_let_block_opt_bytes, "c913_04_let_block_opt_bytes";
    out_05_two_fresh, san_05_two_fresh, heap_05_two_fresh, live_05_two_fresh, mir_05_two_fresh, "c913_05_two_fresh";
    out_06_if_let_block, san_06_if_let_block, heap_06_if_let_block, live_06_if_let_block, mir_06_if_let_block, "c913_06_if_let_block";
    out_07_match_let_block, san_07_match_let_block, heap_07_match_let_block, live_07_match_let_block, mir_07_match_let_block, "c913_07_match_let_block";
}

shapes_nomir! {
    out_08_early_exit_after, san_08_early_exit_after, heap_08_early_exit_after, live_08_early_exit_after, "c913_08_early_exit_after";
}

shapes! {
    out_09_block_node_holder_field_tag, san_09_block_node_holder_field_tag, heap_09_block_node_holder_field_tag, live_09_block_node_holder_field_tag, mir_09_block_node_holder_field_tag, "c913_09_block_node_holder_field_tag";
    out_10_block_holder_nested_bytes_eq, san_10_block_holder_nested_bytes_eq, heap_10_block_holder_nested_bytes_eq, live_10_block_holder_nested_bytes_eq, mir_10_block_holder_nested_bytes_eq, "c913_10_block_holder_nested_bytes_eq";
    out_11_block_field_eq, san_11_block_field_eq, heap_11_block_field_eq, live_11_block_field_eq, mir_11_block_field_eq, "c913_11_block_field_eq";
    out_12_two_fresh_eq, san_12_two_fresh_eq, heap_12_two_fresh_eq, live_12_two_fresh_eq, mir_12_two_fresh_eq, "c913_12_two_fresh_eq";
    out_13_let_block_field_eq2, san_13_let_block_field_eq2, heap_13_let_block_field_eq2, live_13_let_block_field_eq2, mir_13_let_block_field_eq2, "c913_13_let_block_field_eq2";
    out_14_with_body_bytes_eq, san_14_with_body_bytes_eq, heap_14_with_body_bytes_eq, live_14_with_body_bytes_eq, mir_14_with_body_bytes_eq, "c913_14_with_body_bytes_eq";
    out_15_cancel_record_field, san_15_cancel_record_field, heap_15_cancel_record_field, live_15_cancel_record_field, mir_15_cancel_record_field, "c913_15_cancel_record_field";
    out_16_join_record, san_16_join_record, heap_16_join_record, live_16_join_record, mir_16_join_record, "c913_16_join_record";
    out_17_cancel_holder, san_17_cancel_holder, heap_17_cancel_holder, live_17_cancel_holder, mir_17_cancel_holder, "c913_17_cancel_holder";
    out_18_join_holder, san_18_join_holder, heap_18_join_holder, live_18_join_holder, mir_18_join_holder, "c913_18_join_holder";
}

shapes_nomir! {
    out_19_cancel_exit, san_19_cancel_exit, heap_19_cancel_exit, live_19_cancel_exit, "c913_19_cancel_exit";
    out_20_join_exit, san_20_join_exit, heap_20_join_exit, live_20_join_exit, "c913_20_join_exit";
}

// ---- the controls: the bound twin (CONTROL, live_ above) and c913_c2 to c913_c4: right from C and from the debug heap ----
#[test]
fn pin_c1_bound_twin() {
    pinned(CONTROL);
}

#[test]
fn pin_c2_with_lent_cmp() {
    pinned("c913_c2_with_lent_cmp");
}

#[test]
fn pin_c3_with_param_cmp() {
    pinned("c913_c3_with_param_cmp");
}

#[test]
fn pin_c4_plain() {
    pinned("c913_c4_plain");
}
