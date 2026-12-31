//! Lane 349 (B-972; DECISIONS 117.349): std/obs.cm, the observability library (JSON-line logger, counters, gauges and fixed-bucket
//! histograms in one registry, Prometheus text, request ids, the owner pattern, and a metrics endpoint over std/httpnet.cm).
//!
//! The oracles are in tests/obs_349/obs_oracle.py (a strict JSON check, a plain model of the registry, a strict parser for the text
//! format, written from the design note and the goal file and not from the library). Programs run on the interpreter and as C
//! (`--run-c`, and gcc -O0 with `-fsanitize=undefined,address` where a test says so). Generated files go to `scratch/obs_349/`
//! (git-ignored). Run with `-- --nocapture` to see the numbers each test prints.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn scratch() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| common::private_dir(&root().join("scratch/obs_349"), "run")).clone()
}

fn oracle() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/obs_349/obs_oracle.py")
}

fn driver(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/obs_349").join(name)
}

fn python(args: &[&str]) -> String {
    let out = Command::new("python3").arg(oracle()).args(args).output().expect("run python3");
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "obs_oracle.py {:?} failed:\n{}", args, text);
    text
}

/// Runs `prog` on one engine (`interp` or `c`), returns stdout. Scheduler trace and `print` lines are off (CAIMAN_TRACE=off keeps
/// only `raw_line`); `trace_on` keeps the plain `print` lines. Panics with both streams on a non-zero exit.
fn run_engine(prog: &Path, c: bool, secs: u64, print_lines: bool) -> Vec<u8> {
    run_engine_args(prog, c, secs, print_lines, &[])
}

fn run_engine_args(prog: &Path, c: bool, secs: u64, print_lines: bool, args: &[&str]) -> Vec<u8> {
    let mut cmd = Command::new(BIN);
    cmd.env("CAIMAN_TRACE", if print_lines { "stderr" } else { "off" });
    if c {
        cmd.arg("--run-c");
    }
    cmd.arg(prog).args(args).current_dir(scratch());
    let out = common::output_within(&mut cmd, common::scaled(secs), &format!("{} (c={})", prog.display(), c)).expect("run");
    assert!(
        out.status.success(),
        "{} on {} failed ({:?}):\n{}\n{}",
        prog.display(),
        if c { "C" } else { "the interpreter" },
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn both(prog: &Path, secs: u64) -> (PathBuf, PathBuf) {
    let stem = prog.file_stem().unwrap().to_string_lossy().to_string();
    let (a, b) = (scratch().join(format!("{stem}.interp.out")), scratch().join(format!("{stem}.c.out")));
    fs::write(&a, run_engine(prog, false, secs, false)).unwrap();
    fs::write(&b, run_engine(prog, true, secs, false)).unwrap();
    (a, b)
}

fn caiman_test(file: &str) -> String {
    let mut cmd = Command::new(BIN);
    cmd.arg("test").arg(root().join(file)).current_dir(root());
    let out = common::output_within(&mut cmd, common::scaled(900), file).expect("caiman test");
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "`caiman test {file}` failed:\n{text}");
    assert!(text.contains("test result: ok"), "`caiman test {file}`: no `test result: ok`:\n{text}");
    assert!(text.contains("0 engine diffs"), "`caiman test {file}`: engine diffs:\n{text}");
    text
}

// ---------------------------------------------------------------------------------------------------------------------
// C1 logger
// ---------------------------------------------------------------------------------------------------------------------
#[test]
fn logger() {
    // 200 generated lines on both engines; strict json.loads, exact model lines, key order, the cuts at their boundaries
    let prog = scratch().join("logger_corpus.cm");
    let expect = scratch().join("logger_corpus.json");
    println!("{}", python(&["gen-logger", prog.to_str().unwrap(), expect.to_str().unwrap()]).trim());
    let (a, b) = both(&prog, 300);
    let report = python(&["check-logger", expect.to_str().unwrap(), a.to_str().unwrap(), b.to_str().unwrap()]);
    println!("{}", report.trim());

    // the by-hand rows of tests/testing/std/obs_349_log_t.cm, on both engines
    let t = caiman_test("prototype/tests/testing/std/obs_349_log_t.cm");
    println!("{}", t.lines().last().unwrap_or(""));

    // B-1717: explicitly pin the 4,079-byte complete-line cap (4,096 - 18 reserve) vs 4,080..4,096 cut, and align with obs_oracle.py
    let limit_prog = scratch().join("logger_limit_boundary.cm");
    let (s_4078, s_4079, s_4080, s_4096) = ("a".repeat(4038), "a".repeat(4039), "a".repeat(4040), "a".repeat(4056));
    let limit_src = format!(
        r#"import std.obs;
import std.io;
fn emit(s: Str, extra_int: Bool) {{
    var w = io_w_new(4200);
    obs_log_begin(w, 20, 1, "m");
    let f1 = obs_f_str(w, "k", s);
    var f2 = true;
    if extra_int {{
        f2 = obs_f_int(w, "n", 1);
    }}
    let ok = obs_log_end(w);
    if !f1 && ok {{ print("BAD_F1"); }}
    if extra_int && (f2 || ok) {{ print("BAD_F2"); }}
    raw_line(w);
}}
pub fn main() {{
    emit("{s_4078}", false);
    emit("{s_4079}", false);
    emit("{s_4080}", false);
    emit("{s_4096}", false);
    emit("{s_4079}", true);
}}
"#
    );
    fs::write(&limit_prog, limit_src).unwrap();
    let (la, lb) = both(&limit_prog, 60);
    let (la_bytes, lb_bytes) = (fs::read(&la).unwrap(), fs::read(&lb).unwrap());
    assert_eq!(la_bytes, lb_bytes, "B-1717 boundary lines differ across engines");
    let py_check = Command::new("python3")
        .arg("-c")
        .arg(r#"import sys
sys.path.insert(0, sys.argv[1])
import obs_oracle as o
assert o.Line.LINE_MAX == 4096 and o.Line.RESERVE == 18
raw = open(sys.argv[2], "rb").read().splitlines()
cases = [
    ([("str", "k", "a" * 4038)], 4078, True),
    ([("str", "k", "a" * 4039)], 4079, True),
    ([("str", "k", "a" * 4040)], 50, False),
    ([("str", "k", "a" * 4056)], 50, False),
    ([("str", "k", "a" * 4039), ("int", "n", 1)], 4096, False),
]
assert len(raw) == len(cases), (len(raw), len(cases))
for idx, (got_b, (steps, want_len, want_ok)) in enumerate(zip(raw, cases)):
    want_b, got_ok = o.build((20, 1, "m", steps))
    assert got_b == want_b, (idx, len(got_b), len(want_b))
    assert got_ok == want_ok and len(got_b) == want_len and len(got_b) <= 4096, (idx, len(got_b), want_len, got_ok)
    obj = o.strict_loads(got_b.decode("utf-8"))
    assert ("truncated" not in obj) == want_ok
print("boundary: 5 cases aligned with obs_oracle (4078, 4079 complete; 4080, 4096 would-fit cut to 50; 4079+int cut to 4096)")
"#)
        .arg(oracle().parent().unwrap())
        .arg(&la)
        .output()
        .expect("python3 boundary check");
    assert!(
        py_check.status.success(),
        "boundary check failed:\n{}{}",
        String::from_utf8_lossy(&py_check.stdout),
        String::from_utf8_lossy(&py_check.stderr)
    );
    println!("{}", String::from_utf8_lossy(&py_check.stdout).trim());

    // the compile-fail row: a Classified[Str] is not a Str (lane 342); the same program with a plain Str compiles and runs
    let src = fs::read_to_string(driver("classified_field.cm.txt")).unwrap();
    let bad = scratch().join("classified_field.cm");
    fs::write(&bad, &src).unwrap();
    let out = Command::new(BIN).arg(&bad).env("CAIMAN_TRACE", "off").current_dir(scratch()).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr).to_string() + &String::from_utf8_lossy(&out.stdout);
    assert!(!out.status.success() && err.contains("error[E1401]"), "the classified field must be E1401:\n{err}");
    println!("classified_field.cm.txt: {}", err.lines().find(|l| l.contains("E1401")).unwrap_or(""));
    let good = scratch().join("plain_field.cm");
    fs::write(&good, src.replace("classify(\"4111111111111111\")", "\"4111111111111111\"")).unwrap();
    let ok = run_engine(&good, false, 60, false);
    assert!(String::from_utf8_lossy(&ok).contains("\"pan\":\"4111111111111111\""), "plain Str: {}", String::from_utf8_lossy(&ok));
    println!("same program with a plain Str: compiles and prints {}", String::from_utf8_lossy(&ok).trim());
}

/// A `Str` made by `arg()` in a C binary can hold bytes that are not well-formed UTF-8 (the interpreter stops on such an argument),
/// so the logger must still write valid JSON: each ill-formed byte becomes U+FFFD. The cases are the command-line arguments.
#[test]
fn logger_invalid_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let (prog, args, expect) = (scratch().join("logger_invalid.cm"), scratch().join("logger_invalid.args"), scratch().join("logger_invalid.json"));
    println!("{}", python(&["gen-invalid", prog.to_str().unwrap(), args.to_str().unwrap(), expect.to_str().unwrap()]).trim());
    let bin = build_sanitized("logger_invalid", &prog);
    let hex = |h: &str| -> Vec<u8> { (0..h.len()).step_by(2).map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap()).collect() };
    let argv: Vec<Vec<u8>> = fs::read_to_string(&args).unwrap().lines().map(hex).collect();
    let mut cmd = Command::new(&bin);
    for a in &argv {
        cmd.arg(std::ffi::OsStr::from_bytes(a));
    }
    cmd.env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_TRACE", "off");
    let out = common::output_within(&mut cmd, common::scaled(120), "logger_invalid").expect("run");
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    for bad in ["AddressSanitizer", "LeakSanitizer", "runtime error", "SUMMARY:"] {
        assert!(!err.contains(bad), "sanitizer report: {err}");
    }
    assert!(out.status.success(), "logger_invalid failed: {err}");
    let got = scratch().join("logger_invalid.c.out");
    fs::write(&got, &out.stdout).unwrap();
    println!("{}", python(&["check-invalid", expect.to_str().unwrap(), got.to_str().unwrap()]).trim());
}

// ---------------------------------------------------------------------------------------------------------------------
// C2 registry
// ---------------------------------------------------------------------------------------------------------------------
#[test]
fn registry() {
    let t = caiman_test("prototype/tests/testing/std/obs_349_reg_t.cm");
    println!("{}", t.lines().last().unwrap_or(""));
    let prog = driver("registry_driver.cm");
    let (a, b) = both(&prog, 600);
    let report = python(&["check-registry", a.to_str().unwrap(), b.to_str().unwrap()]);
    println!("{}", report.trim());

    // B-1720: Prometheus 0.0.4 spec edges on both engines (empty registry, zero-obs histogram, negative gauge, :/_ names, non-zero self-metrics, short-cap no-op)
    let edge_prog = scratch().join("prom_004_edges.cm");
    let edge_src = r#"import std.obs;
import std.io;
import std.data;
pub fn main() {
    var empty = obs_reg_new(1);
    var reg = obs_reg_new(8);
    let c = obs_counter(reg, ":rec_rule_0");
    let g = obs_gauge(reg, "_neg_gauge");
    let h = obs_histogram(reg, "empty_hist", obs_bounds_ms());
    obs_add(reg, c, 0);
    obs_set(reg, g, -4611686018427387904);
    obs_add(reg, c, -1); // bad update -> caiman_obs_bad_updates_total = 1
    var lw = io_w_new(64);
    obs_log_begin(lw, 20, 1, "m");
    discard obs_f_str(lw, "k", "a");
    let ok = obs_log_end(lw);
    obs_note_log(reg, !ok); // truncated -> caiman_obs_log_truncated_total = 1
    discard obs_apply(reg, obs_msg(0, 4, 3)); // op 4 lost report -> caiman_obs_lost_updates_total = 3

    var tiny = io_w_new(obs_metrics_room(reg) + 3);
    io_w_text(tiny, "keep"); // remaining capacity = obs_metrics_room(reg) - 1
    if obs_w_metrics(tiny, reg) { print("FAIL_TINY"); }
    if bytes_len(tiny) != 4 { print("FAIL_TINY_WRITE"); }

    var o = io_w_new(obs_metrics_room(empty) + obs_metrics_room(reg) + 64);
    if obs_w_metrics(o, empty) == false { print("FAIL_EMPTY"); }
    io_w_text(o, "---\n");
    if obs_w_metrics(o, reg) == false || obs_hist_count(reg, h) != 0 { print("FAIL_EDGE"); }
    bytes_truncate(o, bytes_len(o) - 1);
    raw_line(o);
}
"#;
    fs::write(&edge_prog, edge_src).unwrap();
    let (ea, eb) = both(&edge_prog, 60);
    let edge_report = python(&["check-prom-004", ea.to_str().unwrap(), eb.to_str().unwrap()]);
    println!("{}", edge_report.trim());
    assert!(String::from_utf8_lossy(&fs::read(&ea).unwrap()).contains("caiman_obs_lost_updates_total 3\n"));
}

// ---------------------------------------------------------------------------------------------------------------------
// C3 owner pattern, request ids, memory
// ---------------------------------------------------------------------------------------------------------------------
fn field(line: &str, key: &str) -> i64 {
    let at = line.find(&format!("{key}=")).unwrap_or_else(|| panic!("no {key}= in {line}")) + key.len() + 1;
    line[at..].split_whitespace().next().unwrap().parse().unwrap()
}

#[test]
fn owner() {
    let prog = driver("owner_driver.cm");
    for (name, c) in [("interpreter", false), ("C", true)] {
        let out = String::from_utf8(run_engine(&prog, c, 300, false)).unwrap();
        let mut lines = out.lines();
        let head = lines.next().unwrap();
        let body: String = lines.map(|l| format!("{l}\n")).collect();
        let (sum, acc, lost, attempts) = (field(head, "sum"), field(head, "accepted"), field(head, "lost"), field(head, "attempts"));
        assert_eq!(attempts, 3000, "{name}: {head}");
        assert!(head.contains("same=true"), "{name}: the snapshot differs from obs_w_metrics of the reference: {head}");
        assert!(acc > 0 && lost > 0, "{name}: the channel of capacity 8 must both accept and lose updates: {head}");
        let owner: Vec<(String, i64)> = body.lines().filter(|l| !l.starts_with('#') && !l.is_empty()).map(|l| { let mut f = l.split(' '); (f.next().unwrap().to_string(), f.next().unwrap().parse().unwrap()) }).collect();
        let get = |n: &str| owner.iter().find(|(k, _)| k == n).unwrap_or_else(|| panic!("{n} missing in\n{body}")).1;
        assert_eq!(get("work_total"), sum, "{name}: the owner's counter differs from the sum of accepted updates\n{body}");
        assert_eq!(get("caiman_obs_lost_updates_total"), lost, "{name}: the owner's lost count differs from the updates lost\n{body}");
        assert_eq!(get("caiman_obs_bad_updates_total"), 0, "{name}: bad updates\n{body}");
        println!("owner on the {name}: attempts {attempts} = accepted {acc} + lost {lost}; owner counter {} = sum of accepted values {sum}; owner lost count {} = lost {lost}", get("work_total"), get("caiman_obs_lost_updates_total"));
    }
}

#[test]
fn request_ids() {
    let prog = driver("rid_driver.cm");
    let mut texts = Vec::new();
    for (name, c) in [("interpreter", false), ("C", true)] {
        let out = String::from_utf8(run_engine_args(&prog, c, 900, false, &["1000000"])).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 5, "{name}: {out}");
        let head = lines[3];
        let rid = field(head, "rid");
        assert!(head.contains("back=true"), "{name}: {head}");
        assert!(head.contains(&format!("hex={:016x}", rid)), "{name}: hex form of {rid}: {head}");
        for (i, (stage, ts)) in [("a", 1000), ("b", 1001), ("c", 1002)].iter().enumerate() {
            let want = format!("{{\"ts\":{ts},\"level\":\"info\",\"msg\":\"stage {stage}\",\"rid\":\"{:016x}\",\"stage\":\"{stage}\"}}", rid);
            assert_eq!(lines[i], want, "{name}: log line {i}");
        }
        assert_eq!(lines[4], "ids=1000000 distinct=1000000 duplicates=0 in62bits=true", "{name}");
        println!("request ids on the {name}: rid {rid} (hex {:016x}) found in the log lines of stages a, b, c in order; {}", rid, lines[4]);
        texts.push(out);
    }
    assert_eq!(texts[0], texts[1], "the engines print different bytes");
}

fn stats_of(json: &Path) -> (u64, u64) {
    let t = fs::read_to_string(json).expect("stats record");
    let num = |k: &str| -> u64 {
        let at = t.find(&format!("\"{k}\":")).unwrap_or_else(|| panic!("no {k} in {t}")) + k.len() + 3;
        t[at..].split(|c: char| !c.is_ascii_digit()).next().unwrap().parse().unwrap()
    };
    (num("allocs"), num("peak_live_bytes"))
}

fn build_sanitized(name: &str, src: &Path) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let unique = format!("{}_{}", name, NEXT.fetch_add(1, Ordering::SeqCst));
    let c = scratch().join(format!("{unique}.c"));
    let emit = Command::new(BIN).arg("--emit-c").arg(src).arg("-o").arg(&c).output().expect("emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}{}", String::from_utf8_lossy(&emit.stdout), String::from_utf8_lossy(&emit.stderr));
    let bin = scratch().join(&unique);
    let cc = Command::new("gcc").args(["-O0", "-fsanitize=undefined,address", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    bin
}

fn run_mem(bin: &Path, n: u64, mode: &str) -> (u64, u64, String) {
    let json = scratch().join(format!("stats_{mode}_{n}.json"));
    let _ = fs::remove_file(&json);
    let mut cmd = Command::new(bin);
    cmd.arg(n.to_string()).arg(mode).env("ASAN_OPTIONS", "detect_leaks=1").env("CAIMAN_STATS_JSON", &json).env("CAIMAN_TRACE", "off");
    let out = common::output_within(&mut cmd, common::scaled(900), &format!("mem_driver {mode} {n}")).expect("run");
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    for bad in ["AddressSanitizer", "LeakSanitizer", "runtime error", "SUMMARY:"] {
        assert!(!err.contains(bad), "sanitizer report in {mode} {n}: {err}");
    }
    assert!(out.status.success(), "mem_driver {mode} {n}: {err}");
    let (a, p) = stats_of(&json);
    (a, p, String::from_utf8_lossy(&out.stdout).to_string())
}

#[test]
fn memory() {
    let bin = build_sanitized("mem_driver", &driver("mem_driver.cm"));
    let host = Command::new("uname").arg("-srm").output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    let commit = Command::new("git").args(["rev-parse", "--short", "HEAD"]).current_dir(root()).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    println!("provenance: compiler commit {commit}, gcc -O0 -fsanitize=undefined,address, ASAN_OPTIONS=detect_leaks=1, host {host}; stats records from CAIMAN_STATS_JSON");
    let (a4, p4, _) = run_mem(&bin, 10_000, "upd");
    let (a6, p6, _) = run_mem(&bin, 1_000_000, "upd");
    println!("registry updates and exposition renders: 10^4 -> allocs {a4} peak_live_bytes {p4}; 10^6 -> allocs {a6} peak_live_bytes {p6}");
    assert_eq!((a4, p4), (a6, p6), "registry updates must allocate nothing per update");
    let (la4, lp4, _) = run_mem(&bin, 10_000, "log");
    let (la6, lp6, _) = run_mem(&bin, 1_000_000, "log");
    println!("log lines into a reused buffer: 10^4 -> allocs {la4} peak_live_bytes {lp4}; 10^6 -> allocs {la6} peak_live_bytes {lp6}");
    let (ba4, bp4, _) = run_mem(&bin, 10_000, "logb");
    let (ba6, bp6, _) = run_mem(&bin, 1_000_000, "logb");
    println!("log lines with a prepared message and keys (obs_log_begin_b, obs_f_rid, obs_f_int_b, obs_f_bool_b): 10^4 -> allocs {ba4} peak_live_bytes {bp4}; 10^6 -> allocs {ba6} peak_live_bytes {bp6}");
    assert_eq!((ba4, bp4), (ba6, bp6), "log lines with prepared keys must allocate nothing per line");
    // The Str functions (obs_log_begin, obs_f_str, obs_f_int with a Str key): a Str can only be read through bytes_from_str or io_w_text, each of which makes one
    // temporary Bytes, so a log line costs one allocation per Str argument (the message, each key and each string value) and the
    // allocs counter grows with the lines. The temporaries are freed at once: peak_live_bytes does not move.
    assert_eq!(lp4, lp6, "peak_live_bytes of the log lines must not grow with the number of lines");
    assert_eq!((la6 - la4) % (1_000_000 - 10_000), 0, "allocations per log line must be a constant");
    println!("Str log functions: {} temporary allocations per line (message, three keys, one string value), freed at once; peak_live_bytes equal; use the prepared functions on a hot path", (la6 - la4) / (1_000_000 - 10_000));
}

fn perf_instructions(bin: &Path, n: u64, mode: &str) -> Option<u64> {
    let out = Command::new("perf").args(["stat", "-e", "instructions:u", "-x,", "--"]).arg(bin).arg(n.to_string()).arg(mode).output().ok()?;
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    err.lines().find(|l| l.contains("instructions")).and_then(|l| l.split(',').next()).and_then(|v| v.trim().parse().ok())
}

#[test]
fn instructions() {
    let src = driver("perf_driver.cm");
    let c = scratch().join("perf_driver.c");
    let emit = Command::new(BIN).arg("--emit-c").arg(&src).arg("-o").arg(&c).output().expect("emit-c");
    assert!(emit.status.success(), "{}", String::from_utf8_lossy(&emit.stderr));
    let bin = scratch().join("perf_driver");
    let cc = Command::new("gcc").args(["-O2", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("gcc");
    assert!(cc.status.success(), "{}", String::from_utf8_lossy(&cc.stderr));
    let n = 10_000_000u64;
    let host = Command::new("uname").arg("-srm").output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    match (perf_instructions(&bin, n, "base"), perf_instructions(&bin, n, "inc"), perf_instructions(&bin, n, "obs")) {
        (Some(b), Some(i), Some(o)) => println!("instructions per call (C via gcc -O2, perf stat -e instructions:u, {n} calls minus the loop alone, host {host}): obs_inc {:.1}, obs_observe with 10 bounds {:.1}; sanity line, no claim", (i as f64 - b as f64) / n as f64, (o as f64 - b as f64) / n as f64),
        _ => println!("perf stat is not usable on this host: no instruction line"),
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// C4 endpoint (C only)
// ---------------------------------------------------------------------------------------------------------------------
#[test]
fn endpoint() {
    use std::io::{BufRead, BufReader, Read};
    let port = common::free_ports(1)[0];
    let src = fs::read_to_string(driver("../host/obs_349_server.cm")).expect("the server program")
        .replace("__PORT__", &port.to_string())
        .replace("__KEEP__", "20000")
        .replace("__HEAD__", "20000")
        .replace("__IDLE__", "20000")
        .replace("__BODY__", "30000")
        .replace("__MAXREQ__", "1000")
        .replace("__CONNS__", "16");
    let prog = scratch().join("obs_349_server.cm");
    fs::write(&prog, src).unwrap();
    let bin = build_sanitized("obs_349_server", &prog);
    let mut child = Command::new(&bin)
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("start the server");
    let pid = child.id();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut err = child.stderr.take().unwrap();
    let err_thread = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });
    // one blocking read of the READY line
    let mut line = String::new();
    let n = stdout.read_line(&mut line).expect("read the READY line");
    assert!(n > 0 && line.trim().ends_with("READY"), "the server said {line:?} instead of READY");
    let client = Command::new("python3").arg(driver("obs_client.py")).arg(port.to_string()).output().expect("run the client");
    let report = String::from_utf8_lossy(&client.stdout).to_string() + &String::from_utf8_lossy(&client.stderr);
    println!("{report}");
    if !client.status.success() {
        let _ = child.kill();
    }
    let mut rest = String::new();
    let _ = stdout.read_to_string(&mut rest);
    let status = child.wait().expect("wait for the server");
    let err = err_thread.join().unwrap();
    assert!(client.status.success(), "the client failed:\n{report}\nserver stderr:\n{err}");
    println!("server stdout after READY: {}", rest.trim());
    assert!(rest.contains("DRAINED"), "no DRAINED line: {rest:?}");
    assert_eq!(status.code(), Some(0), "server exit status; stderr:\n{err}");
    for bad in ["AddressSanitizer", "LeakSanitizer", "runtime error", "SUMMARY:", "deadlock"] {
        assert!(!err.contains(bad), "server stderr holds `{bad}`:\n{err}");
    }
    assert!(!Path::new(&format!("/proc/{pid}")).exists(), "the server process {pid} is still there");
    println!("server exit 0, 0 sanitizer reports (ASan, UBSan, detect_leaks=1), process {pid} gone");
}
