//! Lane 926 output, sanitizer, debug-heap, live-block and `--run-mir` checks (B-2278, B-2280, B-2279 (a) and (b)); checks C1 and C2 of the
//! goal.
//!
//! Three misses of one situation: a value nobody else names (an owned `with` value handed on as a field or of a counted kind, a `r?`
//! read as a field base, a chained field read or a `None` arm) reaches an exit or a reader that does not free it
//! (`tests/programs/c914_*.cm`). Each program runs its shape in a loop of `n` rounds (`let n = 200;`):
//! - `out_`: the C built at -O0 and -O2 with diff_c's flags (`-DRT_FRAME_POISON -fsanitize=undefined,address -Wall -Werror`) and run
//!   prints the interpreter's lines;
//! - `san_`: the same builds exit 0 and write no sanitizer report;
//! - `heap_`: the `--emit-c --debug-heap` build at -O0 exits 0, writes no `not live` line and prints the interpreter's lines;
//! - `live_`: the C built with `cc -O2 -Wall -Werror` and run with `CAIMAN_STATS=1` at n=200 and n=400 prints the interpreter's
//!   lines at each count and leaves equal live blocks at both counts, equal to the control `c914_c1_try_block_field_bound_twin`'s (6, 6);
//! - `mir_`: `--run-mir` prints the interpreter's lines;
//! - `hook_`: the rows of the `with` close error (c914_01 to c914_08) under `CAIMAN_CLOSE_FAIL=Doc` (the hook is read at emit time, by
//!   the interpreter and at run time): `out_hook_`, `san_hook_` and `live_hook_` (live blocks against the control, 6 and 6, no hook);
//! - `pin_`: the controls `c914_c1` and `c914_c2` print the interpreter's lines from C at -O0 and -O2 with no sanitizer report, and from
//!   the debug-heap build with no `not live` line.
//! Leak detection is on on every host (lane 924, B-2271): the run needs Homebrew clang first on PATH (tools/macos/bin); with Apple's
//! clang `common::sanitizer_setup_error` stops the test with a setup message. A leak LeakSanitizer cannot see (every Caiman block stays
//! on `rt_blocks` until exit) is measured by `live_`.
//! Generated files go to `scratch/leak_914/` (git-ignored).
//! Copied from leak_913.rs (the lane 925 harness) for lane 926.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[allow(dead_code)]
mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const CONTROL: &str = "c914_c1_try_block_field_bound_twin";
const NO_ENV: &[(&str, &str)] = &[];
const HOOK: &[(&str, &str)] = &[("CAIMAN_CLOSE_FAIL", "Doc")];
const SAN_FLAGS: [&str; 6] = ["-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-fno-sanitize-recover=all", "-Wall", "-Werror", "-g"];
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];

fn leak_detection() -> &'static str {
    "detect_leaks=1"
}

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_914");
    fs::create_dir_all(&dir).expect("create scratch/leak_914");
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

/// The interpreter's stdout for `src` under `env` (the reference every C run is compared with).
fn interp(src: &Path, env: &[(&str, &str)]) -> String {
    let out = Command::new(BIN).envs(env.iter().copied()).arg(src).output().expect("run the interpreter");
    assert!(out.status.success(), "{}: the interpreter failed: {}", src.display(), text(&out.stderr));
    text(&out.stdout)
}

fn emit(src: &Path, c: &Path, flags: &[&str], trace: bool, env: &[(&str, &str)]) {
    let mut cmd = Command::new(BIN);
    cmd.envs(env.iter().copied());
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

/// One sanitized run of `name` at -O0 and at -O2 under `env`: (opt, exit status, stdout, stderr) each. `tag` keeps two tests' files apart.
fn sanitized_runs(tag: &str, name: &str, env: &[(&str, &str)]) -> Vec<(&'static str, Option<i32>, String, String)> {
    let src = program(name);
    let dir = scratch();
    let c = dir.join(format!("{tag}__{name}.c"));
    emit(&src, &c, &[], false, env);
    let mut runs = Vec::new();
    for opt in ["-O0", "-O2"] {
        let exe = dir.join(format!("{tag}__{name}{opt}"));
        let mut flags = vec![opt];
        flags.extend(SAN_FLAGS);
        cc(&c, &exe, &flags);
        let out = Command::new(&exe).envs(env.iter().copied()).env("ASAN_OPTIONS", leak_detection()).output().expect("run the program");
        if let Some(msg) = common::sanitizer_setup_error(&text(&out.stderr)) {
            panic!("{name} {opt}: {msg}");
        }
        let _ = fs::remove_file(&exe);
        runs.push((opt, out.status.code(), text(&out.stdout), text(&out.stderr)));
    }
    runs
}

/// `out_`: the C of `name` built at -O0 and -O2 with the sanitizers prints the interpreter's lines.
fn same_output(name: &str, env: &[(&str, &str)], tag: &str) {
    let want = interp(&program(name), env);
    for (opt, _, stdout, _) in sanitized_runs(tag, name, env) {
        let first = stdout.lines().zip(want.lines()).find(|(a, b)| a != b);
        assert_eq!(stdout, want, "{name} {opt}: C prints other lines than the interpreter (first differing line, C then interpreter: {first:?})");
    }
}

/// `san_`: the C of `name` built at -O0 and -O2 with the sanitizers exits 0 and writes no report.
fn no_report(name: &str, env: &[(&str, &str)], tag: &str) {
    for (opt, code, _, err) in sanitized_runs(tag, name, env) {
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
    let want = interp(&src, NO_ENV);
    let dir = scratch();
    let c = dir.join(format!("heap__{name}.c"));
    emit(&src, &c, &["--debug-heap"], false, NO_ENV);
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
/// and is kept as `V`; the other `step` and `trace:` lines are dropped.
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

/// Runs `name` with its loop count set to `n` under `env`: the C is built with `cc -O2 -Wall -Werror` and run with `CAIMAN_STATS=1`; the
/// printed lines must equal the interpreter's at that count. Returns the live blocks at exit. `tag` (the calling test's name) is in every
/// generated file name, so two tests that run the same program never write or run the same file in parallel.
fn live_at(tag: &str, name: &str, n: u32, env: &[(&str, &str)]) -> u64 {
    let body = fs::read_to_string(program(name)).expect("read the program");
    assert!(body.contains(COUNT_LINE), "{name} has no `{COUNT_LINE}` line to set the count");
    let dir = scratch();
    let src = dir.join(format!("{tag}__{name}_{n}.cm"));
    fs::write(&src, body.replace(COUNT_LINE, &format!("let n = {n};"))).expect("write the program");
    let c = dir.join(format!("{tag}__{name}_{n}.c"));
    emit(&src, &c, &[], true, env);
    let exe = dir.join(format!("{tag}__{name}_{n}"));
    cc(&c, &exe, &["-O2", "-Wall", "-Werror"]);
    let out = Command::new(&exe).envs(env.iter().copied()).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    let _ = fs::remove_file(&exe);
    let err = text(&out.stderr);
    assert!(out.status.success(), "{name} at n={n}: exit {:?}: {}", out.status.code(), head(&err, 800));
    assert_eq!(printed(&text(&out.stdout)), interp(&src, env), "{name} at n={n}: C prints other lines than the interpreter");
    let line = err.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    live.parse().expect("live is a number")
}

/// `live_`: equal live blocks at n=200 and n=400, equal to the control's (measured without the hook).
fn live_like(tag: &str, name: &str, env: &[(&str, &str)]) {
    let small = live_at(tag, name, 200, env);
    let large = live_at(tag, name, 400, env);
    let ref_small = live_at(&format!("{tag}_ref"), CONTROL, 200, NO_ENV);
    let ref_large = live_at(&format!("{tag}_ref"), CONTROL, 400, NO_ENV);
    eprintln!("{name}: n=200 live={small}; n=400 live={large}; reference {CONTROL}: n=200 live={ref_small}; n=400 live={ref_large}");
    assert_eq!(small, large, "{name}: live blocks grew with the count (n=200: {small}, n=400: {large})");
    assert_eq!((small, large), (ref_small, ref_large), "{name}: live blocks differ from the reference {CONTROL}");
}

/// `pin_`: a control is right from C (the interpreter's lines, no sanitizer report) and from the debug-heap build.
fn pinned(name: &str) {
    same_output(name, NO_ENV, &format!("pin_out_{name}"));
    no_report(name, NO_ENV, &format!("pin_san_{name}"));
    debug_heap(name);
}

/// `mir_`: `--run-mir` prints the interpreter's lines.
fn mir_lines(name: &str) {
    let src = program(name);
    let want = interp(&src, NO_ENV);
    let out = Command::new(BIN).arg("--run-mir").arg(&src).output().expect("run --run-mir");
    assert!(out.status.success(), "{name}: --run-mir failed: {}", text(&out.stderr));
    assert_eq!(text(&out.stdout), want, "{name}: --run-mir prints other lines than the interpreter");
}

/// The `out_`, `san_`, `heap_`, `live_` and `mir_` tests of one row.
macro_rules! shapes {
    ($($out:ident, $san:ident, $heap:ident, $live:ident, $mir:ident, $name:expr;)*) => {
        $(
            #[test]
            fn $out() {
                same_output($name, NO_ENV, stringify!($out));
            }

            #[test]
            fn $san() {
                no_report($name, NO_ENV, stringify!($san));
            }

            #[test]
            fn $heap() {
                debug_heap($name);
            }

            #[test]
            fn $live() {
                live_like(stringify!($live), $name, NO_ENV);
            }

            #[test]
            fn $mir() {
                mir_lines($name);
            }
        )*
    };
}

/// The `out_hook_`, `san_hook_` and `live_hook_` tests of one `with` row under `CAIMAN_CLOSE_FAIL=Doc`.
macro_rules! hooked {
    ($($out:ident, $san:ident, $live:ident, $name:expr;)*) => {
        $(
            #[test]
            fn $out() {
                same_output($name, HOOK, stringify!($out));
            }

            #[test]
            fn $san() {
                no_report($name, HOOK, stringify!($san));
            }

            #[test]
            fn $live() {
                live_like(stringify!($live), $name, HOOK);
            }
        )*
    };
}

// ---- B-2278 (the close-error exit of a with value, held as a field, of a counted kind, or a Result), B-2280 (a r? read as a field base),
// B-2279 (a) (a chained field read) and (b) (a None arm of an if); c914_01 to c914_08 also run under the close-error hook ----
shapes! {
    out_01_with_runtime_str_let_block, san_01_with_runtime_str_let_block, heap_01_with_runtime_str_let_block, live_01_with_runtime_str_let_block, mir_01_with_runtime_str_let_block, "c914_01_with_runtime_str_let_block";
    out_02_with_str_name_let_block, san_02_with_str_name_let_block, heap_02_with_str_name_let_block, live_02_with_str_name_let_block, mir_02_with_str_name_let_block, "c914_02_with_str_name_let_block";
    out_03_with_runtime_str_discard, san_03_with_runtime_str_discard, heap_03_with_runtime_str_discard, live_03_with_runtime_str_discard, mir_03_with_runtime_str_discard, "c914_03_with_runtime_str_discard";
    out_04_with_holder_field_record, san_04_with_holder_field_record, heap_04_with_holder_field_record, live_04_with_holder_field_record, mir_04_with_holder_field_record, "c914_04_with_holder_field_record";
    out_05_with_holder_field_param, san_05_with_holder_field_param, heap_05_with_holder_field_param, live_05_with_holder_field_param, mir_05_with_holder_field_param, "c914_05_with_holder_field_param";
    out_06_with_result_value, san_06_with_result_value, heap_06_with_result_value, live_06_with_result_value, mir_06_with_result_value, "c914_06_with_result_value";
    out_07_with_nested_holder, san_07_with_nested_holder, heap_07_with_nested_holder, live_07_with_nested_holder, mir_07_with_nested_holder, "c914_07_with_nested_holder";
    out_08_with_state_machine, san_08_with_state_machine, heap_08_with_state_machine, live_08_with_state_machine, mir_08_with_state_machine, "c914_08_with_state_machine";
    out_09_try_block_field_alone, san_09_try_block_field_alone, heap_09_try_block_field_alone, live_09_try_block_field_alone, mir_09_try_block_field_alone, "c914_09_try_block_field_alone";
    out_10_try_block_field_if_arms, san_10_try_block_field_if_arms, heap_10_try_block_field_if_arms, live_10_try_block_field_if_arms, mir_10_try_block_field_if_arms, "c914_10_try_block_field_if_arms";
    out_11_try_block_field_if_mixed_call, san_11_try_block_field_if_mixed_call, heap_11_try_block_field_if_mixed_call, live_11_try_block_field_if_mixed_call, mir_11_try_block_field_if_mixed_call, "c914_11_try_block_field_if_mixed_call";
    out_12_try_name_after_try_statement, san_12_try_name_after_try_statement, heap_12_try_name_after_try_statement, live_12_try_name_after_try_statement, mir_12_try_name_after_try_statement, "c914_12_try_name_after_try_statement";
    out_13_try_let_after_try_statement, san_13_try_let_after_try_statement, heap_13_try_let_after_try_statement, live_13_try_let_after_try_statement, mir_13_try_let_after_try_statement, "c914_13_try_let_after_try_statement";
}

hooked! {
    out_hook_01, san_hook_01, live_hook_01, "c914_01_with_runtime_str_let_block";
    out_hook_02, san_hook_02, live_hook_02, "c914_02_with_str_name_let_block";
    out_hook_03, san_hook_03, live_hook_03, "c914_03_with_runtime_str_discard";
    out_hook_04, san_hook_04, live_hook_04, "c914_04_with_holder_field_record";
    out_hook_05, san_hook_05, live_hook_05, "c914_05_with_holder_field_param";
    out_hook_06, san_hook_06, live_hook_06, "c914_06_with_result_value";
    out_hook_07, san_hook_07, live_hook_07, "c914_07_with_nested_holder";
    out_hook_08, san_hook_08, live_hook_08, "c914_08_with_state_machine";
}

// ---- the controls: the bound twin (CONTROL, the live reference) and c914_c2 (a return inside a with, no hook): right from C and from the debug heap ----
#[test]
fn pin_c1_bound_twin() {
    pinned(CONTROL);
}

#[test]
fn pin_c2_with_return_inside() {
    pinned("c914_c2_with_return_inside");
}
