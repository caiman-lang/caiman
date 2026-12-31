//! B-2498 (`std/postgres`, `std/httpsclient`, `std/httpnet`, `docs/spec/STD_{CTX,SYNCX}.md`, `DOCS_MAP.md`):
//! - Lint-deny & zero `W1613` (`ctx_dropped`) verification across migrated drivers (`std/uds_tls` untouched).
//! - Nested `80 ms` inside `200 ms` `DeadlineScope` restoration across fast non-suspending, `TimedOut`, and
//!   `CancelScope`-aborted paths for `pg_*_ctx`, `hn_*_ctx`, and `https_*_ctx`.
//! - Legacy non-`ctx` shims composing via `min_nonzero` against active `Context` stacks (Decision `O5 = A`).

mod common;

use common::{free_ports, output_within, private_dir, scaled};
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const O2_FLAGS: &str = "-O2 -ffp-contract=off";
const SAN_FLAGS: &str = "-O0 -g -ffp-contract=off -fsanitize=address,undefined -fno-omit-frame-pointer";
const MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "UndefinedBehaviorSanitizer",
    "runtime error:",
];

static RUN_C: Mutex<()> = Mutex::new(());

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn report(out: &Output) -> String {
    format!(
        "exit {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    )
}

fn no_findings(out: &Output, label: &str) {
    let err = text(&out.stderr);
    if let Some(msg) = common::sanitizer_setup_error(&err) {
        panic!("{label}: {msg}\n{}", report(out));
    }
    for m in MARKERS {
        assert!(!err.contains(m), "{label}: sanitizer reported `{m}`\n{}", report(out));
    }
}

fn scratch(label: &str) -> PathBuf {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    let root = ROOT.get_or_init(|| private_dir(&repo_root().join("scratch/ctx_drivers"), "run"));
    let dir = root.join(label);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn run_bin(args: &[&str], dir: &Path, env: &[(&str, &str)], secs: u64) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args)
        .current_dir(dir)
        .env("CAIMAN_STD_ROOT", repo_root().join("std"));
    for (k, v) in env {
        cmd.env(k, v);
    }
    output_within(&mut cmd, scaled(secs), &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn run_c_both_impl(dir: &Path, want_stdout: &str, deny_global_lint: bool) {
    for (label, cflags, san) in [("o2", O2_FLAGS, false), ("san", SAN_FLAGS, true)] {
        let _g = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
        let mut envs = vec![("CAIMAN_CFLAGS", cflags)];
        if deny_global_lint {
            envs.push(("CAIMAN_LINT", "deny"));
        }
        if san {
            envs.push(("ASAN_OPTIONS", "detect_leaks=1"));
        }
        let out = run_bin(&["--run-c", "main.cm"], dir, &envs, 240);
        if san {
            no_findings(&out, label);
        }
        assert!(out.status.success(), "{label} failed:\n{}", report(&out));
        assert_eq!(text(&out.stdout), want_stdout, "{label} stdout mismatch:\n{}", report(&out));
    }
}

fn run_c_both(dir: &Path, want_stdout: &str) {
    run_c_both_impl(dir, want_stdout, true);
}

fn run_c_both_strict_pkg(dir: &Path, want_stdout: &str) {
    run_c_both_impl(dir, want_stdout, false);
}

#[test]
fn t1_driver_lint_deny_and_docs_checks() {
    let root = repo_root();
    let lint = run_bin(
        &[
            "--lint-report",
            "--lint-deny",
            "std/postgres/postgres.cm",
            "std/httpsclient/client.cm",
            "std/httpsclient/hc_ctx.cm",
            "std/httpnet.cm",
        ],
        &root,
        &[("CAIMAN_LINT", "deny")],
        120,
    );
    assert!(lint.status.success(), "driver lint-deny failed\n{}", report(&lint));
    assert!(!text(&lint.stderr).contains("W1613"), "{}", report(&lint));

    for rel in [
        "std/httpsclient/client.cm",
        "std/httpsclient/hc_ctx.cm",
    ] {
        let lines = fs::read_to_string(root.join(rel)).unwrap().lines().count();
        assert!(lines <= 500, "{rel} has {lines} lines (> 500)");
    }

    let hc_ctx = fs::read_to_string(root.join("std/httpsclient/hc_ctx.cm")).unwrap();
    assert!(!hc_ctx.contains("net_deadline("), "std/httpsclient/hc_ctx.cm must not use net_deadline");
    let pg = fs::read_to_string(root.join("std/postgres/postgres.cm")).unwrap();
    let pg_ctx_part = pg.split("Scoped Context (*_ctx)").nth(1).unwrap();
    assert!(!pg_ctx_part.contains("net_deadline("), "pg *_ctx paths must not use net_deadline");

    for script in ["tools/docs_lint.py", "tools/docs_check.py", "tools/links_check.py"] {
        let mut cmd = Command::new("python3");
        cmd.arg(script).current_dir(&root);
        let out = output_within(&mut cmd, scaled(60), script).unwrap();
        assert!(out.status.success(), "{script} failed:\n{}", report(&out));
    }
}

fn spawn_pg_mock(port: u16, mode: &'static str, stop: Arc<AtomicBool>) -> thread::JoinHandle<()> {
    let listener = TcpListener::bind(("127.0.0.1", port)).expect("bind pg mock");
    listener.set_nonblocking(true).expect("pg listener nonblocking");
    thread::spawn(move || {
        for _ in 0..2 {
            let mut s = loop {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                match listener.accept() {
                    Ok((sock, _)) => break sock,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => return,
                }
            };
            let _ = s.set_nonblocking(false);
            let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
            let mut len_buf = [0u8; 4];
            if s.read_exact(&mut len_buf).is_err() {
                continue;
            }
            let plen = u32::from_be_bytes(len_buf) as usize;
            let mut body = vec![0u8; plen.saturating_sub(4)];
            if s.read_exact(&mut body).is_err() {
                continue;
            }
            // AuthenticationOk ('R', 0), BackendKeyData ('K', 42, 99), ReadyForQuery ('Z', 'I')
            let mut init = Vec::new();
            init.extend_from_slice(&[b'R', 0, 0, 0, 8, 0, 0, 0, 0]);
            init.extend_from_slice(&[b'K', 0, 0, 0, 12, 0, 0, 0, 42, 0, 0, 0, 99]);
            init.extend_from_slice(&[b'Z', 0, 0, 0, 5, b'I']);
            let _ = s.write_all(&init);
            let _ = s.flush();

            // Loop reading Extended Query batches until Sync ('S')
            loop {
                let mut hdr = [0u8; 5];
                if s.read_exact(&mut hdr).is_err() {
                    break;
                }
                let flen = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
                let mut fbody = vec![0u8; flen.saturating_sub(4)];
                if !fbody.is_empty() && s.read_exact(&mut fbody).is_err() {
                    break;
                }
                if hdr[0] == b'X' {
                    break;
                }
                if hdr[0] == b'S' {
                    if mode == "slow" {
                        thread::sleep(Duration::from_millis(250));
                    }
                    let mut rep = Vec::new();
                    // RowDescription: 1 col "v"
                    rep.push(b'T');
                    rep.extend_from_slice(&(26u32).to_be_bytes());
                    rep.extend_from_slice(&(1u16).to_be_bytes());
                    rep.extend_from_slice(b"v\0");
                    rep.extend_from_slice(&[0u8; 18]);
                    // DataRow: 1 col "42"
                    rep.extend_from_slice(&[b'D', 0, 0, 0, 12, 0, 1, 0, 0, 0, 2, b'4', b'2']);
                    // CommandComplete: "SELECT 1\0"
                    rep.extend_from_slice(&[b'C', 0, 0, 0, 13]);
                    rep.extend_from_slice(b"SELECT 1\0");
                    // ReadyForQuery: 'I'
                    rep.extend_from_slice(&[b'Z', 0, 0, 0, 5, b'I']);
                    if s.write_all(&rep).is_err() {
                        break;
                    }
                    let _ = s.flush();
                }
            }
        }
    })
}

#[test]
fn t2_postgres_nested_ctx_deadlines_and_cancel() {
    let ports = free_ports(3);
    let stop = Arc::new(AtomicBool::new(false));
    let j1 = spawn_pg_mock(ports[0], "fast", stop.clone());
    let j2 = spawn_pg_mock(ports[1], "slow", stop.clone());
    let j3 = spawn_pg_mock(ports[2], "slow", stop.clone());

    let dir = scratch("pg_ctx");
    let main_cm = format!(
        r#"
import std.ctx.ctx;
import std.postgres.wire_v3;
import std.postgres.postgres;

fn cancel_after(cs: CancelScope) with Suspend, Clock {{
    var i = 0;
    while i < 5 {{ yield(); i = i + 1; }}
    cancel_scope_trigger(cs);
    discard cancel_scope_close(cs);
}}

fn check_fast(root: borrow Context): Result[CtxErr, Bool] with Foreign[Crypto], Net, Suspend, Clock {{
    with outer = ctx_timeout(root, 250)? {{
        let oc = scope_ctx(outer);
        let c = match pg_connect_ctx(oc, "127.0.0.1", {p0}, "u", "d", classify("pw")) {{
            Ok(x) => x, Err(_) => {{ return Ok(false); }},
        }};
        var ok_row = false;
        match ctx_timeout(oc, 80) {{
            Ok(sub) => {{
                let sc = scope_ctx(sub);
                match pg_query_ctx(sc, c, "SELECT 1", pg_params_new(), 10) {{
                    Ok(rows) => {{ ok_row = match pg_rows_int(rows, 0, 0) {{ Ok(42) => true, _ => false }}; }},
                    Err(_) => {{}},
                }}
                discard deadline_scope_close(sub);
            }},
            Err(_) => {{}},
        }}
        let rem_ok = match ctx_remaining_ms(oc) {{ Some(ms) => ms > 100, None => false }};
        discard pg_close(c);
        Ok(ok_row && rem_ok)
    }}
}}

fn check_slow_timeout(root: borrow Context): Result[CtxErr, Bool] with Foreign[Crypto], Net, Suspend, Clock {{
    with outer = ctx_timeout(root, 300)? {{
        let oc = scope_ctx(outer);
        let c = match pg_connect_ctx(oc, "127.0.0.1", {p1}, "u", "d", classify("pw")) {{
            Ok(x) => x, Err(_) => {{ return Ok(false); }},
        }};
        var timed_out = false;
        match ctx_timeout(oc, 80) {{
            Ok(sub) => {{
                let sc = scope_ctx(sub);
                timed_out = pg_query_ctx(sc, c, "SELECT 1", pg_params_new(), 10) is Err(Timeout);
                discard deadline_scope_close(sub);
            }},
            Err(_) => {{}},
        }}
        let rem_ok = match ctx_remaining_ms(oc) {{ Some(ms) => ms > 80, None => false }};
        discard pg_close(c);
        Ok(timed_out && rem_ok)
    }}
}}

fn check_cancel(root: borrow Context): Result[CtxErr, Bool] with Foreign[Crypto], Net, Suspend, Clock, Spawn {{
    let cs = ctx_with_cancel(root)?;
    let cc = cancel_scope_ctx(cs);
    let c = match pg_connect_ctx(cc, "127.0.0.1", {p2}, "u", "d", classify("pw")) {{
        Ok(x) => x, Err(_) => {{ discard cancel_scope_close(cs); return Ok(false); }},
    }};
    discard spawn cancel_after(cs);
    let cancelled = match pg_query_ctx(cc, c, "SELECT 1", pg_params_new(), 10) {{
        Err(PgError::Other(125)) => true,
        _ => false,
    }};
    discard pg_close(c);
    Ok(cancelled)
}}

pub fn main() with Foreign[Crypto], Net, Suspend, Clock, Spawn {{
    let root = ctx_background();
    let a = match check_fast(root) {{ Ok(v) => v, Err(_) => false }};
    let b = match check_slow_timeout(root) {{ Ok(v) => v, Err(_) => false }};
    let c = match check_cancel(root) {{ Ok(v) => v, Err(_) => false }};
    print(a, b, c);
}}
"#,
        p0 = ports[0],
        p1 = ports[1],
        p2 = ports[2],
    );

    fs::write(
        dir.join("caiman.toml"),
        "package = \"pg_ctx_test\"\nlayer = 4\ndepends = [\"std\", \"ctx\", \"crypto\", \"tls\", \"postgres\"]\n",
    )
    .unwrap();
    fs::write(dir.join("main.cm"), main_cm).unwrap();
    run_c_both(&dir, "true true true\n");

    stop.store(true, Ordering::Release);
    let _ = j1.join();
    let _ = j2.join();
    let _ = j3.join();
}

fn spawn_http_mock(port: u16, delay_ms: u64, stop: Arc<AtomicBool>) -> thread::JoinHandle<()> {
    let listener = TcpListener::bind(("127.0.0.1", port)).expect("bind http mock");
    listener.set_nonblocking(true).expect("http listener nonblocking");
    thread::spawn(move || {
        for _ in 0..2 {
            let mut s = loop {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                match listener.accept() {
                    Ok((sock, _)) => break sock,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => return,
                }
            };
            let _ = s.set_nonblocking(false);
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf);
            if delay_ms > 0 {
                thread::sleep(Duration::from_millis(delay_ms));
            }
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
            let _ = s.flush();
        }
    })
}

#[test]
fn t3_httpnet_nested_ctx_deadlines_cancel_and_min_nonzero_shim() {
    let ports = free_ports(4);
    let stop = Arc::new(AtomicBool::new(false));
    let j1 = spawn_http_mock(ports[0], 0, stop.clone());
    let j2 = spawn_http_mock(ports[1], 250, stop.clone());
    let j3 = spawn_http_mock(ports[2], 300, stop.clone());
    let j4 = spawn_http_mock(ports[3], 250, stop.clone());

    let dir = scratch("httpnet_ctx");
    let main_cm = format!(
        r#"
import std.data;
import std.io;
import std.http;
import std.httpnet;
import std.ctx.ctx;

fn cancel_soon(cs: CancelScope) with Suspend, Clock {{
    var i = 0;
    while i < 5 {{ yield(); i = i + 1; }}
    cancel_scope_trigger(cs);
    discard cancel_scope_close(cs);
}}

fn check_fast_and_timeout(root: borrow Context): Result[CtxErr, Bool] with Net, Suspend, Clock {{
    with outer = ctx_timeout(root, 300)? {{
        let oc = scope_ctx(outer);
        let lim = hn_lim_new(500, 500, 500, 500, 500, 10);
        var body1 = bytes_with_cap(16);
        var ok1 = false;
        with s1 = ctx_timeout(oc, 80)? {{
            ok1 = hn_get_ctx(scope_ctx(s1), "127.0.0.1", {p0}, bytes_from_str("/ok"), body1, lim) == 200;
        }}
        let rem1 = match ctx_remaining_ms(oc) {{ Some(ms) => ms > 120, None => false }};

        var body2 = bytes_with_cap(16);
        var to2 = false;
        with s2 = ctx_timeout(oc, 80)? {{
            to2 = hn_get_ctx(scope_ctx(s2), "127.0.0.1", {p1}, bytes_from_str("/slow"), body2, lim) == -2;
        }}
        let rem2 = match ctx_remaining_ms(oc) {{ Some(ms) => ms > 60, None => false }};
        Ok(ok1 && bytes_eq_str(body1, "ok") && rem1 && to2 && rem2)
    }}
}}

fn check_cancel(root: borrow Context): Result[CtxErr, Bool] with Net, Suspend, Clock, Spawn {{
    let cs = ctx_with_cancel(root)?;
    let cc = cancel_scope_ctx(cs);
    let lim = hn_lim_new(500, 500, 500, 500, 500, 10);
    var body = bytes_with_cap(16);
    discard spawn cancel_soon(cs);
    let code = hn_get_ctx(cc, "127.0.0.1", {p2}, bytes_from_str("/slow"), body, lim);
    Ok(code < 0)
}}

fn call_legacy_hn_get(port: Int): Int with Net, Suspend, Clock {{
    let lim = hn_lim_new(5000, 5000, 5000, 5000, 5000, 10);
    var body = bytes_with_cap(16);
    hn_get("127.0.0.1", port, bytes_from_str("/slow"), body, lim)
}}

fn check_legacy_min_nonzero(root: borrow Context): Result[CtxErr, Bool] with Net, Suspend, Clock {{
    with outer = ctx_timeout(root, 70)? {{
        let _sc = scope_ctx(outer);
        let code = call_legacy_hn_get({p3});
        Ok(code == -2)
    }}
}}

pub fn main() with Net, Suspend, Clock, Spawn {{
    let root = ctx_background();
    let a = match check_fast_and_timeout(root) {{ Ok(v) => v, Err(_) => false }};
    let b = match check_cancel(root) {{ Ok(v) => v, Err(_) => false }};
    let c = match check_legacy_min_nonzero(root) {{ Ok(v) => v, Err(_) => false }};
    print(a, b, c);
}}
"#,
        p0 = ports[0],
        p1 = ports[1],
        p2 = ports[2],
        p3 = ports[3],
    );

    fs::write(
        dir.join("caiman.toml"),
        "package = \"httpnet_ctx_test\"\nlayer = 4\ndepends = [\"std\", \"ctx\"]\n\n[limits]\nstrict = true\n",
    )
    .unwrap();
    fs::write(dir.join("main.cm"), main_cm).unwrap();
    run_c_both_strict_pkg(&dir, "true true true\n");

    stop.store(true, Ordering::Release);
    let _ = j1.join();
    let _ = j2.join();
    let _ = j3.join();
    let _ = j4.join();
}

fn ensure_tls_certs(dir: &Path) {
    let ec = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes"];
    fs::write(
        dir.join("leaf.ext"),
        "subjectAltName=DNS:localhost,IP:127.0.0.1\nbasicConstraints=CA:FALSE\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n",
    )
    .unwrap();
    let mut ca = vec!["req", "-x509"];
    ca.extend(ec);
    ca.extend([
        "-keyout", "ca.key", "-out", "ca.pem", "-days", "2", "-subj", "/CN=HcCtxCA",
        "-addext", "basicConstraints=critical,CA:TRUE",
        "-addext", "keyUsage=critical,keyCertSign",
    ]);
    assert!(Command::new("openssl").args(&ca).current_dir(dir).output().unwrap().status.success());
    let mut req = vec!["req", "-new"];
    req.extend(ec);
    req.extend(["-keyout", "srv.key", "-out", "srv.csr", "-subj", "/CN=localhost"]);
    assert!(Command::new("openssl").args(&req).current_dir(dir).output().unwrap().status.success());
    assert!(Command::new("openssl")
        .args(["x509", "-req", "-in", "srv.csr", "-CA", "ca.pem", "-CAkey", "ca.key", "-CAcreateserial", "-out", "srv.pem", "-days", "2", "-extfile", "leaf.ext"])
        .current_dir(dir)
        .output()
        .unwrap()
        .status
        .success());
}

fn spawn_https_mock(dir: &Path, port: u16) -> Child {
    let srv_cm = dir.join("srv.cm");
    let srv_c = dir.join("srv.c");
    let srv_bin = dir.join("srv_bin");
    fs::write(
        &srv_cm,
        r#"
import std.data;
import std.io;
import std.http;
import std.tls.tls;

fn serve_one(ctx: Int, c: Conn) with Foreign[Tls], Net, Suspend, Clock {
    match tls_session_new(ctx, "") {
        None => { discard c.close(); },
        Some(s) => match tls_accept(c, s, 3000) {
            Err(_) => { discard s.close(); discard c.close(); },
            Ok(_) => {
                var st = http_new(0, 65536, 16384, 64, 65536, 0);
                var rbuf = bytes_new(4096);
                var tgt = bytes_with_cap(64);
                var done = false;
                while !done {
                    let ev = http_next(st);
                    if ev == 0 {
                        match tls_recv(c, s, rbuf, 3000) {
                            Ok(n) => { discard http_feed(st, rbuf, 0, n); },
                            Err(_) => { done = true; },
                        }
                    } else if ev == 5 { done = true; }
                    else if ev < 0 { done = true; }
                }
                http_target_into(st, tgt);
                if bytes_eq_str(tgt, "/slow") {
                    let t0 = monotonic_ms();
                    while monotonic_ms() - t0 < 250 { yield(); }
                }
                let resp = bytes_from_str("HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
                discard tls_send(c, s, resp, 0, bytes_len(resp), 2000);
                discard tls_shutdown_send(c, s, 200);
                discard s.close();
                discard c.close();
            },
        },
    }
}

pub fn main() with Foreign[Tls], Net, Suspend, Clock, Spawn {
    let port = match parse_int(arg(0)) { Ok(p) => p, Err(_) => { exit(1); 0 } };
    let ctx = match tls_ctx_server(arg(1), arg(2)) { Ok(id) => id, Err(_) => { exit(2); -1 } };
    let l = match tcp_listen(port) { Ok(lh) => lh, Err(_) => { exit(3); return {}; } };
    raw_line(bytes_from_str("READY"));
    var i = 0;
    while i < 6 {
        net_deadline(30000);
        match tcp_accept(l) {
            Ok(c) => { discard spawn serve_one(ctx, c); },
            Err(_) => { break; },
        }
        i = i + 1;
    }
    let t0 = monotonic_ms();
    while monotonic_ms() - t0 < 500 { yield(); }
    discard l.close();
}
"#,
    )
    .unwrap();
    let eo = run_bin(&["--emit-c", srv_cm.to_str().unwrap(), "-o", srv_c.to_str().unwrap()], dir, &[], 60);
    assert!(eo.status.success(), "emit srv failed:\n{}", report(&eo));
    let co = Command::new("cc")
        .args(["-O2", "-ffp-contract=off", "-o"])
        .arg(&srv_bin)
        .arg(&srv_c)
        .arg(repo_root().join("std/tls/cm_tls.c"))
        .args(["-lssl", "-lcrypto", "-lm"])
        .output()
        .unwrap();
    assert!(co.status.success(), "cc srv failed:\n{}", report(&co));

    let mut cmd = Command::new(&srv_bin);
    cmd.args([
        &port.to_string(),
        dir.join("srv.pem").to_str().unwrap(),
        dir.join("srv.key").to_str().unwrap(),
    ])
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = common::spawn_locked(&mut cmd).expect("spawn https mock");
    use std::io::{BufRead, BufReader};
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    let deadline = Instant::now() + scaled(15);
    while Instant::now() < deadline {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) > 0 && line.trim() == "READY" {
            break;
        }
    }
    assert_eq!(line.trim(), "READY");
    thread::spawn(move || {
        let mut sink = String::new();
        while reader.read_line(&mut sink).unwrap_or(0) > 0 {
            sink.clear();
        }
    });
    child
}

#[test]
fn t4_httpsclient_nested_ctx_deadlines_and_cancel() {
    let dir = scratch("https_ctx");
    ensure_tls_certs(&dir);
    let port = free_ports(1)[0];
    let mut srv = spawn_https_mock(&dir, port);

    let main_cm = format!(
        r#"
import std.ctx.ctx;
import std.httpsclient.hc_types;
import std.httpsclient.client;
import std.httpsclient.hc_ctx;

fn cancel_soon(cs: CancelScope, done_ch: Channel[Int]) with Suspend, Clock {{
    let t0 = monotonic_ms();
    while monotonic_ms() - t0 < 20 {{ yield(); }}
    cancel_scope_trigger(cs);
    discard recv(done_ch);
    discard cancel_scope_close(cs);
}}

pub fn main() with Foreign[Dns], Foreign[Tls], Net, Suspend, Clock, Spawn {{
    let root = ctx_background();
    let cfg = https_config_default("{ca}");
    let cl = match https_client_new(cfg) {{ Ok(x) => x, Err(_) => {{ return {{}}; }} }};

    // 1. Nested 80 ms inside 350 ms outer DeadlineScope: fast request succeeds and preserves outer budget
    let r1: Result[CtxErr, Bool] = try {{
        with outer = ctx_timeout(root, 350)? {{
            let oc = scope_ctx(outer);
            let fok = match https_get_ctx(oc, cl, "https://localhost:{port}/fast", https_split_deadline(80)) {{
                Ok(r) => r.status == 200 && bytes_eq_str(r.body, "ok"),
                Err(_) => false,
            }};
            let rem_ok = match ctx_remaining_ms(oc) {{ Some(ms) => ms > 120, None => false }};
            Ok(fok && rem_ok)
        }}
    }};
    let fast_and_rem_ok = match r1 {{ Ok(v) => v, Err(_) => false }};

    // 2. Slow response triggers 80 ms timeout inside 350 ms outer DeadlineScope
    let r2: Result[CtxErr, Bool] = try {{
        with outer2 = ctx_timeout(root, 350)? {{
            let oc2 = scope_ctx(outer2);
            Ok(https_get_ctx(oc2, cl, "https://localhost:{port}/slow", https_split_deadline(80)) is Err(ResponseTimeout))
        }}
    }};
    let slow_to = match r2 {{ Ok(v) => v, Err(_) => false }};

    // 3. CancelScope aborts in-flight https_get_ctx cleanly
    var cancelled = false;
    match ctx_with_cancel(root) {{
        Ok(cs) => {{
            let cc = cancel_scope_ctx(cs);
            let done_ch: Channel[Int] = channel(1, Block);
            discard spawn cancel_soon(cs, done_ch.clone());
            cancelled = https_get_ctx(cc, cl, "https://localhost:{port}/slow", https_split_deadline(5000)) is Err(Closed);
            discard send(done_ch, 1);
        }},
        Err(_) => {{}},
    }}

    https_client_close(cl);
    print(fast_and_rem_ok, slow_to, cancelled);
}}
"#,
        ca = dir.join("ca.pem").to_str().unwrap(),
        port = port,
    );

    fs::write(
        dir.join("caiman.toml"),
        "package = \"https_ctx_test\"\nlayer = 4\ndepends = [\"std\", \"ctx\", \"dns\", \"tls\", \"h2\", \"httpsclient\"]\n",
    )
    .unwrap();
    fs::write(dir.join("main.cm"), main_cm).unwrap();
    run_c_both(&dir, "true true true\n");

    let _ = srv.kill();
    let _ = srv.wait();
}
