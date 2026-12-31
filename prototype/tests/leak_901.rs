//! Lane 901 output, sanitizer, debug-heap, live-block and `--run-mir` checks (B-1816, B-1890, B-1919, B-1920; checks C1 to C3 of the goal).
//!
//! A field read off a call result (`{ mkr2(i) }.b`, `lr(mkrr(i).inner)`, `mknnn(i).m.inn`, `mkrw(i).w.b`, a match or an if whose
//! arms are call results) and the block passed straight to a `borrow` parameter (`tests/programs/c901_*.cm`,
//! `leak495_29_pin_block_passed_to_a_call.cm`) leave no live block at the end of the statement. Each program runs its shape in a loop
//! of `n` rounds (`let n = 200;`):
//! - `out_`: the C built at -O0 and -O2 with diff_c's flags (`-DRT_FRAME_POISON -fsanitize=undefined,address -Wall -Werror`) and run
//!   prints the interpreter's lines;
//! - `san_`: the same builds exit 0 and write no sanitizer report;
//! - `heap_`: the `--emit-c --debug-heap` build at -O0 exits 0, writes no `not live` line and prints the interpreter's lines;
//! - `live_`: the C built with `cc -O2 -Wall -Werror` and run with `CAIMAN_STATS=1` at n=200 and n=400 prints the interpreter's
//!   lines at each count and leaves equal live blocks at both counts, equal to the control `c901_c1_bound_twin_two_bytes`'s;
//!   `live_leak495_29_tracked` is the same check for the tracked pin `leak495_29_pin_block_passed_to_a_call` (B-1920);
//! - `mir_`: `--run-mir` prints the interpreter's lines;
//! - `pin_`: the controls `c901_c1` to `c901_c4` print the interpreter's lines from C at -O0 and -O2 with no sanitizer report,
//!   and from the debug-heap build with no `not live` line.
//! Leak detection is on on every host (lane 924, B-2271): the run needs Homebrew clang first on PATH (tools/macos/bin); with Apple's clang
//! `common::sanitizer_setup_error` stops the test with a setup message. A leak LeakSanitizer cannot see (every Caiman block stays on
//! `rt_blocks` until exit) is measured by `live_`.
//! Generated files go to `scratch/leak_901/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[allow(dead_code)]
mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const CONTROL: &str = "c901_c1_bound_twin_two_bytes";
const SAN_FLAGS: [&str; 6] = ["-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-fno-sanitize-recover=all", "-Wall", "-Werror", "-g"];
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];

fn leak_detection() -> &'static str {
    "detect_leaks=1"
}

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_901");
    fs::create_dir_all(&dir).expect("create scratch/leak_901");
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

/// `live_`: equal live blocks at both counts, equal to the reference's.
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

// ---- B-1816: a field of a call result read in a block, an if, a match, and the three-read and let-copy forms ----
shapes! {
    out_01_block_root_field, san_01_block_root_field, heap_01_block_root_field, live_01_block_root_field, mir_01_block_root_field, "c901_01_block_root_field";
    out_02_if_root_field, san_02_if_root_field, heap_02_if_root_field, live_02_if_root_field, mir_02_if_root_field, "c901_02_if_root_field";
    out_03_block_and_if_root, san_03_block_and_if_root, heap_03_block_and_if_root, live_03_block_and_if_root, mir_03_block_and_if_root, "c901_03_block_and_if_root";
    out_04_block_root_three_reads, san_04_block_root_three_reads, heap_04_block_root_three_reads, live_04_block_root_three_reads, mir_04_block_root_three_reads, "c901_04_block_root_three_reads";
    out_05_match_root_field, san_05_match_root_field, heap_05_match_root_field, live_05_match_root_field, mir_05_match_root_field, "c901_05_match_root_field";
    out_06_record_field_to_borrow_param, san_06_record_field_to_borrow_param, heap_06_record_field_to_borrow_param, live_06_record_field_to_borrow_param, mir_06_record_field_to_borrow_param, "c901_06_record_field_to_borrow_param";
    // ---- B-1890: a call result's field passed to a borrow parameter, generic or not ----
    out_07_record_field_to_generic_borrow, san_07_record_field_to_generic_borrow, heap_07_record_field_to_generic_borrow, live_07_record_field_to_generic_borrow, mir_07_record_field_to_generic_borrow, "c901_07_record_field_to_generic_borrow";
    // ---- B-1919: a field of a three-level unique record and its chain, and the let-copy forms ----
    out_08_node_field_of_three_levels, san_08_node_field_of_three_levels, heap_08_node_field_of_three_levels, live_08_node_field_of_three_levels, mir_08_node_field_of_three_levels, "c901_08_node_field_of_three_levels";
    out_09_node_chain_of_three_levels, san_09_node_chain_of_three_levels, heap_09_node_chain_of_three_levels, live_09_node_chain_of_three_levels, mir_09_node_chain_of_three_levels, "c901_09_node_chain_of_three_levels";
    out_10_node_field_let_copy, san_10_node_field_let_copy, heap_10_node_field_let_copy, live_10_node_field_let_copy, mir_10_node_field_let_copy, "c901_10_node_field_let_copy";
    out_11_node_chain_let_copy_of_copy, san_11_node_chain_let_copy_of_copy, heap_11_node_chain_let_copy_of_copy, live_11_node_chain_let_copy_of_copy, mir_11_node_chain_let_copy_of_copy, "c901_11_node_chain_let_copy_of_copy";
    out_12_plain_record_chain, san_12_plain_record_chain, heap_12_plain_record_chain, live_12_plain_record_chain, mir_12_plain_record_chain, "c901_12_plain_record_chain";
    // ---- B-1920 (the pin of leak495_29 is checked by live_leak495_29_tracked below): the block passed straight to a borrow parameter ----
    out_13_pin_block_passed_to_a_call, san_13_pin_block_passed_to_a_call, heap_13_pin_block_passed_to_a_call, live_13_pin_block_passed_to_a_call, mir_13_pin_block_passed_to_a_call, "c901_13_pin_block_passed_to_a_call";
}

/// B-1920: the tracked pin of lane 495 gets the live-block comparison its own test (leak_495.rs) does not make.
#[test]
fn live_leak495_29_tracked() {
    live_like("live_leak495_29_tracked", "leak495_29_pin_block_passed_to_a_call", CONTROL);
}

// ---- the controls: the bound twin (CONTROL, live_ above), the bound record field, the bound node field, the bound block local ----
#[test]
fn pin_c1_bound_twin_two_bytes() {
    pinned(CONTROL);
}

#[test]
fn pin_c2_bound_twin_record_field() {
    pinned("c901_c2_bound_twin_record_field");
}

#[test]
fn pin_c3_bound_twin_node_field() {
    pinned("c901_c3_bound_twin_node_field");
}

#[test]
fn pin_c4_bound_twin_block_local() {
    pinned("c901_c4_bound_twin_block_local");
}
