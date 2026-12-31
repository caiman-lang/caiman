//! Lane 591 sanitizer, debug-heap and live-block checks (B-2076, BB-1 of the T65 re-assembly review; ruling 118.53): an `Option` or
//! `Result` payload that a block, `if` or `match` took out of a block-local node (`{ mkn(i).o }`: lane 576's normal form names the node
//! and lane 578's D2 takes the payload out) is freed by C when only `==` or `!=` reads it (D1: the comparison frees, right after it
//! compares, every operand that it alone holds, the operands a `borrow` argument frees after its call), and when a `with` body's value is
//! such a payload and the close fails first (D2: `with_block` judges that value owned, so `with_close` frees it before `with_err`
//! leaves). The base C left one block a round: 206 and 406 live blocks at n = 200 and n = 400 against the controls' 6 and 6, with no
//! sanitizer, debug-heap or `-Werror` report; the hand-named twins (`{ let x = mkn(i); x.o }`) leaked the same.
//!
//! The families (a cargo filter selects exactly one: no test name contains another family's prefix):
//! - `san_c591_NN` (01 to 26): the C of `tests/programs/c591_NN_*.cm` at `-O0` and `-O2` with `-DRT_FRAME_POISON -fsanitize=undefined,address
//!   -fno-sanitize-recover=all -Wall -Werror`, run with `ASAN_OPTIONS=detect_leaks=1`: no report, the interpreter's stdout, exit 0. The
//!   `with` programs (09 to 14) run both without and with `CAIMAN_CLOSE_FAIL=Doc` (every close of `Doc` fails: at emit, at run time and
//!   in the interpreter).
//! - `heap_c591_NN` (01 to 26): `--emit-c --debug-heap` built at `-O0`: no `not live` line, exit 0, the interpreter's stdout; the `with`
//!   programs without and with the hook.
//! - `live_c591_NN`: the live blocks at exit (`CAIMAN_STATS=1`, the leak_486.rs method: `CAIMAN_TRACE=on` at emit and run time, gcc
//!   `-O2`) at n = 200 and n = 400, the C stdout equal to the interpreter's at the same n. 01 to 08 (the default-environment five and
//!   their three twins) and 22 to 25: equal at the two counts, and 01 to 08 equal to the control `c591_p1`'s. 09 to 21 (the `with`
//!   forms without the hook and T65's HEAD-FIX programs): at most the base's at both counts (`BASE_LIVE`). 26 (B-2062's form, D3) is
//!   recorded, not judged.
//! - `close_c591_NN` (09 to 14): the live blocks under `CAIMAN_CLOSE_FAIL=Doc` at n = 200 and n = 400, equal to each other and to the
//!   control `c591_p3`'s under the hook.
//! - `pin_c591_pN` (p1 to p5): programs whose C does not change (a comparison or `with` whose operands or value own no buffer): the
//!   sanitizer runs are clean on the base and on the head (the `with` pins also under the hook). The byte identity of their `--emit-c`
//!   output on the two binaries is the lane's `cmp` (lanes/done/591-HANDOFF.md).
//!
//! Every failure message starts with the first report line (sanitizer, `not live`, glibc abort) or says how the run ended.
//! Generated files go to `scratch/leak_591/` (git-ignored); the test name is in every file name.

use std::collections::HashMap;
use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Mutex, OnceLock};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
/// The count line of every c591 program (DECISIONS 117.54: a small default, the large counts set here).
const COUNT_LINE: &str = "let n = 5;";
/// The control of the default environment (`{ mkn(i).next } == None`: an `Option` of a node, released by its count) and the control
/// under the hook (`{ with d = mk(i)? { mkn(i).next } } is None`).
const CTL: &str = "c591_p1_t76f_next_field_eq_none";
const CTL_HOOK: &str = "c591_p3_m22n_next_field";
const HOOK: [(&str, &str); 1] = [("CAIMAN_CLOSE_FAIL", "Doc")];
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];
/// Report lines of a plain build or a debug-heap build: a glibc abort, a `not live` line.
const ABORTS: [&str; 7] = ["not live", "double free", "free():", "corrupted", "malloc():", "munmap_chunk", "invalid pointer"];
const SAN_FLAGS: [&str; 6] = ["-g", "-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-fno-sanitize-recover=all", "-Wall", "-Werror"];
/// Lane 591 step 1: the live blocks at n = 200 and n = 400 on the base release binary (BASE 914943d8, sha256 prefix 2173df1889a1),
/// without the hook, of the `with` forms (09 to 14) and T65's HEAD-FIX programs (15 to 21). The head keeps at most these.
const BASE_LIVE: [(&str, u64, u64); 13] = [
    ("c591_09_b22_with_body_temp_node_option_tail", 6, 6),
    ("c591_10_m22_with_body_node_temp_option_tail_close_error", 6, 6),
    ("c591_11_m22i_if_arm", 6, 6),
    ("c591_12_m24_with_body_node_temp_result_tail", 6, 6),
    ("c591_13_m22t_named_twin", 6, 6),
    ("c591_14_b21_with_body_node_takeout_block_local", 6, 6),
    ("c591_15_c03_temp_holder_node_on_path_tag", 6, 6),
    ("c591_16_c04_temp_holder_node_on_path_result_eq", 406, 806),
    ("c591_17_c05_temp_holder_node_on_path_if_arm", 6, 6),
    ("c591_18_c06_temp_holder_node_on_path_match_arm", 6, 6),
    ("c591_19_c11_node_eq_some_compare_leak", 406, 806),
    ("c591_20_a07_block_node_result_of_temp_tag", 6, 6),
    ("c591_21_w58_fa_t04_node_block_temp_option_tag", 6, 6),
];

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_591");
    fs::create_dir_all(&dir).expect("create scratch/leak_591");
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

/// The environment's name in file names and messages.
fn env_tag(env: &[(&str, &str)]) -> &'static str {
    if env.is_empty() {
        "dflt"
    } else {
        "hook"
    }
}

/// Writes the program `src` with its count line set to `n` (`None`: as it is) to `scratch/leak_591/<tag>__<name>[_<n>].cm`.
fn write_prog(src: &Path, tag: &str, name: &str, n: Option<u32>) -> PathBuf {
    let text = fs::read_to_string(src).expect("read the program");
    let (file, body) = match n {
        None => (format!("{tag}__{name}.cm"), text),
        Some(n) => {
            assert!(text.contains(COUNT_LINE), "{} has no count line `{COUNT_LINE}`", src.display());
            (format!("{tag}__{name}_{n}.cm"), text.replace(COUNT_LINE, &format!("let n = {n};")))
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
    let et = env_tag(env);
    let prog = write_prog(&program(name), &format!("{tag}_{et}"), name, None);
    let want = interp(&prog, false, env, name);
    let exe = build(&prog, opt, true, &[], env, &format!("san{}", opt.trim_start_matches('-')));
    let out = run_out(Command::new(&exe).envs(env.iter().copied()).env("ASAN_OPTIONS", "detect_leaks=1"), "run the sanitizer build");
    let _ = fs::remove_file(&exe);
    if let Some(l) = first_report(&out) {
        panic!("{name} {opt} ({et}): {l}");
    }
    assert_same_stdout(&format!("{name} {opt} ({et})"), &out, &want);
    assert!(out.status.success(), "{name} {opt} ({et}): {}", diag(&out));
}

/// The sanitizer runs of `name` at -O0 and -O2, without the hook and, for a `with` program, with it.
fn sanitized_all(tag: &str, name: &str, hook: bool) {
    for opt in ["-O0", "-O2"] {
        sanitized(tag, name, opt, &[]);
        if hook {
            sanitized(tag, name, opt, &HOOK);
        }
    }
}

/// The `--emit-c --debug-heap` build at -O0: no `not live` line, exit 0, the interpreter's stdout. `env` as for `sanitized`.
fn debug_heap(tag: &str, name: &str, env: &[(&str, &str)]) {
    let et = env_tag(env);
    let ptag = format!("{tag}_{et}");
    let prog = write_prog(&program(name), &ptag, name, None);
    let want = interp(&prog, false, env, name);
    let exe = build(&prog, "-O0", false, &["--debug-heap"], env, "dh");
    let dir = scratch();
    let dump = dir.join(format!("{ptag}__{name}.dump.jsonl"));
    let report = dir.join(format!("{ptag}__{name}.report.json"));
    let out = run_out(
        Command::new(&exe).current_dir(&dir).envs(env.iter().copied()).env("CAIMAN_HEAP_DUMP", &dump).env("CAIMAN_ALLOC_REPORT", &report),
        "run the debug-heap build",
    );
    let _ = fs::remove_file(&exe);
    let _ = fs::remove_file(&dump);
    let _ = fs::remove_file(&report);
    if let Some(l) = first_report(&out) {
        panic!("{name} debug heap ({et}): {l}");
    }
    assert_same_stdout(&format!("{name} debug heap ({et})"), &out, &want);
    assert!(out.status.success(), "{name} debug heap ({et}): {}", diag(&out));
}

fn heap_all(tag: &str, name: &str, hook: bool) {
    debug_heap(tag, name, &[]);
    if hook {
        debug_heap(tag, name, &HOOK);
    }
}

/// The live blocks at exit of `name` at count `n` (leak_486.rs `run_env`): `CAIMAN_TRACE=on` at emit and run time, `gcc -O2`, `CAIMAN_STATS=1`.
/// The C stdout must be the interpreter's at the same `n` with the trace on. Returns the C stdout and the live blocks.
fn live(tag: &str, name: &str, n: u32, env: &[(&str, &str)]) -> (String, u64) {
    let prog = write_prog(&program(name), &format!("{tag}_{}", env_tag(env)), name, Some(n));
    let want = interp(&prog, true, env, name);
    let mut traced = env.to_vec();
    traced.push(("CAIMAN_TRACE", "on"));
    let exe = build(&prog, "-O2", false, &[], &traced, "live");
    let out = run_out(Command::new(&exe).envs(traced.iter().copied()).env("CAIMAN_STATS", "1"), "run the live build");
    let _ = fs::remove_file(&exe);
    assert!(out.status.success(), "{name} at n={n} ({}): the run failed: {}", env_tag(env), diag(&out));
    assert_same_stdout(&format!("{name} at n={n} ({})", env_tag(env)), &out, &want);
    let stderr = text(&out.stderr);
    let line = stderr.lines().find(|l| l.starts_with("stats:")).unwrap_or_else(|| panic!("{name} at n={n}: no stats line"));
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    (text(&out.stdout), live.parse().expect("live is a number"))
}

/// The live blocks of `name` at n = 200 and n = 400; the two runs must differ in their stdout (they ran with the new count).
fn live_both(tag: &str, name: &str, env: &[(&str, &str)]) -> (u64, u64) {
    let (out_small, small) = live(tag, name, 200, env);
    let (out_large, large) = live(tag, name, 400, env);
    assert_ne!(out_small, out_large, "{name}: the two runs must differ in their count (the program ran with the new count)");
    eprintln!("{name} ({}): n=200 live={small}; n=400 live={large}", env_tag(env));
    (small, large)
}

/// The control's live blocks at the two counts, measured once per test binary run (`CTL` without the hook, `CTL_HOOK` with it). The
/// lock is held while the control runs, so the tests that ask at once wait for one build instead of racing on its files.
fn control(hook: bool) -> (u64, u64) {
    static CACHE: OnceLock<Mutex<HashMap<bool, (u64, u64)>>> = OnceLock::new();
    let mut cache = CACHE.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(|e| e.into_inner());
    if let Some(v) = cache.get(&hook).copied() {
        return v;
    }
    let (name, env): (&str, &[(&str, &str)]) = if hook { (CTL_HOOK, &HOOK) } else { (CTL, &[]) };
    let v = live_both("control", name, env);
    cache.insert(hook, v);
    v
}

/// The live blocks of a loop program: equal at the two counts and equal to the control's (`CTL`, or `CTL_HOOK` under the hook).
fn check_live(tag: &str, name: &str, env: &[(&str, &str)]) {
    let (small, large) = live_both(tag, name, env);
    let ctl = control(!env.is_empty());
    let which = if env.is_empty() { CTL } else { CTL_HOOK };
    eprintln!("{name} ({}): control {which}: n=200 live={}; n=400 live={}", env_tag(env), ctl.0, ctl.1);
    assert_eq!(small, large, "{name} ({}): live blocks grew with the iteration count (n=200: {small}, n=400: {large})", env_tag(env));
    assert_eq!((small, large), ctl, "{name} ({}): live blocks differ from the control {which}", env_tag(env));
}

/// The live blocks of a loop program equal at the two counts (no control).
fn check_flat(tag: &str, name: &str) {
    let (small, large) = live_both(tag, name, &[]);
    assert_eq!(small, large, "{name}: live blocks grew with the iteration count (n=200: {small}, n=400: {large})");
}

/// The live blocks of `name` without the hook at most the base's at both counts (`BASE_LIVE`).
fn check_at_most_base(tag: &str, name: &str) {
    let (b_small, b_large) = BASE_LIVE.iter().find(|(n, _, _)| *n == name).map(|(_, s, l)| (*s, *l)).unwrap_or_else(|| panic!("{name} has no base row"));
    let (small, large) = live_both(tag, name, &[]);
    eprintln!("{name}: the base: n=200 live={b_small}; n=400 live={b_large}");
    assert!(small <= b_small && large <= b_large, "{name}: live blocks above the base's: n=200 {small} (base {b_small}), n=400 {large} (base {b_large})");
}

// ---- san_: the sanitizer runs of every c591 program (the base: no report; the leak is in live blocks only) ----
macro_rules! san {
    ($t:ident, $p:expr) => {
        #[test]
        fn $t() {
            sanitized_all(stringify!($t), $p, false);
        }
    };
    ($t:ident, $p:expr, hook) => {
        #[test]
        fn $t() {
            sanitized_all(stringify!($t), $p, true);
        }
    };
}

san!(san_c591_01, "c591_01_t76_node_tail_opt_eq_none");
san!(san_c591_02, "c591_02_t76b_ne_none");
san!(san_c591_03, "c591_03_t76d_if_arm_eq_none");
san!(san_c591_04, "c591_04_t76e_match_arm_eq_none");
san!(san_c591_05, "c591_05_m76_min_node_block_option_eq_none");
san!(san_c591_06, "c591_06_t76t_named_twin");
san!(san_c591_07, "c591_07_m76_min_t_named_twin");
san!(san_c591_08, "c591_08_c11t_named_twin_node_eq_some");
san!(san_c591_09, "c591_09_b22_with_body_temp_node_option_tail", hook);
san!(san_c591_10, "c591_10_m22_with_body_node_temp_option_tail_close_error", hook);
san!(san_c591_11, "c591_11_m22i_if_arm", hook);
san!(san_c591_12, "c591_12_m24_with_body_node_temp_result_tail", hook);
san!(san_c591_13, "c591_13_m22t_named_twin", hook);
san!(san_c591_14, "c591_14_b21_with_body_node_takeout_block_local", hook);
san!(san_c591_15, "c591_15_c03_temp_holder_node_on_path_tag");
san!(san_c591_16, "c591_16_c04_temp_holder_node_on_path_result_eq");
san!(san_c591_17, "c591_17_c05_temp_holder_node_on_path_if_arm");
san!(san_c591_18, "c591_18_c06_temp_holder_node_on_path_match_arm");
san!(san_c591_19, "c591_19_c11_node_eq_some_compare_leak");
san!(san_c591_20, "c591_20_a07_block_node_result_of_temp_tag");
san!(san_c591_21, "c591_21_w58_fa_t04_node_block_temp_option_tag");
san!(san_c591_22, "c591_22_c11u_unwrapped_node_eq_some");
san!(san_c591_23, "c591_23_c11v_named_compared_value");
san!(san_c591_24, "c591_24_ne_result_if_arm_right");
san!(san_c591_25, "c591_25_riverflow_compare_cancel");
san!(san_c591_26, "c591_26_holder_result_field_eq_ok");

// ---- heap_: the `--emit-c --debug-heap` build at -O0 (the base: no `not live` line) ----
macro_rules! heap_test {
    ($t:ident, $p:expr) => {
        #[test]
        fn $t() {
            heap_all(stringify!($t), $p, false);
        }
    };
    ($t:ident, $p:expr, hook) => {
        #[test]
        fn $t() {
            heap_all(stringify!($t), $p, true);
        }
    };
}

heap_test!(heap_c591_01, "c591_01_t76_node_tail_opt_eq_none");
heap_test!(heap_c591_02, "c591_02_t76b_ne_none");
heap_test!(heap_c591_03, "c591_03_t76d_if_arm_eq_none");
heap_test!(heap_c591_04, "c591_04_t76e_match_arm_eq_none");
heap_test!(heap_c591_05, "c591_05_m76_min_node_block_option_eq_none");
heap_test!(heap_c591_06, "c591_06_t76t_named_twin");
heap_test!(heap_c591_07, "c591_07_m76_min_t_named_twin");
heap_test!(heap_c591_08, "c591_08_c11t_named_twin_node_eq_some");
heap_test!(heap_c591_09, "c591_09_b22_with_body_temp_node_option_tail", hook);
heap_test!(heap_c591_10, "c591_10_m22_with_body_node_temp_option_tail_close_error", hook);
heap_test!(heap_c591_11, "c591_11_m22i_if_arm", hook);
heap_test!(heap_c591_12, "c591_12_m24_with_body_node_temp_result_tail", hook);
heap_test!(heap_c591_13, "c591_13_m22t_named_twin", hook);
heap_test!(heap_c591_14, "c591_14_b21_with_body_node_takeout_block_local", hook);
heap_test!(heap_c591_15, "c591_15_c03_temp_holder_node_on_path_tag");
heap_test!(heap_c591_16, "c591_16_c04_temp_holder_node_on_path_result_eq");
heap_test!(heap_c591_17, "c591_17_c05_temp_holder_node_on_path_if_arm");
heap_test!(heap_c591_18, "c591_18_c06_temp_holder_node_on_path_match_arm");
heap_test!(heap_c591_19, "c591_19_c11_node_eq_some_compare_leak");
heap_test!(heap_c591_20, "c591_20_a07_block_node_result_of_temp_tag");
heap_test!(heap_c591_21, "c591_21_w58_fa_t04_node_block_temp_option_tag");
heap_test!(heap_c591_22, "c591_22_c11u_unwrapped_node_eq_some");
heap_test!(heap_c591_23, "c591_23_c11v_named_compared_value");
heap_test!(heap_c591_24, "c591_24_ne_result_if_arm_right");
heap_test!(heap_c591_25, "c591_25_riverflow_compare_cancel");
heap_test!(heap_c591_26, "c591_26_holder_result_field_eq_ok");

// ---- live_: the live blocks without the hook (the base: 01 to 08 grow a block or two a round, F2's numbers) ----
macro_rules! live_test {
    ($t:ident, $p:expr, ctl) => {
        #[test]
        fn $t() {
            check_live(stringify!($t), $p, &[]);
        }
    };
    ($t:ident, $p:expr, base) => {
        #[test]
        fn $t() {
            check_at_most_base(stringify!($t), $p);
        }
    };
    ($t:ident, $p:expr, flat) => {
        #[test]
        fn $t() {
            check_flat(stringify!($t), $p);
        }
    };
}

live_test!(live_c591_01, "c591_01_t76_node_tail_opt_eq_none", ctl);
live_test!(live_c591_02, "c591_02_t76b_ne_none", ctl);
live_test!(live_c591_03, "c591_03_t76d_if_arm_eq_none", ctl);
live_test!(live_c591_04, "c591_04_t76e_match_arm_eq_none", ctl);
live_test!(live_c591_05, "c591_05_m76_min_node_block_option_eq_none", ctl);
live_test!(live_c591_06, "c591_06_t76t_named_twin", ctl);
live_test!(live_c591_07, "c591_07_m76_min_t_named_twin", ctl);
live_test!(live_c591_08, "c591_08_c11t_named_twin_node_eq_some", ctl);
live_test!(live_c591_09, "c591_09_b22_with_body_temp_node_option_tail", base);
live_test!(live_c591_10, "c591_10_m22_with_body_node_temp_option_tail_close_error", base);
live_test!(live_c591_11, "c591_11_m22i_if_arm", base);
live_test!(live_c591_12, "c591_12_m24_with_body_node_temp_result_tail", base);
live_test!(live_c591_13, "c591_13_m22t_named_twin", base);
live_test!(live_c591_14, "c591_14_b21_with_body_node_takeout_block_local", base);
live_test!(live_c591_15, "c591_15_c03_temp_holder_node_on_path_tag", base);
live_test!(live_c591_16, "c591_16_c04_temp_holder_node_on_path_result_eq", base);
live_test!(live_c591_17, "c591_17_c05_temp_holder_node_on_path_if_arm", base);
live_test!(live_c591_18, "c591_18_c06_temp_holder_node_on_path_match_arm", base);
live_test!(live_c591_19, "c591_19_c11_node_eq_some_compare_leak", base);
live_test!(live_c591_20, "c591_20_a07_block_node_result_of_temp_tag", base);
live_test!(live_c591_21, "c591_21_w58_fa_t04_node_block_temp_option_tag", base);
live_test!(live_c591_22, "c591_22_c11u_unwrapped_node_eq_some", flat);
live_test!(live_c591_23, "c591_23_c11v_named_compared_value", flat);
live_test!(live_c591_24, "c591_24_ne_result_if_arm_right", flat);
live_test!(live_c591_25, "c591_25_riverflow_compare_cancel", flat);

/// c591_26 (B-2062's form, `mkh(i).r == Ok(bytes_new(5))`; D3): the live blocks are recorded here, not judged (B-2062 stays open
/// unless they are equal at the two counts); the C stdout is the interpreter's at both counts.
#[test]
fn live_c591_26_recorded() {
    let tag = "live_c591_26_recorded";
    let name = "c591_26_holder_result_field_eq_ok";
    let (small, large) = live_both(tag, name, &[]);
    eprintln!("{name} (B-2062's form, recorded): n=200 live={small}; n=400 live={large}; {}", if small == large { "equal" } else { "growing" });
}

// ---- close_: the `with` forms under `CAIMAN_CLOSE_FAIL=Doc` (every close of `Doc` fails: at emit, at run time and in the interpreter;
// the base: 206 and 406, or 203 and 403 for the `if` arm, against the control's 6 and 6) ----
macro_rules! close_test {
    ($t:ident, $p:expr) => {
        #[test]
        fn $t() {
            check_live(stringify!($t), $p, &HOOK);
        }
    };
}

close_test!(close_c591_09, "c591_09_b22_with_body_temp_node_option_tail");
close_test!(close_c591_10, "c591_10_m22_with_body_node_temp_option_tail_close_error");
close_test!(close_c591_11, "c591_11_m22i_if_arm");
close_test!(close_c591_12, "c591_12_m24_with_body_node_temp_result_tail");
close_test!(close_c591_13, "c591_13_m22t_named_twin");
close_test!(close_c591_14, "c591_14_b21_with_body_node_takeout_block_local");

// ---- pin_: the C of these does not change (operands or a `with` value that own no buffer); clean on the base and on the head ----
macro_rules! pin_test {
    ($t:ident, $p:expr) => {
        #[test]
        fn $t() {
            sanitized_all(stringify!($t), $p, false);
        }
    };
    ($t:ident, $p:expr, hook) => {
        #[test]
        fn $t() {
            sanitized_all(stringify!($t), $p, true);
        }
    };
}

pin_test!(pin_c591_p1, "c591_p1_t76f_next_field_eq_none");
pin_test!(pin_c591_p2, "c591_p2_t76g_unwrapped_eq_none");
pin_test!(pin_c591_p3, "c591_p3_m22n_next_field", hook);
pin_test!(pin_c591_p4, "c591_p4_m23_with_value_option_bytes_literal", hook);
pin_test!(pin_c591_p5, "c591_p5_m25_with_value_bytes_moved_out_of_named_node", hook);

#[test]
fn b2094_vec_pop_str_eq_some_is_flat() {
    let src = r#"
pub fn main() {
    let n = 200;
    var i = 0;
    var hits = 0;
    while i < n {
        var v: Vec[Str] = vec_new();
        vec_push(v, "x" + int_str(i));
        if vec_pop(v) == Some("xyz") {
            hits = hits + 1;
        }
        i = i + 1;
    }
    print(hits);
}
"#;
    let dir = scratch();
    let measure = |n: u32| -> (PathBuf, PathBuf, String, u64) {
        let prog = dir.join(format!("b2094_vec_pop_{n}.cm"));
        fs::write(&prog, src.replace("let n = 200;", &format!("let n = {n};"))).expect("write");
        let want_out = run_out(Command::new(BIN).env("CAIMAN_TRACE", "on").arg(&prog), "interp");
        assert!(want_out.status.success(), "interp n={n}: {}", diag(&want_out));
        let want = text(&want_out.stdout);
        let c = dir.join(format!("b2094_vec_pop_{n}.c"));
        let e = run_out(Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c), "emit");
        assert!(e.status.success(), "emit n={n}: {}", diag(&e));
        let exe = dir.join(format!("b2094_vec_pop_{n}"));
        let cc = run_out(Command::new("cc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&exe).arg(&c).arg("-lm"), "cc");
        assert!(cc.status.success(), "cc n={n}: {}", diag(&cc));
        let out = run_out(Command::new(&exe).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1"), "run");
        let _ = fs::remove_file(&exe);
        assert!(out.status.success(), "run n={n}: {}", diag(&out));
        assert_eq!(text(&out.stdout), want);
        let stderr = text(&out.stderr);
        let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("stats line");
        let lv: u64 = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("live").parse().expect("u64");
        (prog, c, want, lv)
    };
    let (_, c200, want, small) = measure(200);
    let (_, _, _, large) = measure(400);
    eprintln!("b2094_vec_pop: n=200 live={small}; n=400 live={large}");
    assert_eq!((small, large), (6, 6), "b2094_vec_pop: expected flat 6/6 live, got ({small}, {large})");
    for opt in ["-O0", "-O2"] {
        let exe = dir.join(format!("b2094_vec_pop_san_{opt}"));
        let mut flags = vec![opt];
        flags.extend(SAN_FLAGS);
        let cc = run_out(Command::new("cc").args(&flags).arg("-o").arg(&exe).arg(&c200).arg("-lm"), "cc san");
        assert!(cc.status.success(), "cc san {opt}: {}", diag(&cc));
        let out = run_out(Command::new(&exe).env("CAIMAN_TRACE", "on").env("ASAN_OPTIONS", "detect_leaks=1"), "run san");
        let _ = fs::remove_file(&exe);
        if let Some(l) = first_report(&out) {
            panic!("b2094_vec_pop {opt}: {l}");
        }
        assert!(out.status.success(), "b2094_vec_pop {opt}: {}", diag(&out));
        assert_eq!(text(&out.stdout), want);
    }
}

#[test]
fn b2094_vec_str_counted_holder_edge_cases_are_flat() {
    let src = r#"
enum AppError { Bad }
impl Error for AppError { code: "E_BAD", retryable: false, personal: false }
unique type RecV { v: Vec[Str] }
fn mkv(i: Int): Vec[Str] { [int_str(i) + "m0", int_str(i) + "m1"] }
fn id_vec_ret(v: borrow Vec[Str]): borrow[v] Vec[Str] { return v; }
fn id_vec_impl(v: borrow Vec[Str]): borrow[v] Vec[Str] { v }
fn mkr(i: Int): Result[AppError, Vec[Str]] { if i % 2 == 0 { Ok(["r" + int_str(i)]) } else { Err(AppError::Bad) } }
fn mko(i: Int): Option[Vec[Str]] { if i % 2 == 0 { Some(["o" + int_str(i)]) } else { None } }
pub fn main() {
    let n = 200;
    var i = 0;
    var t = 0;
    while i < n {
        var v: Vec[Str] = vec_new();
        vec_push(v, int_str(i) + "a");
        vec_push(v, int_str(i) + "b");
        v[1] = v[0];
        v[0] = v[0] + "!";
        t = t + len(v[0]) + len(v[1]);
        for idx in 0..vec_len(v) {
            t = t + len(v[idx]);
        }
        vec_push(v, int_str(i) + "c");
        let sl = slice(v, 1, 2);
        t = t + vec_len(sl);
        discard vec_pop(v);
        vec_clear(v);
        let z = vec_fill(0, int_str(i) + "z");
        let f3 = vec_fill(3, int_str(i) + "f");
        t = t + vec_len(z) + vec_len(f3) + len(mkv(i)[1]);
        let rv = RecV { v: [int_str(i) + "rv"] };
        t = t + vec_len(rv.v);
        t = t + match mkr(i) { Ok(xs) => vec_len(xs), Err(_) => 0 };
        t = t + match mko(i) { Some(xs) => vec_len(xs), None => 0 };
        let bv: Vec[Str] = [int_str(i) + "b1", int_str(i) + "b2"];
        let bw1 = id_vec_ret(bv);
        let bw2 = id_vec_impl(bv);
        t = t + len(bw1[0] + "!") + len(bw2[1] + "!") + len(bv[0] + "!");
        i = i + 1;
    }
    print(t);
}
"#;
    let dir = scratch();
    let measure = |n: u32| -> (PathBuf, PathBuf, String, u64) {
        let prog = dir.join(format!("b2094_edges_{n}.cm"));
        fs::write(&prog, src.replace("let n = 200;", &format!("let n = {n};"))).expect("write");
        let want_out = run_out(Command::new(BIN).env("CAIMAN_TRACE", "on").arg(&prog), "interp");
        assert!(want_out.status.success(), "interp n={n}: {}", diag(&want_out));
        let want = text(&want_out.stdout);
        let c = dir.join(format!("b2094_edges_{n}.c"));
        let e = run_out(Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c), "emit");
        assert!(e.status.success(), "emit n={n}: {}", diag(&e));
        let exe = dir.join(format!("b2094_edges_{n}"));
        let cc = run_out(Command::new("cc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&exe).arg(&c).arg("-lm"), "cc");
        assert!(cc.status.success(), "cc n={n}: {}", diag(&cc));
        let out = run_out(Command::new(&exe).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1"), "run");
        let _ = fs::remove_file(&exe);
        assert!(out.status.success(), "run n={n}: {}", diag(&out));
        assert_eq!(text(&out.stdout), want);
        let stderr = text(&out.stderr);
        let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("stats line");
        let lv: u64 = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("live").parse().expect("u64");
        (prog, c, want, lv)
    };
    let (_, c200, want, small) = measure(200);
    let (_, _, _, large) = measure(400);
    eprintln!("b2094_edges: n=200 live={small}; n=400 live={large}");
    assert_eq!((small, large), (6, 6), "b2094_edges: expected flat 6/6 live, got ({small}, {large})");
    for opt in ["-O0", "-O2"] {
        let exe = dir.join(format!("b2094_edges_san_{opt}"));
        let mut flags = vec![opt];
        flags.extend(SAN_FLAGS);
        let cc = run_out(Command::new("cc").args(&flags).arg("-o").arg(&exe).arg(&c200).arg("-lm"), "cc san");
        assert!(cc.status.success(), "cc san {opt}: {}", diag(&cc));
        let out = run_out(Command::new(&exe).env("CAIMAN_TRACE", "on").env("ASAN_OPTIONS", "detect_leaks=1"), "run san");
        let _ = fs::remove_file(&exe);
        if let Some(l) = first_report(&out) {
            panic!("b2094_edges {opt}: {l}");
        }
        assert!(out.status.success(), "b2094_edges {opt}: {}", diag(&out));
        assert_eq!(text(&out.stdout), want);
    }
}
