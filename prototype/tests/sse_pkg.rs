//! B-2399 (`std/sse/`): RFC/WHATWG EventSource codec dual-engine tests, `runtime_stat` allocation & `P-A3` idle
//! parser state checks, opaque `SseHub` enforcement (`E0706`), loopback fan-out, slow-consumer 16-slot resync &
//! 3-resync-in-30s stream close, and non-reading peer `net_deadline` timeout under both `gcc -O2 -ffp-contract=off`
//! and `gcc -O0 -g -ffp-contract=off -fsanitize=address,undefined` (`ASAN_OPTIONS=detect_leaks=1`).

mod common;

use common::{free_ports, output_within, scaled};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const MARKERS: [&str; 5] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "UndefinedBehaviorSanitizer",
    "runtime error:",
    "SUMMARY:",
];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn scratch() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| common::private_dir(&repo().join("scratch/sse_pkg"), "run"))
        .clone()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn report(out: &Output) -> String {
    format!(
        "exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    )
}

fn assert_no_san_findings(stderr: &str, ctx: &str) {
    for m in MARKERS {
        assert!(!stderr.contains(m), "{ctx}: sanitizer finding `{m}`:\n{stderr}");
    }
}

fn build_c_prog(name: &str, src_text: &str, sanitize: bool) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let uid = format!("{}_{}", name, NEXT.fetch_add(1, Ordering::SeqCst));
    let dir = scratch();
    let cm = dir.join(format!("{uid}.cm"));
    let c = dir.join(format!("{uid}.c"));
    let bin = dir.join(&uid);
    fs::write(&cm, src_text).expect("write .cm");

    let mut emit = Command::new(BIN);
    emit.arg("--emit-c")
        .arg(&cm)
        .arg("-o")
        .arg(&c)
        .current_dir(repo())
        .env("CAIMAN_LINT", "deny");
    let emit_out = output_within(&mut emit, scaled(60), &format!("emit-c {uid}"))
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(emit_out.status.success(), "--emit-c failed:\n{}", report(&emit_out));

    let mut cc = Command::new("gcc");
    if sanitize {
        cc.args([
            "-O0",
            "-g",
            "-ffp-contract=off",
            "-fsanitize=address,undefined",
            "-Wall",
            "-Werror",
        ]);
    } else {
        cc.args(["-O2", "-ffp-contract=off", "-Wall", "-Werror"]);
    }
    cc.arg("-o").arg(&bin).arg(&c).arg("-lm");
    let cc_out = output_within(&mut cc, scaled(60), &format!("gcc {uid}"))
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(cc_out.status.success(), "gcc failed:\n{}", report(&cc_out));
    bin
}

fn run_built(bin: &Path, sanitize: bool, timeout_secs: u64) -> Output {
    let mut cmd = Command::new(bin);
    if sanitize {
        cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    }
    let out = output_within(&mut cmd, scaled(timeout_secs), &bin.display().to_string())
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.status.code(), Some(0), "binary failed:\n{}", report(&out));
    assert_no_san_findings(&text(&out.stderr), &bin.display().to_string());
    out
}

fn spawn_server(bin: &Path, sanitize: bool) -> Child {
    let mut cmd = Command::new(bin);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    if sanitize {
        cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    }
    common::spawn_locked(&mut cmd).expect("spawn SSE server")
}

fn connect_with_retry(port: u16) -> TcpStream {
    let deadline = std::time::Instant::now() + scaled(10);
    loop {
        match TcpStream::connect(("127.0.0.1", port)) {
            Ok(s) => {
                s.set_read_timeout(Some(scaled(15))).unwrap();
                s.set_write_timeout(Some(scaled(15))).unwrap();
                s.set_nodelay(true).unwrap();
                return s;
            }
            Err(_) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => panic!("failed to connect to 127.0.0.1:{port}: {e}"),
        }
    }
}

fn finish_child(mut child: Child, timeout_secs: u64, ctx: &str) -> Output {
    let limit = scaled(timeout_secs);
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                let out = child.wait_with_output().expect("wait_with_output");
                assert_eq!(out.status.code(), Some(0), "{ctx}:\n{}", report(&out));
                assert_no_san_findings(&text(&out.stderr), ctx);
                return out;
            }
            Ok(None) => {
                if start.elapsed() > limit {
                    let _ = child.kill();
                    let out = child.wait_with_output().expect("wait killed");
                    panic!("{ctx}: timed out after {:?}\n{}", limit, report(&out));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => panic!("{ctx}: try_wait failed: {e}"),
        }
    }
}

#[test]
fn t1_dual_engine_codec_tests() {
    let mut cmd = Command::new(BIN);
    cmd.args(["test", "--engine", "both", "std/sse/codec.cm"])
        .current_dir(repo())
        .env("CAIMAN_LINT", "deny");
    let out = output_within(&mut cmd, scaled(120), "caiman-proto test std/sse/codec.cm")
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    let so = text(&out.stdout);
    let summary = so
        .lines()
        .find(|l| l.starts_with("test result:"))
        .unwrap_or_else(|| panic!("no summary:\n{}", report(&out)));
    assert!(summary.starts_with("test result: ok."), "{}", report(&out));
    assert!(summary.contains("0 failed; 0 todo; 0 errors; 0 engine diffs"), "{}", report(&out));
}

#[test]
fn t2_allocs_per_broadcast_and_idle_parser_state_p_a3() {
    let prog = r#"
import std.http;
import std.sse.codec;
import std.sse.hub;

fn measure_n(n: Int) with Suspend, Clock, Spawn {
    let hub = sse_hub_new(n + 2);
    let warm = match sse_hub_subscribe(hub) {
        Ok(ch) => ch,
        Err(_) => { exit(1); channel(1, Fail) },
    };
    let ev = bytes_new(0);
    let data = bytes_from_str("ABCDEFGHIJKLMNOPQRSTUV");
    discard sse_hub_broadcast(hub, -1, ev, data);
    discard recv(warm);

    let ring = channel(n + 1, Block);
    discard send(ring, warm);
    var i = 1;
    while i < n {
        match sse_hub_subscribe(hub) {
            Ok(ch) => { discard send(ring, ch); },
            Err(_) => { exit(2); },
        }
        i = i + 1;
    }
    // Warm up every subscriber channel ring buffer.
    discard sse_hub_broadcast(hub, 1, ev, data);
    var j = 0;
    while j < n {
        let ch = recv(ring);
        discard recv(ch);
        discard send(ring, ch);
        j = j + 1;
    }

    let a0 = runtime_stat(0);
    let b0 = runtime_stat(3);
    discard sse_hub_broadcast(hub, 2, ev, data);
    j = 0;
    while j < n {
        let ch = recv(ring);
        discard recv(ch);
        discard send(ring, ch);
        j = j + 1;
    }
    let a1 = runtime_stat(0);
    let b1 = runtime_stat(3);
    print("fanout", n, a1 - a0, b1 - b0);
    sse_hub_stop(hub);
}

fn run_p_a3_drop(): Bytes {
    var st = http_new(0, 1024, 4096, 32, 0, 0);
    let req = bytes_from_str("GET /events HTTP/1.1\r\nHost: localhost\r\nLast-Event-ID: 42\r\n\r\n");
    discard http_feed(st, req, 0, bytes_len(req));
    var done = false;
    while !done {
        let ev = http_next(st);
        if ev == 3 || ev == 5 { done = true; }
        else if ev <= 0 { exit(3); }
    }
    match sse_extract_idle_state(st) {
        Ok(idle) => idle,
        Err(_) => { exit(4); bytes_new(0) },
    }
}

pub fn main() with Suspend, Clock, Spawn {
    let ev = bytes_new(0);
    let data = bytes_from_str("ABCDEFGHIJKLMNOPQRSTUV");
    let ca0 = runtime_stat(0);
    let cb0 = runtime_stat(3);
    let chk = sse_chunk_encode(-1, ev, data);
    let ca1 = runtime_stat(0);
    let cb1 = runtime_stat(3);
    let clen = match chk { Ok(b) => bytes_len(b), Err(_) => -1 };
    print("chunk", ca1 - ca0, cb1 - cb0, clen);

    measure_n(1);
    measure_n(10);
    measure_n(100);

    let live0 = runtime_stat(2);
    let idle = run_p_a3_drop();
    let live1 = runtime_stat(2);
    print("p_a3", bytes_len(idle), bytes_get_be(idle, 0, 8), bytes_get_be(idle, 8, 8), live1 - live0);
}
"#;
    for sanitize in [false, true] {
        let bin = build_c_prog("t2_allocs", prog, sanitize);
        let out = run_built(&bin, sanitize, 120);
        let so = text(&out.stdout);
        assert!(so.contains("chunk 1 1 35"), "{}", report(&out));
        // N = 1: zero fan-out payload copies (bytes_new == 1) and O(1) 3-frame overhead.
        assert!(so.contains("fanout 1 4 1"), "{}", report(&out));
        assert!(so.contains("fanout 10 13 10"), "{}", report(&out));
        assert!(so.contains("fanout 100 103 100"), "{}", report(&out));
        // P-A3: http_new window freed on return; only 16-byte (<= 64 B) idle state remains live.
        assert!(so.contains("p_a3 16 1 42 1"), "{}", report(&out));
    }
}

#[test]
fn t3_opaque_ssehub_encapsulation_e0706() {
    let dir = scratch();
    let bad_construct = dir.join("e0706_construct.cm");
    fs::write(
        &bad_construct,
        "import std.sse.hub;\npub fn main() with Suspend {\n    let h = SseHub { sub_reg: channel(1, Fail), bcast_ch: channel(1, Block), resync_ch: channel(1, Block), ctrl_ch: channel(1, Block), done_ch: channel(1, Block), max_subs: 1 };\n}\n",
    )
    .unwrap();
    let r1 = output_within(
        Command::new(BIN).arg(&bad_construct).current_dir(repo()),
        scaled(30),
        "e0706 construct",
    )
    .unwrap();
    assert!(!r1.status.success(), "{}", report(&r1));
    assert!(text(&r1.stderr).contains("E0706"), "{}", report(&r1));

    let bad_field = dir.join("e0706_field.cm");
    fs::write(
        &bad_field,
        "import std.sse.hub;\npub fn main() with Suspend, Clock, Spawn {\n    let h = sse_hub_new(4);\n    discard h.ctrl_ch;\n    sse_hub_stop(h);\n}\n",
    )
    .unwrap();
    let r2 = output_within(
        Command::new(BIN).arg(&bad_field).current_dir(repo()),
        scaled(30),
        "e0706 field",
    )
    .unwrap();
    assert!(!r2.status.success(), "{}", report(&r2));
    assert!(text(&r2.stderr).contains("E0706"), "{}", report(&r2));
}

#[test]
fn t4_loopback_fanout_and_handshake_p_a3() {
    for sanitize in [false, true] {
        let port = free_ports(1)[0];
        let prog = format!(
            r#"
import std.sse.codec;
import std.sse.hub;

fn serve_client(c: Conn, rx: Channel[Bytes], ack: Channel[Int], done: Channel[Int]) with Net, Suspend, Clock {{
    var ok = true;
    match sse_handshake_read(c, 5000) {{
        Ok(idle) => {{
            if bytes_len(idle) > 64 || bytes_get_be(idle, 0, 8) != 1 || bytes_get_be(idle, 8, 8) != 77 {{
                ok = false;
            }}
        }},
        Err(_) => {{ ok = false; }},
    }}
    if ok {{
        match sse_write_head(c, 5000) {{
            Ok(_) => {{}},
            Err(_) => {{ ok = false; }},
        }}
    }}
    discard send(ack, 1);
    if ok {{
        discard sse_serve_sub(c, rx, 5000);
    }}
    discard c.close();
    discard send(done, 1);
}}

pub fn main() with Net, Suspend, Clock, Spawn {{
    let hub = sse_hub_new(8);
    match tcp_listen_at("127.0.0.1", {port}) {{
        Ok(ln) => {{
            let ack = channel(3, Block);
            let done = channel(3, Block);
            var i = 0;
            while i < 3 {{
                match tcp_accept(ln) {{
                    Ok(c) => {{
                        match sse_hub_subscribe(hub) {{
                            Ok(rx) => {{
                                let h = spawn serve_client(c, rx, ack.clone(), done.clone());
                                discard h;
                            }},
                            Err(_) => {{
                                discard c.close();
                                exit(3);
                            }},
                        }}
                    }},
                    Err(_) => {{ exit(2); }},
                }}
                i = i + 1;
            }}
            discard ln.close();
            i = 0;
            while i < 3 {{
                discard recv(ack);
                i = i + 1;
            }}
            discard sse_hub_broadcast(hub, -1, bytes_new(0), bytes_from_str("ABCDEFGHIJKLMNOPQRSTUV"));
            discard sse_hub_broadcast(hub, 78, bytes_from_str("delta"), bytes_from_str("line1\nline2"));
            sse_hub_stop(hub);
            i = 0;
            while i < 3 {{
                discard recv(done);
                i = i + 1;
            }}
            print("LOOPBACK_FANOUT_OK");
        }},
        Err(_) => {{ exit(1); }},
    }}
}}
"#
        );
        let bin = build_c_prog("t4_fanout", &prog, sanitize);
        let child = spawn_server(&bin, sanitize);

        let handles: Vec<_> = (0..3)
            .map(|_| {
                std::thread::spawn(move || {
                    let mut s = connect_with_retry(port);
                    s.write_all(b"GET /events HTTP/1.1\r\nHost: localhost\r\nLast-Event-ID: 77\r\n\r\n")
                        .unwrap();
                    let mut buf = String::new();
                    s.read_to_string(&mut buf).unwrap();
                    buf
                })
            })
            .collect();

        for h in handles {
            let body = h.join().unwrap();
            assert!(body.starts_with("HTTP/1.1 200 OK\r\n"), "{body}");
            assert!(body.contains("Content-Type: text/event-stream\r\n"), "{body}");
            assert!(body.contains("Cache-Control: no-store\r\n"), "{body}");
            assert!(body.contains("Transfer-Encoding: chunked\r\n\r\n"), "{body}");
            assert!(body.contains("1d\r\ndata:ABCDEFGHIJKLMNOPQRSTUV\n\n\r\n"), "{body}");
            assert!(body.contains("id:78\nevent:delta\ndata:line1\ndata:line2\n\n"), "{body}");
            assert!(body.ends_with("0\r\n\r\n"), "{body}");
        }
        let out = finish_child(child, 60, "t4_fanout");
        assert!(text(&out.stdout).contains("LOOPBACK_FANOUT_OK"), "{}", report(&out));
    }
}

#[test]
fn t5_slow_consumer_16_resync_and_3_resync_in_30s_close() {
    for sanitize in [false, true] {
        let port = free_ports(1)[0];
        let prog = format!(
            r#"
import std.sse.codec;
import std.sse.hub;

fn run_writer(c: Conn, rx: Channel[Bytes], done: Channel[Int]) with Net, Suspend, Clock {{
    discard sse_write_head(c, 5000);
    discard sse_serve_sub(c, rx, 5000);
    discard c.close();
    discard send(done, 1);
}}

fn test_slow_tcp(c: Conn, hub: borrow SseHub, sub_b: Channel[Bytes]) with Net, Suspend, Clock, Spawn {{
    var ok = true;
    match sse_hub_subscribe(hub) {{
        Ok(sub_c) => {{
            // Trigger 3 resyncs inside hub before starting writer (17 + 16 + 16 = 49 broadcasts),
            // while draining sub_b so sub_b stays healthy.
            var m = 1;
            while m <= 49 {{
                discard sse_hub_broadcast(hub, m, bytes_from_str("tick"), bytes_from_str("q"));
                discard recv(sub_b);
                m = m + 1;
            }}
            let done = channel(1, Block);
            let wh = spawn run_writer(c, sub_c, done.clone());
            discard wh;
            discard recv(done);
        }},
        Err(_) => {{
            discard c.close();
            ok = false;
        }},
    }}
    if !ok {{
        exit(6);
    }}
}}

pub fn main() with Net, Suspend, Clock, Spawn {{
    let hub = sse_hub_new(8);
    discard sse_hub_set_resync(hub, 999, bytes_from_str("resync"), bytes_from_str("snap-v999"));

    // 1. Slow subscriber B with 16-slot ring: 17 broadcasts -> ring drained, 1 resync queued.
    let sub_b = match sse_hub_subscribe(hub) {{
        Ok(ch) => ch,
        Err(_) => {{ exit(1); channel(1, Fail) }},
    }};
    var k = 1;
    while k <= 17 {{
        discard sse_hub_broadcast(hub, k, bytes_from_str("tick"), bytes_from_str("p"));
        k = k + 1;
    }}
    let only = recv(sub_b);
    if !bytes_eq_str(only, "24\r\nid:999\nevent:resync\ndata:snap-v999\n\n\r\n") {{
        print("BAD_RESYNC", bytes_len(only));
        exit(2);
    }}
    match try_recv(sub_b) {{
        Some(_) => {{ print("NOT_DRAINED"); exit(3); }},
        None => {{}},
    }}

    // 2. Slow subscriber C on loopback TCP: 3 resyncs in < 30s -> close frame + 0\r\n\r\n.
    match tcp_listen_at("127.0.0.1", {port}) {{
        Ok(ln) => {{
            match tcp_accept(ln) {{
                Ok(c) => {{
                    discard ln.close();
                    test_slow_tcp(c, hub, sub_b);
                }},
                Err(_) => {{ discard ln.close(); exit(5); }},
            }}
        }},
        Err(_) => {{ exit(4); }},
    }}
    sse_hub_stop(hub);
    print("SLOW_CONSUMER_OK");
}}
"#
        );
        let bin = build_c_prog("t5_slow", &prog, sanitize);
        let child = spawn_server(&bin, sanitize);

        let mut s = connect_with_retry(port);
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        assert!(resp.starts_with("HTTP/1.1 200 OK\r\n"), "{resp}");
        assert!(resp.contains("event:close\ndata:lagging\n\n"), "{resp}");
        assert!(resp.ends_with("0\r\n\r\n"), "{resp}");

        let out = finish_child(child, 60, "t5_slow");
        assert!(text(&out.stdout).contains("SLOW_CONSUMER_OK"), "{}", report(&out));
    }
}

#[test]
fn t6_non_reading_peer_net_deadline_timeout() {
    for sanitize in [false, true] {
        let port = free_ports(1)[0];
        let prog = format!(
            r#"
import std.sse.codec;
import std.sse.hub;

fn run_timeout_test(c: Conn) with Net, Suspend, Clock {{
    discard sse_write_head(c, 5000);
    let rx = channel(16, Fail);
    var payload = bytes_new(262144);
    var k = 0;
    while k < 262144 {{
        bytes_put_be(payload, k, 1, 65);
        k = k + 1;
    }}
    var i = 0;
    var ok = true;
    while i < 16 && ok {{
        match sse_chunk_encode(i, bytes_from_str("bulk"), payload) {{
            Ok(chk) => {{ discard send(rx, chk); }},
            Err(_) => {{ ok = false; }},
        }}
        i = i + 1;
    }}
    let res = if ok {{ sse_serve_sub(c, rx, 120) }} else {{ Err(SseError::Io) }};
    discard c.close();
    match res {{
        Err(SseError::Timeout) => {{ print("TIMEOUT_OK"); }},
        Ok(_) => {{ print("UNEXPECTED_OK"); exit(4); }},
        Err(_) => {{ print("UNEXPECTED_ERR"); exit(5); }},
    }}
}}

pub fn main() with Net, Suspend, Clock {{
    match tcp_listen_at("127.0.0.1", {port}) {{
        Ok(ln) => {{
            match tcp_accept(ln) {{
                Ok(c) => {{
                    discard ln.close();
                    run_timeout_test(c);
                }},
                Err(_) => {{ discard ln.close(); exit(2); }},
            }}
        }},
        Err(_) => {{ exit(1); }},
    }}
}}
"#
        );
        let bin = build_c_prog("t6_timeout", &prog, sanitize);
        let child = spawn_server(&bin, sanitize);

        let mut s = connect_with_retry(port);
        // Read only the initial head bytes, then stop draining the socket so peer send buffer fills.
        let mut head = [0u8; 64];
        let _ = s.read(&mut head);

        let out = finish_child(child, 30, "t6_timeout");
        drop(s);
        assert!(text(&out.stdout).contains("TIMEOUT_OK"), "{}", report(&out));
    }
}
