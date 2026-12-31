//! Lane 905 output, sanitizer, debug-heap, live-block and `--run-mir` checks (B-2022, B-2011, B-1901; the flat pins close B-2010; checks C1 and C2 of the goal).
//!
//! Three shapes leave a count that is never released on the base: an arena block whose value is not a `Str` (`c905_01` to `c905_04`),
//! a self tail call that passes a `Str` by value (`c905_05`, `c905_06`) and `raw_line` of a temporary `Bytes` (`c905_07`, `c905_08`).
//! Each program runs its shape in a loop of `n` rounds (`let n = 200;`):
//! - `out_`: the C built at -O0 and -O2 with diff_c's flags (`-DRT_FRAME_POISON -fsanitize=undefined,address -Wall -Werror`) and run
//!   prints the interpreter's lines;
//! - `san_`: the same builds exit 0 and write no sanitizer report;
//! - `heap_`: the `--emit-c --debug-heap` build at -O0 exits 0, writes no `not live` line and prints the interpreter's lines;
//! - `live_`: the C built with `cc -O2 -Wall -Werror` and run with `CAIMAN_STATS=1` at n=200 and n=400 prints the interpreter's
//!   lines at each count and leaves equal live blocks at both counts, equal to the control `c905_c1_option_str_no_arena`'s (6 and 6);
//! - `mir_`: `--run-mir` prints the interpreter's lines;
//! - `pin_`: the flat pins and the controls print the interpreter's lines from C at -O0 and -O2 with no sanitizer report, and from the
//!   debug-heap build with no `not live` line;
//! - `flat_`: the flat pins `c905_09` and `c905_10` and the arena `Str` value `c905_c5` leave the control's live blocks (B-2010 is
//!   closed by `c905_09` and `c905_10`: `discard own(<producer>)` reads flat on the base as well).
//! Leak detection is on on every host (lane 924, B-2271): the run needs Homebrew clang first on PATH (tools/macos/bin); with Apple's clang
//! `common::sanitizer_setup_error` stops the test with a setup message. A leak LeakSanitizer cannot see (every Caiman block stays on
//! `rt_blocks` until exit) is measured by `live_`.
//! Generated files go to `scratch/leak_905/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[allow(dead_code)]
mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const CONTROL: &str = "c905_c1_option_str_no_arena";
const SAN_FLAGS: [&str; 6] = ["-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-fno-sanitize-recover=all", "-Wall", "-Werror", "-g"];
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];

fn leak_detection() -> &'static str {
    "detect_leaks=1"
}

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_905");
    fs::create_dir_all(&dir).expect("create scratch/leak_905");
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

// ---- B-2022 (arena block, value not a Str), B-2011 (self tail call passing a Str), B-1901 (raw_line of a temporary Bytes) ----
shapes! {
    out_01_arena_option_str, san_01_arena_option_str, heap_01_arena_option_str, live_01_arena_option_str, mir_01_arena_option_str, "c905_01_arena_option_str";
    out_02_arena_result_str, san_02_arena_result_str, heap_02_arena_result_str, live_02_arena_result_str, mir_02_arena_result_str, "c905_02_arena_result_str";
    out_03_arena_record_with_str, san_03_arena_record_with_str, heap_03_arena_record_with_str, live_03_arena_record_with_str, mir_03_arena_record_with_str, "c905_03_arena_record_with_str";
    out_04_arena_generic_record, san_04_arena_generic_record, heap_04_arena_generic_record, live_04_arena_generic_record, mir_04_arena_generic_record, "c905_04_arena_generic_record";
    out_05_tail_call_own_str, san_05_tail_call_own_str, heap_05_tail_call_own_str, live_05_tail_call_own_str, mir_05_tail_call_own_str, "c905_05_tail_call_own_str";
    out_06_tail_call_plain_str, san_06_tail_call_plain_str, heap_06_tail_call_plain_str, live_06_tail_call_plain_str, mir_06_tail_call_plain_str, "c905_06_tail_call_plain_str";
    out_07_raw_line_fresh_bytes, san_07_raw_line_fresh_bytes, heap_07_raw_line_fresh_bytes, live_07_raw_line_fresh_bytes, mir_07_raw_line_fresh_bytes, "c905_07_raw_line_fresh_bytes";
    out_08_raw_line_bytes_from_str_literal, san_08_raw_line_bytes_from_str_literal, heap_08_raw_line_bytes_from_str_literal, live_08_raw_line_bytes_from_str_literal, mir_08_raw_line_bytes_from_str_literal, "c905_08_raw_line_bytes_from_str_literal";
}

// ---- B-2010 (`discard own(<producer>)`, closed flat by these pins) and the controls: right from C and flat ----
#[test]
fn pin_09_discard_own_int_str() {
    pinned("c905_09_discard_own_int_str");
}

#[test]
fn flat_09_discard_own_int_str() {
    live_like("flat_09", "c905_09_discard_own_int_str", CONTROL);
}

#[test]
fn pin_10_discard_own_named_str() {
    pinned("c905_10_discard_own_named_str");
}

#[test]
fn flat_10_discard_own_named_str() {
    live_like("flat_10", "c905_10_discard_own_named_str", CONTROL);
}

#[test]
fn pin_c1_option_str_no_arena() {
    pinned(CONTROL);
}

#[test]
fn pin_c2_record_no_arena() {
    pinned("c905_c2_record_no_arena");
}

#[test]
fn pin_c3_not_a_tail_call() {
    pinned("c905_c3_not_a_tail_call");
}

#[test]
fn pin_c4_print_not_raw_line() {
    pinned("c905_c4_print_not_raw_line");
}

#[test]
fn pin_c5_arena_str_value() {
    pinned("c905_c5_arena_str_value");
}

#[test]
fn flat_c5_arena_str_value() {
    live_like("flat_c5", "c905_c5_arena_str_value", CONTROL);
}
