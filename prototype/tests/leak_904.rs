//! Lane 904 output, sanitizer, debug-heap, live-block and `--run-mir` checks (B-1932, B-1934, B-1894; checks C1 to C4 of the goal).
//!
//! A nested `Option` of a node holder (`Some(Some(mkh(i)))`, `Some(mko(i))`, three layers) dropped unread, and a spawned child's
//! result (a Vec, a Bytes, a record, an `Option[Bytes]`) that nothing joins, are freed by the C backend (B-1932, B-1934). Each program
//! runs its shapes in a loop of `n` rounds (`let n = 200;`) (`tests/programs/c904_*.cm`):
//! - `out_`: the C built at -O0 and -O2 with diff_c's flags (`-DRT_FRAME_POISON -fsanitize=undefined,address -Wall -Werror`) and run
//!   prints the interpreter's lines;
//! - `san_`: the same builds exit 0 and write no sanitizer report;
//! - `heap_`: the `--emit-c --debug-heap` build at -O0 exits 0, writes no `not live` line and prints the interpreter's lines;
//! - `live_`: the C built with `cc -O2 -Wall -Werror` and run with `CAIMAN_STATS=1` at n=200 and n=400 prints the interpreter's
//!   lines at each count and leaves equal live blocks at both counts, equal to the control (`c904_c1` for the nested Option shapes,
//!   `c904_c4` for the spawn shapes);
//! - `mir_`: `--run-mir` prints the interpreter's lines (not for 06 and 08: the MIR executor refuses a Vec literal, lane 511);
//! - `pin_`: the controls `c904_c1` to `c904_c5` print the interpreter's lines from C at -O0 and -O2 with no sanitizer report, from
//!   the debug-heap build with no `not live` line, and leave 6 and 6 live blocks; `c904_c6` and `c904_c7` (B-1894) read 10 and 10
//!   and are equal;
//! - `refused_`: none (no E0118 program in this lane).
//! Leak detection is on on every host (lane 924, B-2271): the run needs Homebrew clang first on PATH (tools/macos/bin); with Apple's clang
//! `common::sanitizer_setup_error` stops the test with a setup message. A leak LeakSanitizer cannot see (every Caiman block stays on
//! `rt_blocks` until exit) is measured by `live_`.
//! Generated files go to `scratch/leak_904/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[allow(dead_code)]
mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const CONTROL: &str = "c904_c1_nested_option_matched";
const CONTROL_SPAWN: &str = "c904_c4_spawn_int_not_joined";
const SAN_FLAGS: [&str; 6] = ["-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-fno-sanitize-recover=all", "-Wall", "-Werror", "-g"];
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];

fn leak_detection() -> &'static str {
    "detect_leaks=1"
}

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_904");
    fs::create_dir_all(&dir).expect("create scratch/leak_904");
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

/// Runs `name` with its loop count set to `n` (lane 924: the C build and run are `common::live_run`, which keeps the copy of the program
/// for the interpreter); the printed lines must equal the interpreter's at that count. Returns the live blocks at exit. `tag` is kept
/// for the callers' readability: `common::live_run` names its files by a process-wide sequence, so two tests that run the same program
/// (the control) never write or run the same file in parallel.
fn live_at(tag: &str, name: &str, n: u32) -> u64 {
    let _ = tag;
    let run = common::live_run(&program(name), n);
    assert_eq!(run.printed, interp(&run.copy), "{name} at n={n}: C prints other lines than the interpreter");
    run.live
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

/// The control's live blocks: 6 at n=200 and n=400 (a leak-free loop, the bound-twin count).
fn pinned_live(tag: &str, name: &str) {
    let (small, large) = lives(tag, name);
    eprintln!("{name}: n=200 live={small}; n=400 live={large}");
    assert_eq!((small, large), (6, 6), "{name}: live blocks are not the bound-twin count 6 and 6");
}


/// The `--run-mir` stdout for `src`, compared with the interpreter's.
fn mir_lines(name: &str) {
    let src = program(name);
    let want = interp(&src);
    let out = Command::new(BIN).arg("--run-mir").arg(&src).output().expect("run --run-mir");
    assert!(out.status.success(), "{name}: --run-mir failed: {}", text(&out.stderr));
    assert_eq!(text(&out.stdout), want, "{name}: --run-mir prints other lines than the interpreter");
}

/// One shape: its output, sanitizer, debug-heap and live-block tests (and its `--run-mir` test when `mir` is set).
macro_rules! shape {
    ($out:ident, $san:ident, $heap:ident, $live:ident, $name:expr, $reference:expr) => {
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
    };
}

// ---- B-1932: a nested Option of a node holder dropped unread (the reference is the bound control c904_c1) ----
shape!(out_01_some_some_dropped, san_01_some_some_dropped, heap_01_some_some_dropped, live_01_some_some_dropped, "c904_01_some_some_dropped", CONTROL);
shape!(out_02_some_mko_dropped, san_02_some_mko_dropped, heap_02_some_mko_dropped, live_02_some_mko_dropped, "c904_02_some_mko_dropped", CONTROL);
shape!(out_03_discard_some_some, san_03_discard_some_some, heap_03_discard_some_some, live_03_discard_some_some, "c904_03_discard_some_some", CONTROL);
shape!(out_04_three_layers_dropped, san_04_three_layers_dropped, heap_04_three_layers_dropped, live_04_three_layers_dropped, "c904_04_three_layers_dropped", CONTROL);
shape!(out_05_nested_option_early_return, san_05_nested_option_early_return, heap_05_nested_option_early_return, live_05_nested_option_early_return, "c904_05_nested_option_early_return", CONTROL);

// ---- B-1934: a spawned child's result that nothing joins (the reference is the Int control c904_c4) ----
shape!(out_06_spawn_vec_not_joined, san_06_spawn_vec_not_joined, heap_06_spawn_vec_not_joined, live_06_spawn_vec_not_joined, "c904_06_spawn_vec_not_joined", CONTROL_SPAWN);
shape!(out_07_spawn_bytes_not_joined, san_07_spawn_bytes_not_joined, heap_07_spawn_bytes_not_joined, live_07_spawn_bytes_not_joined, "c904_07_spawn_bytes_not_joined", CONTROL_SPAWN);
shape!(out_08_spawn_vec_bare_statement, san_08_spawn_vec_bare_statement, heap_08_spawn_vec_bare_statement, live_08_spawn_vec_bare_statement, "c904_08_spawn_vec_bare_statement", CONTROL_SPAWN);
shape!(out_09_spawn_record_not_joined, san_09_spawn_record_not_joined, heap_09_spawn_record_not_joined, live_09_spawn_record_not_joined, "c904_09_spawn_record_not_joined", CONTROL_SPAWN);
shape!(out_10_spawn_option_bytes_not_joined, san_10_spawn_option_bytes_not_joined, heap_10_spawn_option_bytes_not_joined, live_10_spawn_option_bytes_not_joined, "c904_10_spawn_option_bytes_not_joined", CONTROL_SPAWN);
shape!(out_11_spawn_bytes_finished_before_drop, san_11_spawn_bytes_finished_before_drop, heap_11_spawn_bytes_finished_before_drop, live_11_spawn_bytes_finished_before_drop, "c904_11_spawn_bytes_finished_before_drop", CONTROL_SPAWN);
shape!(out_12_spawn_bytes_dropped_while_running, san_12_spawn_bytes_dropped_while_running, heap_12_spawn_bytes_dropped_while_running, live_12_spawn_bytes_dropped_while_running, "c904_12_spawn_bytes_dropped_while_running", CONTROL_SPAWN);

// ---- the MIR executor: every shape except 06 and 08 (a Vec literal, lane 511) ----
#[test]
fn mir_01_some_some_dropped() {
    mir_lines("c904_01_some_some_dropped");
}

#[test]
fn mir_02_some_mko_dropped() {
    mir_lines("c904_02_some_mko_dropped");
}

#[test]
fn mir_03_discard_some_some() {
    mir_lines("c904_03_discard_some_some");
}

#[test]
fn mir_04_three_layers_dropped() {
    mir_lines("c904_04_three_layers_dropped");
}

#[test]
fn mir_05_nested_option_early_return() {
    mir_lines("c904_05_nested_option_early_return");
}

#[test]
fn mir_07_spawn_bytes_not_joined() {
    mir_lines("c904_07_spawn_bytes_not_joined");
}

#[test]
fn mir_09_spawn_record_not_joined() {
    mir_lines("c904_09_spawn_record_not_joined");
}

#[test]
fn mir_10_spawn_option_bytes_not_joined() {
    mir_lines("c904_10_spawn_option_bytes_not_joined");
}

#[test]
fn mir_11_spawn_bytes_finished_before_drop() {
    mir_lines("c904_11_spawn_bytes_finished_before_drop");
}

#[test]
fn mir_12_spawn_bytes_dropped_while_running() {
    mir_lines("c904_12_spawn_bytes_dropped_while_running");
}

// ---- the controls: c1 (a nested Option matched on the outer and the inner read), c2 (a single Option[H]), c3 (a plain holder wrapped
// twice), c4 (an Int result never joined), c5 (a Vec result joined): each 6 and 6 live, right from C and the debug heap ----
#[test]
fn pin_c1_nested_option_matched() {
    pinned("c904_c1_nested_option_matched");
    pinned_live("pin_c1", "c904_c1_nested_option_matched");
}

#[test]
fn pin_c2_single_option_dropped() {
    pinned("c904_c2_single_option_dropped");
    pinned_live("pin_c2", "c904_c2_single_option_dropped");
}

#[test]
fn pin_c3_plain_holder_wrapped_twice() {
    pinned("c904_c3_plain_holder_wrapped_twice");
    pinned_live("pin_c3", "c904_c3_plain_holder_wrapped_twice");
}

#[test]
fn pin_c4_spawn_int_not_joined() {
    pinned("c904_c4_spawn_int_not_joined");
    pinned_live("pin_c4", "c904_c4_spawn_int_not_joined");
}

#[test]
fn pin_c5_spawn_vec_joined() {
    pinned("c904_c5_spawn_vec_joined");
    pinned_live("pin_c5", "c904_c5_spawn_vec_joined");
}

// ---- B-1894 & B-473: a Q received from a Channel[Q] with every field bound reads 6 and 6, equal to the Int channel control (counted LetPair channel freed at exit) ----
#[test]
fn pin_c6_recv_q_all_bound() {
    pinned("c904_c6_recv_q_all_bound");
    let (small, large) = lives("pin_c6", "c904_c6_recv_q_all_bound");
    let (ref_small, ref_large) = lives("pin_c7", "c904_c7_channel_int_control");
    eprintln!("c6: n=200 live={small}; n=400 live={large}; c7: n=200 live={ref_small}; n=400 live={ref_large}");
    assert_eq!((small, large), (6, 6), "c904_c6: live blocks are not 6 and 6");
    assert_eq!((ref_small, ref_large), (6, 6), "c904_c7: live blocks are not 6 and 6");
}

// ---- B-2151 (updated from B-2268 guard): `c904_07_spawn_bytes_not_joined` (plain-fn spawn + Handle of Bytes) now passes 6-engine parity,
// including `--emit-c --from-mir` at MIR-O0/O1 and gcc -O0/-O2 with sanitizers and flat live blocks ----
#[test]
fn guard_b2200_from_mir_refuses_owning_spawn() {
    let name = "c904_07_spawn_bytes_not_joined";
    pinned(name);
    pinned_live("guard_b2200", name);
    let src = program(name);
    let want = interp(&src);
    let dir = scratch();

    for mir_opt in ["0", "1"] {
        let mir_out = Command::new(BIN)
            .env("CAIMAN_MIR_OPT", mir_opt)
            .arg("--run-mir")
            .arg(&src)
            .output()
            .expect("run --run-mir");
        assert!(mir_out.status.success(), "{name} MIR-O{mir_opt}: --run-mir failed: {}", text(&mir_out.stderr));
        assert_eq!(text(&mir_out.stdout), want, "{name} MIR-O{mir_opt}: --run-mir stdout differs");

        let c = dir.join(format!("guard_b2200__c904_07_m{mir_opt}.c"));
        let emit = Command::new(BIN)
            .env("CAIMAN_MIR_OPT", mir_opt)
            .arg("--emit-c")
            .arg("--from-mir")
            .arg(&src)
            .arg("-o")
            .arg(&c)
            .output()
            .expect("run --emit-c --from-mir");
        assert!(emit.status.success(), "{name} MIR-O{mir_opt}: --emit-c --from-mir failed: {}", text(&emit.stderr));

        for opt in ["-O0", "-O2"] {
            let exe = dir.join(format!("guard_b2200__c904_07_m{mir_opt}{opt}"));
            let mut flags = vec![opt];
            flags.extend(SAN_FLAGS);
            cc(&c, &exe, &flags);
            let out = Command::new(&exe).env("ASAN_OPTIONS", leak_detection()).output().expect("run the program");
            let err = text(&out.stderr);
            if let Some(msg) = common::sanitizer_setup_error(&err) {
                panic!("{name} MIR-O{mir_opt} {opt}: {msg}");
            }
            let _ = fs::remove_file(&exe);
            let first = err.lines().find(|l| REPORTS.iter().any(|m| l.contains(m)));
            if let Some(line) = first {
                panic!("{name} MIR-O{mir_opt} {opt}: a sanitizer report: {line}\n{}", head(&err, 1500));
            }
            assert_eq!(out.status.code(), Some(0), "{name} MIR-O{mir_opt} {opt}: exit {:?}: {}", out.status.code(), head(&err, 800));
            assert_eq!(text(&out.stdout), want, "{name} MIR-O{mir_opt} {opt}: --from-mir C stdout differs");
        }
        let _ = fs::remove_file(&c);
    }

    // Verify flat live blocks (6 and 6 at n=200 and n=400) under --emit-c --from-mir.
    let body = fs::read_to_string(&src).expect("read the program");
    let mut lives_mir = Vec::new();
    for n in [200u32, 400u32] {
        let copy = dir.join(format!("guard_b2200__c904_07_{n}.cm"));
        fs::write(&copy, body.replace("let n = 200;", &format!("let n = {n};"))).expect("write the program");
        let copy_want = interp(&copy);
        let c = dir.join(format!("guard_b2200__c904_07_{n}_mir.c"));
        emit(&copy, &c, &["--from-mir"], true);
        let exe = dir.join(format!("guard_b2200__c904_07_{n}_mir"));
        cc(&c, &exe, &["-O2", "-Wall", "-Werror"]);
        let _ = fs::remove_file(&c);
        let out = Command::new(&exe).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run --from-mir stats");
        let _ = fs::remove_file(&exe);
        let _ = fs::remove_file(&copy);
        let err = text(&out.stderr);
        assert!(out.status.success(), "{name} --from-mir at n={n}: exit {:?}: {}", out.status.code(), head(&err, 800));
        let printed: String = text(&out.stdout).lines().filter_map(|l| l.split(" prints: ").nth(1)).map(|v| format!("{v}\n")).collect();
        assert_eq!(printed, copy_want, "{name} --from-mir at n={n}: printed lines differ from interpreter");
        let line = err.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
        let live: u64 = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count").parse().expect("live is a number");
        lives_mir.push(live);
    }
    assert_eq!((lives_mir[0], lives_mir[1]), (6, 6), "{name} --from-mir: live blocks are not 6 and 6: {lives_mir:?}");
}

// ---- B-2308 (RT1-05): uniform Class::Borrow Prov::Owned/Mixed cleanup, zeroed SM frame slots, and deferred Cell allocation ----

fn parse_live_stat(stderr: &str) -> u64 {
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("live count").parse().expect("live is a number")
}

fn check_mir_san_and_stats(tag: &str, src: &Path, want_stdout: &str, want_live: u64) {
    let dir = scratch();
    for mir_opt in ["0", "1"] {
        let c = dir.join(format!("{tag}_m{mir_opt}.c"));
        let emit_out = Command::new(BIN)
            .env("CAIMAN_MIR_OPT", mir_opt)
            .args(["--emit-c", "--from-mir"])
            .arg(src)
            .arg("-o")
            .arg(&c)
            .output()
            .expect("emit --from-mir");
        assert!(emit_out.status.success(), "{tag} MIR-O{mir_opt}: --emit-c failed: {}", text(&emit_out.stderr));

        for opt in ["-O0", "-O2"] {
            let exe = dir.join(format!("{tag}_m{mir_opt}{opt}"));
            let mut flags = vec![opt];
            flags.extend(SAN_FLAGS);
            cc(&c, &exe, &flags);
            let out = Command::new(&exe).env("ASAN_OPTIONS", leak_detection()).output().expect("run san");
            let err = text(&out.stderr);
            if let Some(msg) = common::sanitizer_setup_error(&err) {
                panic!("{tag} MIR-O{mir_opt} {opt}: {msg}");
            }
            let _ = fs::remove_file(&exe);
            let first = err.lines().find(|l| REPORTS.iter().any(|m| l.contains(m)));
            if let Some(line) = first {
                panic!("{tag} MIR-O{mir_opt} {opt}: sanitizer report: {line}\n{}", head(&err, 1500));
            }
            assert_eq!(out.status.code(), Some(0), "{tag} MIR-O{mir_opt} {opt}: exit {:?}: {}", out.status.code(), head(&err, 800));
            assert_eq!(text(&out.stdout), want_stdout, "{tag} MIR-O{mir_opt} {opt}: stdout mismatch");
        }

        // Non-ASan -O2 run exercises pooled rt_frame_alloc (catching unzeroed SM slots) and CAIMAN_STATS live counts.
        let exe_o2 = dir.join(format!("{tag}_m{mir_opt}_o2"));
        cc(&c, &exe_o2, &["-O2", "-Wall", "-Werror"]);
        let _ = fs::remove_file(&c);
        let out_o2 = Command::new(&exe_o2).env("CAIMAN_STATS", "1").output().expect("run -O2 stats");
        let _ = fs::remove_file(&exe_o2);
        let err_o2 = text(&out_o2.stderr);
        assert_eq!(out_o2.status.code(), Some(0), "{tag} MIR-O{mir_opt} -O2: exit {:?}: {}", out_o2.status.code(), head(&err_o2, 800));
        assert_eq!(text(&out_o2.stdout), want_stdout, "{tag} MIR-O{mir_opt} -O2: stdout mismatch");
        let live = parse_live_stat(&err_o2);
        assert_eq!(live, want_live, "{tag} MIR-O{mir_opt} -O2: live={live} != baseline {want_live}");
    }
}

#[test]
fn rt1_05_redteam_repros_pass_from_mir_san_and_flat_live() {
    let redteam = repo_prototype().join("tests/testing/redteam_tw9");
    let repros = [
        "rt1_05a_mir_borrow_owners_leak",
        "rt1_05b_mir_cancel_and_precharge_leak",
        "rt1_05c_mir_cancel_borrow_owner",
        "fuzz_div1_borrow_call_mir_leak",
        "fuzz_div2_borrow_join_mir_leak",
    ];
    for name in repros {
        let src = redteam.join(format!("{name}.cm"));
        let ast_out = Command::new(BIN).env("CAIMAN_STATS", "1").args(["--run-c"]).arg(&src).output().expect("run AST --run-c");
        assert!(ast_out.status.success(), "{name} AST: {}", text(&ast_out.stderr));
        let want_stdout = text(&ast_out.stdout);
        let baseline = parse_live_stat(&text(&ast_out.stderr));
        check_mir_san_and_stats(name, &src, &want_stdout, baseline);
    }
}

#[test]
fn rt1_05_borrow_owners_mixed_records_pooled_frames_and_precharge_cell_bytes() {
    let src_text = r#"
unique type Box { b: Bytes, res: Result[ConvertError, Bytes], tag: Int }
unique type CellBytesBox { c: Cell[Bytes], x: Int }
struct CellIntBox { c: Cell[Int], x: Int }

fn mk_box(n: Int): Box { Box { b: bytes_new(n), res: Ok(bytes_new(n)), tag: n } }

fn borrow_owners_plain(i: Int): Int {
    let w_rec: borrow Box = Box { b: bytes_new(32), res: Ok(bytes_new(16)), tag: i };
    let w_var: borrow Option[Box] = Some(mk_box(32));
    let bx = Box { b: bytes_new(32), res: Ok(bytes_new(16)), tag: i };
    let r_len = if (match (i & 1) {
        0 => bx.res,
        _ => Ok(bytes_new(48)),
    }) is Ok(_) { 1 } else { 0 };
    let w_join: borrow Bytes = if (i & 1) == 0 { bytes_new(48) } else { bytes_new(16) };
    discard w_var;
    bytes_len(w_rec.b) + bytes_len(bx.b) + bytes_len(w_join) + r_len
}

fn poison_pool(): Int with Suspend {
    let a = 4702111234474983745;
    let b = 4702111234474983745;
    let c = 4702111234474983745;
    yield();
    if a == b && b == c { 1 } else { 0 }
}

fn sm_unwritten_borrow_owner(take_branch: Bool): Int with Suspend {
    yield();
    if take_branch {
        let w: borrow Bytes = bytes_new(64);
        bytes_len(w)
    } else {
        let w: borrow Bytes = bytes_new(64);
        let _keep = bytes_len(w);
        return 7;
    }
}

fn sm_mixed_borrow_cancel(flag: Bool): Int with Suspend {
    let w: borrow Bytes = if flag { bytes_new(64) } else { bytes_new(32) };
    let w_rec: borrow Box = Box { b: bytes_new(16), res: Ok(bytes_new(16)), tag: 1 };
    yield();
    discard w_rec;
    bytes_len(w)
}

fn fail_cell_bytes_budget(): Int {
    arena a budget 1 {
        let p = CellBytesBox.new_in(a, c: bytes_new(32), x: 1);
        bytes_len(p.c.get())
    }
}

fn fail_cell_int_budget(): Int {
    arena a budget 1 {
        let p = CellIntBox.new_in(a, c: 99, x: 2);
        p.c.get()
    }
}

fn sm_fail_cell_budget(use_bytes: Bool): Int with Suspend {
    yield();
    if use_bytes { fail_cell_bytes_budget() } else { fail_cell_int_budget() }
}

pub fn main() with Spawn, Suspend {
    let hp = spawn poison_pool();
    discard hp.join();

    var i = 0;
    var sum = 0;
    while i < 60 {
        sum = sum + borrow_owners_plain(i);

        let h0 = spawn sm_unwritten_borrow_owner(false);
        sum = sum + h0.join();

        let h1 = spawn sm_mixed_borrow_cancel((i & 1) == 0);
        yield();
        cancel(h1);
        yield();

        let h2 = spawn sm_fail_cell_budget((i & 1) == 0);
        yield();
        yield();
        discard h2;

        i = i + 1;
    }
    print("rt1_05_extra", sum);
}
"#;
    let dir = scratch();
    let src = dir.join("rt1_05_extra.cm");
    fs::write(&src, src_text).expect("write rt1_05_extra");
    let ast_out = Command::new(BIN).env("CAIMAN_STATS", "1").args(["--run-c"]).arg(&src).output().expect("run AST --run-c");
    assert!(ast_out.status.success(), "rt1_05_extra AST: {}", text(&ast_out.stderr));
    let want_stdout = text(&ast_out.stdout);
    // Runtime baseline is 6 blocks (0 leaked user/frame allocations); LSan + CAIMAN_STATS=1 enforce zero leaks on MIR.
    check_mir_san_and_stats("rt1_05_extra", &src, &want_stdout, 6);
}

#[test]
fn b1975_channel_field_off_counted_call_result_is_flat() {
    let dir = scratch();
    let src = "\
struct Node { s: Str, c: Channel[Int], next: Option[Node] }\n\
unique type Holder { b: Bytes, c: Channel[Int], n: Node }\n\
fn mkn(i: Int): Node { Node { s: int_str(i), c: channel(1, Block), next: Some(Node { s: int_str(i + 1), c: channel(1, Block), next: None }) } }\n\
fn mkh(i: Int): Holder { Holder { b: bytes_new(24), c: channel(1, Block), n: mkn(i) } }\n\
pub fn main() with Suspend {\n\
    let n = 200;\n\
    var i = 0;\n\
    while i < n {\n\
        let c0 = mkn(i).c;\n\
        let c1 = { mkn(i).c };\n\
        let c2 = if i % 2 == 0 { mkn(i).c } else { mkh(i).c };\n\
        let c3 = match Some(i) { Some(_) => mkh(i).c, None => channel(1, Block) };\n\
        discard send(c0, i);\n\
        discard send(c1, i);\n\
        discard send({ mkn(i).c }, i);\n\
        let _r1 = try_recv({ mkn(i).c });\n\
        let _r2 = try_recv(mkn(i).c);\n\
        let inbox = channel(2, Block);\n\
        discard send(inbox, { mkn(i).c });\n\
        discard send(inbox, c2);\n\
        let r_ch = recv(inbox);\n\
        discard send(r_ch, i);\n\
        discard send(c3, i);\n\
        i = i + 1;\n\
    }\n\
    print(\"done\", i)\n\
}\n";
    let control_src = "\
pub fn main() with Suspend {\n\
    let n = 200;\n\
    var i = 0;\n\
    while i < n {\n\
        let c0 = channel(1, Block);\n\
        let c1 = { channel(1, Block) };\n\
        let c2 = if i % 2 == 0 { channel(1, Block) } else { channel(1, Block) };\n\
        let c3 = match Some(i) { Some(_) => channel(1, Block), None => channel(1, Block) };\n\
        discard send(c0, i);\n\
        discard send(c1, i);\n\
        discard send({ channel(1, Block) }, i);\n\
        let _r1 = try_recv({ channel(1, Block) });\n\
        let _r2 = try_recv(channel(1, Block));\n\
        let inbox = channel(2, Block);\n\
        discard send(inbox, { channel(1, Block) });\n\
        discard send(inbox, c2);\n\
        let r_ch = recv(inbox);\n\
        discard send(r_ch, i);\n\
        discard send(c3, i);\n\
        i = i + 1;\n\
    }\n\
    print(\"done\", i)\n\
}\n";
    let cm = dir.join("b1975_channel_field.cm");
    fs::write(&cm, src).unwrap();
    let ctl = dir.join("b1975_channel_field_control.cm");
    fs::write(&ctl, control_src).unwrap();
    let want200 = interp(&cm);
    let ctl_want200 = interp(&ctl);
    assert_eq!(want200, ctl_want200);
    let mir_out = Command::new(BIN).arg("--run-mir").arg(&cm).output().expect("run --run-mir");
    assert!(mir_out.status.success(), "b1975 --run-mir failed: {}", text(&mir_out.stderr));
    assert_eq!(text(&mir_out.stdout), want200);

    let r200 = common::live_run(&cm, 200);
    let r400 = common::live_run(&cm, 400);
    let c200 = common::live_run(&ctl, 200);
    let c400 = common::live_run(&ctl, 400);
    assert_eq!(r200.printed, want200);
    assert_eq!((r200.live, r400.live), (c200.live, c400.live), "b1975 AST-C: differs from control twin");
    assert_eq!((r200.live, r400.live), (6, 6), "b1975 AST-C: live blocks are not flat 6 and 6");
    let c = dir.join("b1975_channel_field.c");
    emit(&cm, &c, &[], false);
    for opt in ["-O0", "-O2"] {
        let exe = dir.join(format!("b1975_channel_field{opt}"));
        let mut flags = vec![opt];
        flags.extend_from_slice(&SAN_FLAGS);
        cc(&c, &exe, &flags);
        let out = Command::new(&exe).env("ASAN_OPTIONS", leak_detection()).output().expect("run");
        let err = text(&out.stderr);
        assert!(out.status.success(), "b1975 AST-C {opt} failed: {}", head(&err, 800));
        assert!(!REPORTS.iter().any(|m| err.contains(m)), "b1975 AST-C {opt} sanitizer report: {}", head(&err, 800));
        assert_eq!(text(&out.stdout), want200);
    }

    // Verify MIR-C (`--emit-c --from-mir`, MIR-O0 and MIR-O1, -O0/-O2 ASan+LSan+UBSan, CAIMAN_STATS=1 live == 6) at n=200 and n=400.
    for n in [200u32, 400u32] {
        let copy = dir.join(format!("b1975_channel_field_{n}.cm"));
        fs::write(&copy, src.replace("let n = 200;", &format!("let n = {n};"))).unwrap();
        let want_n = interp(&copy);
        check_mir_san_and_stats(&format!("b1975_{n}"), &copy, &want_n, 6);
        let _ = fs::remove_file(&copy);
    }
}
