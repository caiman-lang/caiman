//! Lane 303 (DECISIONS 117.303): sockets over a dotted-quad address (`tcp_listen_at`, `tcp_connect_to`) and the stdin read
//! (`stdin_read`) in the C backend, and their types, effects and interpreter stub.
//!
//! Each program of `tests/host/` is emitted as C, compiled with `gcc -O0 -fsanitize=undefined,address -Wall -Werror` and run
//! under a time limit, as in `host_c.rs`. The tests bind only 127.0.0.1 and, for the non-loopback case, one address that
//! `getifaddrs` reports for this machine (never 0.0.0.0), and connect only to those (D5).

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch() -> PathBuf {
    common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/host_net_stdin"), "run")
}

/// `src` with each port number of `written` replaced by a free loopback port (two worktrees' gates do not collide, lane 069).
fn with_ports(src: &str, written: &[u16]) -> String {
    let mut out = src.to_string();
    for (w, a) in written.iter().zip(common::free_ports(written.len())) {
        out = out.replace(&w.to_string(), &a.to_string());
    }
    out
}

/// Emit C for source text, compile it with the sanitizers, return the binary. Panics with the compiler's text on failure.
fn build_text(name: &str, text: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let unique = format!("{}_{}", name, NEXT.fetch_add(1, Ordering::SeqCst));
    let src = scratch().join(format!("{unique}.cm"));
    fs::write(&src, text).expect("write the program");
    let c = scratch().join(format!("{unique}.c"));
    let emit = Command::new(BIN).arg("--emit-c").arg(&src).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = scratch().join(&unique);
    let cc = Command::new("gcc")
        .args(["-O0", "-fsanitize=undefined,address", "-Wall", "-Werror", "-o"])
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    bin
}

fn host_source(name: &str) -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/host").join(format!("{name}.cm"))).expect("read the host program")
}

fn build(name: &str, ports: &[u16]) -> PathBuf {
    build_text(name, &with_ports(&host_source(name), ports))
}

struct Run {
    stdout: String,
    stderr: String,
    code: i32,
}

fn limit() -> std::time::Duration {
    common::scaled(60)
}

/// Run `bin` with the given stdin and arguments. A sanitizer report or a timeout fails the test.
fn run_with(bin: &Path, args: &[&str], stdin: Stdio) -> Run {
    let mut cmd = Command::new(bin);
    cmd.args(args).env("ASAN_OPTIONS", "detect_leaks=1");
    // `output_within` gives the child a null stdin; this variant keeps the caller's.
    let mut child = cmd.stdin(stdin).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("start the program");
    let mut out = child.stdout.take().expect("stdout");
    let mut err = child.stderr.take().expect("stderr");
    let t_out = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = out.read_to_end(&mut v);
        v
    });
    let t_err = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = err.read_to_end(&mut v);
        v
    });
    let start = std::time::Instant::now();
    let status = loop {
        match child.try_wait().expect("wait") {
            Some(s) => break s,
            None if start.elapsed() >= limit() => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("TIMEOUT: {} did not finish within {:?}", bin.display(), limit());
            }
            None => std::thread::sleep(std::time::Duration::from_millis(10)),
        }
    };
    let stdout = String::from_utf8_lossy(&t_out.join().unwrap_or_default()).to_string();
    let stderr = String::from_utf8_lossy(&t_err.join().unwrap_or_default()).to_string();
    assert!(!stderr.contains("AddressSanitizer") && !stderr.contains("runtime error:") || stderr.contains("runtime error in"), "sanitizer report: {stderr}");
    Run { stdout, stderr, code: status.code().unwrap_or(-1) }
}

fn run(bin: &Path, args: &[&str]) -> Run {
    run_with(bin, args, Stdio::null())
}

// ---- C1: sockets with an address ----

#[test]
fn c1a_a_listener_and_a_client_on_the_loopback_address_echo_1000_bytes() {
    let bin = build("addr_echo", &[7721]);
    let r = run(&bin, &[]);
    assert_eq!(r.code, 0, "{}{}", r.stdout, r.stderr);
    assert_eq!(r.stdout.lines().collect::<Vec<_>>(), vec!["client 1000", "Ok(1000)"], "{}", r.stdout);
}

/// The first up, non-loopback IPv4 address that `getifaddrs` reports for this machine.
fn own_non_loopback_address() -> Option<String> {
    #[repr(C)]
    struct IfAddrs {
        next: *mut IfAddrs,
        name: *mut u8,
        flags: u32,
        addr: *const u8, // a sockaddr: family (u16), then for AF_INET the port (u16) and the four address bytes
    }
    extern "C" {
        fn getifaddrs(out: *mut *mut IfAddrs) -> i32;
        fn freeifaddrs(p: *mut IfAddrs);
    }
    const AF_INET: u16 = 2;
    const IFF_UP: u32 = 0x1;
    const IFF_LOOPBACK: u32 = 0x8;
    let mut found = None;
    unsafe {
        let mut all: *mut IfAddrs = std::ptr::null_mut();
        if getifaddrs(&mut all) != 0 {
            return None;
        }
        let mut p = all;
        while !p.is_null() && found.is_none() {
            let i = &*p;
            if !i.addr.is_null() && i.flags & IFF_UP != 0 && i.flags & IFF_LOOPBACK == 0 {
                let family = u16::from_ne_bytes([*i.addr, *i.addr.add(1)]);
                if family == AF_INET {
                    found = Some(format!("{}.{}.{}.{}", *i.addr.add(4), *i.addr.add(5), *i.addr.add(6), *i.addr.add(7)));
                }
            }
            p = i.next;
        }
        freeifaddrs(all);
    }
    found
}

#[test]
fn c1b_a_listener_on_a_non_loopback_address_serves_it_and_refuses_the_loopback() {
    let Some(addr) = own_non_loopback_address() else {
        println!("SKIP non-loopback: no address");
        return;
    };
    let bin = build("addr_nonloop", &[7722]);
    let r = run(&bin, &[&addr]);
    assert_eq!(r.code, 0, "{}{}", r.stdout, r.stderr);
    assert_eq!(r.stdout.lines().collect::<Vec<_>>(), vec!["client 9 served Ok(9)", "loopback refused", "Ok(9)"], "{}", r.stdout);
}

#[test]
fn c1c_hosts_that_are_not_dotted_quad_and_ports_out_of_range_give_an_error_value() {
    let bin = build("addr_bad", &[7723]);
    let r = run(&bin, &[]);
    assert_eq!(r.code, 0, "{}{}", r.stdout, r.stderr);
    // Seven hosts, then ports -1 and 65536: every listen and every connect is Err(IoError), the program goes on.
    assert_eq!(r.stdout.lines().collect::<Vec<_>>(), vec!["err err"; 9], "{}", r.stdout);
}

// ---- C2: stdin ----

/// The checksum of `stdin_sum.cm`: sum = (sum * 31 + byte) mod 1000000007.
fn checksum(data: &[u8]) -> u64 {
    data.iter().fold(0u64, |s, b| (s * 31 + *b as u64) % 1_000_000_007)
}

fn expected_sum_lines(data: &[u8]) -> Vec<String> {
    vec![format!("bytes {} sum {} again 0", data.len(), checksum(data)), format!("Ok({})", data.len())]
}

fn pattern(n: usize) -> Vec<u8> {
    let mut x: u32 = 12345;
    (0..n)
        .map(|_| {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            (x >> 24) as u8
        })
        .collect()
}

/// Feed `data` through a pipe and run `stdin_sum`.
fn sum_through_a_pipe(bin: &Path, data: &[u8]) -> Run {
    let mut child_in = Stdio::piped();
    let _ = &mut child_in;
    let mut cmd = Command::new(bin);
    cmd.env("ASAN_OPTIONS", "detect_leaks=1").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("start");
    let mut w = child.stdin.take().expect("stdin");
    let payload = data.to_vec();
    let writer = std::thread::spawn(move || {
        let _ = w.write_all(&payload); // the pipe closes when `w` drops: end of input
    });
    let out = child.wait_with_output().expect("wait");
    writer.join().expect("writer");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(!stderr.contains("AddressSanitizer") && !stderr.contains("runtime error:"), "sanitizer report: {stderr}");
    Run { stdout, stderr, code: out.status.code().unwrap_or(-1) }
}

#[test]
fn c2a_c2b_stdin_through_a_pipe_is_read_whole_with_a_checksum_and_zero_at_the_end() {
    let bin = build("stdin_sum", &[]);
    for data in [Vec::new(), b"0123456789".to_vec(), pattern(1_048_576)] {
        let r = sum_through_a_pipe(&bin, &data);
        assert_eq!(r.code, 0, "{} bytes: {}{}", data.len(), r.stdout, r.stderr);
        assert_eq!(r.stdout.lines().map(String::from).collect::<Vec<_>>(), expected_sum_lines(&data), "{} bytes", data.len());
    }
}

#[test]
fn c2d_stdin_redirected_from_a_regular_file_and_from_dev_null_works() {
    let bin = build("stdin_sum", &[]);
    let data = pattern(70_000);
    let path = scratch().join("stdin_regular.bin");
    fs::write(&path, &data).expect("write the input file");
    let r = run_with(&bin, &[], Stdio::from(fs::File::open(&path).expect("open the input file")));
    assert_eq!(r.code, 0, "{}{}", r.stdout, r.stderr);
    assert_eq!(r.stdout.lines().map(String::from).collect::<Vec<_>>(), expected_sum_lines(&data));
    let r = run_with(&bin, &[], Stdio::from(fs::File::open("/dev/null").expect("open /dev/null")));
    assert_eq!(r.code, 0, "{}{}", r.stdout, r.stderr);
    assert_eq!(r.stdout.lines().map(String::from).collect::<Vec<_>>(), expected_sum_lines(&[]));
}

/// C source of the preload shim of lane 371 (D3): `epoll_ctl` refuses descriptor 0 with EPERM and passes every other call on,
/// and `poll` records fd 0 fallback probes to `CAIMAN_FD0_POLL_PROBE` when set.
const EPOLL_REFUSES_FD0: &str = r#"#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/epoll.h>
static void mark_probe(const char* what) {
    const char* path = getenv("CAIMAN_FD0_POLL_PROBE");
    if (!path) return;
    FILE* f = fopen(path, "a");
    if (f) { fputs(what, f); fclose(f); }
}
int epoll_ctl(int epfd, int op, int fd, struct epoll_event* ev) {
    static int (*real)(int, int, int, struct epoll_event*);
    if (fd == 0) { mark_probe("EPERM\n"); errno = EPERM; return -1; }
    if (!real) real = (int (*)(int, int, int, struct epoll_event*))dlsym(RTLD_NEXT, "epoll_ctl");
    return real(epfd, op, fd, ev);
}
int poll(struct pollfd* fds, nfds_t nfds, int timeout) {
    static int (*real_poll)(struct pollfd*, nfds_t, int);
    if (!real_poll) real_poll = (int (*)(struct pollfd*, nfds_t, int))dlsym(RTLD_NEXT, "poll");
    for (nfds_t i = 0; i < nfds; i++) {
        if (fds[i].fd == 0) { mark_probe("POLL\n"); break; }
    }
    return real_poll(fds, nfds, timeout);
}
"#;

fn has_sanitizer_report(stderr: &str) -> bool {
    let has_ubsan = stderr.lines().any(|l| l.contains("runtime error:") && !l.contains("runtime error in"));
    stderr.contains("AddressSanitizer")
        || stderr.contains("LeakSanitizer")
        || stderr.contains("UndefinedBehaviorSanitizer")
        || has_ubsan
}

/// Feed `first`, synchronize on the child entering its wait state (and when `preload` is given, observing `epoll_ctl` EPERM + `poll(2)` on fd 0),
/// then write `second` through the pipe and run `stdin_sum` with `CAIMAN_EPOLL=1`.
fn sum_through_a_delayed_pipe(bin: &Path, first: &[u8], second: &[u8], preload: Option<&Path>) -> Run {
    static PROBE_SEQ: AtomicUsize = AtomicUsize::new(0);
    let mut cmd = Command::new(bin);
    // The sanitizer runtime must come first in the initial library list; the shim is not first, so the check is off.
    cmd.env("CAIMAN_EPOLL", "1").env("ASAN_OPTIONS", "detect_leaks=1:verify_asan_link_order=0");
    let probe_path = preload.map(|p| {
        let path = scratch().join(format!("fd0_probe_{}.log", PROBE_SEQ.fetch_add(1, Ordering::SeqCst)));
        let _ = fs::remove_file(&path);
        cmd.env("LD_PRELOAD", p).env("CAIMAN_FD0_POLL_PROBE", &path);
        path
    });
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("start");
    let mut w = child.stdin.take().expect("stdin");
    w.write_all(first).expect("write first");
    w.flush().expect("flush first");
    let wait_start = std::time::Instant::now();
    if let Some(ref p) = probe_path {
        while wait_start.elapsed() < limit() {
            if let Ok(txt) = fs::read_to_string(p) {
                if txt.contains("EPERM") && txt.contains("POLL") {
                    break;
                }
            }
            assert!(child.try_wait().expect("wait").is_none(), "child exited before entering poll(2) fallback");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let txt = fs::read_to_string(p).unwrap_or_default();
        assert!(txt.contains("EPERM") && txt.contains("POLL"), "expected epoll EPERM and poll(2) fallback on fd 0, saw {txt:?}");
        let _ = fs::remove_file(p);
    } else {
        while wait_start.elapsed() < std::time::Duration::from_millis(50) {
            assert!(child.try_wait().expect("wait").is_none(), "child exited while waiting for delayed pipe chunk");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    let b = second.to_vec();
    let writer = std::thread::spawn(move || {
        let _ = w.write_all(&b); // a program that stopped early closes the pipe: ignore the error
    });
    let started = std::time::Instant::now();
    let out = loop {
        if child.try_wait().expect("wait").is_some() {
            break child.wait_with_output().expect("output");
        }
        assert!(started.elapsed() < limit(), "TIMEOUT: the program did not finish within {:?}", limit());
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    writer.join().expect("writer");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(!has_sanitizer_report(&stderr), "sanitizer report: {stderr}");
    Run { stdout, stderr, code: out.status.code().unwrap_or(-1) }
}

#[test]
fn b1399_sanitizer_check_does_not_mask_reports_behind_runtime_error_in() {
    assert!(!has_sanitizer_report("error: runtime error in riverflow 1: boom\n"));
    assert!(has_sanitizer_report("error: runtime error in riverflow 1\n==1==ERROR: AddressSanitizer: heap-use-after-free\n"));
    assert!(has_sanitizer_report("error: runtime error in riverflow 1\nruntime error: signed integer overflow\n"));
}

#[test]
// Linux only: the shim interposes epoll_ctl through LD_PRELOAD; macOS has no epoll (the runtime always waits with poll(2)), see docs/SETUP.md section 5.
#[cfg_attr(not(target_os = "linux"), ignore = "Linux only: the shim interposes epoll_ctl through LD_PRELOAD; macOS has no epoll (the runtime always waits with poll(2)), see docs/SETUP.md section 5")]
fn c2i_stdin_read_falls_back_to_poll_when_epoll_refuses_the_descriptor() {
    // B-1003 (lane 371). This test SIMULATES the refusal: a preloaded shared object makes `epoll_ctl` fail with EPERM for
    // descriptor 0, on an ordinary pipe. It proves nothing about a real device that epoll refuses (none was available).
    let bin = build("stdin_sum", &[]);
    let dir = scratch();
    let src = dir.join("epoll_refuses_fd0.c");
    let so = dir.join("epoll_refuses_fd0.so");
    fs::write(&src, EPOLL_REFUSES_FD0).expect("write the shim");
    let cc = Command::new("gcc").args(["-shared", "-fPIC", "-O2", "-o"]).arg(&so).arg(&src).arg("-ldl").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed on the shim: {}", String::from_utf8_lossy(&cc.stderr));
    let (first, rest) = (b"0123456789".to_vec(), pattern(70_000));
    let all: Vec<u8> = first.iter().chain(rest.iter()).copied().collect();
    // Control: the same run without the shim waits on the epoll registration.
    let r = sum_through_a_delayed_pipe(&bin, &first, &rest, None);
    assert_eq!(r.code, 0, "control: {}{}", r.stdout, r.stderr);
    assert_eq!(r.stdout.lines().map(String::from).collect::<Vec<_>>(), expected_sum_lines(&all), "control");
    // With the refusal, the wait falls back to poll(2) and the read succeeds.
    let r = sum_through_a_delayed_pipe(&bin, &first, &rest, Some(&so));
    assert_eq!(r.code, 0, "{}{}", r.stdout, r.stderr);
    assert!(!r.stderr.contains("reactor register failed"), "{}", r.stderr);
    assert_eq!(r.stdout.lines().map(String::from).collect::<Vec<_>>(), expected_sum_lines(&all));
}

#[test]
fn c2c_a_second_riverflow_runs_while_the_first_waits_for_stdin() {
    let bin = build("stdin_gap", &[]);
    let mut child = Command::new(&bin)
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start");
    let mut w = child.stdin.take().expect("stdin");
    let mut lines = BufReader::new(child.stdout.take().expect("stdout"));
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let reader = std::thread::spawn(move || {
        let mut l = String::new();
        while lines.read_line(&mut l).unwrap_or(0) > 0 {
            let _ = tx.send(l.trim_end().to_string());
            l.clear();
        }
    });
    w.write_all(b"abc").expect("first part");
    w.flush().expect("flush");
    // The second part is written only after "ticks done" has been printed: the program has not seen the end of its
    // input, so the ticker ran while main waited in stdin_read. If the wait blocked the scheduler this times out.
    let mut seen: Vec<String> = Vec::new();
    loop {
        let l = rx.recv_timeout(limit()).unwrap_or_else(|_| panic!("TIMEOUT: no \"ticks done\" before the input ended; seen {seen:?}"));
        let done = l == "ticks done";
        seen.push(l);
        if done {
            break;
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(300));
    w.write_all(b"defgh").expect("second part");
    drop(w); // end of input
    let status = child.wait().expect("wait");
    reader.join().expect("reader");
    seen.extend(rx.try_iter());
    assert!(status.success(), "{seen:?}");
    let pos = |s: &str| seen.iter().position(|l| l == s).unwrap_or_else(|| panic!("missing {s:?} in {seen:?}"));
    assert!(pos("ticks done") < pos("read 5"), "{seen:?}");
    assert_eq!(seen.iter().filter(|l| l.starts_with("tick ")).count(), 3, "{seen:?}");
    assert_eq!(seen.last().map(String::as_str), Some("eof Ok(8)"), "{seen:?}");
    let reads: Vec<&String> = seen.iter().filter(|l| l.starts_with("read ")).collect();
    assert_eq!(reads, vec!["read 3", "read 5"], "{seen:?}");
}

#[test]
fn c2g_two_riverflows_waiting_for_stdin_give_one_the_bytes_and_the_other_an_error_in_both_reactor_modes() {
    // Found by the Opus validation: with epoll the reactor keeps one waiter per descriptor, so a second waiter on
    // descriptor 0 used to replace the first and the program hung. The second now gets Err(IoError) at once.
    let bin = build("stdin_two", &[]);
    for mode in ["0", "1"] {
        let mut child = Command::new(&bin)
            .env("CAIMAN_EPOLL", mode)
            .env("ASAN_OPTIONS", "detect_leaks=1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start");
        let mut w = child.stdin.take().expect("stdin");
        // Both readers are waiting by now; the bytes arrive in two parts, then the end of input.
        std::thread::sleep(std::time::Duration::from_millis(300));
        w.write_all(b"abc").expect("first part");
        w.flush().expect("flush");
        std::thread::sleep(std::time::Duration::from_millis(100));
        w.write_all(b"defgh").expect("second part");
        drop(w);
        let started = std::time::Instant::now();
        let out = loop {
            if child.try_wait().expect("wait").is_some() {
                break child.wait_with_output().expect("output");
            }
            assert!(started.elapsed() < limit(), "TIMEOUT with CAIMAN_EPOLL={mode}: the program hung");
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        assert!(out.status.success(), "CAIMAN_EPOLL={mode}: {stdout}{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(stdout.trim(), "sum 7", "CAIMAN_EPOLL={mode}: one reader got the 8 bytes, the other got Err (-1)");
    }
}

#[test]
fn c2h_a_descriptor_zero_open_for_writing_only_fails_the_read_instead_of_waiting() {
    let bin = build("stdin_sum", &[]);
    // `0>&1`: descriptor 0 becomes the write end of the pipe that this test reads, so a read of it can never succeed.
    let mut child = Command::new("sh")
        .args(["-c", "exec \"$0\" 0>&1", bin.to_str().expect("utf8 path")])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start");
    let started = std::time::Instant::now();
    let out = loop {
        if child.try_wait().expect("wait").is_some() {
            break child.wait_with_output().expect("output");
        }
        assert!(started.elapsed() < limit(), "TIMEOUT: stdin_read waited on a descriptor that cannot be read");
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(out.status.success(), "{stdout}{}", String::from_utf8_lossy(&out.stderr));
    assert!(stdout.contains("Err(IoError::"), "{stdout}");
}

#[test]
fn c2e_a_read_past_the_buffer_stops_like_tcp_read() {
    let stdin_bin = build("stdin_bounds", &[]);
    let tcp_bin = build("tcp_bounds", &[7724]);
    let s = run(&stdin_bin, &[]);
    let t = run(&tcp_bin, &[]);
    assert_eq!(s.code, 1, "{}{}", s.stdout, s.stderr);
    assert_eq!(t.code, 1, "{}{}", t.stdout, t.stderr);
    assert!(s.stderr.contains("bytes index out of range"), "{}", s.stderr);
    assert_eq!(s.stderr.trim(), t.stderr.trim());
    // Descriptor 0 is not left non-blocking: tested in runtime/tests/test_net_host.c (fcntl(0, F_GETFL) before and after).
}

#[test]
fn c2f_the_interpreter_returns_an_error_value_and_one_host_io_trace_line() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/host/stdin_sum.cm");
    let out = Command::new(BIN).env("CAIMAN_TRACE", "on").arg(&src).stdin(Stdio::null()).output().expect("run the interpreter");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let trace: Vec<&str> = stdout.lines().filter(|l| l.contains("host I/O needs the C backend")).collect();
    assert_eq!(trace, vec!["step 2: riverflow 0 stdin_read: host I/O needs the C backend"], "{stdout}");
    assert!(stdout.contains("prints: Err(IoError::Failed)"), "{stdout}");
    // The two address calls stop the same way (the interpreter has no sockets).
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/host/addr_bad.cm");
    let out = Command::new(BIN).env("CAIMAN_TRACE", "on").arg(&src).output().expect("run the interpreter");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(stdout.contains("tcp_listen_at: host I/O needs the C backend"), "{stdout}");
    assert!(stdout.contains("tcp_connect_to: host I/O needs the C backend"), "{stdout}");
}

// ---- C3: types and effects ----

const NEW_BUILTINS: [(&str, &str, &str); 3] = [
    // (name, a function body that uses it with the effects given in `with`, the effects it needs)
    ("tcp_listen_at", "match tcp_listen_at(\"127.0.0.1\", 1) { Ok(l) => { discard l.close(); 1 } Err(_) => 0 }", "Net"),
    ("tcp_connect_to", "match tcp_connect_to(\"127.0.0.1\", 1) { Ok(c) => { discard c.close(); 1 } Err(_) => 0 }", "Net, Suspend"),
    ("stdin_read", "var b = bytes_new(8); match stdin_read(b, 0, 8) { Ok(n) => n, Err(_) => 0 }", "Disk, Suspend"),
];

/// What the interpreter's checker and the C path say about the program: (interpreter stderr+stdout, emit-c stderr, emit-c ok).
fn check_both(text: &str) -> (String, String, bool) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let src = scratch().join(format!("neg_{}.cm", NEXT.fetch_add(1, Ordering::SeqCst)));
    fs::write(&src, text).expect("write");
    let i = Command::new(BIN).arg(&src).stdin(Stdio::null()).output().expect("run");
    let interp = format!("{}{}", String::from_utf8_lossy(&i.stdout), String::from_utf8_lossy(&i.stderr));
    let c = src.with_extension("c");
    let _ = fs::remove_file(&c);
    let e = Command::new(BIN).arg("--emit-c").arg(&src).arg("-o").arg(&c).output().expect("run");
    (interp, String::from_utf8_lossy(&e.stderr).to_string(), e.status.success() && c.exists())
}

#[test]
fn c3_a_function_without_the_effect_is_e0301_in_the_checker_and_on_the_c_path() {
    for (name, body, with) in NEW_BUILTINS {
        // Each effect of the row, removed in turn: the call is rejected before any C is built.
        for drop_one in with.split(", ") {
            let kept: Vec<&str> = with.split(", ").filter(|e| *e != drop_one).collect();
            // A function with no `with` clause has its effects inferred, so a row that lacks the effect is written out.
            let row = if kept.is_empty() { " with Clock".to_string() } else { format!(" with {}", kept.join(", ")) };
            let text = format!("fn f(): Int{row} {{ {body} }}\npub fn main() {{}}\n");
            let (interp, emit, built) = check_both(&text);
            assert!(interp.contains("E0301"), "{name} without {drop_one}: interpreter said {interp}");
            assert!(emit.contains("E0301") && !built, "{name} without {drop_one}: C path said {emit}");
        }
        // With the whole row the program is accepted by both.
        let text = format!("fn f(): Int with {with} {{ {body} }}\npub fn main() {{}}\n");
        let (interp, emit, built) = check_both(&text);
        assert!(!interp.contains("error"), "{name}: interpreter said {interp}");
        assert!(built, "{name}: C path said {emit}");
    }
}

#[test]
fn c3_a_wrong_argument_count_is_e1403_and_a_wrong_argument_type_is_rejected() {
    let cases: [(&str, &str, &str); 8] = [
        ("tcp_listen_at", "tcp_listen_at(\"127.0.0.1\")", "E1403"),
        ("tcp_listen_at", "tcp_listen_at(\"127.0.0.1\", 1, 2)", "E1403"),
        ("tcp_connect_to", "tcp_connect_to(1)", "E1403"),
        ("tcp_connect_to", "tcp_connect_to(\"127.0.0.1\", 1, 2)", "E1403"),
        ("stdin_read", "stdin_read(b, 0)", "E1403"),
        ("stdin_read", "stdin_read(b, 0, 1, 2)", "E1403"),
        ("tcp_listen_at", "tcp_listen_at(7000, 1)", "E14"),
        ("stdin_read", "stdin_read(b, \"0\", 8)", "E14"),
    ];
    for (name, call, code) in cases {
        let text = format!("fn f(): Int with Net, Disk, Suspend {{ var b = bytes_new(8); discard {call}; 0 }}\npub fn main() {{}}\n");
        let (interp, emit, built) = check_both(&text);
        assert!(interp.contains(code), "{name} {call}: interpreter said {interp}");
        assert!(emit.contains(code) && !built, "{name} {call}: C path said {emit}");
    }
    // The old calls reject the same wrong type: the same family of code.
    let (interp, _, _) = check_both("fn f(): Int with Net { discard tcp_listen(\"x\"); 0 }\npub fn main() {}\n");
    assert!(interp.contains("E14"), "{interp}");
}
