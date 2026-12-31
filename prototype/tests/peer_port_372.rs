//! Lane 372 (B-1046, B-1001): `tcp_peer_ip4` (the IPv4 address of the peer of a `Conn`, as an `Int`) and `tcp_listener_port`
//! (the bound port of a `Listener`) in the C backend, their types and effects, and the interpreter stub.
//!
//! `tests/host/peer_port.cm` is emitted as C, compiled with `gcc -O0 -fsanitize=undefined,address -Wall -Werror` and run under a
//! time limit in both reactor modes (`CAIMAN_EPOLL` 0 and 1). Every listener is opened on port 0, so no port is written in the
//! source and no Rust peer is needed. The program binds 127.0.0.1 and, once, the any-address with a client that connects to the
//! loopback address only.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

mod common;

// diff-model: tcp_peer_ip4 rt_tcp_peer_ip4 tcp_listener_port rt_tcp_listener_port

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch() -> PathBuf {
    common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/peer_port_372"), "run")
}

fn host_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/host").join(format!("{name}.cm"))
}

/// Probes whether binding `0.0.0.0:0` and connecting via `127.0.0.1:<port>` completes within 1 s.
/// On macOS with `socketfilterfw` State=2 + Stealth Mode, incoming connections to `0.0.0.0` are silently dropped.
fn wildcard_loopback_allowed() -> bool {
    static ALLOWED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ALLOWED.get_or_init(|| {
        let Ok(listener) = std::net::TcpListener::bind("0.0.0.0:0") else {
            return false;
        };
        let Ok(addr) = listener.local_addr() else {
            return false;
        };
        let target = std::net::SocketAddr::from(([127, 0, 0, 1], addr.port()));
        std::net::TcpStream::connect_timeout(&target, std::time::Duration::from_secs(1)).is_ok()
    })
}

/// Returns `tests/host/peer_port.cm` when `0.0.0.0` accepts loopback connections, or a scratch-filtered copy that still
/// checks `tcp_listen_at("0.0.0.0", 0)` and `any port in range true` while returning `0` instead of `round("any", w, pw)`.
fn peer_port_source() -> PathBuf {
    let orig = host_path("peer_port");
    if wildcard_loopback_allowed() {
        return orig;
    }
    eprintln!("note: skipping round \"any\" on 0.0.0.0 (socketfilterfw blocks incoming connections to 0.0.0.0)");
    let text = fs::read_to_string(&orig).expect("read peer_port.cm");
    let needle = "let n = round(\"any\", w, pw);";
    assert!(text.contains(needle), "expected `{needle}` in {}", orig.display());
    let filtered = text.replacen(needle, "let n = 0;", 1);
    let dst = scratch().join("peer_port_no_any_round.cm");
    fs::write(&dst, filtered).expect("write scratch peer_port");
    dst
}

/// Emit C for `src`, compile it with the sanitizers, return the binary. Panics with the compiler's text on failure.
fn build(src: &Path, unique: &str) -> PathBuf {
    let c = scratch().join(format!("{unique}.c"));
    let emit = Command::new(BIN).arg("--emit-c").arg(src).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = scratch().join(unique);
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

/// Run `bin` under the time limit with `CAIMAN_EPOLL=ep`: (stdout lines, exit code). A sanitizer report fails the test.
fn run_reactor(bin: &Path, ep: &str) -> (Vec<String>, i32) {
    let mut cmd = Command::new(bin);
    cmd.env("CAIMAN_EPOLL", ep).env("ASAN_OPTIONS", "detect_leaks=1").stdin(Stdio::null());
    let out = common::output_within(&mut cmd, common::scaled(60), "peer_port").expect("the program finished in time");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(!stderr.contains("AddressSanitizer") && !stderr.contains("runtime error:"), "sanitizer report: {stderr}");
    (stdout.lines().map(|l| l.to_string()).collect(), out.status.code().unwrap_or(-1))
}

fn peer_port_runs() -> Vec<(String, Vec<String>)> {
    // Built once: the tests of this file run in parallel and would otherwise write the same binary.
    static BIN: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    let bin = BIN.get_or_init(|| build(&peer_port_source(), "peer_port"));
    ["0", "1"]
        .iter()
        .map(|ep| {
            let (lines, code) = run_reactor(bin, ep);
            assert_eq!(code, 0, "CAIMAN_EPOLL={ep}: {lines:?}");
            (ep.to_string(), lines)
        })
        .collect()
}

// ---- C1: the port of a listener (B-1001) ----

#[test]
fn c1_a_listener_on_port_zero_reports_its_bound_port_in_both_reactor_modes() {
    let wildcard_ok = wildcard_loopback_allowed();
    if !wildcard_ok {
        eprintln!("note: skipping round \"any\" on 0.0.0.0 (socketfilterfw blocks incoming connections to 0.0.0.0)");
    }
    for (ep, lines) in peer_port_runs() {
        let has = |l: &str| assert!(lines.iter().any(|x| x == l), "CAIMAN_EPOLL={ep}: missing `{l}` in {lines:?}");
        has("a port in range true");
        has("b port in range true");
        has("b differs from a true");
        // The client connected to the port that was read, and that listener accepted it: the port is the bound one.
        assert!(lines.iter().any(|x| x.starts_with("round a accepted 1 ")), "CAIMAN_EPOLL={ep}: {lines:?}");
        assert!(lines.iter().any(|x| x.starts_with("round b accepted 1 ")), "CAIMAN_EPOLL={ep}: {lines:?}");
        has("chosen port kept true");
        has("any port in range true");
        if !wildcard_ok {
            assert_eq!(lines.last().map(|s| s.as_str()), Some("accepted total 2"), "CAIMAN_EPOLL={ep}: {lines:?}");
        }
        assert!(!lines.iter().any(|x| x.contains("false")), "CAIMAN_EPOLL={ep}: {lines:?}");
    }
}

// ---- C2: the peer of a Conn (B-1046) ----

#[test]
fn c2_the_peer_of_an_accepted_and_of_a_client_conn_is_the_loopback_value() {
    let peer = "accepted 1 server peer 2130706433 127.0.0.1 client peer 2130706433 127.0.0.1";
    let wildcard_ok = wildcard_loopback_allowed();
    if !wildcard_ok {
        eprintln!("note: skipping round \"any\" on 0.0.0.0 (socketfilterfw blocks incoming connections to 0.0.0.0)");
    }
    let labels: &[&str] = if wildcard_ok { &["a", "b", "any"] } else { &["a", "b"] };
    let expected_total = if wildcard_ok { "accepted total 3" } else { "accepted total 2" };
    for (ep, lines) in peer_port_runs() {
        for label in labels {
            let want = format!("round {label} {peer}");
            assert!(lines.contains(&want), "CAIMAN_EPOLL={ep}: missing `{want}` in {lines:?}");
        }
        if !wildcard_ok {
            assert!(lines.iter().any(|x| x == "chosen port kept true"), "CAIMAN_EPOLL={ep}: {lines:?}");
            assert!(lines.iter().any(|x| x == "any port in range true"), "CAIMAN_EPOLL={ep}: {lines:?}");
        }
        assert_eq!(lines.last().map(|s| s.as_str()), Some(expected_total), "CAIMAN_EPOLL={ep}: {lines:?}");
    }
}

// ---- C3: types, effects and the interpreter stub ----

/// What the interpreter's checker and the C path say about the program: (interpreter stdout+stderr, emit-c stderr, emit-c ok).
fn check_both(text: &str) -> (String, String, bool) {
    use std::sync::atomic::{AtomicUsize, Ordering};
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

/// (name, the function parameter it needs, a call of it): both need Net only, and neither suspends.
const CALLS: [(&str, &str, &str); 2] = [
    ("tcp_peer_ip4", "c: borrow Conn", "match tcp_peer_ip4(c) { Ok(a) => a, Err(_) => 0 }"),
    ("tcp_listener_port", "l: borrow Listener", "match tcp_listener_port(l) { Ok(p) => p, Err(_) => 0 }"),
];

#[test]
fn c3_a_function_without_net_is_e0301_in_the_checker_and_on_the_c_path() {
    for (name, param, body) in CALLS {
        let text = format!("fn f({param}): Int with Clock {{ {body} }}\npub fn main() {{}}\n");
        let (interp, emit, built) = check_both(&text);
        assert!(interp.contains("E0301"), "{name} without Net: interpreter said {interp}");
        assert!(emit.contains("E0301") && !built, "{name} without Net: C path said {emit}");
        // With Net alone (no Suspend: the call never waits) both accept it.
        let text = format!("fn f({param}): Int with Net {{ {body} }}\npub fn main() {{}}\n");
        let (interp, emit, built) = check_both(&text);
        assert!(!interp.contains("error"), "{name}: interpreter said {interp}");
        assert!(built, "{name}: C path said {emit}");
    }
}

#[test]
fn c3_a_wrong_argument_count_is_e1403_and_a_wrong_argument_type_is_e1401() {
    let cases: [(&str, &str); 6] = [
        ("tcp_peer_ip4()", "E1403"),
        ("tcp_peer_ip4(c, 1)", "E1403"),
        ("tcp_listener_port()", "E1403"),
        ("tcp_listener_port(l, 1)", "E1403"),
        // The same code the base gives `tcp_accept(5)` and `tcp_accept(c)`: a type mismatch.
        ("tcp_peer_ip4(l)", "E1401"),
        ("tcp_listener_port(c)", "E1401"),
    ];
    for (call, code) in cases {
        let text = format!("fn f(c: borrow Conn, l: borrow Listener): Int with Net {{ discard {call}; 0 }}\npub fn main() {{}}\n");
        let (interp, emit, built) = check_both(&text);
        assert!(interp.contains(code), "{call}: interpreter said {interp}");
        assert!(emit.contains(code) && !built, "{call}: C path said {emit}");
    }
    let (interp, _, _) = check_both("fn f(): Int with Net { discard tcp_peer_ip4(5); 0 }\npub fn main() {}\n");
    assert!(interp.contains("E1401"), "{interp}");
}

#[test]
fn c3_the_mir_shows_both_names_and_the_interpreter_stops_at_the_first_socket_call() {
    let src = host_path("peer_port");
    let mir = Command::new(BIN).arg("--emit-mir").arg(&src).output().expect("run --emit-mir");
    let text = format!("{}{}", String::from_utf8_lossy(&mir.stdout), String::from_utf8_lossy(&mir.stderr));
    assert!(mir.status.success(), "--emit-mir failed: {text}");
    assert!(text.contains("tcp_peer_ip4") && text.contains("tcp_listener_port"), "{text}");
    // The interpreter has no sockets (B-366): tcp_listen is the first call that stops it, so no Listener or Conn exists.
    let out = Command::new(BIN).env("CAIMAN_TRACE", "on").arg(&src).stdin(Stdio::null()).output().expect("run the interpreter");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(out.status.success(), "{stdout}");
    assert!(stdout.contains("riverflow 0 tcp_listen: host I/O needs the C backend"), "{stdout}");
    // Every listener failed, so no Listener or Conn existed and neither new call was reached: the program ends on its error path.
    assert!(!stdout.contains("tcp_peer_ip4") && !stdout.contains("tcp_listener_port"), "{stdout}");
    assert!(stdout.contains("prints: accepted total -1"), "{stdout}");
}
