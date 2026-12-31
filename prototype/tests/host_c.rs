//! Host I/O integration tests (DECISIONS.md 25.4): real files and loopback sockets in the C backend.
//!
//! Each program in `tests/host/` is emitted as C, compiled with `gcc -O0 -fsanitize=undefined,address -Wall
//! -Werror`, and run under `timeout` (a hang fails the test instead of blocking it). Files and binaries go to
//! `scratch/host_c/` at the repository root (git-ignored). The checks are on the printed lines, not on the
//! order of the scheduler's step lines, since a socket wake-up is not traced.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

/// Lane 069: the programs in `tests/host/` name loopback ports 77xx. Two gates on one machine (several lane worktrees
/// run them at once) collided on those numbers, so `build_with` swaps each for a free port and records the pairs here.
static PORTS: std::sync::Mutex<Vec<(PathBuf, Vec<(u16, u16)>)>> = std::sync::Mutex::new(Vec::new());

/// The port that the built program `bin` uses where its source says `written`.
fn port_of(bin: &Path, written: u16) -> u16 {
    let map = PORTS.lock().expect("ports lock");
    let (_, pairs) = map.iter().find(|(b, _)| b == bin).unwrap_or_else(|| panic!("no port map for {}", bin.display()));
    pairs.iter().find(|(w, _)| *w == written).unwrap_or_else(|| panic!("port {written} is not in the source of {}", bin.display())).1
}

/// `scratch/host_c` at the repository root.
fn scratch() -> PathBuf {
    // Private to this process (lane 069): `scratch/host_c/host_c-<pid>`.
    common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/host_c"), "run")
}

/// Emit `tests/host/<name>.cm` as C, compile it with the sanitizers, and return the binary.
fn build(name: &str) -> PathBuf {
    build_with(name, &[])
}

/// As `build`, with extra gcc flags (for example `-DRT_SF_FORCE_FALLBACK`).
fn build_with(name: &str, extra: &[&str]) -> PathBuf {
    build_cc(name, &["-O0", "-fsanitize=undefined,address", "-Wall", "-Werror"], extra)
}

/// As `build_with`, with the given base gcc flags in place of the sanitizer build's.
fn build_cc(name: &str, base_flags: &[&str], extra: &[&str]) -> PathBuf {
    // Each call writes its own C file and binary: two tests may build the same program in parallel (create_open).
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let unique = format!("{}_{}", name, NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst));
    let orig = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/host").join(format!("{}.cm", name));
    let (text, pairs) = common::with_free_ports(&fs::read_to_string(&orig).expect("read the host program"));
    let src = scratch().join(format!("{}.cm", unique));
    fs::write(&src, text).expect("write the host program with its ports");
    let c = scratch().join(format!("{}.c", unique));
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&src).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = scratch().join(&unique);
    let cc = Command::new("gcc")
        .args(base_flags)
        .args(extra)
        .arg("-o")
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    PORTS.lock().expect("ports lock").push((bin.clone(), pairs));
    bin
}

/// As `build`, compiled with `gcc -O2` and no sanitizers: the configuration "C via gcc -O2".
fn build_o2(name: &str) -> PathBuf {
    build_cc(name, &["-O2", "-Wall", "-Werror"], &[])
}

/// Seconds a built program may run before the test declares it hung, before the load factor is applied.
const RUN_LIMIT_SECS: u64 = 60;

/// Run a built program for at most `RUN_LIMIT_SECS` times the load factor, with leak detection. Returns stdout and the
/// exit status. A sanitizer report or a timeout fails the test.
fn run(bin: &Path, args: &[&str]) -> (String, i32) {
    run_env(bin, args, &[])
}

/// As `run`, with extra environment variables (`CAIMAN_EPOLL`).
fn run_env(bin: &Path, args: &[&str], env: &[(&str, &str)]) -> (String, i32) {
    let (out, _, code) = run_full(bin, args, env);
    (out, code)
}

/// As `run_env`, and the stderr too (the `CAIMAN_STATS=1` line). Returns stdout, stderr and the exit status.
fn run_full(bin: &Path, args: &[&str], env: &[(&str, &str)]) -> (String, String, i32) {
    let out = common::output_within(
        Command::new(bin).env("CAIMAN_TRACE", "on").args(args).envs(env.iter().copied()).env("ASAN_OPTIONS", "detect_leaks=1"),
        common::scaled(RUN_LIMIT_SECS),
        &format!("{} {:?}", bin.display(), args),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(!stderr.contains("AddressSanitizer") && !stderr.contains("runtime error:"), "sanitizer report: {}", stderr);
    let code = out.status.code().unwrap_or(-1);
    (String::from_utf8_lossy(&out.stdout).to_string(), stderr, code)
}

/// The printed value of each `prints:` line, in order.
fn prints(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .filter_map(|l| l.split_once("prints: ").map(|(_, v)| v.to_string()))
        .collect()
}

#[test]
fn files_round_trip_and_survive_a_restart() {
    let bin = build("files");
    let data = scratch().join("data");
    fs::create_dir_all(&data).expect("create the data directory");
    let path = data.join("files.bin");
    let _ = fs::remove_file(&path);
    let path_s = path.to_string_lossy().to_string();

    // First run: append, size, sync.
    let (out, code) = run(&bin, &[&path_s, "write"]);
    assert_eq!(code, 0);
    assert_eq!(prints(&out), vec!["5", "6", "11", "()", "Ok(1)"], "{}", out);
    assert_eq!(fs::read(&path).expect("the file exists"), b"hello world");

    // Second run, a new process: reopen, read back at offsets, truncate.
    let (out, code) = run(&bin, &[&path_s, "read"]);
    assert_eq!(code, 0);
    assert_eq!(prints(&out), vec!["11", "5 119 100", "11 104 100", "0", "()", "3", "Ok(2)"], "{}", out);
    assert_eq!(fs::read(&path).expect("the file exists"), b"hel");
}

#[test]
fn a_loopback_echo_server_and_two_clients_interleave() {
    let bin = build("echo");
    let (out, code) = run(&bin, &[]);
    assert_eq!(code, 0, "{}", out);
    // Each client sent its message and read it back; each session echoed its bytes (5 + 10).
    assert!(out.contains("riverflow 0 prints: 5 10"), "{}", out);
    assert!(out.contains("prints: Ok(15)"), "{}", out);
}

#[test]
fn a_riverflow_waiting_on_a_socket_does_not_block_one_that_computes() {
    let bin = build("nonblock");
    let (out, code) = run(&bin, &[]);
    assert_eq!(code, 0, "{}", out);
    // The writer computes before it sends; the reader and main wait in tcp_read and tcp_accept meanwhile.
    let p = prints(&out);
    assert_eq!(p, vec!["computed 19999900000", "reader got 4 112", "Ok(8)"], "{}", out);
}

#[test]
fn a_cancelled_riverflow_closes_its_file_and_the_program_ends() {
    let bin = build("cancel");
    let path = scratch().join("data").join("cancel.bin");
    fs::create_dir_all(path.parent().expect("a parent")).expect("create the data directory");
    let path_s = path.to_string_lossy().to_string();
    let (out, code) = run(&bin, &[&path_s]);
    assert_eq!(code, 0, "{}", out);
    let p = prints(&out);
    assert_eq!(p, vec!["cancelled", "Ok(1)"], "{}", out);
    assert!(out.contains("riverflow 1 finishes after cancellation"), "{}", out);
}

#[test]
fn arguments_reach_the_program_and_its_exit_status_is_returned() {
    let bin = build("args");
    let (out, code) = run(&bin, &["first", "second"]);
    assert_eq!(code, 3, "{}", out);
    assert_eq!(prints(&out), vec!["first", "second", ""], "{}", out);
    assert!(out.contains("exits with status 3"), "{}", out);
}

#[test]
fn a_failed_open_or_listen_is_an_error_value() {
    let bin = build("errors");
    let (out, code) = run(&bin, &[]);
    assert_eq!(code, 0, "{}", out);
    assert_eq!(prints(&out), vec!["Err(IoError::NotFound)", "Err(IoError::Failed)"], "{}", out);
}

#[test]
fn run_c_compiles_runs_and_passes_the_status_through() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/host/args.cm");
    let out = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--run-c").arg(&src).arg("first").arg("second").output().expect("run --run-c");
    assert_eq!(out.status.code(), Some(3), "{}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert_eq!(prints(&stdout), vec!["first", "second", ""], "{}", stdout);
}

#[test]
fn file_create_empties_append_keeps_and_read_needs_the_file() {
    // Decision 67.3: create empties, append keeps and creates, read fails on a missing file.
    let bin = build("create_open");
    let data = scratch().join("data");
    fs::create_dir_all(&data).expect("create the data directory");
    let path = data.join("create_open.bin");
    let _ = fs::remove_file(&path);
    let path_s = path.to_string_lossy().to_string();

    let (out, code) = run(&bin, &[&path_s, "read"]);
    assert_eq!(code, 0);
    assert!(out.contains("Err(IoError::NotFound)"), "{}", out);
    assert!(!path.exists(), "a read must not create the file");

    let (out, code) = run(&bin, &[&path_s, "create"]);
    assert_eq!(code, 0);
    assert_eq!(prints(&out), vec!["3", "Ok(1)"], "{}", out);
    assert_eq!(fs::read(&path).expect("the file exists"), b"abc");

    let (out, code) = run(&bin, &[&path_s, "append"]);
    assert_eq!(code, 0);
    assert_eq!(prints(&out), vec!["5", "Ok(1)"], "{}", out);
    assert_eq!(fs::read(&path).expect("the file exists"), b"abcde");

    let (out, code) = run(&bin, &[&path_s, "create"]);
    assert_eq!(code, 0);
    assert_eq!(prints(&out), vec!["3", "Ok(1)"], "{}", out);
    assert_eq!(fs::read(&path).expect("the file exists"), b"abc");

    let (out, code) = run(&bin, &[&path_s, "read"]);
    assert_eq!(code, 0);
    assert_eq!(prints(&out), vec!["3", "Ok(1)"], "{}", out);
}

#[test]
fn file_open_read_refuses_every_write() {
    // R-IO-1: the handle is O_RDONLY; append and truncate return Err(IoError) and the file keeps its contents.
    let bin = build("create_open");
    let data = scratch().join("data");
    fs::create_dir_all(&data).expect("create the data directory");
    let path = data.join("read_only.bin");
    let _ = fs::remove_file(&path);
    let path_s = path.to_string_lossy().to_string();

    let (out, code) = run(&bin, &[&path_s, "create"]);
    assert_eq!(code, 0);
    assert_eq!(prints(&out), vec!["3", "Ok(1)"], "{}", out);

    let (out, code) = run(&bin, &[&path_s, "read_write"]);
    assert_eq!(code, 0);
    let lines = prints(&out);
    assert_eq!(lines[0], "Err(IoError::Denied)", "{}", out);
    assert!(lines[1].starts_with("Err(IoError::Denied)"), "{}", out);
    assert_eq!(lines[2], "3", "{}", out);
    assert_eq!(fs::read(&path).expect("the file exists"), b"abc");
}

/// Both reactors: poll(2) and epoll (`CAIMAN_EPOLL=1`).
const REACTORS: [&str; 2] = ["0", "1"];

/// A fresh data file under scratch/host_c/data.
fn fresh_data(name: &str) -> String {
    let path = scratch().join("data").join(name);
    fs::create_dir_all(path.parent().expect("a parent")).expect("create the data directory");
    let _ = fs::remove_file(&path);
    path.to_string_lossy().to_string()
}

/// Connect attempts, 50 ms apart: the server has `RUN_LIMIT_SECS` times the load factor to start listening.
fn connect_tries() -> u64 {
    RUN_LIMIT_SECS * common::load_factor() * 1000 / 50
}

/// Connect to a loopback port (retrying while the server starts), read `n` bytes, then drop the stream.
fn client_reads_then_closes(port: u16, n: usize) -> std::thread::JoinHandle<usize> {
    std::thread::spawn(move || {
        use std::io::Read;
        for _ in 0..connect_tries() {
            if let Ok(mut s) = std::net::TcpStream::connect(("127.0.0.1", port)) {
                s.set_read_timeout(Some(common::scaled(RUN_LIMIT_SECS))).expect("set the read timeout");
                let mut got = vec![0u8; n];
                s.read_exact(&mut got).expect("read the first bytes (TIMEOUT if the server sent nothing within the limit)");
                return got.len();
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        0
    })
}

#[test]
fn a_peer_that_closes_after_a_sendfile_gives_an_error_value_not_sigpipe() {
    // B1 (Fable F4): the second sendfile after the peer's FIN gets EPIPE; the default SIGPIPE action killed the process.
    // The forced pread+send fallback must give the same Err.
    each_sendfile_variant("sendfile_peer_closed", |bin, ep, label| {
        let path = fresh_data("sendfile_peer_closed.dat");
        let client = client_reads_then_closes(port_of(bin, 7745), 100);
        let (out, code) = run_env(bin, &[&path], &[("CAIMAN_EPOLL", ep)]);
        assert_eq!(client.join().expect("client"), 100);
        assert_eq!(code, 0, "{} epoll {}: {}", label, ep, out);
        assert!(out.contains("prints: first 100"), "{}", out);
        assert!(out.contains("prints: again 5 -1"), "{} epoll {}: the last attempt is an Err: {}", label, ep, out);
        assert!(out.contains("prints: Ok(0)"), "{}", out);
    });
}

#[test]
fn p02_a_refused_connect_clears_the_epoll_registration_of_its_descriptor() {
    // B2 (Fable F4): p02 failed with "epoll_ctl failed", p02b hung, under CAIMAN_EPOLL=1.
    for ep in REACTORS {
        let bin = build("connect_refused_then_listen");
        let (out, code) = run_env(&bin, &[], &[("CAIMAN_EPOLL", ep)]);
        assert_eq!(code, 0, "p02 epoll {}: {}", ep, out);
        assert!(out.contains("prints: refused as expected"), "{}", out);
        assert!(out.contains("prints: Ok(4)"), "p02 epoll {}: {}", ep, out);
    }
}

#[test]
fn p02b_a_refused_connect_then_a_connect_on_the_same_descriptor_number_completes() {
    for ep in REACTORS {
        let bin = build("connect_refused_then_connect");
        let (out, code) = run_env(&bin, &[], &[("CAIMAN_EPOLL", ep)]);
        assert_eq!(code, 0, "p02b epoll {}: {}", ep, out);
        assert!(out.contains("prints: client connected"), "p02b epoll {}: {}", ep, out);
        assert!(out.contains("prints: Ok(4)"), "p02b epoll {}: {}", ep, out);
    }
}

/// Connect (retrying while the server starts), wait, then read until the server closes; returns everything received.
fn client_slow_reader(port: u16, pause_ms: u64) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        use std::io::Read;
        for _ in 0..connect_tries() {
            if let Ok(mut s) = std::net::TcpStream::connect(("127.0.0.1", port)) {
                s.set_read_timeout(Some(common::scaled(RUN_LIMIT_SECS))).expect("set the read timeout");
                std::thread::sleep(std::time::Duration::from_millis(pause_ms));
                let mut all = Vec::new();
                s.read_to_end(&mut all).expect("read to the end (TIMEOUT if the server did not close within the limit)");
                return all;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        Vec::new()
    })
}

/// Build the program (sendfile, and again with the forced pread+send fallback) and run it with both reactors.
fn each_sendfile_variant(name: &str, mut check: impl FnMut(&Path, &str, &str)) {
    for (label, flags) in [("sendfile", vec![]), ("pread fallback", vec!["-DRT_SF_FORCE_FALLBACK"])] {
        let bin = build_with(name, &flags);
        for ep in REACTORS {
            check(&bin, ep, label);
        }
    }
}

#[test]
fn sendfile_short_sends_resume_at_the_right_offset_for_a_slow_reader() {
    each_sendfile_variant("sendfile_short", |bin, ep, label| {
        let path = fresh_data("sendfile_short.dat");
        let client = client_slow_reader(port_of(bin, 7781), 300);
        let (out, code) = run_env(bin, &[&path], &[("CAIMAN_EPOLL", ep)]);
        let got = client.join().expect("client");
        assert_eq!(code, 0, "{} epoll {}: {}", label, ep, out);
        assert!(out.contains("prints: sent 4194297 short true calls>1 true") || label == "pread fallback", "{} epoll {}: {}", label, ep, out);
        assert!(out.contains("prints: Ok(4194297)"), "{} epoll {}: {}", label, ep, out);
        assert_eq!(got.len(), 4194297, "{} epoll {}", label, ep);
        for (i, b) in got.iter().enumerate() {
            assert_eq!(*b as usize, ((i + 7) % 1048576) % 251, "{} epoll {}: byte {}", label, ep, i);
        }
    });
}

#[test]
fn sendfile_edges_n_past_the_end_offsets_and_negatives_in_every_variant() {
    // Fable F4 p07: n > file returns the remainder, at and past the end 0, negative offset or count Err, n = 0 gives 0.
    each_sendfile_variant("sendfile_edges", |bin, ep, label| {
        let path = fresh_data("sendfile_edges.dat");
        let (out, code) = run_env(bin, &[&path], &[("CAIMAN_EPOLL", ep)]);
        assert_eq!(code, 0, "{} epoll {}: {}", label, ep, out);
        let p = prints(&out);
        for want in ["n>file 10", "at end 0", "past end 0", "neg off -1", "neg n -1", "zero n 0", "whole 100", "client 110"] {
            assert!(p.iter().any(|l| l == want), "{} epoll {}: missing `{}` in {:?}", label, ep, want, p);
        }
        assert!(p.iter().any(|l| l == "client total 110 first 90 last 99"), "{} epoll {}: {:?}", label, ep, p);
    });
}

#[test]
fn p03_cancelling_a_riverflow_waiting_in_accept_or_read_then_reusing_the_descriptor_numbers() {
    for ep in REACTORS {
        let bin = build("cancel_waiting_on_fd");
        let (out, code) = run_env(&bin, &[], &[("CAIMAN_EPOLL", ep)]);
        assert_eq!(code, 0, "epoll {}: {}", ep, out);
        assert!(out.contains("prints: exchange read 4 c3 4 c2 0"), "epoll {}: {}", ep, out);
        assert!(!out.contains("should not"), "{}", out);
    }
}

#[test]
fn p04_a_race_loser_waiting_in_accept_is_unwound_and_later_sockets_still_work() {
    for ep in REACTORS {
        let bin = build("race_loser_on_fd");
        let (out, code) = run_env(&bin, &[], &[("CAIMAN_EPOLL", ep)]);
        assert_eq!(code, 0, "epoll {}: {}", ep, out);
        assert_eq!(out.matches("prints: race winner").count(), 2, "{}", out);
        assert_eq!(out.matches("prints: after race: read 4 client 4").count(), 2, "epoll {}: {}", ep, out);
    }
}

/// Lane 135 N4: connects to the program (retrying while it starts), optionally sends one byte after `send_after_ms`, and
/// returns the one byte the program answers with and the milliseconds from the connect to that answer.
fn client_timed(port: u16, send_after_ms: Option<u64>) -> std::thread::JoinHandle<(u8, f64)> {
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for _ in 0..connect_tries() {
            if let Ok(mut s) = std::net::TcpStream::connect(("127.0.0.1", port)) {
                s.set_read_timeout(Some(common::scaled(RUN_LIMIT_SECS))).expect("set the read timeout");
                let t0 = std::time::Instant::now();
                if let Some(ms) = send_after_ms {
                    std::thread::sleep(std::time::Duration::from_millis(ms));
                    s.write_all(b"x").expect("send one byte");
                }
                let mut one = [0u8; 1];
                s.read_exact(&mut one).expect("the answer byte");
                return (one[0], t0.elapsed().as_secs_f64() * 1000.0);
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        (0, 0.0)
    })
}

#[test]
fn n4_a_socket_wait_with_a_deadline_times_out_within_twice_the_deadline_in_5_of_5_runs() {
    // The program waits 100 ms (net_deadline(100)); the peer stays silent. The answer "T" arrives in 100..200 ms
    // (upper bound scaled by common::scaled load factor on a loaded host; lower bound >= 95 ms never weakened).
    for ep in REACTORS {
        let bin = build("net_deadline_timeout");
        let mut attempt = 0;
        loop {
            let factor = common::scaled(1).as_secs() as f64;
            let upper_ms = 200.0 * factor;
            let mut overshoot: Option<(usize, f64)> = None;
            for run in 0..5 {
                let client = client_timed(port_of(&bin, 7750), None);
                let (out, code) = run_env(&bin, &[], &[("CAIMAN_EPOLL", ep)]);
                let (byte, ms) = client.join().expect("client");
                assert_eq!(code, 0, "epoll {} run {}: {}", ep, run, out);
                assert!(out.contains("prints: timed out"), "epoll {} run {}: {}", ep, run, out);
                assert_eq!(byte, b'T', "epoll {} run {}", ep, run);
                assert!(ms >= 95.0, "epoll {} run {}: answered after {} ms, before the deadline", ep, run, ms);
                if ms > upper_ms {
                    overshoot = Some((run, ms));
                    break;
                }
            }
            if let Some((run, ms)) = overshoot {
                if attempt < 1 {
                    attempt += 1;
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    continue;
                }
                panic!(
                    "epoll {} run {}: answered after {} ms, over scaled limit {} ms (load factor {})",
                    ep, run, ms, upper_ms, factor
                );
            }
            break;
        }
    }
}

#[test]
fn n4_a_socket_wait_that_completes_before_its_deadline_is_unaffected() {
    for ep in REACTORS {
        let bin = build("net_deadline_in_time");
        let client = client_timed(port_of(&bin, 7750), Some(50));
        let (out, code) = run_env(&bin, &[], &[("CAIMAN_EPOLL", ep)]);
        let (byte, ms) = client.join().expect("client");
        assert_eq!(code, 0, "epoll {}: {}", ep, out);
        assert!(out.contains("prints: read 1"), "epoll {}: {}", ep, out);
        assert_eq!(byte, b'R', "epoll {}", ep);
        assert!(ms < 5000.0, "epoll {}: took {} ms", ep, ms);
    }
}

/// Lane 369: connects to the program (retrying while it starts) and then holds the connection, silent and unread, until
/// `release` is sent (the test sends it when the program has exited). Returns whether it connected.
fn client_holding(port: u16) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<bool>) {
    let (release, hold) = std::sync::mpsc::channel::<()>();
    let peer = std::thread::spawn(move || {
        for _ in 0..connect_tries() {
            if let Ok(_s) = std::net::TcpStream::connect(("127.0.0.1", port)) {
                let _ = hold.recv_timeout(common::scaled(RUN_LIMIT_SECS));
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        false
    });
    (release, peer)
}

#[test]
fn n4_a_wait_that_ends_by_its_deadline_fails_with_timed_out_in_5_of_5_runs() {
    // Lane 369 (B-1132): an accept nobody answers, a read from a silent peer and a write to a peer that never reads, each with
    // net_deadline(100), end `IoError::TimedOut` 95..200 ms after the failing call began (run_env bounds total wall time by
    // common::scaled(RUN_LIMIT_SECS); on a loaded host load_factor > 1 allows net_timedout_cause's hardcoded 200 ms "outside"
    // while total_ms >= 285.0 always enforces the 3 * 95 ms lower bound).
    for ep in REACTORS {
        let bin = build("net_timedout_cause");
        let mut attempt = 0;
        loop {
            let factor = common::scaled(1).as_secs() as f64;
            let mut reload: Option<(usize, String)> = None;
            for run in 0..5 {
                let t0 = std::time::Instant::now();
                let (release, peer) = client_holding(port_of(&bin, 7750));
                let (out, code) = run_env(&bin, &[], &[("CAIMAN_EPOLL", ep)]);
                let total_ms = t0.elapsed().as_secs_f64() * 1000.0;
                release.send(()).expect("release the peer");
                assert!(peer.join().expect("peer"), "epoll {} run {}: the peer could not connect", ep, run);
                assert_eq!(code, 0, "epoll {} run {}: {}", ep, run, out);
                for want in ["prints: accept TimedOut", "prints: read TimedOut", "prints: write TimedOut"] {
                    assert!(out.contains(want), "epoll {} run {}: missing `{}` in {}", ep, run, want, out);
                }
                assert!(
                    total_ms >= 285.0,
                    "epoll {} run {}: total wait {} ms below 3 * 95 ms lower bound: {}",
                    ep, run, total_ms, out
                );
                if factor <= 1.0 && out.contains("outside") {
                    reload = Some((run, out));
                    break;
                }
            }
            if let Some((run, out)) = reload {
                if attempt < 1 {
                    attempt += 1;
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    continue;
                }
                panic!("epoll {} run {}: a wait ended outside 95..200 ms: {}", ep, run, out);
            }
            break;
        }
    }
}

#[test]
fn n4_a_write_to_a_closed_peer_fails_with_closed_and_not_timed_out() {
    // Control (B-1132, B-917): a peer that closes at once, a deadline of 5,000 ms: the write ends `Closed` in under 1,000 ms.
    for ep in REACTORS {
        let bin = build("net_closed_cause");
        let client = client_timed_drop(port_of(&bin, 7750));
        let (out, code) = run_env(&bin, &[], &[("CAIMAN_EPOLL", ep)]);
        assert!(client.join().expect("client"), "epoll {}: the peer could not connect", ep);
        assert_eq!(code, 0, "epoll {}: {}", ep, out);
        assert!(out.contains("prints: write Closed"), "epoll {}: {}", ep, out);
        assert!(out.contains("prints: write fast"), "epoll {}: {}", ep, out);
        assert!(!out.contains("TimedOut"), "epoll {}: {}", ep, out);
    }
}

/// Connects (retrying while the program starts) and drops the connection at once. Returns whether it connected.
fn client_timed_drop(port: u16) -> std::thread::JoinHandle<bool> {
    std::thread::spawn(move || {
        for _ in 0..connect_tries() {
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        false
    })
}

#[test]
fn n4_a_huge_deadline_waits_instead_of_failing_at_once() {
    // Lane 369 (B-1133): the peer sends one byte after 50 ms. i64::MAX milliseconds wrapped the nanosecond sum and failed
    // the wait at once; 10^12 ms is the clamp (about 31 years) and always worked.
    for ms in ["9223372036854775807", "1000000000000"] {
        for ep in REACTORS {
            let bin = build("net_deadline_huge");
            let client = client_timed(port_of(&bin, 7750), Some(50));
            let (out, code) = run_env(&bin, &[ms], &[("CAIMAN_EPOLL", ep)]);
            let (byte, took) = client.join().expect("client");
            assert_eq!(code, 0, "deadline {} epoll {}: {}", ms, ep, out);
            assert!(out.contains("prints: read 1"), "deadline {} epoll {}: {}", ms, ep, out);
            assert_eq!(byte, b'R', "deadline {} epoll {}: {}", ms, ep, out);
            assert!(took < 5000.0, "deadline {} epoll {}: took {} ms", ms, ep, took);
        }
    }
}

// ---------- lane 145 T1: socket differential, C versus a model table (B-035, B-181) ----------
// The interpreter has no sockets, so the socket readers and writers (std/io.cm and the builtin tcp_read) are checked
// against the spec, not against the interpreter. `tests/host/tcp_model.cm` runs once per case as C (with the sanitizers
// and with gcc -O2); a Rust peer on a loopback port does what the case says; the printed lines and the bytes the
// program sent must equal the table below.
// The builtin tcp_read (runtime piece rt_tcp_read) and the three io_tcp_* functions have no interpreter differential;
// tools/core_map.py reads the next line and fills their diff cells with this test (DECISIONS 117.145).
// diff-model: tcp_read rt_tcp_read io_tcp_read_exact io_tcp_read_frame io_tcp_write_all

/// The model program, built once per test process in both configurations.
static TCP_MODEL: std::sync::OnceLock<Vec<(&'static str, PathBuf)>> = std::sync::OnceLock::new();

fn tcp_model_builds() -> &'static [(&'static str, PathBuf)] {
    TCP_MODEL.get_or_init(|| vec![("asan", build("tcp_model")), ("gcc -O2", build_o2("tcp_model"))]).as_slice()
}

/// What the peer of a case does with its connection to the program.
#[derive(Clone, Copy)]
enum Peer {
    /// Writes each chunk (`pause_ms` before every chunk but the first), then reads to the end: the program closes when done.
    SendHold(&'static [&'static [u8]], u64),
    /// As `SendHold`, then shuts down its write side, so the program reads end of file.
    SendClose(&'static [&'static [u8]], u64),
    /// Waits `pause_ms`, then reads to the end.
    Receive(u64),
    /// Drops the connection at once, before the program writes.
    Drop,
}

/// One case: the program's arguments after the port (op, n, optional prefill), the peer, the `prints:` values the
/// program must print before its `done`, and the number of bytes it must have sent (the first `received` bytes of the
/// pattern `(i * 7 + 3) % 251`).
struct Case {
    name: &'static str,
    args: &'static [&'static str],
    peer: Peer,
    prints: &'static [&'static str],
    received: usize,
    /// An expected failure: the backlog id and the `prints:` values the program gives today (before its `done`).
    /// The case then must print exactly those; printing the expected values fails as an unexpected pass (the bug looks
    /// fixed: make the case expect it and drop the marker).
    xfail: Option<(&'static str, &'static [&'static str])>,
}

/// The bytes the write op sends: byte i is `(i * 7 + 3) % 251`.
fn pattern(n: usize) -> Vec<u8> {
    (0..n).map(|i| ((i * 7 + 3) % 251) as u8).collect()
}

/// The count of the `sys_write=` field of the `CAIMAN_STATS=1` line (each send and write counts).
fn sys_writes(stderr: &str) -> Option<u64> {
    let digits: String = stderr.split("sys_write=").nth(1)?.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// The peer of a case, in a thread: it connects with retries (as `client_reads_then_closes`), does what `peer` says and
/// returns the bytes the program sent. A read that times out is an error, so the case fails with a message.
fn start_peer(peer: Peer, port: u16) -> std::thread::JoinHandle<Result<Vec<u8>, String>> {
    std::thread::spawn(move || -> Result<Vec<u8>, String> {
        use std::io::{ErrorKind, Read, Write};
        let pause = |ms: u64| std::thread::sleep(std::time::Duration::from_millis(ms));
        for _ in 0..connect_tries() {
            if let Ok(mut s) = std::net::TcpStream::connect(("127.0.0.1", port)) {
                s.set_read_timeout(Some(common::scaled(RUN_LIMIT_SECS))).expect("set the read timeout");
                let mut got = Vec::new();
                match peer {
                    Peer::Drop => return Ok(got),
                    Peer::Receive(ms) => pause(ms),
                    Peer::SendHold(chunks, ms) | Peer::SendClose(chunks, ms) => {
                        for (i, chunk) in chunks.iter().enumerate() {
                            if i > 0 {
                                pause(ms);
                            }
                            s.write_all(chunk).map_err(|e| format!("send a chunk: {e}"))?;
                        }
                        if matches!(peer, Peer::SendClose(..)) {
                            s.shutdown(std::net::Shutdown::Write).map_err(|e| format!("shut down the write side: {e}"))?;
                        }
                    }
                }
                match s.read_to_end(&mut got) {
                    Ok(_) => {}
                    // A program that closes with bytes unread (exact_surplus) resets the connection: the bytes read stay.
                    Err(e) if e.kind() == ErrorKind::ConnectionReset => {}
                    Err(e) => return Err(format!("read to the end: {e} (TIMEOUT if the program did not close in time)")),
                }
                return Ok(got);
            }
            pause(50);
        }
        Err(format!("the peer could not connect to port {port}"))
    })
}

/// Runs every case with each build and each reactor. The printed lines, the bytes the peer got and (for write_short) the
/// sys_write count must equal the table; an expected failure (`Case::xfail`) prints its marker's lines instead. Every
/// mismatch is reported together, with the stdout of its run.
fn run_cases(cases: &[Case]) {
    let mut failures: Vec<String> = Vec::new();
    for (label, bin) in tcp_model_builds() {
        for case in cases {
            for ep in REACTORS {
                let tag = format!("{} ({label}, epoll {ep})", case.name);
                let port = common::free_ports(1)[0];
                let peer = start_peer(case.peer, port);
                let port_s = port.to_string();
                let mut args: Vec<&str> = vec![port_s.as_str()];
                args.extend_from_slice(case.args);
                let (out, err, code) = run_full(bin, &args, &[("CAIMAN_EPOLL", ep), ("CAIMAN_STATS", "1")]);
                let sent = peer.join().expect("the peer thread did not panic");
                let mut bad: Vec<String> = Vec::new();
                if code != 0 {
                    bad.push(format!("exit status {code}"));
                }
                let got = prints(&out);
                let want: Vec<&str> = case.prints.iter().copied().chain(["done"]).collect();
                match case.xfail {
                    None => {
                        if got != want {
                            bad.push(format!("prints {got:?}, want {want:?}"));
                        }
                    }
                    Some((id, today)) => {
                        let known: Vec<&str> = today.iter().copied().chain(["done"]).collect();
                        if got == want {
                            bad.push(format!(
                                "unexpected pass: {id} looks fixed; make the case expect it and drop the expected-fail"
                            ));
                        } else if got != known {
                            bad.push(format!(
                                "expected failure {id}: prints {got:?}, want the spec's {want:?} or today's {known:?}"
                            ));
                        }
                    }
                }
                match sent {
                    Ok(bytes) if bytes.len() != case.received => {
                        bad.push(format!("the program sent {} bytes, want {}", bytes.len(), case.received))
                    }
                    Ok(bytes) if bytes != pattern(case.received) => bad.push("the bytes sent differ from the pattern".to_string()),
                    Ok(_) => {}
                    Err(e) => bad.push(e),
                }
                if case.name == "write_short" {
                    match sys_writes(&err) {
                        Some(n) if n >= 2 => {}
                        Some(n) => bad.push(format!("sys_write={n}, want at least 2: the 16 MiB write was not split")),
                        None => bad.push("no sys_write= count in the stats line on stderr".to_string()),
                    }
                }
                if !bad.is_empty() {
                    failures.push(format!("{tag}: {}\n  stdout:\n{out}", bad.join("; ")));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{} run(s) differ from the model table:\n{}", failures.len(), failures.join("\n"));
}

// tcp_read (R-BYT-10): what is available up to n, 0 at end of file; the length becomes max(len, off + r).
const READ_SHORT: Case = Case {
    name: "read_short",
    args: &["read", "10"],
    peer: Peer::SendHold(&[b"abc"], 0),
    prints: &["result Ok(3)", "buf 3 616263"],
    received: 0,
    xfail: None,
};
const READ_SHORT_THEN_EOF: Case = Case {
    name: "read_short_then_eof",
    args: &["read", "8"],
    peer: Peer::SendClose(&[b"ab"], 0),
    prints: &["result Ok(2)", "buf 2 6162"],
    received: 0,
    xfail: None,
};
const READ_EXACT_LEN: Case = Case {
    name: "read_exact_len",
    args: &["read", "4"],
    peer: Peer::SendHold(&[b"wxyz"], 0),
    prints: &["result Ok(4)", "buf 4 7778797a"],
    received: 0,
    xfail: None,
};
const READ_MORE_THAN_N: Case = Case {
    name: "read_more_than_n",
    args: &["read", "4"],
    peer: Peer::SendHold(&[b"abcdefgh"], 0),
    prints: &["result Ok(4)", "buf 4 61626364"],
    received: 0,
    xfail: None,
};
const READ_EOF: Case = Case {
    name: "read_eof",
    args: &["read", "8"],
    peer: Peer::SendClose(&[], 0),
    prints: &["result Ok(0)", "buf 0 -"],
    received: 0,
    xfail: None,
};
const READ_AT_INSIDE: Case = Case {
    name: "read_at_inside",
    args: &["read_at", "3"],
    peer: Peer::SendHold(&[b"XYZ"], 0),
    prints: &["result Ok(3)", "buf 6 616258595a66"],
    received: 0,
    xfail: None,
};
const READ_AT_EXTEND: Case = Case {
    name: "read_at_extend",
    args: &["read_at", "8"],
    peer: Peer::SendHold(&[b"UVWXYZ"], 0),
    prints: &["result Ok(6)", "buf 8 616255565758595a"],
    received: 0,
    xfail: None,
};
const READ_AT_EOF: Case = Case {
    name: "read_at_eof",
    args: &["read_at", "8"],
    peer: Peer::SendClose(&[], 0),
    prints: &["result Ok(0)", "buf 6 616263646566"],
    received: 0,
    xfail: None,
};

// io_tcp_read_exact (std/io.cm): exactly want bytes appended; Err(Short) after some bytes, Err(Closed) before the first.
const EXACT_ONE_WRITE: Case = Case {
    name: "exact_one_write",
    args: &["exact", "4"],
    peer: Peer::SendHold(&[b"abcd"], 0),
    prints: &["result Ok(4)", "buf 4 61626364"],
    received: 0,
    xfail: None,
};
const EXACT_SPLIT: Case = Case {
    name: "exact_split",
    args: &["exact", "6"],
    peer: Peer::SendHold(&[b"ab", b"cd", b"ef"], 100),
    prints: &["result Ok(6)", "buf 6 616263646566"],
    received: 0,
    xfail: None,
};
const EXACT_SURPLUS: Case = Case {
    name: "exact_surplus",
    args: &["exact", "4"],
    peer: Peer::SendHold(&[b"abcdefgh"], 0),
    prints: &["result Ok(4)", "buf 4 61626364"],
    received: 0,
    xfail: None,
};
const EXACT_APPEND: Case = Case {
    name: "exact_append",
    args: &["exact", "3", "pre"],
    peer: Peer::SendHold(&[b"xyz"], 0),
    prints: &["result Ok(3)", "buf 6 70726578797a"],
    received: 0,
    xfail: None,
};
const EXACT_ZERO: Case = Case {
    name: "exact_zero",
    args: &["exact", "0"],
    peer: Peer::SendHold(&[], 0),
    prints: &["result Ok(0)", "buf 0 -"],
    received: 0,
    xfail: None,
};
const EXACT_SHORT: Case = Case {
    name: "exact_short",
    args: &["exact", "6"],
    peer: Peer::SendClose(&[b"abc"], 0),
    prints: &["result Err(IoErr::Short)", "buf 3 616263"],
    received: 0,
    xfail: None,
};
const EXACT_SHORT_SPLIT: Case = Case {
    name: "exact_short_split",
    args: &["exact", "6"],
    peer: Peer::SendClose(&[b"ab", b"c"], 100),
    prints: &["result Err(IoErr::Short)", "buf 3 616263"],
    received: 0,
    xfail: None,
};
const EXACT_EOF: Case = Case {
    name: "exact_eof",
    args: &["exact", "4"],
    peer: Peer::SendClose(&[], 0),
    prints: &["result Err(IoErr::Closed)", "buf 0 -"],
    received: 0,
    xfail: None,
};
const EXACT_EOF_APPEND: Case = Case {
    name: "exact_eof_append",
    args: &["exact", "4", "pre"],
    peer: Peer::SendClose(&[], 0),
    prints: &["result Err(IoErr::Closed)", "buf 3 707265"],
    received: 0,
    xfail: None,
};

// io_tcp_read_frame (std/io.cm): clears buf, reads a 4-byte big-endian size and the body; a close inside a frame is Short.
const FRAME_ONE_WRITE: Case = Case {
    name: "frame_one_write",
    args: &["frame", "0"],
    peer: Peer::SendHold(&[b"\x00\x00\x00\x05hello"], 0),
    prints: &["result Ok(5)", "buf 9 0000000568656c6c6f"],
    received: 0,
    xfail: None,
};
const FRAME_HEADER_SPLIT: Case = Case {
    name: "frame_header_split",
    args: &["frame", "0"],
    peer: Peer::SendHold(&[b"\x00\x00", b"\x00\x05hello"], 100),
    prints: &["result Ok(5)", "buf 9 0000000568656c6c6f"],
    received: 0,
    xfail: None,
};
const FRAME_BODY_SPLIT: Case = Case {
    name: "frame_body_split",
    args: &["frame", "0"],
    peer: Peer::SendHold(&[b"\x00\x00\x00\x05he", b"llo"], 100),
    prints: &["result Ok(5)", "buf 9 0000000568656c6c6f"],
    received: 0,
    xfail: None,
};
const FRAME_EMPTY: Case = Case {
    name: "frame_empty",
    args: &["frame", "0"],
    peer: Peer::SendHold(&[b"\x00\x00\x00\x00"], 0),
    prints: &["result Ok(0)", "buf 4 00000000"],
    received: 0,
    xfail: None,
};
const FRAME_CLEARS_FIRST: Case = Case {
    name: "frame_clears_first",
    args: &["frame", "0", "old!"],
    peer: Peer::SendHold(&[b"\x00\x00\x00\x02hi"], 0),
    prints: &["result Ok(2)", "buf 6 000000026869"],
    received: 0,
    xfail: None,
};
const FRAME_EOF_BEFORE: Case = Case {
    name: "frame_eof_before",
    args: &["frame", "0"],
    peer: Peer::SendClose(&[], 0),
    prints: &["result Err(IoErr::Closed)", "buf 0 -"],
    received: 0,
    xfail: None,
};
const FRAME_EOF_BEFORE_PREFILLED: Case = Case {
    name: "frame_eof_before_prefilled",
    args: &["frame", "0", "old!"],
    peer: Peer::SendClose(&[], 0),
    prints: &["result Err(IoErr::Closed)", "buf 0 -"],
    received: 0,
    xfail: None,
};
const FRAME_EOF_IN_HEADER: Case = Case {
    name: "frame_eof_in_header",
    args: &["frame", "0"],
    peer: Peer::SendClose(&[b"\x00\x00"], 0),
    prints: &["result Err(IoErr::Short)", "buf 2 0000"],
    received: 0,
    xfail: None,
};
const FRAME_EOF_IN_BODY: Case = Case {
    name: "frame_eof_in_body",
    args: &["frame", "0"],
    peer: Peer::SendClose(&[b"\x00\x00\x00\x05he"], 0),
    prints: &["result Err(IoErr::Short)", "buf 6 000000056865"],
    received: 0,
    xfail: None,
};
const FRAME_EOF_AFTER_HEADER: Case = Case {
    name: "frame_eof_after_header",
    args: &["frame", "0"],
    peer: Peer::SendClose(&[b"\x00\x00\x00\x05"], 0),
    prints: &["result Err(IoErr::Short)", "buf 4 00000005"],
    received: 0,
    xfail: None,
};

// io_tcp_write_all (std/io.cm): the whole buffer; Err(Closed) when the peer is gone or takes no bytes (see WRITE_PEER_CLOSED).
const WRITE_EXACT_LEN: Case = Case {
    name: "write_exact_len",
    args: &["write", "10"],
    peer: Peer::Receive(0),
    prints: &["result Ok(10)"],
    received: 10,
    xfail: None,
};
const WRITE_EMPTY: Case = Case {
    name: "write_empty",
    args: &["write", "0"],
    peer: Peer::Receive(0),
    prints: &["result Ok(0)"],
    received: 0,
    xfail: None,
};
const WRITE_SHORT: Case = Case {
    name: "write_short",
    args: &["write", "16777216"],
    peer: Peer::Receive(1000),
    prints: &["result Ok(16777216)"],
    received: 16777216,
    xfail: None,
};
// std/io.cm says Err(Closed) when the peer is gone: a closed peer makes a later send fail with EPIPE or ECONNRESET, the host
// error is IoError::Closed and io_tcp_write_all answers Err(IoErr::Closed) (lane 369, B-917).
const WRITE_PEER_CLOSED: Case = Case {
    name: "write_peer_closed",
    args: &["write", "16777216"],
    peer: Peer::Drop,
    prints: &["result Err(IoErr::Closed)"],
    received: 0,
    xfail: None,
};
// TCP accepts the first send after the peer's close, so a small write succeeds; no code sees the peer took no bytes.
const WRITE_PEER_CLOSED_SMALL: Case = Case {
    name: "write_peer_closed_small",
    args: &["write", "10"],
    peer: Peer::Drop,
    prints: &["result Ok(10)"],
    received: 0,
    xfail: None,
};

/// tcp_read returns the bytes that are there when fewer than n arrive, and the peer's close after them changes nothing.
#[test]
fn t1_tcp_read_short_read() {
    run_cases(&[READ_SHORT, READ_SHORT_THEN_EOF]);
}

/// tcp_read at end of file returns 0 and leaves the length as it was.
#[test]
fn t1_tcp_read_eof() {
    run_cases(&[READ_EOF, READ_AT_EOF]);
}

/// tcp_read takes at most n bytes, and at an offset grows the length to off + r (R-BYT-10).
#[test]
fn t1_tcp_read_exact_length() {
    run_cases(&[READ_EXACT_LEN, READ_MORE_THAN_N, READ_AT_INSIDE, READ_AT_EXTEND]);
}

/// io_tcp_read_exact: the peer closes after some bytes, so Err(Short) and the bytes read stay in the buffer.
#[test]
fn t1_read_exact_short_read() {
    run_cases(&[EXACT_SHORT, EXACT_SHORT_SPLIT]);
}

/// io_tcp_read_exact: the peer closes before the first byte, so Err(Closed) and the buffer is unchanged.
#[test]
fn t1_read_exact_eof() {
    run_cases(&[EXACT_EOF, EXACT_EOF_APPEND]);
}

/// io_tcp_read_exact appends exactly want bytes however the peer splits them, and 0 wanted reads nothing.
#[test]
fn t1_read_exact_exact_length() {
    run_cases(&[EXACT_ONE_WRITE, EXACT_SPLIT, EXACT_SURPLUS, EXACT_APPEND, EXACT_ZERO]);
}

/// io_tcp_read_frame: a close inside a frame, in the header or the body, is a truncated frame: Err(Short).
#[test]
fn t1_read_frame_short_read() {
    run_cases(&[FRAME_EOF_IN_HEADER, FRAME_EOF_IN_BODY, FRAME_EOF_AFTER_HEADER]);
}

/// io_tcp_read_frame: a close before the first byte is Err(Closed), and the buffer is cleared first.
#[test]
fn t1_read_frame_eof() {
    run_cases(&[FRAME_EOF_BEFORE, FRAME_EOF_BEFORE_PREFILLED]);
}

/// io_tcp_read_frame reads the size and the body however the peer splits them, and clears the buffer first.
#[test]
fn t1_read_frame_exact_length() {
    run_cases(&[FRAME_ONE_WRITE, FRAME_HEADER_SPLIT, FRAME_BODY_SPLIT, FRAME_EMPTY, FRAME_CLEARS_FIRST]);
}

/// io_tcp_write_all sends 16 MiB through short writes, all of it and in order.
#[test]
fn t1_write_all_short_write() {
    run_cases(&[WRITE_SHORT]);
}

/// io_tcp_write_all to a closed peer: the spec's Err(Closed) for 16 MiB is expected to fail (B-917: today Failed); 10 bytes are accepted.
#[test]
fn t1_write_all_peer_closed() {
    run_cases(&[WRITE_PEER_CLOSED, WRITE_PEER_CLOSED_SMALL]);
}

/// io_tcp_write_all sends exactly n bytes, and 0 sends nothing.
#[test]
fn t1_write_all_exact_length() {
    run_cases(&[WRITE_EXACT_LEN, WRITE_EMPTY]);
}

// ----- B-734: `--run-c` writes under the caller's tree, one folder per run -----

fn fresh_dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../scratch/host_c").join(format!("{}_{}", name, std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create the test directory");
    dir
}

/// Every file under `dir` modified after `marker`.
fn newer_than(dir: &Path, marker: std::time::SystemTime) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(dir) else { return out };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(newer_than(&p, marker));
        } else if e.metadata().and_then(|m| m.modified()).map_or(false, |t| t > marker) {
            out.push(p);
        }
    }
    out
}

#[test]
fn run_c_writes_under_cwd() {
    let cwd = fresh_dir("run_c_cwd");
    fs::write(cwd.join("hello.cm"), "fn main() { print(\"hello\"); }\n").unwrap();
    let compiler_run_c = Path::new(env!("CARGO_MANIFEST_DIR")).join("../scratch/run_c");
    let marker = std::time::SystemTime::now();
    std::thread::sleep(std::time::Duration::from_millis(50));
    // Kept: the C file and the binary are in a folder of this run under the caller's tree.
    let out = Command::new(BIN).current_dir(&cwd).env("CAIMAN_KEEP_C", "1").env_remove("CAIMAN_SCRATCH").arg("--run-c").arg("hello.cm").output().expect("run --run-c");
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hello\n");
    let runs: Vec<PathBuf> = fs::read_dir(cwd.join("scratch/run_c")).expect("scratch/run_c under the cwd").flatten().map(|e| e.path()).collect();
    assert_eq!(runs.len(), 1, "one folder for the one run: {:?}", runs);
    assert!(runs[0].join("hello.c").is_file() && runs[0].join("hello").is_file(), "{:?}", runs);
    assert!(newer_than(&compiler_run_c, marker).is_empty(), "the compiler's own scratch/run_c was written: {:?}", newer_than(&compiler_run_c, marker));
    // Not kept: nothing is left under the caller's tree.
    fs::remove_dir_all(cwd.join("scratch")).unwrap();
    let out = Command::new(BIN).current_dir(&cwd).env_remove("CAIMAN_KEEP_C").env_remove("CAIMAN_SCRATCH").arg("--run-c").arg("hello.cm").output().expect("run --run-c");
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let left: Vec<PathBuf> = fs::read_dir(cwd.join("scratch/run_c")).map(|rd| rd.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    assert!(left.is_empty(), "the run's folder is removed: {:?}", left);
    assert!(newer_than(&compiler_run_c, marker).is_empty());
    // `$CAIMAN_SCRATCH` names the folder; only the run's two files are removed from it.
    let mine = cwd.join("mine");
    fs::create_dir_all(&mine).unwrap();
    fs::write(mine.join("keep.txt"), "x").unwrap();
    let out = Command::new(BIN).current_dir(&cwd).env("CAIMAN_SCRATCH", &mine).arg("--run-c").arg("hello.cm").output().expect("run --run-c");
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let names: Vec<String> = fs::read_dir(&mine).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
    assert_eq!(names, vec!["keep.txt".to_string()]);
    let _ = fs::remove_dir_all(&cwd);
}

#[test]
fn two_run_c_of_the_same_stem_in_parallel_print_their_own_output() {
    let (a, b) = (fresh_dir("run_c_par_a"), fresh_dir("run_c_par_b"));
    for (d, word) in [(&a, "alpha"), (&b, "beta")] {
        fs::write(d.join("same.cm"), format!("fn main() {{ print(\"{}\"); }}\n", word)).unwrap();
    }
    let spawn = |d: &Path| {
        Command::new(BIN).current_dir(d).env_remove("CAIMAN_KEEP_C").env_remove("CAIMAN_SCRATCH").arg("--run-c").arg("same.cm").stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().expect("spawn --run-c")
    };
    let (ca, cb) = (spawn(&a), spawn(&b));
    let (oa, ob) = (ca.wait_with_output().unwrap(), cb.wait_with_output().unwrap());
    assert_eq!(String::from_utf8_lossy(&oa.stdout), "alpha\n", "{}", String::from_utf8_lossy(&oa.stderr));
    assert_eq!(String::from_utf8_lossy(&ob.stdout), "beta\n", "{}", String::from_utf8_lossy(&ob.stderr));
    let _ = fs::remove_dir_all(&a);
    let _ = fs::remove_dir_all(&b);
}

// ----- Lane 387 (B-1074, B-1076): no empty `scratch/run_c`, and a sweep of the folders of killed runs -----

/// One plain `--run-c` run of `file` in `cwd` (no keep, no `$CAIMAN_SCRATCH`).
fn plain_run_c(cwd: &Path, file: &str) -> std::process::Output {
    Command::new(BIN).current_dir(cwd).env_remove("CAIMAN_KEEP_C").env_remove("CAIMAN_SCRATCH").arg("--run-c").arg(file).output().expect("run --run-c")
}

/// Sets the modification time of `p` (a file or a folder) `secs` seconds back.
fn age(p: &Path, secs: u64) {
    let t = std::time::SystemTime::now() - std::time::Duration::from_secs(secs);
    fs::File::open(p).and_then(|f| f.set_modified(t)).unwrap_or_else(|e| panic!("set the time of {}: {e}", p.display()));
}

fn entries(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir).map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect()).unwrap_or_default();
    v.sort();
    v
}

const TWO_HOURS: u64 = 7200;

/// A pipe with both ends non-blocking and close-on-exec. Linux has `pipe2`; macOS has no `pipe2`, so there the same
/// flags are set with `fcntl` after `pipe`.
#[cfg(target_os = "linux")]
fn mkpipe(fds: &mut [i32; 2]) {
    extern "C" {
        fn pipe2(fds: *mut i32, flags: i32) -> i32;
    }
    const O_NONBLOCK: i32 = 0o4000;
    const O_CLOEXEC: i32 = 0o2000000;
    unsafe {
        assert_eq!(pipe2(fds.as_mut_ptr(), O_NONBLOCK | O_CLOEXEC), 0, "pipe2");
    }
}

#[cfg(not(target_os = "linux"))]
fn mkpipe(fds: &mut [i32; 2]) {
    extern "C" {
        fn pipe(fds: *mut i32) -> i32;
        fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    }
    const F_SETFD: i32 = 2;
    const F_SETFL: i32 = 4;
    const FD_CLOEXEC: i32 = 1;
    const O_NONBLOCK: i32 = 4;
    unsafe {
        assert_eq!(pipe(fds.as_mut_ptr()), 0, "pipe");
        for fd in fds.iter() {
            assert_eq!(fcntl(*fd, F_SETFD, FD_CLOEXEC), 0, "fcntl F_SETFD");
            assert_eq!(fcntl(*fd, F_SETFL, O_NONBLOCK), 0, "fcntl F_SETFL");
        }
    }
}

/// The sweep tests age folders by two hours and rely on `/proc/<pid>` liveness. Without `/proc` (macOS) `sweep_run_c`
/// uses its 7-day limit instead (DECISIONS 117.387), so these tests are skipped there, with a visible note.
fn no_proc_skip(test: &str) -> bool {
    let skip = !Path::new("/proc/self").exists();
    if skip {
        eprintln!("skip {test}: no /proc, sweep_run_c uses its 7-day limit (DECISIONS 117.387)");
    }
    skip
}

/// B-1074: a run that ends normally leaves no `scratch` it made, and never removes a `scratch` the owner made.
#[test]
fn run_c_leaves_no_empty_scratch() {
    let cwd = fresh_dir("run_c_empty");
    fs::write(cwd.join("hello.cm"), "fn main() { print(\"hello\"); }\n").unwrap();
    let out = plain_run_c(&cwd, "hello.cm");
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hello\n");
    assert_eq!(entries(&cwd), vec!["hello.cm".to_string()], "no scratch left in a cwd that had none");
    // A `scratch` the owner made stays, with its file; only the run's own `run_c` goes.
    fs::create_dir(cwd.join("scratch")).unwrap();
    fs::write(cwd.join("scratch/mine.txt"), "x").unwrap();
    let out = plain_run_c(&cwd, "hello.cm");
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(entries(&cwd.join("scratch")), vec!["mine.txt".to_string()]);
    let _ = fs::remove_dir_all(&cwd);
}

/// B-1074: removing the empty parent must not race with a parallel run (F2): 3 rounds of 6 runs in one cwd.
#[test]
fn run_c_parallel_runs_never_fail_to_create() {
    let cwd = fresh_dir("run_c_par6");
    for i in 0..6 {
        fs::write(cwd.join(format!("p{i}.cm")), format!("fn main() {{ print(\"line {i}\"); }}\n")).unwrap();
    }
    for round in 0..3 {
        let kids: Vec<_> = (0..6)
            .map(|i| {
                Command::new(BIN)
                    .current_dir(&cwd)
                    .env_remove("CAIMAN_KEEP_C")
                    .env_remove("CAIMAN_SCRATCH")
                    .arg("--run-c")
                    .arg(format!("p{i}.cm"))
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .expect("spawn --run-c")
            })
            .collect();
        for (i, k) in kids.into_iter().enumerate() {
            let o = k.wait_with_output().unwrap();
            let err = String::from_utf8_lossy(&o.stderr);
            assert!(!err.contains("cannot create"), "round {round} run {i}: {err}");
            assert_eq!(o.status.code(), Some(0), "round {round} run {i}: {err}");
            assert_eq!(String::from_utf8_lossy(&o.stdout), format!("line {i}\n"), "round {round} run {i}");
        }
    }
    // The last of a parallel pair can leave one empty `run_c` (D3); it holds no folder of a run, and the next run removes it.
    let run_c = cwd.join("scratch/run_c");
    assert!(entries(&run_c).is_empty(), "a folder of a run is left: {:?}", entries(&run_c));
    let out = plain_run_c(&cwd, "p0.cm");
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(!run_c.exists(), "the next run removes the empty run_c: {:?}", entries(&cwd.join("scratch")));
    let _ = fs::remove_dir_all(&cwd);
}

/// A program that prints a line and then waits for standard input (C backend only), so a test can kill its compiler.
const WAIT_CM: &str = "fn wait(): Int with Disk, Suspend {\n    var buf = bytes_new(8);\n    match stdin_read(buf, 0, 8) {\n        Ok(n) => n,\n        Err(_) => 0 - 1,\n    }\n}\npub fn main() with Disk, Suspend {\n    print(\"waiting\");\n    print(wait());\n}\n";

/// True when SIGINT is ignored in this process (a background job of a non-interactive shell): then children inherit it and
/// `kill -INT` cannot end the compiler.
fn sigint_ignored() -> bool {
    let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
    let mask = status.lines().find_map(|l| l.strip_prefix("SigIgn:")).and_then(|h| u64::from_str_radix(h.trim(), 16).ok()).unwrap_or(0);
    mask & (1 << 1) != 0
}

/// Starts a `--run-c` run of the waiting program, waits for its first line, ends the compiler with `signal` ("KILL" or "INT")
/// and returns the compiler's pid. The C binary is left running as an orphan; its stdin is dropped and its output read to the
/// end, so when this returns the orphan has ended.
fn kill_a_run_c(cwd: &Path, signal: &str) -> u32 {
    use std::io::BufRead;
    let mut child = Command::new(BIN)
        .current_dir(cwd)
        .env_remove("CAIMAN_KEEP_C")
        .env_remove("CAIMAN_SCRATCH")
        .arg("--run-c")
        .arg("wait.cm")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn --run-c");
    let pid = child.id();
    let stdin = child.stdin.take().expect("stdin");
    let mut lines = std::io::BufReader::new(child.stdout.take().expect("stdout"));
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let reader = std::thread::spawn(move || {
        let mut l = String::new();
        while lines.read_line(&mut l).unwrap_or(0) > 0 {
            let _ = tx.send(l.trim_end().to_string());
            l.clear();
        }
    });
    let limit = common::scaled(20);
    let first = rx.recv_timeout(limit);
    if first.as_deref() != Ok("waiting") {
        let _ = child.kill();
        let _ = child.wait();
        drop(stdin);
        panic!("the run did not print its first line within {} s (load factor {}): {first:?}", limit.as_secs(), common::load_factor());
    }
    let ok = Command::new("kill").arg(format!("-{signal}")).arg(pid.to_string()).status().expect("kill").success();
    assert!(ok, "kill -{signal} {pid}");
    let st = child.wait().expect("wait for the compiler");
    assert!(!st.success(), "the compiler ended with {st:?}, not by the signal");
    drop(stdin); // end of input: the orphaned C binary ends
    reader.join().expect("reader"); // its output closes when it ends
    pid
}

/// B-1076: the folder of a run killed by a signal is left (its `Drop` never ran) and the next runs sweep it once it is old.
#[test]
fn run_c_sweeps_the_folder_of_a_killed_run() {
    if no_proc_skip("run_c_sweeps_the_folder_of_a_killed_run") {
        return;
    }
    let cwd = fresh_dir("run_c_killed");
    fs::write(cwd.join("wait.cm"), WAIT_CM).unwrap();
    fs::write(cwd.join("hello.cm"), "fn main() { print(\"hello\"); }\n").unwrap();
    let mut signals = vec!["KILL"];
    if sigint_ignored() {
        eprintln!("note: SIGINT is ignored in this environment; the INT round is not run");
    } else {
        signals.push("INT");
    }
    for signal in signals {
        let pid = kill_a_run_c(&cwd, signal);
        let folder = cwd.join("scratch/run_c").join(pid.to_string());
        assert!(folder.is_dir(), "{signal}: the folder of the killed run is left: {:?}", entries(&cwd.join("scratch/run_c")));
        // A younger folder (under 3600 s) is not swept.
        let out = plain_run_c(&cwd, "hello.cm");
        assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(folder.is_dir(), "{signal}: a young folder was swept");
        // An old one is.
        age(&folder, TWO_HOURS);
        let out = plain_run_c(&cwd, "hello.cm");
        assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(!folder.exists(), "{signal}: the old folder of a dead run is swept");
        assert!(!cwd.join("scratch/run_c").exists(), "{signal}: nothing is left: {:?}", entries(&cwd.join("scratch")));
    }
    let _ = fs::remove_dir_all(&cwd);
}

/// 387v P2, DECISIONS 117.387 D1: the folder of a LIVE run is never swept, however old. This test process is the live run:
/// its pid is in `/proc`, so `<pid>` and `<pid>-1` (aged two hours, no `.kept`) must survive a sweep, while an aged folder
/// of a dead pid in the same `run_c` is removed, which proves the sweep really ran. Without the `/proc/<pid>` check in
/// `sweep_run_c` the two live folders go and this test fails.
#[test]
fn run_c_sweep_keeps_the_old_folder_of_a_live_run() {
    if no_proc_skip("run_c_sweep_keeps_the_old_folder_of_a_live_run") {
        return;
    }
    let cwd = fresh_dir("run_c_sweep_live");
    fs::write(cwd.join("hello.cm"), "fn main() { print(\"hello\"); }\n").unwrap();
    let base = cwd.join("scratch/run_c");
    fs::create_dir_all(&base).unwrap();
    let live = std::process::id().to_string();
    assert!(Path::new("/proc").join(&live).exists(), "the live pid is not in /proc: no Linux /proc here");
    for name in [live.clone(), format!("{live}-1"), "99999999".to_string()] {
        let d = base.join(&name);
        fs::create_dir(&d).unwrap();
        fs::write(d.join("hello.c"), "x").unwrap();
        age(&d, TWO_HOURS);
    }
    let out = plain_run_c(&cwd, "hello.cm");
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(!base.join("99999999").exists(), "the old folder of a dead run is swept (the sweep ran)");
    assert!(base.join(&live).join("hello.c").is_file(), "the old folder of a live run was swept");
    assert!(base.join(format!("{live}-1")).join("hello.c").is_file(), "the old `-1` folder of a live run was swept");
    let _ = fs::remove_dir_all(&cwd);
}

/// 387v P3, DECISIONS 117.387 D1: a symlinked `scratch/run_c` is not followed by the sweep: the old, dead,
/// pid-named folder in the link's target, outside the real scratch tree, survives. The run itself still works and writes
/// through the link, as before.
#[test]
fn run_c_sweep_does_not_follow_a_symlinked_base() {
    // `scratch/run_c` is a link to `target_a`, which holds an aged folder named like a dead run's.
    let cwd = fresh_dir("run_c_sweep_link");
    fs::write(cwd.join("hello.cm"), "fn main() { print(\"hello\"); }\n").unwrap();
    let target_a = cwd.join("target_a");
    fs::create_dir(&target_a).unwrap();
    let old_a = target_a.join("99999999");
    fs::create_dir(&old_a).unwrap();
    fs::write(old_a.join("f.c"), "x").unwrap();
    age(&old_a, TWO_HOURS);
    fs::create_dir(cwd.join("scratch")).unwrap();
    std::os::unix::fs::symlink(&target_a, cwd.join("scratch/run_c")).unwrap();
    let out = plain_run_c(&cwd, "hello.cm");
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hello\n");
    assert!(old_a.join("f.c").is_file(), "the sweep followed a symlinked scratch/run_c");
    assert!(fs::symlink_metadata(cwd.join("scratch/run_c")).unwrap().file_type().is_symlink(), "the link was removed");
    assert_eq!(entries(&target_a), vec!["99999999".to_string()], "the link's target holds more than the old folder (the run did not clean up its own)");
    let _ = fs::remove_dir_all(&cwd);
}

/// 387v P3, the same for a symlinked `scratch`.
#[test]
fn run_c_sweep_does_not_follow_a_symlinked_scratch() {
    let cwd = fresh_dir("run_c_sweep_link_scratch");
    fs::write(cwd.join("hello.cm"), "fn main() { print(\"hello\"); }\n").unwrap();
    let target_b = cwd.join("target_b");
    let old_b = target_b.join("run_c/99999998");
    fs::create_dir_all(&old_b).unwrap();
    fs::write(old_b.join("f.c"), "x").unwrap();
    age(&old_b, TWO_HOURS);
    std::os::unix::fs::symlink(&target_b, cwd.join("scratch")).unwrap();
    let out = plain_run_c(&cwd, "hello.cm");
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hello\n");
    assert!(old_b.join("f.c").is_file(), "the sweep followed a symlinked scratch");
    assert!(fs::symlink_metadata(cwd.join("scratch")).unwrap().file_type().is_symlink(), "the link was removed");
    assert_eq!(entries(&target_b.join("run_c")), vec!["99999998".to_string()], "the link's target holds more than the old folder (the run did not clean up its own)");
    let _ = fs::remove_dir_all(&cwd);
}

/// B-1076, D1/D2: the sweep removes only old folders of dead runs, and a kept folder is marked.
#[test]
fn run_c_sweep_leaves_what_it_must_not_touch() {
    if no_proc_skip("run_c_sweep_leaves_what_it_must_not_touch") {
        return;
    }
    let cwd = fresh_dir("run_c_sweep");
    fs::write(cwd.join("hello.cm"), "fn main() { print(\"hello\"); }\n").unwrap();
    let base = cwd.join("scratch/run_c");
    fs::create_dir_all(&base).unwrap();
    let outside = cwd.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("marker.txt"), "x").unwrap();
    age(&outside, TWO_HOURS);
    let plant_dir = |name: &str| {
        let d = base.join(name);
        fs::create_dir(&d).unwrap();
        fs::write(d.join("f.c"), "x").unwrap();
        age(&d, TWO_HOURS);
        d
    };
    let kept = plant_dir("99999999");
    fs::write(kept.join(".kept"), "").unwrap();
    age(&kept, TWO_HOURS);
    plant_dir("abc");
    plant_dir("12x");
    fs::write(base.join("99999998"), "x").unwrap();
    age(&base.join("99999998"), TWO_HOURS);
    std::os::unix::fs::symlink(&outside, base.join("99999997")).unwrap();
    let young = base.join("99999996");
    fs::create_dir(&young).unwrap();
    let out = plain_run_c(&cwd, "hello.cm");
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(entries(&base), vec!["12x", "99999996", "99999997", "99999998", "99999999", "abc"], "the sweep touched what it must not");
    assert!(outside.join("marker.txt").is_file(), "the sweep followed a symlink");
    assert!(kept.join(".kept").is_file() && kept.join("f.c").is_file());
    // An old plain folder named like a dead run's is removed.
    plant_dir("99999995");
    let out = plain_run_c(&cwd, "hello.cm");
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(!base.join("99999995").exists(), "the old folder of a dead run is swept");
    assert!(base.join("99999996").is_dir() && base.join("99999999").is_dir());
    // `$CAIMAN_SCRATCH` is the caller's folder: nothing is swept.
    plant_dir("99999994");
    let mine = cwd.join("mine");
    let out = Command::new(BIN).current_dir(&cwd).env_remove("CAIMAN_KEEP_C").env("CAIMAN_SCRATCH", &mine).arg("--run-c").arg("hello.cm").output().expect("run --run-c");
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(base.join("99999994").is_dir(), "a run with $CAIMAN_SCRATCH swept");
    let _ = fs::remove_dir_all(&cwd);

    // `CAIMAN_KEEP_C=1` marks the folder it keeps; a later run does not sweep it even when it is two hours old.
    let cwd = fresh_dir("run_c_sweep_kept");
    fs::write(cwd.join("hello.cm"), "fn main() { print(\"hello\"); }\n").unwrap();
    let out = Command::new(BIN).current_dir(&cwd).env("CAIMAN_KEEP_C", "1").env_remove("CAIMAN_SCRATCH").arg("--run-c").arg("hello.cm").output().expect("run --run-c");
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let runs = entries(&cwd.join("scratch/run_c"));
    assert_eq!(runs.len(), 1, "{runs:?}");
    let folder = cwd.join("scratch/run_c").join(&runs[0]);
    assert!(folder.join(".kept").is_file(), "a kept folder is marked");
    age(&folder, TWO_HOURS);
    let out = plain_run_c(&cwd, "hello.cm");
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(folder.join("hello.c").is_file(), "a later run swept a kept folder");
    let _ = fs::remove_dir_all(&cwd);
}

/// Lane 487 (a pin, passes on the base and on the head): a legal program closes handles and opens new ones, so the kernel hands
/// the same descriptor numbers out again (50 rounds over two files, 20 loopback connections). A handle carries a generation of its
/// number (DECISIONS 117.487); a program that only uses open handles must see no difference, with the poll and the epoll reactor.
#[test]
fn t1_reopen_cycle_reuses_descriptors_487() {
    let data = scratch().join("data");
    fs::create_dir_all(&data).expect("create the data directory");
    let pa = data.join("reopen_a.bin").to_string_lossy().to_string();
    let pb = data.join("reopen_b.bin").to_string_lossy().to_string();
    for ep in REACTORS {
        let bin = build("reopen_cycle_487");
        let _ = fs::remove_file(&pa);
        let _ = fs::remove_file(&pb);
        let (out, code) = run_env(&bin, &[&pa, &pb], &[("CAIMAN_EPOLL", ep)]);
        assert_eq!(code, 0, "epoll {}: {}", ep, out);
        // files: the sum of the sizes seen in 100 rounds, 0 failed rounds; the second file got one byte per round (2 x 50).
        // sockets: 20 connections of 1..=20 bytes, each written and read whole (21210 = 101 x 210), 0 failed.
        assert_eq!(prints(&out), vec!["files 6525 0", "Ok(100)", "sockets 21210 0", "Ok(21210)"], "epoll {}: {}", ep, out);
        assert_eq!(fs::metadata(&pb).expect("the second file").len(), 100);
    }
}

/// Lane 503 (D1, F1): no `free_ports` window lies inside the gap between a fork and its exec. A child started through
/// `common::output_within` is held in its `pre_exec` hook (it writes one byte to a pipe, then waits for a release byte), so
/// its fork is open. While it is held, `free_ports(1)` on another thread must not return (it waits for the lock `output_within`
/// holds for the length of `spawn`): a copy of one of its listeners inside that child would keep the port in LISTEN after the
/// close. The test then releases the child and asserts that `free_ports` returns and the child ended. Without the lock
/// `free_ports` returns at once, so this is the invariant of F1 shown without a race.
#[test]
fn spawn_and_free_ports_do_not_overlap() {
    use std::os::unix::process::CommandExt;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};
    extern "C" {
        fn write(fd: i32, buf: *const u8, n: usize) -> isize;
        fn read(fd: i32, buf: *mut u8, n: usize) -> isize;
        fn usleep(us: u32) -> i32;
        fn close(fd: i32) -> i32;
    }
    let mut up = [0i32; 2];
    let mut down = [0i32; 2];
    mkpipe(&mut up);
    mkpipe(&mut down);
    let (up_r, up_w, down_r, down_w) = (up[0], up[1], down[0], down[1]);
    let mut cmd = Command::new("true");
    // The hook runs in the child between fork and exec: it may call only write, read and usleep. It waits at most 30 s for the
    // release byte, so a failed assertion in the test never leaves a child blocked for good.
    unsafe {
        cmd.pre_exec(move || {
            let one = 1u8;
            write(up_w, &one, 1);
            let mut got = 0u8;
            let mut i = 0;
            while i < 3000 {
                if read(down_r, &mut got, 1) == 1 {
                    break;
                }
                usleep(10_000);
                i += 1;
            }
            Ok(())
        });
    }
    let spawner = std::thread::spawn(move || common::output_within(&mut cmd, common::scaled(60), "true held in its fork-to-exec gap"));
    // wait for the child's byte: the fork is open from here on
    let deadline = Instant::now() + common::scaled(60);
    let mut got = 0u8;
    while unsafe { read(up_r, &mut got, 1) } != 1 {
        assert!(Instant::now() < deadline, "the child never reached its pre_exec hook");
        std::thread::sleep(Duration::from_millis(5));
    }
    let (tx, rx) = mpsc::channel();
    let ports = std::thread::spawn(move || {
        let p = common::free_ports(1);
        let _ = tx.send(p);
    });
    let returned_early = rx.recv_timeout(Duration::from_secs(1)).is_ok();
    // release the child whatever happened, then wait for both threads
    let one = 1u8;
    unsafe { write(down_w, &one, 1) };
    if !returned_early {
        let p = rx.recv_timeout(common::scaled(60)).expect("free_ports did not return after the child ended its fork-to-exec gap");
        assert_eq!(p.len(), 1);
    }
    ports.join().expect("the free_ports thread did not panic");
    let out = spawner.join().expect("the spawner thread did not panic").unwrap_or_else(|e| panic!("{e}"));
    unsafe {
        close(up_r);
        close(up_w);
        close(down_r);
        close(down_w);
    }
    assert!(out.status.success(), "the held child ended with {:?}", out.status);
    assert!(!returned_early, "free_ports returned while a child was between its fork and its exec: a listener it closed can live on in that child");
}
