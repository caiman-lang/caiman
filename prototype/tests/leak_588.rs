//! Lane 588 output, sanitizer, debug-heap, live-block and pin checks (579x FINDING 1; checks C1 and C2 of the goal).
//!
//! A statement whose value is a block, `if`, `match`, `arena` or `with` with a tail that reads a field through a lane 120 node bound
//! outside the value (`discard { m.w };`, `{ m.w };`, `discard if c { m.w4 } else { m.w4 };`, `discard match k { 0 => m.w, _ => m.w };`)
//! is a read position: the field is read in place, nothing is taken out of the node and the statement frees nothing, so a later read
//! of the same field finds it full. Each program `tests/programs/c588_*.cm` runs its shapes in a loop of `n` rounds (`let n = 200;`):
//! - `out_`: the C built at -O0 and -O2 with diff_c's flags (`-DRT_FRAME_POISON -fsanitize=undefined,address -Wall -Werror`) and run
//!   with `ASAN_OPTIONS=detect_leaks=1` prints the interpreter's lines;
//! - `san_`: the same builds exit 0 and write no sanitizer report;
//! - `heap_`: the `--emit-c --debug-heap` build at -O0 exits 0, writes no `not live` line and prints the interpreter's lines;
//! - `live_`: the C built with `gcc -O2 -Wall -Werror` and run with `CAIMAN_STATS=1` at n=200 and n=400 prints the interpreter's
//!   lines at each count and leaves equal live blocks at both counts, equal to the control `c588_c1_control`'s; the holder form c588_06
//!   is compared with its pin `c588_p4_pin_holder_no_stmt` (the named holder's own buffers, B-546's class);
//! - `pin_`: the pins `c588_p1` to `c588_p4` and the control print the interpreter's lines from C at -O0 and -O2 with no sanitizer
//!   report, and from the debug-heap build with no `not live` line, on the base and on the head.
//!
//! Generated files go to `scratch/leak_588/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const CONTROL: &str = "c588_c1_control";
const HOLDER_PIN: &str = "c588_p4_pin_holder_no_stmt";
const SAN_FLAGS: [&str; 6] = ["-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-fno-sanitize-recover=all", "-Wall", "-Werror", "-g"];
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_588");
    fs::create_dir_all(&dir).expect("create scratch/leak_588");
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

fn gcc(c: &Path, exe: &Path, flags: &[&str]) {
    let out = Command::new("gcc").args(flags).arg("-o").arg(exe).arg(c).arg("-lm").output().expect("run gcc");
    assert!(out.status.success(), "gcc {flags:?} failed for {}: {}", c.display(), text(&out.stderr));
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
        gcc(&c, &exe, &flags);
        let out = Command::new(&exe).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run the program");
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

/// `san_`: the C of `name` built at -O0 and -O2 with the sanitizers, run with leak detection, exits 0 and writes no report.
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
    gcc(&c, &exe, &["-O0", "-g", "-Wall", "-Werror"]);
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

/// Runs `name` with its loop count set to `n`: the C is built with `gcc -O2 -Wall -Werror` and run with `CAIMAN_STATS=1`; the printed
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
    gcc(&c, &exe, &["-O2", "-Wall", "-Werror"]);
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

/// `live_`: equal live blocks at both counts, equal to the reference's (the control, or the holder pin for c588_06).
fn live_like(tag: &str, name: &str, reference: &str) {
    let (small, large) = lives(tag, name);
    let (ref_small, ref_large) = lives(tag, reference);
    eprintln!("{name}: n=200 live={small}; n=400 live={large}; reference {reference}: n=200 live={ref_small}; n=400 live={ref_large}");
    assert_eq!(small, large, "{name}: live blocks grew with the count (n=200: {small}, n=400: {large})");
    assert_eq!((small, large), (ref_small, ref_large), "{name}: live blocks differ from the reference {reference}");
}

/// `pin_`: a pin or the control is right from C (the interpreter's lines, no sanitizer report) and from the debug-heap build.
fn pinned(name: &str) {
    same_output(name);
    no_report(name);
    debug_heap(name);
}

macro_rules! shapes {
    ($($out:ident, $san:ident, $heap:ident, $live:ident, $name:expr, $reference:expr;)*) => {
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
        )*
    };
}

// ---- C1 and C2: the shapes of 579x FINDING 1 and their siblings ----
shapes! {
    out_01_discard_block, san_01_discard_block, heap_01_discard_block, live_01_discard_block,
        "c588_01_discard_block_node_field", CONTROL;
    out_02_stmt_block_and_if, san_02_stmt_block_and_if, heap_02_stmt_block_and_if, live_02_stmt_block_and_if,
        "c588_02_stmt_block_and_if_node_field", CONTROL;
    out_03_discard_match, san_03_discard_match, heap_03_discard_match, live_03_discard_match,
        "c588_03_discard_match_node_field", CONTROL;
    out_04_bytes_field, san_04_bytes_field, heap_04_bytes_field, live_04_bytes_field,
        "c588_04_discard_block_bytes_field", CONTROL;
    out_05_field_of_field, san_05_field_of_field, heap_05_field_of_field, live_05_field_of_field,
        "c588_05_discard_block_field_of_field", CONTROL;
    out_06_holder_node, san_06_holder_node, heap_06_holder_node, live_06_holder_node,
        "c588_06_discard_block_holder_node_field", HOLDER_PIN;
    out_07_nested_values, san_07_nested_values, heap_07_nested_values, live_07_nested_values,
        "c588_07_nested_values_node_field", CONTROL;
    out_08_last_break_continue, san_08_last_break_continue, heap_08_last_break_continue, live_08_last_break_continue,
        "c588_08_stmt_last_break_continue", CONTROL;
    out_09_arena_with, san_09_arena_with, heap_09_arena_with, live_09_arena_with,
        "c588_09_arena_with_node_field", CONTROL;
    out_10_riverflow_cancel, san_10_riverflow_cancel, heap_10_riverflow_cancel, live_10_riverflow_cancel,
        "c588_10_riverflow_node_field_cancel", CONTROL;
}

// ---- C2: the pins and the control, right on the base and on the head ----
#[test]
fn pin_p1_borrow_param() {
    pinned("c588_p1_pin_borrow_param");
}

#[test]
fn pin_p2_let_twin() {
    pinned("c588_p2_pin_let_twin");
}

#[test]
fn pin_p3_direct_forms() {
    pinned("c588_p3_pin_direct_forms");
}

#[test]
fn pin_p4_holder_no_stmt() {
    pinned(HOLDER_PIN);
}

#[test]
fn pin_c1_control() {
    pinned(CONTROL);
}
