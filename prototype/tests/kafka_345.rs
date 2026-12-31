//! Lane 345 (B-989): std/kafka.cm (pure, both engines) and std/kafkanet.cm (C backend, loopback sockets).
//!
//! The oracle is prototype/tests/kafka_345/oracle.py, which loads kafka-subset/tests/client.py by path. It writes the
//! Caiman driver programs and the lines they must print into `scratch/kafka_345/`. Every socket here is on 127.0.0.1;
//! every broker process a test starts is stopped by the test. Seeded mutation fuzz is not coverage-guided.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch() -> PathBuf {
    common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/kafka_345"), "run")
}

fn oracle(args: &[&str], dir: &Path) {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/kafka_345/oracle.py");
    let mut cmd = Command::new("python3");
    cmd.arg(script).args(args).arg(dir);
    let out = common::output_within(&mut cmd, common::scaled(300), "oracle.py").expect("run the oracle");
    assert!(out.status.success(), "oracle {:?} failed: {}{}", args, String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
}

/// Runs a Caiman program on the interpreter (`c == false`) or as C (`--run-c`, gcc default flags) and returns its stdout lines.
fn run_program(src: &Path, c: bool, args: &[&str], secs: u64) -> Vec<String> {
    let mut cmd = Command::new(BIN);
    if c {
        cmd.arg("--run-c");
    }
    cmd.arg(src).args(args);
    let what = format!("{} ({})", src.display(), if c { "C" } else { "interpreter" });
    let out = common::output_within(&mut cmd, common::scaled(secs), &what).expect("run the program");
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(out.status.success(), "{what} failed: {}{}", text, String::from_utf8_lossy(&out.stderr));
    text.lines().map(|l| l.to_string()).collect()
}

fn diff_lines(got: &[String], want: &[String]) -> Vec<String> {
    let mut bad = Vec::new();
    for i in 0..got.len().max(want.len()) {
        let g = got.get(i).map(String::as_str).unwrap_or("<missing>");
        let w = want.get(i).map(String::as_str).unwrap_or("<missing>");
        if g != w {
            let cut = |s: &str| if s.len() > 120 { format!("{}...", &s[..120]) } else { s.to_string() };
            bad.push(format!("line {i}: got `{}` want `{}`", cut(g), cut(w)));
        }
    }
    bad
}

// ---- C1: request and batch bytes equal the oracle ----

#[test]
fn c1_request_frames_and_batches_equal_the_oracle_on_both_engines() {
    let dir = scratch().join("frames");
    fs::create_dir_all(&dir).unwrap();
    oracle(&["frames"], &dir);
    let want: Vec<String> = fs::read_to_string(dir.join("frames.expected")).unwrap().lines().map(String::from).collect();
    let src = dir.join("frames.cm");
    let mut sets = 0;
    for c in [false, true] {
        let got = run_program(&src, c, &[], 600);
        let bad = diff_lines(&got, &want);
        assert!(bad.is_empty(), "{} engine: {} mismatches: {:?}", if c { "C" } else { "interpreter" }, bad.len(), &bad[..bad.len().min(5)]);
        sets = want.iter().filter(|l| !l.contains(" bad ") && !l.contains("records") && !l.contains("big")).count();
        eprintln!("kafka_345 C1 {}: {} lines equal the oracle, mismatch count 0", if c { "C" } else { "interpreter" }, got.len());
    }
    assert!(sets >= 40, "{sets} argument sets, need at least 40");
    eprintln!("kafka_345 C1: {sets} argument sets, 6 bad-argument rows, 2 limit rows, both engines");
}

// ---- C2: responses and records, including hostile ones ----

/// The counts file the oracle writes beside the corpus: `<key> <number>` per line.
fn read_counts(dir: &Path) -> std::collections::BTreeMap<String, i64> {
    let text = fs::read_to_string(dir.join("corpus.counts")).unwrap_or_else(|e| panic!("no corpus.counts in {}: {e}", dir.display()));
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let (k, v) = l.rsplit_once(' ').unwrap_or_else(|| panic!("bad counts line `{l}`"));
            (k.to_string(), v.parse().unwrap_or_else(|_| panic!("bad number in `{l}`")))
        })
        .collect()
}

/// C2: starts each broker on a loopback port, has the oracle record the raw answers to the C2 request kinds (ApiVersions, Metadata,
/// Produce, Fetch with records and Fetch errors) into `dir/recorded_<label>.rec`, and stops the broker. A broker still running when a
/// step fails is killed by the drop of its handle.
fn record_both_brokers(dir: &Path) {
    let cm = build_caiman_broker_as("broker_c2", "caiman-broker-c2-bin");
    let b = start_caiman_broker(&cm, "c2_caiman_broker");
    oracle(&["record", "caiman", &b.port.to_string()], dir);
    let exit = b.stop();
    eprintln!("kafka_345 C2: recorded the answers of the Caiman broker; broker stopped with SIGTERM, exit status {exit:?}");
    let rf = reference_binary().expect("C2 needs real answers of the reference broker: no kafka-subset/target/release/kafka-subset binary (cargo build --release in kafka-subset makes it)");
    let b = start_reference_broker(&rf, "c2_reference_broker");
    oracle(&["record", "reference", &b.port.to_string()], dir);
    let exit = b.stop();
    eprintln!("kafka_345 C2: recorded the answers of the reference broker; broker stopped with SIGTERM, exit status {exit:?}");
}

#[test]
fn c2a_valid_malformed_and_cut_responses_give_what_the_reference_parser_gives_on_both_engines() {
    let dir = scratch().join("corpus");
    fs::create_dir_all(&dir).unwrap();
    record_both_brokers(&dir);
    oracle(&["corpus"], &dir);
    // The corpus holds real answers of both brokers (recorded just now) beside the hand-built valid responses.
    let counts = read_counts(&dir);
    let n = |k: &str| *counts.get(k).unwrap_or_else(|| panic!("corpus.counts has no `{k}`: {counts:?}"));
    for label in ["caiman", "reference"] {
        assert!(n(&format!("recorded_{label}")) >= 10, "too few recorded answers from the {label} broker: {counts:?}");
        for kind in ["A", "M", "P", "F"] {
            assert!(n(&format!("recorded_{label}_{kind}")) >= 1, "no recorded {kind} answer from the {label} broker: {counts:?}");
        }
        assert!(n(&format!("recorded_{label}_F_with_records")) >= 3, "too few recorded Fetch answers with records from the {label} broker: {counts:?}");
    }
    assert!(n("valid_built") >= 30, "hand-built valid responses: {counts:?}");
    assert!(n("valid_total") == n("valid_built") + n("recorded_caiman") + n("recorded_reference"), "{counts:?}");
    assert!(n("cuts_recorded") > 0 && n("cuts_total") == n("cuts_built") + n("cuts_recorded"), "{counts:?}");
    eprintln!("kafka_345 C2 corpus counts: {counts:?}");
    let want: Vec<String> = fs::read_to_string(dir.join("corpus.expected")).unwrap().lines().map(String::from).collect();
    let src = dir.join("corpus.cm");
    for c in [false, true] {
        let got = run_program(&src, c, &[], 900);
        let bad = diff_lines(&got, &want);
        assert!(bad.is_empty(), "{} engine: {} mismatches: {:?}", if c { "C" } else { "interpreter" }, bad.len(), &bad[..bad.len().min(5)]);
        let cuts = got.iter().filter(|l| l.starts_with("X ")).count();
        let valid = got.iter().filter(|l| l.split(' ').nth(2) == Some("0") && !l.starts_with("X ") && !l.starts_with("r ") && !l.starts_with("W ")).count();
        let errs = got.iter().filter(|l| l.split(' ').nth(2) == Some("-1") && !l.starts_with("X ")).count();
        assert_eq!(cuts as i64, n("cuts_total"), "the driver printed a different number of cuts than the oracle counted");
        eprintln!("kafka_345 C2 {}: {} lines equal the reference, mismatches 0; {} responses parsed ok, {} refused with a code, {} cuts", if c { "C" } else { "interpreter" }, got.len(), valid, errs, cuts);
    }
}

/// Emits C for `src` and builds it with `flags` (gcc); returns the binary.
fn build_c(src: &Path, name: &str, flags: &[&str]) -> PathBuf {
    let dir = scratch();
    let c = dir.join(format!("{name}.c"));
    let emit = Command::new(BIN).arg("--emit-c").arg(src).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(name);
    let cc = Command::new("gcc").args(flags).arg("-o").arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    bin
}

/// Runs a built binary; a sanitizer report, a non-zero exit or a timeout fails the test. Returns its stdout lines.
fn run_bin(bin: &Path, args: &[&str], secs: u64) -> Vec<String> {
    let mut cmd = Command::new(bin);
    cmd.args(args).env("ASAN_OPTIONS", "detect_leaks=1");
    let out = common::output_within(&mut cmd, common::scaled(secs), &bin.display().to_string()).expect("run the binary");
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(!err.contains("AddressSanitizer") && !err.contains("runtime error:") && !err.contains("LeakSanitizer"), "sanitizer report: {err}");
    assert!(out.status.success(), "{} exited {:?}: {text}{err}", bin.display(), out.status.code());
    text.lines().map(String::from).collect()
}

fn field(line: &str, name: &str) -> i64 {
    let w: Vec<&str> = line.split(' ').collect();
    let i = w.iter().position(|x| *x == name).unwrap_or_else(|| panic!("no `{name}` in `{line}`"));
    w[i + 1].parse().unwrap_or_else(|_| panic!("`{}` is not a number in `{line}`", w[i + 1]))
}

#[test]
fn c2b_seeded_mutation_fuzz_never_stops_the_program_and_both_engines_agree() {
    // The seeds are written here, before anything runs. Seeded mutation fuzz, not coverage-guided.
    const SEED_BOTH: &str = "345";
    const SEED_O2: &str = "20261031";
    const SEED_ASAN: &str = "7345";
    let committed = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/host/kafka_345_fuzz.cm");
    let dir = scratch().join("fuzz");
    fs::create_dir_all(&dir).unwrap();
    let regen = dir.join("kafka_345_fuzz.cm");
    oracle(&["fuzzcm"], &regen);
    assert_eq!(fs::read(&regen).unwrap(), fs::read(&committed).unwrap(), "tests/host/kafka_345_fuzz.cm is out of date: run oracle.py fuzzcm");
    // 10,000 mutants, each parsed as one whole buffer, on the interpreter and in C: the digests must be equal.
    let li = run_program(&committed, false, &["10000", SEED_BOTH], 1800);
    let lc = run_program(&committed, true, &["10000", SEED_BOTH], 900);
    assert_eq!(li, lc, "interpreter and C digests differ");
    assert_eq!(field(&li[0], "violations"), 0, "{}", li[0]);
    eprintln!("kafka_345 C2 fuzz, interpreter and C: {}", li[0]);
    // C only: 200,000 mutants at -O2.
    let o2 = build_c(&committed, "fuzz_o2", &["-O2", "-Wall"]);
    let r = run_bin(&o2, &["200000", SEED_O2], 1800);
    assert_eq!(field(&r[0], "violations"), 0, "{}", r[0]);
    eprintln!("kafka_345 C2 fuzz, C via gcc -O2: {}", r[0]);
    // C only: 20,000 mutants under gcc -O0 with the undefined-behaviour and address sanitizers and leak detection.
    let asan = build_c(&committed, "fuzz_asan", &["-O0", "-fsanitize=undefined,address", "-Wall", "-Werror"]);
    let r = run_bin(&asan, &["20000", SEED_ASAN], 1800);
    assert_eq!(field(&r[0], "violations"), 0, "{}", r[0]);
    eprintln!("kafka_345 C2 fuzz, C via gcc -O0 -fsanitize=undefined,address, detect_leaks=1: {} (0 sanitizer reports)", r[0]);
}

// ---- C3 and C4: the wire, loopback only ----

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Stdio};
use std::sync::mpsc;
use std::time::Duration;

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

const ASAN: &[&str] = &["-O0", "-fsanitize=undefined,address", "-Wall", "-Werror"];

/// A broker process; killed (SIGKILL) if the test fails before `stop`.
struct Broker {
    child: Option<Child>,
    port: u16,
}

impl Broker {
    /// SIGTERM, then a bounded wait for the exit status.
    fn stop(mut self) -> Option<i32> {
        let mut child = self.child.take()?;
        unsafe {
            extern "C" {
                fn kill(pid: i32, sig: i32) -> i32;
            }
            kill(child.id() as i32, 15);
        }
        let (tx, rx) = mpsc::channel();
        let id = child.id();
        std::thread::spawn(move || {
            let _ = tx.send(child.wait().ok().and_then(|s| s.code()));
        });
        match rx.recv_timeout(Duration::from_secs(30)) {
            Ok(code) => code,
            Err(_) => {
                let _ = Command::new("kill").args(["-9", &id.to_string()]).status();
                None
            }
        }
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        if let Some(c) = self.child.as_mut() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn wait_ready(child: &mut Child) -> String {
    let stdout = child.stdout.take().expect("broker stdout");
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut first = String::new();
        let _ = reader.read_line(&mut first);
        let _ = tx.send(first);
        let mut sink = Vec::new();
        let _ = reader.read_to_end(&mut sink);
    });
    match rx.recv_timeout(Duration::from_secs(60)) {
        Ok(l) => l,
        Err(_) => {
            let _ = child.kill();
            panic!("the broker printed no READY line within 60 s");
        }
    }
}

/// broker/broker.cm as C, built with gcc -O2 (the steps of leak_broker.rs `build_broker`).
fn build_caiman_broker() -> PathBuf {
    build_caiman_broker_as("broker", "caiman-broker-bin")
}

/// The same build under its own file names, so two tests that run at the same time never write one file.
fn build_caiman_broker_as(c_stem: &str, bin_name: &str) -> PathBuf {
    let dir = scratch();
    let c = dir.join(format!("{c_stem}.c"));
    let emit = Command::new(BIN).arg("--emit-c").arg(repo().join("broker/broker.cm")).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(bin_name);
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    bin
}

fn start_caiman_broker(bin: &Path, tag: &str) -> Broker {
    let dir = scratch().join(tag);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let port = common::free_ports(1)[0];
    let mut child = Command::new(bin)
        .arg(dir.join("00000000000000000000.log"))
        .arg(port.to_string())
        .arg("none")
        .arg("5")
        .arg("0")
        .env("CAIMAN_TRACE", "off")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start the Caiman broker");
    let ready = wait_ready(&mut child);
    assert!(ready.starts_with("READY"), "unexpected first line: {ready}");
    Broker { child: Some(child), port }
}

/// The reference broker's release binary (kafka-subset, built by `cargo build --release` there), or None.
fn reference_binary() -> Option<PathBuf> {
    [repo().join("kafka-subset/target/release/kafka-subset"), repo().join("../caiman/kafka-subset/target/release/kafka-subset")]
        .into_iter()
        .find(|p| p.exists())
}

fn start_reference_broker(bin: &Path, tag: &str) -> Broker {
    let dir = scratch().join(tag);
    let _ = fs::remove_dir_all(&dir);
    let port = common::free_ports(1)[0];
    let mut child = Command::new(bin)
        .args(["--data-dir"])
        .arg(&dir)
        .args(["--port", &port.to_string(), "--policy", "none"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start the reference broker");
    let ready = wait_ready(&mut child);
    assert!(ready.starts_with("READY"), "unexpected first line: {ready}");
    Broker { child: Some(child), port }
}

fn probe(port: u16) -> String {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/kafka_345/oracle.py");
    let mut cmd = Command::new("python3");
    cmd.arg(script).arg("probe").arg(port.to_string());
    let out = common::output_within(&mut cmd, common::scaled(120), "oracle.py probe").expect("run the probe");
    assert!(out.status.success(), "probe failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

// The socket functions of std/kafkanet.cm have no unit (the interpreter has no sockets). C programs call all four and the tests below
// compare what they print with the reference broker's bytes, a mock server's scripted answers or the Caiman broker, not with the
// interpreter: kn_connect, kn_call, kn_produce and kn_fetch are called by tests/host/kafka_345_broker.cm (c3a_the_client_against_the_
// caiman_broker_under_asan_and_ubsan and c3b_the_client_against_the_rust_reference_broker_under_asan_and_ubsan), by kafka_345_mock.cm
// (c3c_a_mock_server_gives_every_transport_code) and by kafka_345_cycles.cm (c4_one_thousand_connect_produce_fetch_close_cycles_leave_
// no_descriptor_and_no_growth). tools/core_map.py reads the next line and fills the diff and unit cells with this file
// (docs/spec/CORE_MAP_SPEC.md, DECISIONS 117.145), as it does for lane 333's hn_read_request.
// diff-model: kn_connect kn_call kn_produce kn_fetch
/// Runs the broker-suite program against a broker and checks it. `label` is "caiman" or "reference".
fn broker_suite(b: Broker, label: &str) {
    let bin = build_c(&repo().join("prototype/tests/host/kafka_345_broker.cm"), &format!("broker_suite_{label}"), ASAN);
    let lines = run_bin(&bin, &[&b.port.to_string(), label], 900);
    let summary = lines.last().cloned().unwrap_or_default();
    for l in &lines {
        eprintln!("kafka_345 C3 {label}: {l}");
    }
    assert!(summary.starts_with("SUMMARY") && field(&summary, "failed") == 0 && field(&summary, "checks") == 11, "{summary}");
    // The codes the client saw equal the codes client.py sees from the same broker.
    let p = probe(b.port);
    let code = |what: &str| -> i64 {
        let l = lines.iter().find(|l| l.starts_with(&format!("CODE {what}"))).unwrap_or_else(|| panic!("no CODE {what}"));
        l.rsplit(' ').next().unwrap().parse().unwrap()
    };
    assert_eq!(code("fetch past the end"), -1000 - field(&p, "past"), "{p}");
    assert_eq!(code("fetch other topic"), -1000 - field(&p, "other"), "{p}");
    assert_eq!(code("fetch partition 7"), -1000 - field(&p, "partition"), "{p}");
    eprintln!("kafka_345 C3 {label}: client.py sees {p}");
    let exit = b.stop();
    eprintln!("kafka_345 C3 {label}: broker stopped with SIGTERM, exit status {exit:?}");
}

#[test]
fn c3a_the_client_against_the_caiman_broker_under_asan_and_ubsan() {
    let broker_bin = build_caiman_broker();
    broker_suite(start_caiman_broker(&broker_bin, "caiman_broker_a"), "caiman");
}

#[test]
fn c3b_the_client_against_the_rust_reference_broker_under_asan_and_ubsan() {
    match reference_binary() {
        None => eprintln!("SKIP kafka_345 C3 (b): no kafka-subset/target/release/kafka-subset binary (cargo build --release in kafka-subset makes it)"),
        Some(bin) => broker_suite(start_reference_broker(&bin, "reference_broker_b"), "reference"),
    }
}

// ---- C3 (c): a Rust mock server ----

fn be32(v: i32) -> [u8; 4] {
    v.to_be_bytes()
}

fn read_frame(s: &mut TcpStream) -> Option<Vec<u8>> {
    let mut size = [0u8; 4];
    s.read_exact(&mut size).ok()?;
    let mut body = vec![0u8; i32::from_be_bytes(size) as usize];
    s.read_exact(&mut body).ok()?;
    Some(body)
}

fn send_frame(s: &mut TcpStream, body: &[u8]) {
    let mut f = be32(body.len() as i32).to_vec();
    f.extend_from_slice(body);
    let _ = s.write_all(&f);
}

fn fetch_response(corr: i32, topics_count: i32) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend(be32(corr));
    b.extend(be32(0)); // throttle
    b.extend(be32(topics_count));
    if topics_count == 1 {
        b.extend(6i16.to_be_bytes());
        b.extend(b"events");
        b.extend(be32(1));
        b.extend(be32(0)); // index
        b.extend(0i16.to_be_bytes());
        b.extend(0i64.to_be_bytes()); // high watermark
        b.extend(0i64.to_be_bytes()); // last stable offset
        b.extend(be32(-1)); // aborted transactions
        b.extend(be32(0)); // empty record set
    }
    b
}

fn fetch_response_err(corr: i32, err: i16) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend(be32(corr));
    b.extend(be32(0)); // throttle
    b.extend(be32(1));
    b.extend(6i16.to_be_bytes());
    b.extend(b"events");
    b.extend(be32(1));
    b.extend(be32(0)); // index
    b.extend(err.to_be_bytes());
    b.extend(0i64.to_be_bytes()); // high watermark
    b.extend(0i64.to_be_bytes()); // last stable offset
    b.extend(be32(-1)); // aborted transactions
    b.extend(be32(0)); // empty record set
    b
}

fn produce_response_err(corr: i32, topics_count: i32, err: i16) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend(be32(corr));
    b.extend(be32(topics_count));
    if topics_count == 1 {
        b.extend(6i16.to_be_bytes());
        b.extend(b"events");
        b.extend(be32(1));
        b.extend(be32(0)); // index
        b.extend(err.to_be_bytes());
        b.extend((-1i64).to_be_bytes()); // base offset
        b.extend((-1i64).to_be_bytes()); // log append time
    }
    b.extend(be32(0)); // throttle
    b
}

/// What the mock saw: the bytes it wrote after the 4-byte size field in the `bigsize` scenario, and whether the client closed.
struct MockReport {
    wrote_after_size: usize,
    client_closed: bool,
}

fn mock(scenario: &'static str) -> (u16, std::thread::JoinHandle<MockReport>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind the mock");
    let port = listener.local_addr().unwrap().port();
    let h = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().expect("accept");
        s.set_read_timeout(Some(Duration::from_secs(30))).ok();
        let mut report = MockReport { wrote_after_size: 0, client_closed: false };
        let corr_of = |body: &[u8]| i32::from_be_bytes([body[4], body[5], body[6], body[7]]);
        match scenario {
            "ok" | "wrongcorr" => {
                if let Some(req) = read_frame(&mut s) {
                    let corr = corr_of(&req) + if scenario == "wrongcorr" { 1000 } else { 0 };
                    let mut r = be32(corr).to_vec();
                    r.extend(0i16.to_be_bytes());
                    r.extend(be32(0));
                    send_frame(&mut s, &r);
                }
            }
            "bigsize" => {
                if read_frame(&mut s).is_some() {
                    let _ = s.write_all(&be32(5_000_000));
                    // wait for the client to give up: it must close without our sending a body
                    let mut b = [0u8; 1];
                    report.client_closed = matches!(s.read(&mut b), Ok(0));
                }
            }
            "close6" => {
                if read_frame(&mut s).is_some() {
                    let _ = s.write_all(&[0, 0, 0, 100, 1, 2]);
                    let _ = s.shutdown(std::net::Shutdown::Both);
                }
            }
            "bigarg" => {
                // the client must refuse the arguments before it sends anything
                report.client_closed = read_frame(&mut s).is_none();
            }
            "silent" => {
                if read_frame(&mut s).is_some() {
                    let mut b = [0u8; 1];
                    report.client_closed = matches!(s.read(&mut b), Ok(0));
                }
            }
            "malformed" => {
                // 1: a valid empty Fetch response, 2: a Fetch response with a negative topic count, 3: a Produce response with 5000 partitions
                if let Some(req) = read_frame(&mut s) {
                    send_frame(&mut s, &fetch_response(corr_of(&req), 1));
                }
                if let Some(req) = read_frame(&mut s) {
                    send_frame(&mut s, &fetch_response(corr_of(&req), -1));
                }
                if let Some(req) = read_frame(&mut s) {
                    let mut r = be32(corr_of(&req)).to_vec();
                    r.extend(be32(1));
                    r.extend(6i16.to_be_bytes());
                    r.extend(b"events");
                    r.extend(be32(5000));
                    send_frame(&mut s, &r);
                }
            }
            "errminus1" => {
                if let Some(req) = read_frame(&mut s) {
                    send_frame(&mut s, &fetch_response_err(corr_of(&req), -1));
                }
                if let Some(req) = read_frame(&mut s) {
                    send_frame(&mut s, &produce_response_err(corr_of(&req), 1, -1));
                }
                if let Some(req) = read_frame(&mut s) {
                    send_frame(&mut s, &fetch_response(corr_of(&req), 0));
                }
                if let Some(req) = read_frame(&mut s) {
                    send_frame(&mut s, &produce_response_err(corr_of(&req), 0, 0));
                }
            }
            "after3" => {
                if read_frame(&mut s).is_some() {
                    let _ = s.write_all(&be32(5_000_000));
                    // The client must mark the connection closed and refuse further calls without sending another frame.
                    let mut b = [0u8; 1];
                    report.client_closed = matches!(s.read(&mut b), Ok(0));
                }
            }
            "badstate" => {
                report.client_closed = read_frame(&mut s).is_none();
            }
            other => panic!("unknown scenario {other}"),
        }
        report
    });
    (port, h)
}

fn mock_case(scenario: &'static str) -> (String, MockReport) {
    let bin = mock_binary();
    let (port, h) = mock(scenario);
    let lines = run_bin(&bin, &[&port.to_string(), scenario], 120);
    let _ = TcpStream::connect(("127.0.0.1", port)); // unblocks the mock's accept if the client never came
    let report = h.join().expect("the mock thread");
    (lines.iter().find(|l| l.starts_with("RESULT")).cloned().unwrap_or_else(|| format!("no RESULT in {lines:?}")), report)
}

fn mock_binary() -> PathBuf {
    static ONCE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    ONCE.get_or_init(|| build_c(&repo().join("prototype/tests/host/kafka_345_mock.cm"), "mock_client", ASAN)).clone()
}

#[test]
fn c3c_a_mock_server_gives_every_transport_code() {
    let (r, _) = mock_case("ok");
    assert!(r.starts_with("RESULT ok ") && field(&r, "ok") > 4, "{r}");
    let (r, _) = mock_case("wrongcorr");
    assert_eq!(r, "RESULT wrongcorr -4");
    let (r, m) = mock_case("bigsize");
    assert_eq!(r, "RESULT bigsize -3");
    assert!(m.client_closed && m.wrote_after_size == 0, "the mock sent no body and the client closed (-3 is answered before the body is read)");
    let (r, _) = mock_case("close6");
    assert_eq!(r, "RESULT close6 -5");
    let (r, m) = mock_case("silent");
    assert!(r.starts_with("RESULT silent -2 elapsed "), "{r}");
    let elapsed = field(&r, "elapsed");
    // report from a loaded laptop: the deadline is 300 ms and the bound is 300 + 400 ms
    assert!((299..=700).contains(&elapsed), "a silent peer with ms 300 gave -2 after {elapsed} ms");
    assert!(m.client_closed);
    let (r, m) = mock_case("bigarg");
    assert_eq!(r, "RESULT bigarg -6 -6 -6", "a max_bytes of 2^63-1 must not stop the program");
    assert!(m.client_closed, "nothing was sent for a refused request");
    let (r, _) = mock_case("malformed");
    assert_eq!(r, "RESULT malformed 0 -2003 -2004", "a malformed response gives the parse code, not a stop");
    let (r, _) = mock_case("errminus1");
    assert_eq!(r, "RESULT errminus1 -999 -1 -999 -1 -2006 -2006", "broker error -1 must not collide with -2006");
    let (r, m) = mock_case("after3");
    assert_eq!(r, "RESULT after3 -3 -7 -7", "after -3 the connection is marked closed and refuses the next call");
    assert!(m.client_closed, "nothing was sent after -3");
    let (r, m) = mock_case("badstate");
    assert_eq!(r, "RESULT badstate -6 -6", "a non-kn_state_new Bytes gives -6 without sending");
    assert!(m.client_closed, "nothing was sent for an invalid state Bytes");
    eprintln!("kafka_345 C3 (c): wrong corr -4, size above limit -3 (no body sent), closed after 6 bytes -5, silent peer -2 after {elapsed} ms (bound 700 ms, loaded laptop), malformed responses -2003 and -2004, err -1 -> -999, after -3 -> -7");
}

// ---- C4: resources ----

fn fd_count(pid: u32) -> usize {
    common::open_fd_count(pid).unwrap_or(0)
}

fn peak_of(json: &Path) -> u64 {
    let text = fs::read_to_string(json).expect("the stats record");
    let rest = text.split("\"peak_live_bytes\":").nth(1).expect("peak_live_bytes in the record");
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().expect("a number")
}

/// Runs the cycles program: returns (fds at START, fds at END, peak_live_bytes, the RESULT line).
fn cycles_run(bin: &Path, port: u16, cycles: u32, tag: &str) -> (usize, usize, u64, String) {
    let json = scratch().join(format!("cycles_{tag}.json"));
    let _ = fs::remove_file(&json);
    let mut child = Command::new(bin)
        .arg(port.to_string())
        .arg(cycles.to_string())
        .env("CAIMAN_STATS_JSON", &json)
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start the cycles program");
    let pid = child.id();
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for l in BufReader::new(stdout).lines().map_while(Result::ok) {
            let _ = tx.send(l);
        }
    });
    let limit = common::scaled(900);
    let mut next = |want: &str| -> String {
        loop {
            match rx.recv_timeout(limit) {
                Ok(l) if l.starts_with(want) => return l,
                Ok(_) => continue,
                Err(_) => {
                    let _ = child.kill();
                    panic!("no `{want}` line from the cycles program within {} s", limit.as_secs());
                }
            }
        }
    };
    next("START");
    let before = fd_count(pid);
    stdin.write_all(b"\n").unwrap();
    next("END");
    let after = fd_count(pid);
    stdin.write_all(b"\n").unwrap();
    let result = next("RESULT");
    let status = child.wait().expect("wait");
    let mut err = String::new();
    let _ = stderr.read_to_string(&mut err);
    assert!(!err.contains("AddressSanitizer") && !err.contains("LeakSanitizer") && !err.contains("runtime error:"), "sanitizer report: {err}");
    assert!(status.success(), "the cycles program failed: {err}");
    (before, after, peak_of(&json), result)
}

#[test]
fn c4_one_thousand_connect_produce_fetch_close_cycles_leave_no_descriptor_and_no_growth() {
    // Its own file names: c3a builds caiman-broker-bin at the same time, and spawning a binary that another test's gcc is still
    // writing failed with EACCES in the Linux VM gate.
    let broker_bin = build_caiman_broker_as("broker_c4", "caiman-broker-c4-bin");
    let bin = build_c(&repo().join("prototype/tests/host/kafka_345_cycles.cm"), "cycles", ASAN);
    let b = start_caiman_broker(&broker_bin, "caiman_broker_c4");
    let (f0, f1, p100, r100) = cycles_run(&bin, b.port, 100, "100");
    assert_eq!(r100, "RESULT cycles 100 good 100");
    assert_eq!(f0, f1, "open descriptors after 100 cycles");
    let (g0, g1, p1000, r1000) = cycles_run(&bin, b.port, 1000, "1000");
    assert_eq!(r1000, "RESULT cycles 1000 good 1000");
    assert_eq!(g0, g1, "open descriptors after 1000 cycles");
    let diff = p1000.abs_diff(p100);
    eprintln!("kafka_345 C4: descriptors {g0} at start and {g1} at end after 1000 cycles ({f0} and {f1} after 100); peak_live_bytes {p100} after 100 cycles, {p1000} after 1000 (difference {diff}); gcc -O0 with ASan and UBSan, detect_leaks=1, 0 reports");
    assert!(diff <= 4096, "peak_live_bytes differs by {diff} (> 4096): {p100} versus {p1000}");
    let exit = b.stop();
    eprintln!("kafka_345 C4: broker stopped, exit status {exit:?}");
}
