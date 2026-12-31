//! Lane 585 sanitizer, debug-heap and live-block checks (B-1908 and the double release of B-1907's `with` forms; lane 486 FINDINGS 1, 2 and 8):
//! a `with` block whose value is a counted node, an `Option` or `Result` of one, or a holder record that holds one, is handed to its
//! consumer once. The base C released it twice (`with_block` copies the body's value before the close while the body's block has already
//! registered a temporary for it): a heap-use-after-free under the sanitizers, a glibc `double free detected in tcache 2` at plain -O2, a
//! `not live` line under `--debug-heap`, and a live-block run that crashes or counts below zero.
//!
//! The families (a cargo filter selects exactly one: no test name contains another family's prefix):
//! - `san_c585_NN`: the C of `tests/programs/c585_NN_*.cm` at `-O0` and `-O2` with `-DRT_FRAME_POISON -fsanitize=undefined,address
//!   -fno-sanitize-recover=all -Wall -Werror`, run with `ASAN_OPTIONS=detect_leaks=1`: no report, the interpreter's stdout, exit 0.
//! - `plain_c585_NN`: the same programs built with plain `gcc -O2 -Wall -Werror`: exit 0 and the interpreter's stdout (a glibc double free
//!   aborts here).
//! - `heap_c585_NN`: `--emit-c --debug-heap` built at `-O0`: no `not live` line, exit 0, the interpreter's stdout.
//! - `live_leak585_NN`, `live_c585_04_at_most_the_base`: the live blocks at exit (`CAIMAN_STATS=1`, the leak_486.rs method) of the loop
//!   programs at n = 200 and n = 400, equal to each other and to the control `leak585_ctl_with_record_loop`; the C stdout is compared with the
//!   interpreter's at the same n, both with `CAIMAN_TRACE=on` (the traced C prints its step lines on stdout). g17 (c585_04) keeps at most the
//!   base's live blocks (the holder-rest leak of F5 (b) is not this lane's).
//! - `close_leak585_09`: the same under `CAIMAN_CLOSE_FAIL=Doc` (every close of `Doc` fails: at emit, at run time and in the interpreter).
//! - `flow_c585_17`: a spawned worker binds a `with` node value and suspends at a `recv`; one worker is joined and one is cancelled per
//!   round: sanitizers at `-O0` and `-O2`, and live blocks equal at n = 200 and n = 400.
//! - `pin_<id>`: programs whose C does not change (a plain record value; lane 486's `with` programs that yield `Bytes`): the sanitizer runs
//!   are clean on the base and on the head.
//!
//! Every failure message starts with the first report line (sanitizer, `not live`, glibc abort) or says how the run ended.
//! Generated files go to `scratch/leak_585/` (git-ignored); the test name is in every file name.

use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
/// The count lines the harness rewrites: the loop programs have the first, the c585 programs (copies of the triage's) the second.
const COUNT_LINES: [&str; 2] = ["let n = 200;", "let n = 5;"];
const CTL: &str = "leak585_ctl_with_record_loop";
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];
/// Report lines of a plain build or a debug-heap build: a glibc abort, a `not live` line.
const ABORTS: [&str; 7] = ["not live", "double free", "free():", "corrupted", "malloc():", "munmap_chunk", "invalid pointer"];
const SAN_FLAGS: [&str; 6] = ["-g", "-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-fno-sanitize-recover=all", "-Wall", "-Werror"];
/// Lane 585 step 1: the live blocks of g17 (`c585_04`, the full holder `Hd` of b1907_d) at n = 200 and n = 400 on the base release
/// binary (sha256 prefix 98c2ca301193, BASE 9afe5834): the holder-rest leak of F5 (b), ten blocks a round and six at the end. The head
/// keeps at most these.
const G17_BASE_LIVE: (u64, u64) = (2006, 4006);

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_585");
    fs::create_dir_all(&dir).expect("create scratch/leak_585");
    dir
}

fn program(name: &str) -> PathBuf {
    repo_prototype().join("tests/programs").join(format!("{name}.cm"))
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).to_string()
}

fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// The first line of `out` (stderr, then stdout) that holds a sanitizer report, a `not live` line or a glibc abort message.
fn first_report(out: &Output) -> Option<String> {
    for stream in [text(&out.stderr), text(&out.stdout)] {
        if let Some(l) = stream.lines().find(|l| REPORTS.iter().chain(ABORTS.iter()).any(|m| l.contains(m))) {
            return Some(cut(l.trim(), 300));
        }
    }
    None
}

/// How a run ended, for a failure message: the first report line, else the exit code or signal and the first stderr line.
fn diag(out: &Output) -> String {
    if let Some(l) = first_report(out) {
        return l;
    }
    let err = text(&out.stderr);
    let first = err.lines().find(|l| !l.trim().is_empty() && !l.starts_with("trace:")).map(|l| cut(l.trim(), 200)).unwrap_or_else(|| "(stderr empty)".to_string());
    match (out.status.code(), out.status.signal()) {
        (Some(c), _) => format!("exit {c}: {first}"),
        (None, Some(s)) => format!("killed by signal {s}: {first}"),
        _ => format!("unknown end: {first}"),
    }
}

fn run_out(cmd: &mut Command, what: &str) -> Output {
    cmd.output().unwrap_or_else(|e| panic!("{what}: {e}"))
}

/// Writes the program `src` with its count line set to `n` (`None`: as it is) to `scratch/leak_585/<tag>__<name>[_<n>].cm`.
fn write_prog(src: &Path, tag: &str, name: &str, n: Option<u32>) -> PathBuf {
    let text = fs::read_to_string(src).expect("read the program");
    let (file, body) = match n {
        None => (format!("{tag}__{name}.cm"), text),
        Some(n) => {
            let line = COUNT_LINES.iter().find(|l| text.contains(*l)).unwrap_or_else(|| panic!("{} has no count line", src.display()));
            (format!("{tag}__{name}_{n}.cm"), text.replace(line, &format!("let n = {n};")))
        }
    };
    let prog = scratch().join(file);
    fs::write(&prog, body).expect("write the program");
    prog
}

/// The interpreter's stdout on `prog` (with the trace on when `trace`); it must succeed.
fn interp(prog: &Path, trace: bool, env: &[(&str, &str)], what: &str) -> String {
    let mut cmd = Command::new(BIN);
    cmd.envs(env.iter().copied());
    if trace {
        cmd.env("CAIMAN_TRACE", "on");
    }
    let out = run_out(cmd.arg(prog), "run the interpreter");
    assert!(out.status.success(), "{what}: the interpreter failed: {}", diag(&out));
    text(&out.stdout)
}

/// `--emit-c` of `prog` (extra arguments and environment as given) and a `gcc` build of it; returns the executable.
fn build(prog: &Path, opt: &str, san: bool, emit_args: &[&str], env: &[(&str, &str)], suffix: &str) -> PathBuf {
    let c = prog.with_extension(format!("{suffix}.c"));
    let emit = run_out(Command::new(BIN).envs(env.iter().copied()).arg("--emit-c").args(emit_args).arg(prog).arg("-o").arg(&c), "run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", text(&emit.stderr));
    let exe = prog.with_extension(suffix);
    let mut cc = Command::new("gcc");
    cc.arg(opt);
    if san {
        cc.args(SAN_FLAGS);
    } else {
        cc.args(["-Wall", "-Werror"]);
    }
    let cc = run_out(cc.arg("-o").arg(&exe).arg(&c).arg("-lm"), "run gcc");
    assert!(cc.status.success(), "gcc failed: {}", cut(&text(&cc.stderr), 800));
    let _ = fs::remove_file(&c);
    exe
}

fn first_diff(a: &str, b: &str) -> String {
    match a.lines().zip(b.lines()).enumerate().find(|(_, (x, y))| x != y) {
        Some((i, (x, y))) => format!("line {}: C `{}` against interpreter `{}`", i + 1, cut(x, 100), cut(y, 100)),
        None => format!("C has {} lines, the interpreter {}", a.lines().count(), b.lines().count()),
    }
}

/// C stdout equal to the interpreter's, with the run's end in the message.
fn assert_same_stdout(what: &str, out: &Output, want: &str) {
    let got = text(&out.stdout);
    assert!(got == want, "{what}: C stdout differs from the interpreter's ({}); the run ended: {}", first_diff(&got, want), diag(out));
}

/// The C of `name` with the sanitizers at `opt`, run with leak detection: no report, the interpreter's stdout, exit 0. `env` is set at
/// emit, at run time and for the interpreter.
fn sanitized(tag: &str, name: &str, opt: &str, env: &[(&str, &str)]) {
    let prog = write_prog(&program(name), tag, name, None);
    let want = interp(&prog, false, env, name);
    let exe = build(&prog, opt, true, &[], env, &format!("san{}", opt.trim_start_matches('-')));
    let out = run_out(Command::new(&exe).envs(env.iter().copied()).env("ASAN_OPTIONS", "detect_leaks=1"), "run the sanitizer build");
    let _ = fs::remove_file(&exe);
    if let Some(l) = first_report(&out) {
        panic!("{name} {opt}: {l}");
    }
    assert_same_stdout(&format!("{name} {opt}"), &out, &want);
    assert!(out.status.success(), "{name} {opt}: {}", diag(&out));
}

fn sanitized_both(tag: &str, names: &[&str]) {
    for n in names {
        for opt in ["-O0", "-O2"] {
            sanitized(tag, n, opt, &[]);
        }
    }
}

/// A plain `gcc -O2` build: exit 0 and the interpreter's stdout.
fn plain(tag: &str, name: &str) {
    let prog = write_prog(&program(name), tag, name, None);
    let want = interp(&prog, false, &[], name);
    let exe = build(&prog, "-O2", false, &[], &[], "plain");
    let out = run_out(&mut Command::new(&exe), "run the plain build");
    let _ = fs::remove_file(&exe);
    if let Some(l) = first_report(&out) {
        panic!("{name} plain -O2: {l}");
    }
    assert_same_stdout(&format!("{name} plain -O2"), &out, &want);
    assert!(out.status.success(), "{name} plain -O2: {}", diag(&out));
}

/// The `--emit-c --debug-heap` build at -O0: no `not live` line, exit 0, the interpreter's stdout.
fn debug_heap(tag: &str, name: &str) {
    let prog = write_prog(&program(name), tag, name, None);
    let want = interp(&prog, false, &[], name);
    let exe = build(&prog, "-O0", false, &["--debug-heap"], &[], "dh");
    let dir = scratch();
    let out = run_out(
        Command::new(&exe)
            .current_dir(&dir)
            .env("CAIMAN_HEAP_DUMP", dir.join(format!("{tag}__{name}.dump.jsonl")))
            .env("CAIMAN_ALLOC_REPORT", dir.join(format!("{tag}__{name}.report.json"))),
        "run the debug-heap build",
    );
    let _ = fs::remove_file(&exe);
    let _ = fs::remove_file(dir.join(format!("{tag}__{name}.dump.jsonl")));
    let _ = fs::remove_file(dir.join(format!("{tag}__{name}.report.json")));
    if let Some(l) = first_report(&out) {
        panic!("{name} debug heap: {l}");
    }
    assert_same_stdout(&format!("{name} debug heap"), &out, &want);
    assert!(out.status.success(), "{name} debug heap: {}", diag(&out));
}

/// The live blocks at exit of `name` at count `n` (leak_486.rs `run_env`): `CAIMAN_TRACE=on` at emit and run time, `gcc -O2`, `CAIMAN_STATS=1`.
/// The C stdout must be the interpreter's at the same `n` with the trace on. Returns the C stdout and the live blocks.
fn live(tag: &str, name: &str, n: u32, env: &[(&str, &str)]) -> (String, u64) {
    let prog = write_prog(&program(name), tag, name, Some(n));
    let want = interp(&prog, true, env, name);
    let mut traced = env.to_vec();
    traced.push(("CAIMAN_TRACE", "on"));
    let exe = build(&prog, "-O2", false, &[], &traced, "live");
    let out = run_out(Command::new(&exe).envs(traced.iter().copied()).env("CAIMAN_STATS", "1"), "run the live build");
    let _ = fs::remove_file(&exe);
    assert!(out.status.success(), "{name} at n={n}: the run failed: {}", diag(&out));
    assert_same_stdout(&format!("{name} at n={n}"), &out, &want);
    let stderr = text(&out.stderr);
    let line = stderr.lines().find(|l| l.starts_with("stats:")).unwrap_or_else(|| panic!("{name} at n={n}: no stats line"));
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    (text(&out.stdout), live.parse().expect("live is a number"))
}

/// The live blocks of `name` at n = 200 and n = 400 (equal to each other), and the control's (`CTL`, run without `env`).
fn live_pair(tag: &str, name: &str, env: &[(&str, &str)]) -> ((String, String), (u64, u64), (u64, u64)) {
    let (out_small, small) = live(tag, name, 200, env);
    let (out_large, large) = live(tag, name, 400, env);
    let (_, ctl_small) = live(tag, CTL, 200, &[]);
    let (_, ctl_large) = live(tag, CTL, 400, &[]);
    eprintln!("{name}{}: n=200 live={small}; n=400 live={large}; control {CTL}: n=200 live={ctl_small}; n=400 live={ctl_large}", if env.is_empty() { "" } else { " with CAIMAN_CLOSE_FAIL=Doc" });
    ((out_small, out_large), (small, large), (ctl_small, ctl_large))
}

/// The live blocks of a loop program: equal at the two counts and equal to the control's.
fn check_live(tag: &str, name: &str) {
    let ((out_small, out_large), (small, large), (ctl_small, ctl_large)) = live_pair(tag, name, &[]);
    assert_ne!(out_small, out_large, "the two runs must differ in their count (the program ran with the new count)");
    assert_eq!(small, large, "{name}: live blocks grew with the iteration count (n=200: {small}, n=400: {large})");
    assert_eq!((small, large), (ctl_small, ctl_large), "{name}: live blocks differ from the control {CTL}");
}

// ---- san_: the sanitizer runs of every c585 program (the base: a heap-use-after-free for all but c585_09, the plain-record control) ----
macro_rules! san {
    ($t:ident, $p:expr) => {
        #[test]
        fn $t() {
            sanitized_both(stringify!($t), &[$p]);
        }
    };
}

san!(san_c585_01, "c585_01_b1908a_match_with_some");
san!(san_c585_02, "c585_02_b1908b_with_node_value");
san!(san_c585_03, "c585_03_b1908c_with_option_let");
san!(san_c585_04, "c585_04_g17_with_holder_discard");
san!(san_c585_05, "c585_05_g17v1_with_holder_node_discard");
san!(san_c585_06, "c585_06_g17v3_named_with_holder_discard");
san!(san_c585_07, "c585_07_g17v6_with_holder_node_let_read");
san!(san_c585_08, "c585_08_g17v7_named_with_holder_whole");
san!(san_c585_09, "c585_09_w1908e_with_record_value");
san!(san_c585_10, "c585_10_named_with_node_field_read");
san!(san_c585_11, "c585_11_named_with_full_holder_discard");
san!(san_c585_12, "c585_12_with_moves_outer_node");
san!(san_c585_13, "c585_13_nested_with_node");
san!(san_c585_14, "c585_14_with_node_to_borrow_and_owned_param");
san!(san_c585_15, "c585_15_with_let_before_node_tail");
san!(san_c585_16, "c585_16_with_result_node_let_match");
san!(san_c585_17, "c585_17_riverflow_with_node_cancel");
san!(san_c585_18, "c585_18_with_record_node_str");

// ---- plain_: the plain -O2 build (the base: `double free detected in tcache 2` for 01, 02, 03, 06, 08, 10, 11, 12, 14 to 17; a crash or
// `reference count overflow` for 13 and 18; 04, 05, 07 and 09 pass) ----
macro_rules! plain_test {
    ($t:ident, $p:expr) => {
        #[test]
        fn $t() {
            plain(stringify!($t), $p);
        }
    };
}

plain_test!(plain_c585_01, "c585_01_b1908a_match_with_some");
plain_test!(plain_c585_02, "c585_02_b1908b_with_node_value");
plain_test!(plain_c585_03, "c585_03_b1908c_with_option_let");
plain_test!(plain_c585_04, "c585_04_g17_with_holder_discard");
plain_test!(plain_c585_05, "c585_05_g17v1_with_holder_node_discard");
plain_test!(plain_c585_06, "c585_06_g17v3_named_with_holder_discard");
plain_test!(plain_c585_07, "c585_07_g17v6_with_holder_node_let_read");
plain_test!(plain_c585_08, "c585_08_g17v7_named_with_holder_whole");
plain_test!(plain_c585_09, "c585_09_w1908e_with_record_value");
plain_test!(plain_c585_10, "c585_10_named_with_node_field_read");
plain_test!(plain_c585_11, "c585_11_named_with_full_holder_discard");
plain_test!(plain_c585_12, "c585_12_with_moves_outer_node");
plain_test!(plain_c585_13, "c585_13_nested_with_node");
plain_test!(plain_c585_14, "c585_14_with_node_to_borrow_and_owned_param");
plain_test!(plain_c585_15, "c585_15_with_let_before_node_tail");
plain_test!(plain_c585_16, "c585_16_with_result_node_let_match");
plain_test!(plain_c585_17, "c585_17_riverflow_with_node_cancel");
plain_test!(plain_c585_18, "c585_18_with_record_node_str");

// ---- heap_: the `--emit-c --debug-heap` build (the base: `not live` lines for every program but c585_04, 05, 07 and 09) ----
macro_rules! heap_test {
    ($t:ident, $p:expr) => {
        #[test]
        fn $t() {
            debug_heap(stringify!($t), $p);
        }
    };
}

heap_test!(heap_c585_01, "c585_01_b1908a_match_with_some");
heap_test!(heap_c585_02, "c585_02_b1908b_with_node_value");
heap_test!(heap_c585_03, "c585_03_b1908c_with_option_let");
heap_test!(heap_c585_04, "c585_04_g17_with_holder_discard");
heap_test!(heap_c585_05, "c585_05_g17v1_with_holder_node_discard");
heap_test!(heap_c585_06, "c585_06_g17v3_named_with_holder_discard");
heap_test!(heap_c585_07, "c585_07_g17v6_with_holder_node_let_read");
heap_test!(heap_c585_08, "c585_08_g17v7_named_with_holder_whole");
heap_test!(heap_c585_09, "c585_09_w1908e_with_record_value");
heap_test!(heap_c585_10, "c585_10_named_with_node_field_read");
heap_test!(heap_c585_11, "c585_11_named_with_full_holder_discard");
heap_test!(heap_c585_12, "c585_12_with_moves_outer_node");
heap_test!(heap_c585_13, "c585_13_nested_with_node");
heap_test!(heap_c585_14, "c585_14_with_node_to_borrow_and_owned_param");
heap_test!(heap_c585_15, "c585_15_with_let_before_node_tail");
heap_test!(heap_c585_16, "c585_16_with_result_node_let_match");
heap_test!(heap_c585_17, "c585_17_riverflow_with_node_cancel");
heap_test!(heap_c585_18, "c585_18_with_record_node_str");

// ---- live_: the live blocks of the loop programs (the base: the live run of leak585_01, 02 and 05 to 09 ends in SIGSEGV or exit 1; leak585_03
// and leak585_04 print 6 and 6, the control's, because their use after free does not move the allocator's count; leak585_09 is run here
// without the variable) ----
macro_rules! live_test {
    ($t:ident, $p:expr) => {
        #[test]
        fn $t() {
            check_live(stringify!($t), $p);
        }
    };
}

live_test!(live_leak585_01, "leak585_01_b1908b_loop");
live_test!(live_leak585_02, "leak585_02_b1908c_loop");
live_test!(live_leak585_03, "leak585_03_g17v1_loop");
live_test!(live_leak585_04, "leak585_04_g17v6_loop");
live_test!(live_leak585_05, "leak585_05_g17v7_loop");
live_test!(live_leak585_06, "leak585_06_c585_10_loop");
live_test!(live_leak585_07, "leak585_07_c585_11_loop");
live_test!(live_leak585_08, "leak585_08_c585_13_loop");
// leak585_09 without the variable: its three `Result` functions all succeed.
live_test!(live_leak585_09, "leak585_09_close_error_loop");

/// g17 (c585_04, F5 (b)): the live blocks at n = 200 and n = 400 are at most the base's; the C stdout is the interpreter's.
#[test]
fn live_c585_04_at_most_the_base() {
    let tag = "live_c585_04_at_most_the_base";
    let (_, small) = live(tag, "c585_04_g17_with_holder_discard", 200, &[]);
    let (_, large) = live(tag, "c585_04_g17_with_holder_discard", 400, &[]);
    eprintln!("c585_04 (g17): n=200 live={small}; n=400 live={large}; the base: {:?}", G17_BASE_LIVE);
    assert!(small <= G17_BASE_LIVE.0 && large <= G17_BASE_LIVE.1, "g17 live blocks above the base's: n=200 {small} (base {}), n=400 {large} (base {})", G17_BASE_LIVE.0, G17_BASE_LIVE.1);
}

// ---- close_: a `with` whose close fails (`CAIMAN_CLOSE_FAIL=Doc`: every close of `Doc` fails, at emit, at run time and in the interpreter);
// each round of leak585_09 calls three functions that return the close error, so main counts 3 * n errors and no value ----
#[test]
fn close_leak585_09() {
    let tag = "close_leak585_09";
    let name = "leak585_09_close_error_loop";
    let cf = [("CAIMAN_CLOSE_FAIL", "Doc")];
    for opt in ["-O0", "-O2"] {
        sanitized(tag, name, opt, &cf);
    }
    let ((out_small, out_large), (small, large), (ctl_small, ctl_large)) = live_pair(tag, name, &cf);
    assert!(out_small.contains("prints: 200 0 600") && out_large.contains("prints: 400 0 1200"), "every close fails: {out_small} {out_large}");
    assert_eq!(small, large, "{name} with CAIMAN_CLOSE_FAIL=Doc: live blocks grew with the iteration count (n=200: {small}, n=400: {large})");
    assert_eq!((small, large), (ctl_small, ctl_large), "{name} with CAIMAN_CLOSE_FAIL=Doc: live blocks differ from the control {CTL} without it");
}

// ---- flow_: a riverflow whose worker holds a `with` node value across a suspension, one worker joined and one cancelled at its `recv` ----
#[test]
fn flow_c585_17() {
    let tag = "flow_c585_17";
    let name = "c585_17_riverflow_with_node_cancel";
    sanitized_both(tag, &[name]);
    let (_, small) = live(tag, name, 200, &[]);
    let (_, large) = live(tag, name, 400, &[]);
    eprintln!("c585_17: n=200 live={small}; n=400 live={large}");
    assert_eq!(small, large, "{name}: live blocks grew with the iteration count (n=200: {small}, n=400: {large})");
}

// ---- pin_: the C of these does not change (a plain record value; `with` programs that yield `Bytes`); they pass on the base and on the head ----
macro_rules! pin_test {
    ($t:ident, $p:expr) => {
        #[test]
        fn $t() {
            sanitized_both(stringify!($t), &[$p]);
        }
    };
}

pin_test!(pin_c585_09, "c585_09_w1908e_with_record_value");
pin_test!(pin_c486_09, "c486_09_with_match");
pin_test!(pin_c486_10, "c486_10_with_if");
pin_test!(pin_c486_11, "c486_11_with_plain");
pin_test!(pin_c486_12, "c486_12_with_nested");
pin_test!(pin_c486_13, "c486_13_with_let_copy");
pin_test!(pin_c486_14, "c486_14_with_arg");
pin_test!(pin_c486_15, "c486_15_with_owned_pin");
pin_test!(pin_c486_16, "c486_16_with_callres");
pin_test!(pin_leak486_03, "leak486_03_with_plain_loop");
pin_test!(pin_leak486_13, "leak486_13_with_close_error_loop");
pin_test!(pin_leak486_21, "leak486_21_control_with");

#[test]
fn b2065_c585_18_with_record_node_str_live_equals_control() {
    let (_, (small, large), (ctl_small, ctl_large)) = live_pair("b2065_18", "c585_18_with_record_node_str", &[]);
    assert_eq!(small, large, "c585_18_with_record_node_str grew: n=200 {small}, n=400 {large}");
    assert_eq!((small, large), (ctl_small, ctl_large), "c585_18_with_record_node_str differs from control {CTL}");
}

#[test]
fn b2065_counted_record_and_resource_with_node_and_runtime_str_are_flat() {
    let src_nonflow = r#"
enum AppError { Refused }
impl Error for AppError { code: "E_IO", retryable: false, personal: false }
resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }
fn mk_doc(n: Int): Result[AppError, Doc] { Ok(Doc { fd: n }) }
unique type N { buf: Bytes, s: Str, next: Option[N] }
fn mkn(i: Int): N { var b = bytes_new(4); bytes_set(b, 1, 7); N { buf: b, s: "n" + int_str(i), next: None } }
struct Tree { s: Str, next: Option[Tree] }
struct MX { n: Tree, s: Str, k: Int }
fn mkmx(i: Int): MX { MX { n: Tree { s: "t" + int_str(i), next: None }, s: "mx" + int_str(i), k: i } }
unique type RS { n: N, s: Str }
fn mkrs(i: Int): RS { RS { n: mkn(i), s: "r" + int_str(i) } }
fn run(n: Int): Result[AppError, Int] {
    var i = 0;
    var s = 0;
    while i < n {
        let r0 = mkrs(i);
        s = s + len(r0.s) + len(r0.n.s);
        let r1 = { with x = mk_doc(1)? { mkrs(i) } };
        s = s + len(r1.s) + len(r1.n.s);
        let mx = mkmx(i);
        s = s + mx.k + len(mx.s) + len(mx.n.s);
        i = i + 1;
    }
    Ok(s)
}
pub fn main() {
    let n = 200;
    match run(n) { Ok(v) => print(v), Err(_) => print(-1) }
}
"#;
    let src_flow_tmpl = r#"
enum AppError { Refused }
impl Error for AppError { code: "E_IO", retryable: false, personal: false }
unique type N { buf: Bytes, s: Str, next: Option[N] }
fn mkn(i: Int): N { var b = bytes_new(4); bytes_set(b, 1, 7); N { buf: b, s: __STR__, next: None } }
resource type NdRes closes AppError { nd: N, on_unwind(self) { discard self.close(); } }
fn worker(ch: Channel[Int], i: Int): Int with Suspend {
    let _hr = NdRes { nd: mkn(i) };
    let v = recv(ch) + len(_hr.nd.s);
    discard _hr.close();
    v
}
pub fn main() with Spawn, Suspend {
    let n = 200;
    var i = 0;
    var s = 0;
    while i < n {
        let ch = channel(1, Block);
        let h = spawn worker(ch, i);
        yield();
        yield();
        cancel(h);
        yield();
        s = s + i;
        i = i + 1;
    }
    print(s);
}
"#;
    let dir = scratch();
    let measure = |tag: &str, body: &str, n: u32| -> (PathBuf, u64) {
        let prog = dir.join(format!("{tag}_{n}.cm"));
        fs::write(&prog, body.replace("let n = 200;", &format!("let n = {n};"))).expect("write");
        let want = interp(&prog, true, &[], tag);
        let exe = build(&prog, "-O2", false, &[], &[("CAIMAN_TRACE", "on")], tag);
        let out = run_out(Command::new(&exe).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1"), tag);
        let _ = fs::remove_file(&exe);
        assert!(out.status.success(), "{tag} n={n}: {}", diag(&out));
        assert_same_stdout(&format!("{tag} n={n}"), &out, &want);
        let stderr = text(&out.stderr);
        let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("stats line");
        let lv: u64 = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("live").parse().expect("u64");
        (prog, lv)
    };
    let (prog200, small) = measure("b2065_nonflow", src_nonflow, 200);
    let (_, large) = measure("b2065_nonflow", src_nonflow, 400);
    eprintln!("b2065_nonflow: n=200 live={small}; n=400 live={large}");
    assert_eq!((small, large), (6, 6), "b2065_nonflow: expected flat 6/6 live, got ({small}, {large})");

    let flow_rt = src_flow_tmpl.replace("__STR__", "\"n\" + int_str(i)");
    let flow_ctl = src_flow_tmpl.replace("__STR__", "\"lit\"");
    let (fprog200, frt_200) = measure("b2065_flow_rt", &flow_rt, 200);
    let (_, fctl_200) = measure("b2065_flow_ctl", &flow_ctl, 200);
    let (_, frt_400) = measure("b2065_flow_rt", &flow_rt, 400);
    let (_, fctl_400) = measure("b2065_flow_ctl", &flow_ctl, 400);
    eprintln!("b2065_flow: rt=({frt_200}, {frt_400}); ctl=({fctl_200}, {fctl_400})");
    assert_eq!((frt_200, frt_400), (fctl_200, fctl_400), "b2065_flow runtime Str leaked vs literal control");

    for (tag, p) in [("b2065_nonflow", &prog200), ("b2065_flow_rt", &fprog200)] {
        for opt in ["-O0", "-O2"] {
            let exe = build(p, opt, true, &[], &[], &format!("{tag}_san_{opt}"));
            let out = run_out(Command::new(&exe).env("ASAN_OPTIONS", "detect_leaks=1"), tag);
            let _ = fs::remove_file(&exe);
            if let Some(l) = first_report(&out) {
                panic!("{tag} {opt}: {l}");
            }
            assert!(out.status.success(), "{tag} {opt}: {}", diag(&out));
        }
    }
}
