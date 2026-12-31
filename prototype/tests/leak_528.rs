//! Lane 528 leak, sanitizer and profile checks (BACKLOG B-473, B-1260's note; DECISIONS 117.528): the C runtime frees the three channel
//! tables (`rt_chans`, `rt_cfree`, `rt_dead_tab`) at exit when no channel record is left, so a test unit whose channels are all freed
//! measures live 0 and a program leaves its channel-free twin's live blocks. A program that still holds a channel at exit keeps its
//! tables and today's numbers.
//!
//! - `unit_*`: each unit of `tests/leak_528/units_t.cm` whose channels are all freed measures live 0 under
//!   `caiman-proto test --engine c --leaks` (the runner's own C build); before the lane each left 3 blocks (the tables).
//! - `pin_*`: the two units that hold a channel at exit keep their count (6 and 4), on the base and on the head.
//! - `live_*`: each loop program `tests/programs/leak528_*.cm` at n=200 and n=400, run with `CAIMAN_STATS=1`: its live blocks at exit
//!   are equal for the two counts and equal to its channel-free twin's.
//! - `san_*`: every `leak528_*` and `c528_*` program built with `-fsanitize=address,undefined` at `-O0` and `-O2`, run with leak
//!   detection: no report, and the interpreter's stdout and exit status.
//! - `prof_*`: a profile build that ends in a deadlock still writes its profile: the final write is the one exit-time reader of the
//!   tables, so the release runs after it (D1; a release first reads a freed table there: SIGSEGV at -O2, a UBSan report at -O0, no file).
//!
//! The helpers are copies of those of leaks_baseline.rs, leak_485.rs and profile_block.rs (a test target cannot import another).
//! Generated files go to `scratch/leak_528/` (git-ignored).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const REPORTS: [&str; 4] = ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"];
const UNITS: &str = "tests/leak_528/units_t.cm";

fn repo_prototype() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch() -> PathBuf {
    let dir = repo_prototype().join("../scratch/leak_528");
    fs::create_dir_all(&dir).expect("create scratch/leak_528");
    dir
}

fn program(name: &str) -> PathBuf {
    repo_prototype().join("tests/programs").join(format!("{name}.cm"))
}

/// Every `leak528_*` or `c528_*` program, sorted.
fn programs(prefix: &str) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(repo_prototype().join("tests/programs"))
        .expect("read tests/programs")
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().to_str().map(|s| s.to_string()))
        .filter(|f| f.starts_with(prefix) && f.ends_with(".cm"))
        .map(|f| f.trim_end_matches(".cm").to_string())
        .collect();
    v.sort();
    v
}

// ---- units and pins -------------------------------------------------------------------------------------------------

/// What the runner measured for one unit: its verdict and its live blocks (None when the unit did not finish).
#[derive(Clone, Debug)]
struct Measured {
    verdict: String,
    live: Option<u64>,
}

fn string_field(line: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\":\"");
    let at = line.find(&pat)? + pat.len();
    Some(line[at..].split('"').next()?.to_string())
}

/// One `caiman-proto test tests/leak_528/units_t.cm --engine c --leaks --json` run, shared by every `unit_` and `pin_` test:
/// unit name to its measure.
fn units() -> &'static BTreeMap<String, Measured> {
    static RUN: OnceLock<BTreeMap<String, Measured>> = OnceLock::new();
    RUN.get_or_init(|| {
        let out = Command::new(BIN)
            .current_dir(repo_prototype())
            .args(["test", UNITS, "--engine", "c", "--leaks", "--json", "--timeout-ms", "20000"])
            .output()
            .expect("run caiman-proto test");
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        let mut m = BTreeMap::new();
        for l in text.lines().filter(|l| l.contains("\"engine\":\"c\"")) {
            let name = string_field(l, "name").expect("a unit name");
            let verdict = string_field(l, "verdict").unwrap_or_default();
            let live = l.split("\"live\":").nth(1).and_then(|r| r.split([',', '}']).next()).and_then(|v| v.parse().ok());
            m.insert(name, Measured { verdict, live });
        }
        assert!(m.len() >= 9, "expected at least 9 units in {UNITS}, found {}: {}", m.len(), String::from_utf8_lossy(&out.stderr));
        m
    })
}

fn unit_is_live_zero(name: &str) {
    let m = units().get(name).unwrap_or_else(|| panic!("no unit named {name:?} in {UNITS}"));
    eprintln!("{name}: verdict {} live {:?}", m.verdict, m.live);
    assert_eq!(m.live, Some(0), "{name}: the unit's channels are all freed, so no block may be live at its end (the tables included)");
    assert_eq!(m.verdict, "pass", "{name}: a unit at live 0 passes `--leaks`");
}

fn pin_is(name: &str, live: u64) {
    let m = units().get(name).unwrap_or_else(|| panic!("no unit named {name:?} in {UNITS}"));
    eprintln!("{name}: verdict {} live {:?}", m.verdict, m.live);
    assert_eq!(m.live, Some(live), "{name}: the unit holds a channel at exit, so its tables stay and its count does not move");
}

#[test]
fn unit_a_worker_makes_one_channel() {
    unit_is_live_zero("a worker makes one channel, sends, receives and finishes");
}

#[test]
fn unit_a_worker_makes_two_channels() {
    unit_is_live_zero("a worker makes two channels");
}

#[test]
fn unit_a_worker_makes_nine_channels() {
    unit_is_live_zero("a worker makes nine channels (the slot tables grow)");
}

#[test]
fn unit_a_worker_makes_seventeen_channels() {
    unit_is_live_zero("a worker makes seventeen channels (the tombstone table grows)");
}

#[test]
fn unit_two_workers_in_sequence() {
    unit_is_live_zero("two workers in sequence");
}

#[test]
fn unit_a_worker_cancelled_while_its_channel_holds_a_value() {
    unit_is_live_zero("a worker cancelled while its own channel holds a value");
}

#[test]
fn unit_a_wrapper_sent_and_received_inside_a_worker() {
    unit_is_live_zero("a wrapper sent on a channel and received inside a worker");
}

#[test]
fn pin_a_riverflow_blocked_in_recv_on_the_units_channel() {
    // The two tables, the record, the ring buffer, and the blocked receiver's frame and record: 6 on the base and the head.
    pin_is("pin: a riverflow blocked in recv on the unit's channel when the unit ends", 6);
}

#[test]
fn pin_a_channel_kept_in_a_struct_field() {
    // B-473: the channel kept in a struct field is counted and freed at unit end (`live == 0`).
    pin_is("pin: a channel kept in a struct field", 0);
}

// ---- programs: live blocks against a channel-free twin ------------------------------------------------------------------

/// Builds the C of `src` with its loop count set to `n` (when `n` is Some), runs it with `CAIMAN_STATS=1`; returns its stdout and
/// the live blocks at exit. `tag` is the calling test's name, in every generated file name, so two tests that run the same program
/// (a shared twin) never write or run the same file in parallel.
fn run(src: &Path, tag: &str, name: &str, n: u32) -> (String, u64) {
    let text = fs::read_to_string(src).expect("read the program");
    assert!(text.contains(COUNT_LINE), "{} has no `{}` line to set the count", src.display(), COUNT_LINE);
    let dir = scratch();
    let prog = dir.join(format!("{tag}__{name}_{n}.cm"));
    fs::write(&prog, text.replace(COUNT_LINE, &format!("let n = {};", n))).expect("write the program");
    let c = dir.join(format!("{tag}__{name}_{n}.c"));
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&prog).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(format!("{tag}__{name}_{n}"));
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    assert!(out.status.success(), "{name} at n={n} failed: {}", String::from_utf8_lossy(&out.stderr));
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).expect("a live count");
    let _ = fs::remove_file(&bin);
    let _ = fs::remove_file(&c);
    (String::from_utf8_lossy(&out.stdout).to_string(), live.parse().expect("live is a number"))
}

/// The live blocks of `name` at n=200 and n=400, which must be equal, and equal to the twin's.
fn check(tag: &str, name: &str, twin: &str) {
    let (out_small, live_small) = run(&program(name), tag, name, 200);
    let (out_large, live_large) = run(&program(name), tag, name, 400);
    let (_, twin_small) = run(&program(twin), tag, twin, 200);
    let (_, twin_large) = run(&program(twin), tag, twin, 400);
    eprintln!("{name}: n=200 live={live_small}; n=400 live={live_large}; twin {twin}: n=200 live={twin_small}; n=400 live={twin_large}");
    assert_ne!(out_small, out_large, "the two runs must differ in their count (the program ran with the new count)");
    assert_eq!(live_small, live_large, "{name}: live blocks grew with the iteration count (n=200: {live_small}, n=400: {live_large})");
    assert_eq!((live_small, live_large), (twin_small, twin_large), "{name}: live blocks differ from the channel-free twin {twin}");
}

#[test]
fn live_a_driver_that_sends_and_receives_on_a_channel_a_turn() {
    check("live_a_driver_that_sends_and_receives_on_a_channel_a_turn", "leak528_01_driver_send_recv", "leak528_02_driver_control");
}

#[test]
fn live_a_driver_that_sends_nothing_on_its_channel() {
    check("live_a_driver_that_sends_nothing_on_its_channel", "leak528_03_driver_no_send", "leak528_02_driver_control");
}

#[test]
fn live_a_worker_a_turn_with_its_own_channel_joined() {
    check("live_a_worker_a_turn_with_its_own_channel_joined", "leak528_04_worker_a_turn", "leak528_05_worker_control");
}

#[test]
fn live_a_worker_a_turn_cancelled_while_its_channel_holds_a_value() {
    check("live_a_worker_a_turn_cancelled_while_its_channel_holds_a_value", "leak528_06_worker_cancelled", "leak528_07_cancel_control");
}

// ---- sanitizers ------------------------------------------------------------------------------------------------------------

/// Builds the C of `name` with the sanitizers at `opt`, runs it with leak detection; no report, and the interpreter's stdout and
/// exit status (a program may end with `exit(code)`, a failure or a deadlock: the status is compared, not required to be 0).
fn sanitized(tag: &str, name: &str, opt: &str) {
    let src = program(name);
    let dir = scratch();
    let interp = Command::new(BIN).arg(&src).output().expect("run the interpreter");
    let c = dir.join(format!("{tag}__{name}_san.c"));
    let emit = Command::new(BIN).arg("--emit-c").arg(&src).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(format!("{tag}__{name}_san{}", opt.trim_start_matches('-')));
    let cc = Command::new("gcc")
        .args([opt, "-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=all", "-o"])
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run the program");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let report: Vec<&str> = REPORTS.iter().copied().filter(|m| stderr.contains(m)).collect();
    assert!(report.is_empty(), "{name} {opt}: sanitizer report {report:?}: {}", &stderr[..stderr.len().min(1500)]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&interp.stdout),
        "{name} {opt}: C stdout differs from the interpreter's (exit {:?}): {}",
        out.status.code(),
        &stderr[..stderr.len().min(500)]
    );
    assert_eq!(out.status.code(), interp.status.code(), "{name} {opt}: exit status differs from the interpreter's: {}", &stderr[..stderr.len().min(500)]);
    let _ = fs::remove_file(&bin);
    let _ = fs::remove_file(&c);
}

fn sanitized_all(tag: &str, prefix: &str, opt: &str) {
    let names = programs(prefix);
    assert!(!names.is_empty(), "no {prefix}* program found");
    for n in &names {
        sanitized(tag, n, opt);
    }
}

#[test]
fn san_leak528_programs_at_o0() {
    sanitized_all("san_leak528_programs_at_o0", "leak528_", "-O0");
}

#[test]
fn san_leak528_programs_at_o2() {
    sanitized_all("san_leak528_programs_at_o2", "leak528_", "-O2");
}

#[test]
fn san_c528_programs_at_o0() {
    sanitized_all("san_c528_programs_at_o0", "c528_", "-O0");
}

#[test]
fn san_c528_programs_at_o2() {
    sanitized_all("san_c528_programs_at_o2", "c528_", "-O2");
}

// ---- profile builds that end in a deadlock -----------------------------------------------------------------------------------

/// The builds made so far (the tests of this file run in parallel, and two builds of one variant would write the same files).
static BUILT: Mutex<Vec<(String, PathBuf)>> = Mutex::new(Vec::new());

/// `--emit-c --profile` of `name`, compiled as profile_block.rs does (gcc -O2 -g -fno-omit-frame-pointer), or at -O0 with the
/// sanitizers when `san` is true; once per variant.
fn build_profile(name: &str, san: bool) -> PathBuf {
    let key = format!("{name}:{san}");
    let mut built = BUILT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, bin)) = built.iter().find(|(k, _)| *k == key) {
        return bin.clone();
    }
    let dir = scratch();
    let stem = format!("prof_{name}{}", if san { "_san" } else { "" });
    let (c, bin) = (dir.join(format!("{stem}.c")), dir.join(&stem));
    let emit = Command::new(BIN)
        .args(["--emit-c", "--profile"])
        .arg(program(name))
        .arg("-o")
        .arg(&c)
        .env_remove("CAIMAN_PROFILE")
        .env_remove("CAIMAN_ALLOC")
        .output()
        .expect("run --emit-c --profile");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let mut cc = Command::new("gcc");
    if san {
        cc.args(["-O0", "-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"]);
    } else {
        cc.args(["-O2", "-g", "-fno-omit-frame-pointer"]);
    }
    let r = cc
        .args(["-Wall", "-Werror", "-pthread", "-Wno-unused-function", "-Wno-unused-variable", "-o"])
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("run gcc");
    assert!(r.status.success(), "gcc failed: {}", String::from_utf8_lossy(&r.stderr));
    built.push((key, bin.clone()));
    bin
}

/// Runs the built profile binary with CAIMAN_PROF=`mode`; the profile goes to scratch/leak_528/<tag>.json. The run ends in a deadlock:
/// exit status 1 and `error: deadlock` on stderr, no sanitizer report; the profile is written, with `"final":true`.
fn profile_of_a_deadlock(tag: &str, name: &str, mode: &str, san: bool) -> String {
    let bin = build_profile(name, san);
    let out_file = scratch().join(format!("{tag}.json"));
    let _ = fs::remove_file(&out_file);
    let out = Command::new(&bin)
        .env("CAIMAN_PROF", mode)
        .env("CAIMAN_PROF_OUT", &out_file)
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .output()
        .expect("run the profile build");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let report: Vec<&str> = REPORTS.iter().copied().filter(|m| stderr.contains(m)).collect();
    assert!(report.is_empty(), "{tag}: sanitizer report {report:?}: {}", &stderr[..stderr.len().min(1500)]);
    assert_eq!(out.status.code(), Some(1), "{tag}: a deadlock ends with status 1 (a signal here is a table read after its free): {stderr}");
    assert!(stderr.contains("error: deadlock"), "{tag}: no `error: deadlock` on stderr: {stderr}");
    let text = fs::read_to_string(&out_file).unwrap_or_else(|_| panic!("{tag}: no profile file was written at {}: {stderr}", out_file.display()));
    let r = Command::new("python3")
        .args(["-I", "-c", "import json,sys; d=json.load(open(sys.argv[1])); assert d['run']['final'] is True, d['run']"])
        .arg(&out_file)
        .output()
        .expect("run python3");
    assert!(r.status.success(), "{tag}: the profile is not final: {}", String::from_utf8_lossy(&r.stderr));
    text
}

/// The block profile of the deadlock holds the open wait: a `send` entry on channel 0 (the channel its creator's finish freed).
const OPEN_SEND_CHECK: &str = r#"
import json, sys
d = json.load(open(sys.argv[1]))
assert d["run"]["modes"] == ["block"], d["run"]
assert d["run"]["block_open"] >= 1, d["run"]
sends = [b for b in d["block"] if b["kind"] == "send" and b["chan"] == 0]
assert sends, d["block"]
"#;

/// The timeline of the deadlock ends with the send block: code 5, channel 0.
const LAST_EVENT_CHECK: &str = r#"
import json, sys
d = json.load(open(sys.argv[1]))
ev = d["timeline"]["events"]
assert ev and ev[-1][2] == 5 and ev[-1][3] == 0, ev[-3:]
"#;

/// The block profile of a deadlock on a live channel: an open `recv` entry on channel 0.
const OPEN_RECV_CHECK: &str = r#"
import json, sys
d = json.load(open(sys.argv[1]))
recvs = [b for b in d["block"] if b["kind"] == "recv" and b["chan"] == 0]
assert recvs, d["block"]
"#;

fn python_check(script: &str, file: &Path) {
    let r = Command::new("python3").args(["-I", "-c", script]).arg(file).output().expect("run python3");
    assert!(r.status.success(), "profile check failed: {}\n{}", String::from_utf8_lossy(&r.stderr), String::from_utf8_lossy(&r.stdout));
}

const FREED: &str = "c528_12_deadlock_blocked_send_on_freed";
const LIVE: &str = "c528_13_deadlock_on_live_channel";

#[test]
fn prof_deadlock_on_a_freed_channel_block_at_o2() {
    let tag = "prof_deadlock_on_a_freed_channel_block_at_o2";
    profile_of_a_deadlock(tag, FREED, "block", false);
    python_check(OPEN_SEND_CHECK, &scratch().join(format!("{tag}.json")));
}

#[test]
fn prof_deadlock_on_a_freed_channel_timeline_at_o2() {
    let tag = "prof_deadlock_on_a_freed_channel_timeline_at_o2";
    profile_of_a_deadlock(tag, FREED, "timeline", false);
    python_check(LAST_EVENT_CHECK, &scratch().join(format!("{tag}.json")));
}

#[test]
fn prof_deadlock_on_a_freed_channel_block_with_sanitizers_at_o0() {
    let tag = "prof_deadlock_on_a_freed_channel_block_with_sanitizers_at_o0";
    profile_of_a_deadlock(tag, FREED, "block", true);
    python_check(OPEN_SEND_CHECK, &scratch().join(format!("{tag}.json")));
}

#[test]
fn prof_deadlock_on_a_freed_channel_timeline_with_sanitizers_at_o0() {
    let tag = "prof_deadlock_on_a_freed_channel_timeline_with_sanitizers_at_o0";
    profile_of_a_deadlock(tag, FREED, "timeline", true);
    python_check(LAST_EVENT_CHECK, &scratch().join(format!("{tag}.json")));
}

#[test]
fn prof_deadlock_on_a_live_channel_keeps_its_tables_and_its_profile() {
    let tag = "prof_deadlock_on_a_live_channel_keeps_its_tables_and_its_profile";
    profile_of_a_deadlock(tag, LIVE, "block", false);
    python_check(OPEN_RECV_CHECK, &scratch().join(format!("{tag}.json")));
}
