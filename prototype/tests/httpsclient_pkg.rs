//! B-2418 (`std/h2/h2_sse.cm`) & B-2419 (`std/httpsclient/`):
//! - `std/h2/h2_sse.cm`: SSE over HTTP/2 codec (`:status=200`, `text/event-stream`, `no-store`, 29 B compact delta),
//!   multi-stream fan-out, 16-slot slow-consumer `event:resync` & 3-in-30s close, `send_window == 0 > write_ms` ->
//!   `RST_STREAM(H2_ERR_CANCEL)`, and `h2spec` lifecycle checks (`--engine both`, `-O2`, ASan+UBSan+LSan).
//! - `std/httpsclient/`: zero verification-disable switch grep guard, opaque `HttpsClient` `E0706`, pooled keep-alive
//!   HTTPS/1.1 (`Content-Length` & `Transfer-Encoding: chunked`) & HTTPS/2 (`HttpsProto::H2`) reuse `< 60 s`,
//!   eviction at `max_per_host` and `>= 60 s`, untrusted & wrong-hostname `VerifyFailed`, `follow_redirects == false`
//!   default + `RedirectDisabled`, and all 4 split-deadline timeouts (`DnsTimeout`, `ConnectTimeout`,
//!   `HandshakeTimeout`, `ResponseTimeout`) under `-O2` and ASan+UBSan+LSan (`tls_sessions_live() == 0`).

mod common;

use common::{free_ports, output_within, scaled};
use std::fs;
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const O2_FLAGS: &str = "-O2 -ffp-contract=off -Wall -Werror";
const SAN_FLAGS: &str = "-O0 -g -ffp-contract=off -fsanitize=address,undefined -fno-omit-frame-pointer -Wall -Werror";
const MARKERS: [&str; 5] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "UndefinedBehaviorSanitizer",
    "runtime error:",
    "SUMMARY:",
];

static RUN_C: Mutex<()> = Mutex::new(());

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn scratch() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| common::private_dir(&repo().join("scratch/httpsclient_pkg"), "run"))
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

fn assert_clean_san(out: &Output, ctx: &str) {
    let err = text(&out.stderr);
    if let Some(setup_err) = common::sanitizer_setup_error(&err) {
        panic!("{ctx}: {setup_err}\n{}", report(out));
    }
    for m in MARKERS {
        assert!(!err.contains(m), "{ctx}: sanitizer finding `{m}`:\n{}", report(out));
    }
}

fn skip_77(why: &str) -> ! {
    eprintln!("SKIP {why}");
    std::process::exit(77);
}

fn openssl_in(dir: &Path, args: &[&str]) {
    let out = Command::new("openssl")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|_| skip_77("openssl binary absent"));
    assert!(out.status.success(), "openssl {} failed: {:?}", args[0], out.status.code());
}

/// Generates fresh ECDSA P-256 loopback certificates in `dir`:
/// - `ca.pem` + `cert.pem`/`key.pem` (`SAN=DNS:localhost,IP:127.0.0.1`)
/// - `wrong.pem`/`wrong.key` (signed by `ca.pem`, `SAN=DNS:other.example`)
/// - `ca2.pem` + `untrusted.pem`/`untrusted.key` (signed by `ca2.pem`, `SAN=DNS:localhost,IP:127.0.0.1`)
fn ensure_certs() -> PathBuf {
    static CERTS: OnceLock<PathBuf> = OnceLock::new();
    CERTS
        .get_or_init(|| {
            let dir = scratch().join("certs");
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("mkdir certs");
            let ec = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes"];

            fs::write(
                dir.join("leaf_ok.ext"),
                "subjectAltName=DNS:localhost,IP:127.0.0.1\nbasicConstraints=CA:FALSE\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n",
            )
            .unwrap();
            fs::write(
                dir.join("leaf_wrong.ext"),
                "subjectAltName=DNS:other.example\nbasicConstraints=CA:FALSE\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n",
            )
            .unwrap();

            for (ca, ca_key, leaf, leaf_key, ext) in [
                ("ca.pem", "ca.key", "cert.pem", "key.pem", "leaf_ok.ext"),
                ("ca2.pem", "ca2.key", "untrusted.pem", "untrusted.key", "leaf_ok.ext"),
            ] {
                let mut a = vec!["req", "-x509"];
                a.extend(ec);
                a.extend([
                    "-keyout", ca_key, "-out", ca, "-days", "2", "-subj", "/CN=Test CA",
                    "-addext", "basicConstraints=critical,CA:TRUE",
                    "-addext", "keyUsage=critical,keyCertSign",
                    "-addext", "subjectKeyIdentifier=hash",
                    "-addext", "authorityKeyIdentifier=keyid:always",
                ]);
                openssl_in(&dir, &a);

                let mut r = vec!["req", "-new"];
                r.extend(ec);
                r.extend(["-keyout", leaf_key, "-out", "leaf.csr", "-subj", "/CN=localhost"]);
                openssl_in(&dir, &r);
                openssl_in(
                    &dir,
                    &[
                        "x509", "-req", "-in", "leaf.csr", "-CA", ca, "-CAkey", ca_key,
                        "-CAcreateserial", "-out", leaf, "-days", "2", "-extfile", ext,
                    ],
                );
            }

            // Wrong hostname cert signed by trusted ca.pem
            let mut rw = vec!["req", "-new"];
            rw.extend(ec);
            rw.extend(["-keyout", "wrong.key", "-out", "wrong.csr", "-subj", "/CN=other.example"]);
            openssl_in(&dir, &rw);
            openssl_in(
                &dir,
                &[
                    "x509", "-req", "-in", "wrong.csr", "-CA", "ca.pem", "-CAkey", "ca.key",
                    "-CAcreateserial", "-out", "wrong.pem", "-days", "2", "-extfile", "leaf_wrong.ext",
                ],
            );
            dir
        })
        .clone()
}

fn run_both_engines_test(name: &str, src: &str, timeout_secs: u64) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let uid = format!("{}_{}", name, NEXT.fetch_add(1, Ordering::SeqCst));
    let cm = scratch().join(format!("{uid}.cm"));
    fs::write(&cm, src).expect("write test .cm");

    let mut cmd = Command::new(BIN);
    cmd.args(["test", "--engine", "both"])
        .arg(&cm)
        .current_dir(repo())
        .env("CAIMAN_LINT", "deny");
    let out = output_within(&mut cmd, scaled(timeout_secs), &format!("test both {uid}"))
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.status.code(), Some(0), "{uid}:\n{}", report(&out));
    let so = text(&out.stdout);
    assert!(
        so.contains("0 failed; 0 todo; 0 errors; 0 engine diffs"),
        "{}",
        report(&out)
    );
}

fn run_c_prog_unlocked(
    name: &str,
    src: &str,
    sanitize: bool,
    args: &[&str],
    envs: &[(&str, &str)],
    timeout_secs: u64,
) -> Output {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let uid = format!("{}_{}", name, NEXT.fetch_add(1, Ordering::SeqCst));
    let cm = scratch().join(format!("{uid}.cm"));
    fs::write(&cm, src).expect("write .cm");

    let mut cmd = Command::new(BIN);
    cmd.arg("--run-c")
        .arg(&cm)
        .args(args)
        .current_dir(repo())
        .env("CAIMAN_LINT", "deny")
        .env("CAIMAN_CFLAGS", if sanitize { SAN_FLAGS } else { O2_FLAGS })
        .env_remove("SSL_CERT_FILE")
        .env_remove("SSL_CERT_DIR");
    if sanitize {
        cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = output_within(&mut cmd, scaled(timeout_secs), &format!("run-c {uid}"))
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.status.code(), Some(0), "{uid} failed:\n{}", report(&out));
    if sanitize {
        assert_clean_san(&out, &uid);
    }
    out
}

fn run_c_prog(
    name: &str,
    src: &str,
    sanitize: bool,
    args: &[&str],
    envs: &[(&str, &str)],
    timeout_secs: u64,
) -> Output {
    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    run_c_prog_unlocked(name, src, sanitize, args, envs, timeout_secs)
}

/// Builds a standalone Caiman server binary (with std/tls + std/h2) for loopback HTTPS tests.
fn build_server_bin() -> PathBuf {
    static SRV_BIN: OnceLock<PathBuf> = OnceLock::new();
    SRV_BIN
        .get_or_init(|| {
            let dir = scratch();
            let cm = dir.join("loopback_https_srv.cm");
            let c = dir.join("loopback_https_srv.c");
            let bin = dir.join("loopback_https_srv");

            let srv_src = r#"
import std.data;
import std.io;
import std.http;
import std.tls.tls;
import std.h2.frame;
import std.h2.fsm;
import std.h2.hpack;

fn tls_write_all(c: borrow Conn, s: borrow TlsSession, b: borrow Bytes, dl: Int): Bool with Foreign[Tls], Net, Suspend, Clock {
    let n = bytes_len(b);
    var off = 0;
    while off < n {
        match tls_send(c, s, b, off, n - off, dl) {
            Ok(w) => { if w <= 0 { return false; } off = off + w; },
            Err(_) => { return false; },
        }
    }
    true
}

fn serve_h1_conn(c: Conn, s: TlsSession, redir_url: Str, max_reqs: Int) with Foreign[Tls], Net, Suspend, Clock {
    var st = http_new(0, 65536, 16384, 64, 1048576, 0);
    var rbuf = bytes_new(16384);
    var body = bytes_with_cap(256);
    var tgt = bytes_with_cap(128);
    var served = 0;
    var alive = true;
    while alive && served < max_reqs {
        http_reset(st);
        bytes_clear(body);
        bytes_clear(tgt);
        var done = false;
        while !done {
            let ev = http_next(st);
            if ev == 0 {
                match tls_recv(c, s, rbuf, 5000) {
                    Ok(n) => { discard http_feed(st, rbuf, 0, n); },
                    Err(_) => { alive = false; done = true; },
                }
            } else if ev == 4 {
                discard http_body_into(st, body);
            } else if ev == 5 {
                done = true;
            } else if ev < 0 {
                alive = false; done = true;
            }
        }
        if !alive { break; }
        http_target_into(st, tgt);
        served = served + 1;
        if bytes_eq_str(tgt, "/slow_resp") {
            let t0 = monotonic_ms();
            while monotonic_ms() - t0 < 500 { yield(); }
        } else if bytes_eq_str(tgt, "/delay") {
            let t0 = monotonic_ms();
            while monotonic_ms() - t0 < 150 { yield(); }
        }
        var resp = bytes_with_cap(512);
        if bytes_eq_str(tgt, "/chunked") {
            io_w_text(resp, "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Type: text/plain\r\n\r\n");
            io_w_text(resp, "5\r\nhello\r\n6\r\n_world\r\n0\r\n\r\n");
        } else if bytes_eq_str(tgt, "/redirect") {
            io_w_text(resp, "HTTP/1.1 302 Found\r\nLocation: ");
            io_w_text(resp, redir_url);
            io_w_text(resp, "\r\nContent-Length: 4\r\n\r\nmvd!");
        } else if bytes_eq_str(tgt, "/echo") {
            io_w_text(resp, "HTTP/1.1 200 OK\r\nContent-Length: ");
            io_w_text(resp, int_str(bytes_len(body)));
            io_w_text(resp, "\r\n\r\n");
            io_w_bytes(resp, body);
        } else if bytes_eq_str(tgt, "/close") {
            io_w_text(resp, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 3\r\n\r\nbye");
            alive = false;
        } else {
            let pay = "ok:" + int_str(served);
            io_w_text(resp, "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: ");
            io_w_text(resp, int_str(len(pay)));
            io_w_text(resp, "\r\n\r\n");
            io_w_text(resp, pay);
        }
        if !tls_write_all(c, s, resp, 3000) { alive = false; }
    }
    discard tls_shutdown_send(c, s, 200);
    discard s.close();
    discard c.close();
}

fn h2_consume(rx: var Bytes, n: Int) {
    let rem = bytes_len(rx) - n;
    if rem <= 0 { bytes_clear(rx); }
    else {
        var t = bytes_with_cap(rem);
        bytes_push_copy(t, rx, n, rem);
        bytes_clear(rx);
        bytes_push_copy(rx, t, 0, rem);
    }
}

fn h2_read_exact(c: borrow Conn, s: borrow TlsSession, rx: var Bytes, want: Int): Bool with Foreign[Tls], Net, Suspend, Clock {
    var tmp = bytes_new(16384);
    while bytes_len(rx) < want {
        match tls_recv(c, s, tmp, 5000) {
            Ok(n) => { bytes_push_copy(rx, tmp, 0, n); },
            Err(_) => { return false; },
        }
    }
    true
}

fn serve_h2_conn(c: Conn, s: TlsSession) with Foreign[Tls], Net, Suspend, Clock {
    var rx = bytes_with_cap(4096);
    var alpn_buf = bytes_new(16);
    let alpn_n = tls_alpn_into(s, alpn_buf);
    if alpn_n != 2 || !bytes_eq_str(bd_sub(alpn_buf, 0, 2), "h2") {
        discard s.close(); discard c.close(); return {};
    }
    if !h2_read_exact(c, s, rx, 24) || !h2_preface_check(rx, 0) {
        discard s.close(); discard c.close(); return {};
    }
    h2_consume(rx, 24);
    var srv_init = bytes_with_cap(64);
    discard h2_encode_frame(srv_init, H2_SETTINGS, 0, 0, bytes_new(0));
    discard h2_encode_ping(srv_init, false, bytes_from_str("CAIMANP1"));
    discard tls_write_all(c, s, srv_init, 3000);

    var dec = hpack_table_new(4096, 8192);
    var enc = hpack_table_new(4096, 8192);
    var cur_sid = 0;
    var cur_path = bytes_with_cap(64);
    var cur_body = bytes_with_cap(256);
    var cur_echo = bytes_with_cap(1024);
    var running = true;
    while running {
        if !h2_read_exact(c, s, rx, 9) { break; }
        let hdr = match h2_frame_decode_header(rx, 0, H2_DEFAULT_MAX_FRAME_SIZE) {
            Ok(h) => h, Err(_) => { break; },
        };
        if !h2_read_exact(c, s, rx, 9 + hdr.length) { break; }
        var pay = bytes_with_cap(hdr.length + 1);
        if hdr.length > 0 { bytes_push_copy(pay, rx, 9, hdr.length); }
        h2_consume(rx, 9 + hdr.length);
        if hdr.frame_type == H2_SETTINGS && (hdr.flags & H2_FLAG_ACK) == 0 {
            var ack = bytes_with_cap(16);
            discard h2_encode_settings_ack(ack);
            discard tls_write_all(c, s, ack, 2000);
        } else if hdr.frame_type == H2_GOAWAY {
            running = false;
        } else if hdr.frame_type == H2_HEADERS {
            cur_sid = hdr.stream_id;
            bytes_clear(cur_path); bytes_clear(cur_body); bytes_clear(cur_echo);
            var pairs = vb_new(8192);
            if hpack_decode_block(dec, pay, pairs) is Ok(_) {
                let np = vb_len(pairs);
                var i = 0;
                while i + 1 < np {
                    let hk = vb_get(pairs, i);
                    let hv_in = vb_get(pairs, i + 1);
                    if bytes_eq_str(hk, ":path") {
                        bytes_push_copy(cur_path, hv_in, 0, bytes_len(hv_in));
                    } else if bytes_eq_str(hk, "x-echo-large") {
                        bytes_push_copy(cur_echo, hv_in, 0, bytes_len(hv_in));
                    }
                    i = i + 2;
                }
            }
            if (hdr.flags & H2_FLAG_END_STREAM) != 0 {
                let ec_len = bytes_len(cur_echo);
                var out = bytes_with_cap(256 + ec_len);
                var hn = vb_new(128 + ec_len); var hv = vb_new(128 + ec_len);
                discard vb_push(hn, bytes_from_str(":status")); discard vb_push(hv, bytes_from_str("200"));
                discard vb_push(hn, bytes_from_str("x-h2-sid")); discard vb_push(hv, bytes_from_str(int_str(cur_sid)));
                if ec_len > 0 {
                    discard vb_push(hn, bytes_from_str("x-echo-large"));
                    discard vb_push(hv, cur_echo);
                }
                var hblk = bytes_with_cap(128 + ec_len);
                discard hpack_encode_headers(enc, hn, hv, hblk);
                discard h2_encode_frame(out, H2_HEADERS, H2_FLAG_END_HEADERS, cur_sid, hblk);
                if bytes_eq_str(cur_path, "/big70k") {
                    var chunk = bytes_new(14000);
                    var ci = 0;
                    while ci < 5 {
                        let df = if ci == 4 { H2_FLAG_END_STREAM } else { 0 };
                        discard h2_encode_frame(out, H2_DATA, df, cur_sid, chunk);
                        ci = ci + 1;
                    }
                } else {
                    let msg = bytes_from_str("h2-get:");
                    discard h2_encode_frame(out, H2_DATA, 0, cur_sid, msg);
                    discard h2_encode_frame(out, H2_DATA, H2_FLAG_END_STREAM, cur_sid, cur_path);
                }
                if !tls_write_all(c, s, out, 3000) { running = false; }
            }
        } else if hdr.frame_type == H2_DATA && hdr.stream_id == cur_sid {
            if hdr.length > 0 { bytes_push_copy(cur_body, pay, 0, hdr.length); }
            if (hdr.flags & H2_FLAG_END_STREAM) != 0 {
                let ec_len = bytes_len(cur_echo);
                var out = bytes_with_cap(256 + bytes_len(cur_body) + ec_len);
                var hn = vb_new(128 + ec_len); var hv = vb_new(128 + ec_len);
                discard vb_push(hn, bytes_from_str(":status")); discard vb_push(hv, bytes_from_str("200"));
                discard vb_push(hn, bytes_from_str("x-h2-sid")); discard vb_push(hv, bytes_from_str(int_str(cur_sid)));
                if ec_len > 0 {
                    discard vb_push(hn, bytes_from_str("x-echo-large"));
                    discard vb_push(hv, cur_echo);
                }
                var hblk = bytes_with_cap(128 + ec_len);
                discard hpack_encode_headers(enc, hn, hv, hblk);
                discard h2_encode_frame(out, H2_HEADERS, H2_FLAG_END_HEADERS, cur_sid, hblk);
                discard h2_encode_frame(out, H2_DATA, H2_FLAG_END_STREAM, cur_sid, cur_body);
                if !tls_write_all(c, s, out, 3000) { running = false; }
            }
        }
    }
    discard tls_shutdown_send(c, s, 200);
    discard s.close();
    discard c.close();
}

fn handle_client(mode: Str, ctx: Int, c: Conn, redir_url: Str) with Foreign[Tls], Net, Suspend, Clock {
    if mode == "slow_hs" {
        let t0 = monotonic_ms();
        while monotonic_ms() - t0 < 600 { yield(); }
        discard c.close();
        return {};
    }
    match tls_session_new(ctx, "") {
        None => { discard c.close(); },
        Some(s) => match tls_accept(c, s, 4000) {
            Err(_) => { discard s.close(); discard c.close(); },
            Ok(_) => {
                if mode == "h2_ok" { serve_h2_conn(c, s); }
                else { serve_h1_conn(c, s, redir_url, 64); }
            },
        },
    }
}

pub fn main() with Foreign[Tls], Net, Suspend, Clock, Spawn {
    let mode = arg(0);
    let port = match parse_int(arg(1)) { Ok(p) => p, Err(_) => { exit(1); 0 } };
    let cert = arg(2);
    let key = arg(3);
    let max_conns = match parse_int(arg(4)) { Ok(n) => n, Err(_) => 1 };
    let redir_url = arg(5);
    let ctx = if mode == "slow_hs" {
        -1
    } else {
        match tls_ctx_server(cert, key) {
            Ok(id) => {
                if mode == "h2_ok" { discard tls_ctx_set_alpn_h2(id, true); }
                id
            },
            Err(_) => { exit(2); -1 },
        }
    };
    let l = match tcp_listen(port) { Ok(lh) => lh, Err(_) => { exit(3); return {}; } };
    raw_line(bytes_from_str("READY"));
    var accepted = 0;
    while accepted < max_conns {
        net_deadline(120000);
        let ar = tcp_accept(l);
        net_deadline(0);
        match ar {
            Ok(c) => {
                accepted = accepted + 1;
                raw_line(bytes_from_str("CONN " + int_str(accepted)));
                discard spawn handle_client(mode, ctx, c, redir_url);
            },
            Err(_) => { break; },
        }
    }
    // Brief grace so spawned handlers complete close_notify before exit
    let t0 = monotonic_ms();
    while monotonic_ms() - t0 < 250 { yield(); }
    discard l.close();
}
"#;
            fs::write(&cm, srv_src).expect("write server .cm");
            let mut emit = Command::new(BIN);
            emit.arg("--emit-c")
                .arg(&cm)
                .arg("-o")
                .arg(&c)
                .current_dir(repo());
            let eo = output_within(&mut emit, scaled(60), "emit loopback_https_srv").unwrap();
            assert!(eo.status.success(), "emit server failed:\n{}", report(&eo));

            let mut cc = Command::new("cc");
            cc.args(["-O2", "-ffp-contract=off", "-o"])
                .arg(&bin)
                .arg(&c)
                .arg(repo().join("std/tls/cm_tls.c"))
                .args(["-lssl", "-lcrypto", "-lm"]);
            let co = output_within(&mut cc, scaled(60), "cc loopback_https_srv").unwrap();
            assert!(co.status.success(), "cc server failed:\n{}", report(&co));
            bin
        })
        .clone()
}

fn spawn_srv(mode: &str, port: u16, cert: &Path, key: &Path, max_conns: usize, redir: &str) -> Child {
    let bin = build_server_bin();
    let mut cmd = Command::new(bin);
    cmd.args([
        mode,
        &port.to_string(),
        &cert.to_string_lossy(),
        &key.to_string_lossy(),
        &max_conns.to_string(),
        redir,
    ])
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = common::spawn_locked(&mut cmd).expect("spawn loopback server");
    // Wait until server prints READY
    use std::io::{BufRead, BufReader};
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let _ = reader.read_line(&mut line);
    if line.trim() != "READY" {
        let _ = child.kill();
        let out = child.wait_with_output().unwrap();
        panic!("server did not print READY (got `{line}`)\n{}", report(&out));
    }
    // Put stdout reader back by dropping? No: keep collecting in background or let test wait on child.
    // Spawn a tiny reader thread? Simpler: store stdout lines via pipe only when needed; actually wait_srv can kill + collect.
    // Let's keep stdout open via a background drain thread so child never SIGPIPEs on `CONN` lines.
    std::thread::spawn(move || {
        let mut sink = String::new();
        while reader.read_line(&mut sink).unwrap_or(0) > 0 {
            sink.clear();
        }
    });
    child
}

fn stop_srv(mut child: Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn t1_h2_sse_b2418_codec_fanout_resync_zero_window_cancel_and_h2spec() {
    // 1) Direct dual-engine test of std/h2/h2_sse.cm
    let mut cmd = Command::new(BIN);
    cmd.args(["test", "--engine", "both", "std/h2/h2_sse.cm"])
        .current_dir(repo())
        .env("CAIMAN_LINT", "deny");
    let out = output_within(&mut cmd, scaled(120), "caiman-proto test std/h2/h2_sse.cm").unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert!(text(&out.stdout).contains("0 failed; 0 todo; 0 errors; 0 engine diffs"), "{}", report(&out));

    // 2) Comprehensive B-2418 protocol suite (--engine both + -O2 + ASan/UBSan/LSan)
    let suite = r#"
import std.data;
import std.h2.frame;
import std.h2.fsm;
import std.h2.hpack;
import std.h2.h2_sse;

fn mk_get_hdrs(path: Str): Bytes {
    var enc = hpack_table_new(0, 8192);
    var ns = vb_new(128); var vs = vb_new(128);
    discard vb_push(ns, bytes_from_str(":method")); discard vb_push(vs, bytes_from_str("GET"));
    discard vb_push(ns, bytes_from_str(":scheme")); discard vb_push(vs, bytes_from_str("https"));
    discard vb_push(ns, bytes_from_str(":path")); discard vb_push(vs, bytes_from_str(path));
    var blk = bytes_with_cap(64);
    discard hpack_encode_headers(enc, ns, vs, blk);
    blk
}

fn find_rst_cancel(wire: borrow Bytes, want_sid: Int): Bool {
    var pos = 0;
    let n = bytes_len(wire);
    while pos + 9 <= n {
        match h2_frame_decode(wire, pos, H2_DEFAULT_MAX_FRAME_SIZE) {
            Ok(h) => {
                if h.frame_type == H2_RST_STREAM && h.stream_id == want_sid && h.length == 4 {
                    if bytes_get_be(wire, pos + 9, 4) == H2_ERR_CANCEL { return true; }
                }
                pos = pos + 9 + h.length;
            },
            Err(_) => { return false; },
        }
    }
    false
}

fn collect_data_for(wire: borrow Bytes, want_sid: Int, out: var Bytes): Int {
    var pos = 0;
    let n = bytes_len(wire);
    var end_seen = 0;
    while pos + 9 <= n {
        match h2_frame_decode(wire, pos, H2_DEFAULT_MAX_FRAME_SIZE) {
            Ok(h) => {
                if h.frame_type == H2_DATA && h.stream_id == want_sid {
                    if h.length > 0 { bytes_push_copy(out, wire, pos + 9, h.length); }
                    if (h.flags & H2_FLAG_END_STREAM) != 0 { end_seen = end_seen + 1; }
                }
                pos = pos + 9 + h.length;
            },
            Err(_) => { return -1; },
        }
    }
    end_seen
}

test "h2_sse headers decode 29B delta multiline retry comment and max_frame_size split" {
    var enc = hpack_table_new(0, 8192);
    var dec = hpack_table_new(4096, 8192);
    var out = bytes_with_cap(128);
    check h2_sse_encode_head(enc, 1, out) is Ok(_);
    let h = match h2_frame_decode(out, 0, H2_DEFAULT_MAX_FRAME_SIZE) {
        Ok(x) => x, Err(_) => { check false; H2FrameHeader { length: 0, frame_type: 0, flags: 0, stream_id: 0 } },
    };
    check h.frame_type == H2_HEADERS && h.stream_id == 1;
    check (h.flags & H2_FLAG_END_HEADERS) != 0 && (h.flags & H2_FLAG_END_STREAM) == 0;
    var pairs = vb_new(256);
    check hpack_decode_block(dec, bd_sub(out, 9, h.length), pairs) == Ok(3);
    check bytes_eq_str(vb_get(pairs, 0), ":status") && bytes_eq_str(vb_get(pairs, 1), "200");
    check bytes_eq_str(vb_get(pairs, 2), "content-type") && bytes_eq_str(vb_get(pairs, 3), "text/event-stream");
    check bytes_eq_str(vb_get(pairs, 4), "cache-control") && bytes_eq_str(vb_get(pairs, 5), "no-store");

    var ev = bytes_new(0);
    check h2_sse_encode_event(ev, 7, bytes_from_str("u"), bytes_from_str("a\nb\r\nc\rd")) == Ok(42);
    check bytes_eq_str(ev, "id:7\nevent:u\ndata:a\ndata:b\ndata:c\ndata:d\n\n");
    var rt = bytes_new(0);
    check h2_sse_encode_retry(rt, 2500) == Ok(12) && bytes_eq_str(rt, "retry:2500\n\n");
    check h2_sse_encode_retry(rt, -1) is Err(InvalidField);
    var cm = bytes_new(0);
    check h2_sse_encode_comment(cm, bytes_from_str("hb")) == Ok(5) && bytes_eq_str(cm, ":hb\n\n");
    check h2_sse_encode_comment(cm, bytes_from_str("x\ry")) is Err(InvalidField);

    // Split > 16384 byte payload across 2 H2_DATA frames consuming connection & stream window
    var fsm = h2_conn_new(false, 4, 65535);
    let hb = mk_get_hdrs("/events");
    let req = H2FrameHeader { length: bytes_len(hb), frame_type: H2_HEADERS, flags: H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, stream_id: 1 };
    check h2_fsm_on_frame(fsm, req, hb) == Ok(0);
    var big = bytes_new(20000);
    var df = bytes_with_cap(20100);
    check h2_sse_encode_data_frames(fsm, 1, big, df) == Ok(20000);
    check h2_stream_send_win(fsm, 1) == 65535 - 20000;
    check h2_stream_send_win(fsm, 0) == 65535 - 20000;
    let f1 = match h2_frame_decode(df, 0, H2_DEFAULT_MAX_FRAME_SIZE) { Ok(x) => x, Err(_) => H2FrameHeader { length: 0, frame_type: 0, flags: 0, stream_id: 0 } };
    check f1.frame_type == H2_DATA && f1.length == 16384;
    let f2 = match h2_frame_decode(df, 9 + 16384, H2_DEFAULT_MAX_FRAME_SIZE) { Ok(x) => x, Err(_) => H2FrameHeader { length: 0, frame_type: 0, flags: 0, stream_id: 0 } };
    check f2.frame_type == H2_DATA && f2.length == 3616;
}

test "h2_sse multi-stream fanout 16-slot resync and 3-resyncs-in-30s close" {
    var fsm = h2_conn_new(false, 8, 65535);
    var mux = h2_sse_mux_new(8, 500);
    check h2_sse_set_resync(mux, 99, bytes_from_str("resync"), bytes_from_str("snap")) is Ok(_);
    let hb = mk_get_hdrs("/stream");
    var out = bytes_with_cap(4096);
    let h1 = H2FrameHeader { length: bytes_len(hb), frame_type: H2_HEADERS, flags: H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, stream_id: 1 };
    let h3 = H2FrameHeader { length: bytes_len(hb), frame_type: H2_HEADERS, flags: H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, stream_id: 3 };
    check h2_sse_on_frame(mux, fsm, h1, hb, 1000, out) == Ok(1);
    check h2_sse_on_frame(mux, fsm, h3, hb, 1000, out) == Ok(1);
    check h2_sse_active_subs(mux) == 2;

    // Broadcast 17 events without flushing -> both streams overflow 16-slot ring -> resync #1
    var k = 0;
    while k < 17 {
        check h2_sse_broadcast(mux, k, bytes_new(0), bytes_from_str("d"), 1000) == Ok(2);
        k = k + 1;
    }
    bytes_clear(out);
    check h2_sse_flush(mux, fsm, 1000, out) == 2;
    var s1_data = bytes_with_cap(128);
    check collect_data_for(out, 1, s1_data) == 0;
    check bytes_eq_str(s1_data, "id:99\nevent:resync\ndata:snap\n\n");

    // Trigger resync #2 and #3 within 30s -> event:close data:lagging + END_STREAM and drop
    k = 0; while k < 17 { discard h2_sse_broadcast(mux, k, bytes_new(0), bytes_from_str("d"), 5000); k = k + 1; }
    bytes_clear(out); discard h2_sse_flush(mux, fsm, 5000, out);
    check h2_sse_active_subs(mux) == 2;

    k = 0; while k < 17 { discard h2_sse_broadcast(mux, k, bytes_new(0), bytes_from_str("d"), 10000); k = k + 1; }
    bytes_clear(out); discard h2_sse_flush(mux, fsm, 10000, out);
    var close_data = bytes_with_cap(128);
    check collect_data_for(out, 1, close_data) == 1;
    check bytes_eq_str(close_data, "event:close\ndata:lagging\n\n");
    check h2_sse_active_subs(mux) == 0;
    check h2_stream_state(fsm, 1) is Closed && h2_stream_state(fsm, 3) is Closed;
}

test "h2_sse send_window == 0 > write_ms emits RST_STREAM CANCEL isolating healthy streams" {
    var fsm = h2_conn_new(false, 8, 65535);
    var mux = h2_sse_mux_new(8, 200);
    let hb = mk_get_hdrs("/events");
    var out = bytes_with_cap(4096);

    // Open stream 1 and stream 3
    let h1 = H2FrameHeader { length: bytes_len(hb), frame_type: H2_HEADERS, flags: H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, stream_id: 1 };
    let h3 = H2FrameHeader { length: bytes_len(hb), frame_type: H2_HEADERS, flags: H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, stream_id: 3 };
    check h2_sse_on_frame(mux, fsm, h1, hb, 1000, out) == Ok(1);
    check h2_sse_on_frame(mux, fsm, h3, hb, 1000, out) == Ok(1);

    // Exhaust stream 1's send window to exactly 0 while keeping stream 3 healthy
    check h2_window_consume(fsm, 1, 65535) == Ok(0);
    check h2_window_replenish(fsm, 0, 65535) == Ok(65535);
    check h2_stream_send_win(fsm, 1) == 0 && h2_stream_send_win(fsm, 3) == 65535;

    // Broadcast at t=1000: stream 3 receives it; stream 1 starts win_zero timer at t=1000
    check h2_sse_broadcast(mux, 1, bytes_from_str("msg"), bytes_from_str("alive"), 1000) == Ok(2);
    bytes_clear(out);
    discard h2_sse_flush(mux, fsm, 1000, out);
    check !find_rst_cancel(out, 1) && h2_sse_is_subscribed(mux, 1);
    var s3_a = bytes_with_cap(64);
    discard collect_data_for(out, 3, s3_a);
    check bytes_eq_str(s3_a, "id:1\nevent:msg\ndata:alive\n\n");

    // At t=1200 (elapsed == 200, not > write_ms): still NOT reset
    bytes_clear(out);
    discard h2_sse_flush(mux, fsm, 1200, out);
    check !find_rst_cancel(out, 1) && h2_sse_is_subscribed(mux, 1);

    // At t=1201 (elapsed == 201 > 200): MUST emit RST_STREAM(H2_ERR_CANCEL=8) and close stream 1 ONLY
    bytes_clear(out);
    discard h2_sse_flush(mux, fsm, 1201, out);
    check find_rst_cancel(out, 1);
    check !h2_sse_is_subscribed(mux, 1) && h2_stream_state(fsm, 1) is Closed;
    check h2_sse_is_subscribed(mux, 3) && h2_sse_active_subs(mux) == 1;

    // Healthy stream 3 continues receiving broadcasts undisturbed
    check h2_sse_broadcast(mux, 2, bytes_new(0), bytes_from_str("still_ok"), 1300) == Ok(1);
    bytes_clear(out);
    discard h2_sse_flush(mux, fsm, 1300, out);
    var s3_b = bytes_with_cap(64);
    discard collect_data_for(out, 3, s3_b);
    check bytes_eq_str(s3_b, "id:2\ndata:still_ok\n\n");
}

test "h2_sse h2spec lifecycle rules" {
    var fsm = h2_conn_new(false, 4, 65535);
    var mux = h2_sse_mux_new(4, 200);
    let hb = mk_get_hdrs("/s");
    var out = bytes_with_cap(512);

    // Even client stream ID -> ProtocolError
    let heven = H2FrameHeader { length: bytes_len(hb), frame_type: H2_HEADERS, flags: H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, stream_id: 2 };
    check h2_sse_on_frame(mux, fsm, heven, hb, 1000, out) is Err(ProtocolError);

    // Open stream 3, then try non-monotonic stream 1 -> ProtocolError
    let h3 = H2FrameHeader { length: bytes_len(hb), frame_type: H2_HEADERS, flags: H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, stream_id: 3 };
    check h2_sse_on_frame(mux, fsm, h3, hb, 1000, out) == Ok(1);
    let h1 = H2FrameHeader { length: bytes_len(hb), frame_type: H2_HEADERS, flags: H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, stream_id: 1 };
    check h2_sse_on_frame(mux, fsm, h1, hb, 1000, out) is Err(StreamClosed);

    // WINDOW_UPDATE 0 -> ProtocolError; overflow > 2^31-1 -> FlowControlError
    let wu0 = H2FrameHeader { length: 4, frame_type: H2_WINDOW_UPDATE, flags: 0, stream_id: 3 };
    check h2_sse_on_frame(mux, fsm, wu0, bytes_new(4), 1000, out) is Err(ProtocolError);
    var wubig = bytes_new(4); bytes_put_be(wubig, 0, 4, H2_MAX_WINDOW);
    check h2_sse_on_frame(mux, fsm, wu0, wubig, 1000, out) is Err(FlowControlError);

    // DATA on idle stream 5 -> ProtocolError; DATA on HalfClosedRemote stream 3 -> StreamClosed
    let didle = H2FrameHeader { length: 1, frame_type: H2_DATA, flags: 0, stream_id: 5 };
    check h2_sse_on_frame(mux, fsm, didle, bytes_from_str("x"), 1000, out) is Err(ProtocolError);
    let dclosed = H2FrameHeader { length: 1, frame_type: H2_DATA, flags: 0, stream_id: 3 };
    check h2_sse_on_frame(mux, fsm, dclosed, bytes_from_str("x"), 1000, out) is Err(StreamClosed);

    // Peer RST_STREAM unsubscribes stream 3; open stream 5 and clean close emits empty DATA+END_STREAM
    let rst3 = H2FrameHeader { length: 4, frame_type: H2_RST_STREAM, flags: 0, stream_id: 3 };
    check h2_sse_on_frame(mux, fsm, rst3, bytes_new(4), 1000, out) == Ok(2);
    check !h2_sse_is_subscribed(mux, 3) && h2_stream_state(fsm, 3) is Closed;

    let h5 = H2FrameHeader { length: bytes_len(hb), frame_type: H2_HEADERS, flags: H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, stream_id: 5 };
    check h2_sse_on_frame(mux, fsm, h5, hb, 1000, out) == Ok(1);
    bytes_clear(out);
    check h2_sse_close_stream(mux, fsm, 5, out);
    let ef = match h2_frame_decode(out, 0, H2_DEFAULT_MAX_FRAME_SIZE) { Ok(x) => x, Err(_) => H2FrameHeader { length: 1, frame_type: 9, flags: 0, stream_id: 0 } };
    check ef.frame_type == H2_DATA && ef.length == 0 && (ef.flags & H2_FLAG_END_STREAM) != 0 && ef.stream_id == 5;
    check h2_stream_state(fsm, 5) is Closed && h2_sse_active_subs(mux) == 0;
}

test "h2_sse Gate 2 regressions: PADDED HEADERS, dynamic HPACK, RefusedStream non-leak, mid-event resync boundary" {
    var fsm = h2_conn_new(false, 4, 65535);
    var mux = h2_sse_mux_new(1, 500);
    var cli_enc = hpack_table_new(4096, 8192);
    var ns = vb_new(128); var vs = vb_new(128);
    discard vb_push(ns, bytes_from_str(":method")); discard vb_push(vs, bytes_from_str("GET"));
    discard vb_push(ns, bytes_from_str(":scheme")); discard vb_push(vs, bytes_from_str("https"));
    discard vb_push(ns, bytes_from_str(":path")); discard vb_push(vs, bytes_from_str("/events"));
    discard vb_push(ns, bytes_from_str("x-custom-token")); discard vb_push(vs, bytes_from_str("dynamic-val-42"));
    var blk1 = bytes_with_cap(64);
    check hpack_encode_headers(cli_enc, ns, vs, blk1);
    // Wrap blk1 in a PADDED HEADERS frame (pad_len = 3 + 3 zero bytes)
    var pad_pay = bytes_with_cap(bytes_len(blk1) + 4);
    bytes_push_be(pad_pay, 1, 3);
    bytes_push_copy(pad_pay, blk1, 0, bytes_len(blk1));
    bytes_push_be(pad_pay, 3, 0);
    var out = bytes_with_cap(512);
    let h1 = H2FrameHeader { length: bytes_len(pad_pay), frame_type: H2_HEADERS, flags: H2_FLAG_PADDED | H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, stream_id: 1 };
    check h2_sse_on_frame(mux, fsm, h1, pad_pay, 1000, out) == Ok(1);
    check h2_conn_info(fsm).active_streams == 1;

    // Stream 3 uses dynamic HPACK table entry from stream 1; hits max_subs=1 -> RefusedStream without leaking active_streams!
    var blk2 = bytes_with_cap(64);
    check hpack_encode_headers(cli_enc, ns, vs, blk2);
    let h3 = H2FrameHeader { length: bytes_len(blk2), frame_type: H2_HEADERS, flags: H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, stream_id: 3 };
    check h2_sse_on_frame(mux, fsm, h3, blk2, 1000, out) is Err(RefusedStream);
    check h2_conn_info(fsm).active_streams == 1 && h2_stream_state(fsm, 3) is Closed;

    // Mid-event overflow when ring_off > 0 prepends \n\n before event:resync
    check h2_window_consume(fsm, 1, 65530) == Ok(5);
    check h2_window_replenish(fsm, 0, 65530) == Ok(65535);
    check h2_sse_broadcast(mux, 1, bytes_new(0), bytes_from_str("partial_payload"), 1000) == Ok(1);
    bytes_clear(out);
    discard h2_sse_flush(mux, fsm, 1000, out); // writes 5 bytes -> ring_off[0] == 5
    var k = 0;
    while k < 16 { discard h2_sse_broadcast(mux, k + 2, bytes_new(0), bytes_from_str("x"), 1000); k = k + 1; }
    check h2_window_replenish(fsm, 1, 1024) == Ok(1024);
    bytes_clear(out);
    discard h2_sse_flush(mux, fsm, 1000, out);
    var res_data = bytes_with_cap(128);
    discard collect_data_for(out, 1, res_data);
    check bytes_eq_str(res_data, "\n\nevent:resync\ndata:\n\n");
}
"#;
    run_both_engines_test("t1_h2_sse_suite", suite, 180);

    // 3) Also run H2 SSE fan-out + resync + RST_STREAM(CANCEL) under C -O2 and ASan+UBSan+LSan
    let san_h2_sse = r#"
import std.data;
import std.h2.frame;
import std.h2.fsm;
import std.h2.hpack;
import std.h2.h2_sse;

pub fn main() {
    var fsm = h2_conn_new(false, 4, 65535);
    var mux = h2_sse_mux_new(4, 150);
    var enc = hpack_table_new(0, 8192);
    var ns = vb_new(64); var vs = vb_new(64);
    discard vb_push(ns, bytes_from_str(":method")); discard vb_push(vs, bytes_from_str("GET"));
    discard vb_push(ns, bytes_from_str(":scheme")); discard vb_push(vs, bytes_from_str("https"));
    discard vb_push(ns, bytes_from_str(":path")); discard vb_push(vs, bytes_from_str("/ev"));
    var hb = bytes_with_cap(64);
    if !hpack_encode_headers(enc, ns, vs, hb) { exit(1); }
    var out = bytes_with_cap(512);
    let h1 = H2FrameHeader { length: bytes_len(hb), frame_type: H2_HEADERS, flags: H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, stream_id: 1 };
    let h3 = H2FrameHeader { length: bytes_len(hb), frame_type: H2_HEADERS, flags: H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, stream_id: 3 };
    if !(h2_sse_on_frame(mux, fsm, h1, hb, 1000, out) is Ok(_)) { exit(2); }
    if !(h2_sse_on_frame(mux, fsm, h3, hb, 1000, out) is Ok(_)) { exit(3); }
    if !(h2_window_consume(fsm, 1, 65535) is Ok(_)) { exit(4); }
    if !(h2_window_replenish(fsm, 0, 65535) is Ok(_)) { exit(5); }
    discard h2_sse_broadcast(mux, 1, bytes_from_str("delta"), bytes_from_str("ABCDEFGHIJKLMNOPQRSTUV"), 1000);
    bytes_clear(out);
    discard h2_sse_flush(mux, fsm, 1000, out);
    bytes_clear(out);
    discard h2_sse_flush(mux, fsm, 1151, out);
    if h2_sse_is_subscribed(mux, 1) || !(h2_stream_state(fsm, 1) is Closed) { exit(6); }
    if !h2_sse_is_subscribed(mux, 3) { exit(7); }
    discard h2_sse_close_stream(mux, fsm, 3, out);
    if h2_sse_active_subs(mux) != 0 { exit(8); }
    print("h2_sse_san ok");
}
"#;
    for sanitize in [false, true] {
        let out_c = run_c_prog("t1_h2_sse_c", san_h2_sse, sanitize, &[], &[], 90);
        assert!(text(&out_c.stdout).contains("h2_sse_san ok"), "{}", report(&out_c));
    }
}

#[test]
fn t2_httpsclient_zero_disable_switches_opaque_e0706_and_dual_engine_types() {
    // 1) Grep guard: ZERO verification-disable switches anywhere in std/httpsclient/**
    let forbidden = ["ssl_verify_none", "insecure", "no_verify", "skip_verify", "accept_any"];
    let hc_dir = repo().join("std/httpsclient");
    for entry in fs::read_dir(&hc_dir).expect("read std/httpsclient") {
        let p = entry.unwrap().path();
        if p.is_file() {
            let low = fs::read_to_string(&p).unwrap().to_ascii_lowercase();
            for pat in forbidden {
                assert!(
                    !low.contains(pat),
                    "forbidden verification-disable token `{pat}` found in {}",
                    p.display()
                );
            }
        }
    }

    // 2) Dual-engine test of std/httpsclient/hc_types.cm + INT64_MAX split_deadline non-overflow
    let mut cmd = Command::new(BIN);
    cmd.args(["test", "--engine", "both", "std/httpsclient/hc_types.cm"])
        .current_dir(repo())
        .env("CAIMAN_LINT", "deny");
    let out = output_within(&mut cmd, scaled(120), "test std/httpsclient/hc_types.cm").unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert!(text(&out.stdout).contains("0 failed; 0 todo; 0 errors; 0 engine diffs"), "{}", report(&out));

    run_both_engines_test(
        "t2_split_deadline_max",
        "import std.httpsclient.hc_types;\ntest \"https_split_deadline INT64_MAX no overflow\" {\n    let d = https_split_deadline(9223372036854775807);\n    check d.dns_ms > 0 && d.connect_ms > 0 && d.handshake_ms > 0 && d.response_ms > 0;\n}\n",
        60,
    );

    run_both_engines_test(
        "t2_h2_large_headers_codec",
        r#"
import std.data;
import std.h2.hpack;
import std.httpsclient.hc_types;
import std.httpsclient.h2_wire;

fn rep_str(seed: Str, min_len: Int): Str {
    var s = seed + "";
    while len(s) < min_len { s = s + "0123456789abcdef"; }
    s
}

test "hc_h2_encode_req_headers handles >1KiB SigV4+STS headers and rejects >64KiB" {
    var enc = hpack_table_new(4096, 8192);
    var dec = hpack_table_new(4096, 8192);
    let auth_v = rep_str("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20261231/us-east-1/kms/aws4_request, Signature=", 400);
    let tok_v = rep_str("sts_tok_", 700);
    var extra = vb_new(2048);
    check vb_push(extra, bytes_from_str("Authorization"));
    check vb_push(extra, bytes_from_str(auth_v));
    check vb_push(extra, bytes_from_str("X-Amz-Security-Token"));
    check vb_push(extra, bytes_from_str(tok_v));
    var hblk = bytes_with_cap(2048);
    check hc_h2_encode_req_headers(enc, "POST", "kms.us-east-1.amazonaws.com", "/", extra, hblk) is Ok(_);
    var pairs = vb_new(4096);
    check hpack_decode_block(dec, hblk, pairs) is Ok(_);
    var saw_auth = false;
    var saw_tok = false;
    var i = 0;
    while i + 1 < vb_len(pairs) {
        let k = vb_get(pairs, i);
        let v = vb_get(pairs, i + 1);
        if bytes_eq_str(k, "authorization") && bytes_eq_str(v, auth_v) { saw_auth = true; }
        if bytes_eq_str(k, "x-amz-security-token") && bytes_eq_str(v, tok_v) { saw_tok = true; }
        i = i + 2;
    }
    check saw_auth && saw_tok;

    var huge = vb_new(66000);
    let big_val = bytes_new(65600);
    check vb_push(huge, bytes_from_str("x-huge"));
    check vb_push(huge, big_val);
    var hblk2 = bytes_with_cap(128);
    check hc_h2_encode_req_headers(enc, "POST", "kms.us-east-1.amazonaws.com", "/", huge, hblk2) is Err(ProtocolError);
}

test "hc_h2_decode_resp_headers handles >1KiB response headers" {
    var enc = hpack_table_new(4096, 8192);
    var dec = hpack_table_new(4096, 8192);
    let meta_v = rep_str("meta_", 900);
    var ns = vb_new(128);
    var vs = vb_new(2048);
    check vb_push(ns, bytes_from_str(":status"));
    check vb_push(vs, bytes_from_str("200"));
    check vb_push(ns, bytes_from_str("x-amzn-requestid"));
    check vb_push(vs, bytes_from_str("req-1234-5678-90ab-cdef"));
    check vb_push(ns, bytes_from_str("x-large-meta"));
    check vb_push(vs, bytes_from_str(meta_v));
    var hblk = bytes_with_cap(2048);
    check hpack_encode_headers(enc, ns, vs, hblk);
    var out_hdrs = vb_new(16384);
    check hc_h2_decode_resp_headers(dec, hblk, out_hdrs) == Ok(200);
    var saw_req = false;
    var saw_meta = false;
    var i = 0;
    while i + 1 < vb_len(out_hdrs) {
        let k = vb_get(out_hdrs, i);
        let v = vb_get(out_hdrs, i + 1);
        if bytes_eq_str(k, "x-amzn-requestid") && bytes_eq_str(v, "req-1234-5678-90ab-cdef") { saw_req = true; }
        if bytes_eq_str(k, "x-large-meta") && bytes_eq_str(v, meta_v) { saw_meta = true; }
        i = i + 2;
    }
    check saw_req && saw_meta;
}
"#,
        60,
    );

    // 3) Opaque HttpsClient compile-fail (E0706)
    let dir = scratch();
    let bad_ctor = dir.join("e0706_hc_ctor.cm");
    fs::write(
        &bad_ctor,
        "import std.httpsclient.hc_types;\nimport std.httpsclient.client;\npub fn main() with Suspend {\n    let c = HttpsClient { tls_ctx: 0, cfg: https_config_default(\"\"), req_ch: channel(1, Block), done_ch: channel(1, Block) };\n    discard c;\n}\n",
    )
    .unwrap();
    let r1 = output_within(Command::new(BIN).arg(&bad_ctor).current_dir(repo()), scaled(30), "e0706 hc ctor").unwrap();
    assert!(!r1.status.success(), "{}", report(&r1));
    assert!(text(&r1.stderr).contains("E0706"), "{}", report(&r1));

    let bad_field = dir.join("e0706_hc_field.cm");
    fs::write(
        &bad_field,
        "import std.httpsclient.hc_types;\nimport std.httpsclient.client;\npub fn main() with Foreign[Tls], Suspend, Spawn {\n    match https_client_new(https_config_default(\"\")) {\n        Ok(c) => { print(c.tls_ctx); https_client_close(c); },\n        Err(_) => {},\n    }\n}\n",
    )
    .unwrap();
    let r2 = output_within(Command::new(BIN).arg(&bad_field).current_dir(repo()), scaled(30), "e0706 hc field").unwrap();
    assert!(!r2.status.success(), "{}", report(&r2));
    assert!(text(&r2.stderr).contains("E0706"), "{}", report(&r2));
}

#[test]
fn t3_httpsclient_h1_pool_reuse_eviction_chunked_redirects_verify_o2_and_san() {
    let certs = ensure_certs();
    let ca = certs.join("ca.pem");
    let cert = certs.join("cert.pem");
    let key = certs.join("key.pem");
    let wrong_cert = certs.join("wrong.pem");
    let wrong_key = certs.join("wrong.key");
    let untrusted_cert = certs.join("untrusted.pem");
    let untrusted_key = certs.join("untrusted.key");

    let ports = free_ports(4);
    let p_ok = ports[0];
    let p_wrong = ports[1];
    let p_untrusted = ports[2];
    let p_redir_target = ports[3];
    let redir_url = format!("https://127.0.0.1:{p_redir_target}/must_not_hit");

    let prog = r#"
import std.data;
import std.tls.tls;
import std.httpsclient.hc_types;
import std.httpsclient.client;

fn concurrent_get(cl: HttpsClient, url: Str, done: Channel[Int]) with Foreign[Dns], Foreign[Tls], Net, Suspend, Clock, Spawn {
    let r = https_get(cl, url, 5000);
    let st = match r { Ok(resp) => resp.status, Err(_) => -1 };
    discard send(done, st);
}

fn cancel_target(cl: HttpsClient, url: Str) with Foreign[Dns], Foreign[Tls], Net, Suspend, Clock, Spawn {
    discard https_get(cl, url, 5000);
}

pub fn main() with Foreign[Dns], Foreign[Tls], Net, Suspend, Clock, Spawn {
    let ca = arg(0);
    let p_ok = arg(1);
    let p_wrong = arg(2);
    let p_untrusted = arg(3);

    let cfg0 = https_config_default(ca);
    if cfg0.follow_redirects { exit(1); }
    let cl = match https_client_new(cfg0) { Ok(c) => c, Err(_) => { exit(2); return {}; } };

    // 1) Request 1 (fresh) + Request 2 at +59999ms (reused) + chunked Request 3 (reused) + POST /echo (reused)
    let dl = https_split_deadline(5000);
    let url_ok = "https://localhost:" + p_ok + "/ok";
    let r1 = match https_send_at(cl, https_req_new("GET", url_ok), dl, 10000) {
        Ok(r) => r, Err(_) => { exit(3); return {}; },
    };
    if r1.status != 200 || r1.reused || !bytes_eq_str(r1.body, "ok:1") { exit(4); }

    let r2 = match https_send_at(cl, https_req_new("GET", url_ok), dl, 69999) {
        Ok(r) => r, Err(_) => { exit(5); return {}; },
    };
    if r2.status != 200 || !r2.reused || !bytes_eq_str(r2.body, "ok:2") { exit(6); }

    let r3 = match https_send_at(cl, https_req_new("GET", "https://localhost:" + p_ok + "/chunked"), dl, 70000) {
        Ok(r) => r, Err(_) => { exit(7); return {}; },
    };
    if r3.status != 200 || !r3.reused || !bytes_eq_str(r3.body, "hello_world") { exit(8); }

    let r4 = match https_send_at(cl, https_req_with_body("POST", "https://localhost:" + p_ok + "/echo", vb_new(16), bytes_from_str("payload123")), dl, 70001) {
        Ok(r) => r, Err(_) => { exit(9); return {}; },
    };
    if r4.status != 200 || !r4.reused || !bytes_eq_str(r4.body, "payload123") { exit(10); }
    print("h1_reuse_chunked_echo ok", https_client_idle_count(cl), tls_sessions_live());

    // 2) Eviction at >= 60s idle (70001 + 60000 = 130001) -> fresh connection (reused == false, served counter resets to ok:1)
    let r5 = match https_send_at(cl, https_req_new("GET", url_ok), dl, 130001) {
        Ok(r) => r, Err(_) => { exit(11); return {}; },
    };
    if r5.status != 200 || r5.reused || !bytes_eq_str(r5.body, "ok:1") { exit(12); }
    print("h1_idle_evict_60s ok", tls_sessions_live());

    // 3) Redirect safety: default follow_redirects == false returns 302 with Location and does NOT follow
    let r_redir = match https_send_at(cl, https_req_new("GET", "https://localhost:" + p_ok + "/redirect"), dl, 130002) {
        Ok(r) => r, Err(_) => { exit(13); return {}; },
    };
    let has_loc = match https_resp_header(r_redir, "location") { Some(l) => len(l) > 0, None => false };
    if r_redir.status != 302 || !has_loc { exit(14); }
    print("h1_redirect_default_no_follow ok");

    // 4) Untrusted CA and wrong hostname MUST fail with VerifyFailed and leak 0 sessions
    match https_get(cl, "https://localhost:" + p_untrusted + "/ok", 4000) {
        Err(HttpsError::VerifyFailed) => {},
        _ => { exit(15); },
    }
    match https_get(cl, "https://localhost:" + p_wrong + "/ok", 4000) {
        Err(HttpsError::VerifyFailed) => {},
        _ => { exit(16); },
    }
    print("h1_verify_failed ok");

    https_client_close(cl);
    if tls_sessions_live() != 0 { exit(17); }

    // 5) max_per_host = 2 cap eviction + follow_redirects = true -> RedirectDisabled
    var cfg_cap = https_config_default(ca);
    let cl_cap = match https_client_new(HttpsConfig {
        ca_path: cfg_cap.ca_path,
        max_per_host: 2,
        idle_ttl_ms: 60000,
        max_body_bytes: 1048576,
        follow_redirects: true,
        proto: HttpsProto::Http11,
    }) { Ok(c) => c, Err(_) => { exit(18); return {}; } };

    // 3 concurrent requests to /delay -> 3 sockets dialed simultaneously -> checkin evicts 1 so idle == 2 and tls_sessions_live == 2
    let url_delay = "https://localhost:" + p_ok + "/delay";
    let dch = channel(4, Block);
    discard spawn concurrent_get(cl_cap, url_delay, dch);
    discard spawn concurrent_get(cl_cap, url_delay, dch);
    discard spawn concurrent_get(cl_cap, url_delay, dch);
    if recv(dch) != 200 || recv(dch) != 200 || recv(dch) != 200 { exit(19); }
    if https_client_idle_count(cl_cap) != 2 || tls_sessions_live() != 2 { exit(20); }
    print("h1_cap_evict ok", https_client_idle_count(cl_cap), tls_sessions_live());

    match https_get(cl_cap, "https://localhost:" + p_ok + "/redirect", 4000) {
        Err(HttpsError::RedirectDisabled) => { print("h1_redirect_disabled ok"); },
        _ => { exit(21); },
    }

    // 6) Gate 2 regressions: method injection & smuggling headers rejected; cancel() leaks 0 TLS sessions
    match https_send(cl_cap, https_req_new("GET /evil\t", url_ok), dl) {
        Err(HttpsError::ProtocolError) => {},
        _ => { exit(23); },
    }
    var bad_h = vb_new(64);
    discard vb_push(bad_h, bytes_from_str("Transfer-Encoding"));
    discard vb_push(bad_h, bytes_from_str("chunked"));
    match https_send(cl_cap, https_req_with_body("POST", url_ok, bad_h, bytes_from_str("a")), dl) {
        Err(HttpsError::ProtocolError) => { print("h1_smuggle_reject ok"); },
        _ => { exit(24); },
    }

    let ch_cancel = spawn cancel_target(cl_cap, url_delay);
    let tc0 = monotonic_ms();
    while monotonic_ms() - tc0 < 40 { yield(); }
    cancel(ch_cancel);
    let tc1 = monotonic_ms();
    while monotonic_ms() - tc1 < 60 { yield(); }

    https_client_close(cl_cap);
    if tls_sessions_live() != 0 { exit(22); }
    print("all_live_zero", tls_sessions_live());
}
"#;

    let ca_s = ca.to_string_lossy().into_owned();
    let p_ok_s = p_ok.to_string();
    let p_wrong_s = p_wrong.to_string();
    let p_untrusted_s = p_untrusted.to_string();

    for sanitize in [false, true] {
        let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
        let s_ok = spawn_srv("h1_ok", p_ok, &cert, &key, 16, &redir_url);
        let s_wrong = spawn_srv("h1_ok", p_wrong, &wrong_cert, &wrong_key, 2, &redir_url);
        let s_untrusted = spawn_srv("h1_ok", p_untrusted, &untrusted_cert, &untrusted_key, 2, &redir_url);

        let out = run_c_prog_unlocked(
            "t3_h1_pool",
            prog,
            sanitize,
            &[&ca_s, &p_ok_s, &p_wrong_s, &p_untrusted_s],
            &[],
            120,
        );
        stop_srv(s_ok);
        stop_srv(s_wrong);
        stop_srv(s_untrusted);
        drop(_lock);

        let so = text(&out.stdout);
        assert!(so.contains("h1_reuse_chunked_echo ok 1 1"), "{}", report(&out));
        assert!(so.contains("h1_idle_evict_60s ok 1"), "{}", report(&out));
        assert!(so.contains("h1_redirect_default_no_follow ok"), "{}", report(&out));
        assert!(so.contains("h1_verify_failed ok"), "{}", report(&out));
        assert!(so.contains("h1_cap_evict ok 2 2"), "{}", report(&out));
        assert!(so.contains("h1_redirect_disabled ok"), "{}", report(&out));
        assert!(so.contains("h1_smuggle_reject ok"), "{}", report(&out));
        assert!(so.contains("all_live_zero 0"), "{}", report(&out));
    }
}

#[test]
fn t4_httpsclient_all_4_split_deadlines_and_h2_pooled_reuse_o2_and_san() {
    let certs = ensure_certs();
    let ca = certs.join("ca.pem");
    let cert = certs.join("cert.pem");
    let key = certs.join("key.pem");

    let ports = free_ports(4);
    let p_h1 = ports[0];
    let p_slow_hs = ports[1];
    let p_h2 = ports[2];
    let p_closed = ports[3];

    // Silent black-hole UDP socket for deterministic DnsTimeout
    let bh_udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    let bh_port = bh_udp.local_addr().unwrap().port();
    let dns_env = format!("127.0.0.1:{bh_port}");

    let prog = r#"
import std.data;
import std.tls.tls;
import std.httpsclient.hc_types;
import std.httpsclient.client;

fn check_h2_large_headers(cl_h2: borrow HttpsClient, p_h2: borrow Str) with Foreign[Dns], Foreign[Tls], Net, Suspend, Clock, Spawn {
    var big_tok = "tok_";
    while len(big_tok) < 600 { big_tok = big_tok + "0123456789abcdef"; }
    var big_auth = "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20261231/us-east-1/kms/aws4_request, SignedHeaders=content-type;host;x-amz-date;x-amz-security-token;x-amz-target, Signature=";
    while len(big_auth) < 360 { big_auth = big_auth + "ab"; }
    var big_hdrs = vb_new(2048);
    discard vb_push(big_hdrs, bytes_from_str("authorization"));
    discard vb_push(big_hdrs, bytes_from_str(big_auth));
    discard vb_push(big_hdrs, bytes_from_str("x-echo-large"));
    discard vb_push(big_hdrs, bytes_from_str(big_tok));
    let url = "https://127.0.0.1:" + p_h2 + "/echo";
    let h2_r4 = match https_send(cl_h2, https_req_with_body("POST", url, big_hdrs, bytes_from_str("sigv4_h2_ok")), https_split_deadline(5000)) {
        Ok(r) => r, Err(_) => { exit(16); return {}; },
    };
    let echo_got = match https_resp_header(h2_r4, "x-echo-large") { Some(s) => s, None => "" };
    if h2_r4.status != 200 || !h2_r4.reused || echo_got != big_tok || !bytes_eq_str(h2_r4.body, "sigv4_h2_ok") { exit(17); }
    print("h2_large_headers ok");
}

pub fn main() with Foreign[Dns], Foreign[Tls], Net, Suspend, Clock, Spawn {
    let ca = arg(0);
    let p_h1 = arg(1);
    let p_slow_hs = arg(2);
    let p_h2 = arg(3);
    let p_closed = arg(4);

    let cl = match https_client_new(https_config_default(ca)) { Ok(c) => c, Err(_) => { exit(1); return {}; } };

    // 1) DnsTimeout (black-hole CAIMAN_DNS_SERVERS + dns_ms=90)
    let dl_dns = HttpsDeadlines { total_ms: 2000, dns_ms: 90, connect_ms: 500, handshake_ms: 500, response_ms: 500 };
    match https_send(cl, https_req_new("GET", "https://slow.test:" + p_h1 + "/ok"), dl_dns) {
        Err(HttpsError::DnsTimeout) => { print("dl_dns DnsTimeout"); },
        _ => { exit(2); },
    }

    // 2) ConnectTimeout (connect_ms=0) and ConnectFailed (closed loopback port)
    let dl_conn = HttpsDeadlines { total_ms: 2000, dns_ms: 500, connect_ms: 0, handshake_ms: 500, response_ms: 500 };
    match https_send(cl, https_req_new("GET", "https://127.0.0.1:" + p_h1 + "/ok"), dl_conn) {
        Err(HttpsError::ConnectTimeout) => { print("dl_conn ConnectTimeout"); },
        _ => { exit(3); },
    }
    match https_get(cl, "https://127.0.0.1:" + p_closed + "/ok", 2000) {
        Err(HttpsError::ConnectFailed) => { print("dl_conn_refused ConnectFailed"); },
        _ => { exit(4); },
    }

    // 3) HandshakeTimeout (server accepts TCP and stalls without TLS ServerHello; handshake_ms=100)
    let dl_hs = HttpsDeadlines { total_ms: 2000, dns_ms: 500, connect_ms: 500, handshake_ms: 100, response_ms: 500 };
    match https_send(cl, https_req_new("GET", "https://127.0.0.1:" + p_slow_hs + "/ok"), dl_hs) {
        Err(HttpsError::HandshakeTimeout) => { print("dl_hs HandshakeTimeout"); },
        _ => { exit(5); },
    }

    // 4) ResponseTimeout (server finishes TLS handshake then stalls 500ms before response; response_ms=100)
    let dl_resp = HttpsDeadlines { total_ms: 2000, dns_ms: 500, connect_ms: 500, handshake_ms: 1000, response_ms: 100 };
    match https_send(cl, https_req_new("GET", "https://127.0.0.1:" + p_h1 + "/slow_resp"), dl_resp) {
        Err(HttpsError::ResponseTimeout) => { print("dl_resp ResponseTimeout"); },
        _ => { exit(6); },
    }

    https_client_close(cl);
    if tls_sessions_live() != 0 { exit(7); }

    // 5) Pooled Keep-Alive HTTPS/2 (HttpsProto::H2): GET stream 1 (fresh) + POST stream 3 (reused on same TLS conn!)
    let cl_h2 = match https_client_new(HttpsConfig {
        ca_path: ca,
        max_per_host: 4,
        idle_ttl_ms: 60000,
        max_body_bytes: 1048576,
        follow_redirects: false,
        proto: HttpsProto::H2,
    }) { Ok(c) => c, Err(_) => { exit(8); return {}; } };

    let h2_r1 = match https_get(cl_h2, "https://127.0.0.1:" + p_h2 + "/alpha", 5000) {
        Ok(r) => r, Err(_) => { exit(9); return {}; },
    };
    let h2_p1 = match h2_r1.proto { HttpsProto::H2 => true, _ => false };
    let h2_sid1 = match https_resp_header(h2_r1, "x-h2-sid") { Some(s) => s, None => "" };
    if h2_r1.status != 200 || h2_r1.reused || !h2_p1 || h2_sid1 != "1" || !bytes_eq_str(h2_r1.body, "h2-get:/alpha") {
        exit(10);
    }

    let h2_r2 = match https_post(cl_h2, "https://127.0.0.1:" + p_h2 + "/echo", bytes_from_str("h2_body_ok"), 5000) {
        Ok(r) => r, Err(_) => { exit(11); return {}; },
    };
    let h2_p2 = match h2_r2.proto { HttpsProto::H2 => true, _ => false };
    let h2_sid2 = match https_resp_header(h2_r2, "x-h2-sid") { Some(s) => s, None => "" };
    if h2_r2.status != 200 || !h2_r2.reused || !h2_p2 || h2_sid2 != "3" || !bytes_eq_str(h2_r2.body, "h2_body_ok") {
        exit(12);
    }

    // Gate 2 Finding #6 regression: > 65,535 B H2 response replenishes local recv windows cleanly
    let h2_r3 = match https_get(cl_h2, "https://127.0.0.1:" + p_h2 + "/big70k", 5000) {
        Ok(r) => r, Err(_) => { exit(14); return {}; },
    };
    if h2_r3.status != 200 || !h2_r3.reused || bytes_len(h2_r3.body) != 70000 { exit(15); }
    check_h2_large_headers(cl_h2, p_h2);
    print("h2_pooled_reuse ok", https_client_idle_count(cl_h2), tls_sessions_live());

    https_client_close(cl_h2);
    if tls_sessions_live() != 0 { exit(13); }
    print("h2_live_zero", tls_sessions_live());
}
"#;

    let ca_s = ca.to_string_lossy().into_owned();
    let p_h1_s = p_h1.to_string();
    let p_slow_hs_s = p_slow_hs.to_string();
    let p_h2_s = p_h2.to_string();
    let p_closed_s = p_closed.to_string();

    for sanitize in [false, true] {
        let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
        let s_h1 = spawn_srv("h1_ok", p_h1, &cert, &key, 4, "");
        let s_hs = spawn_srv("slow_hs", p_slow_hs, &cert, &key, 2, "");
        let s_h2 = spawn_srv("h2_ok", p_h2, &cert, &key, 2, "");

        let out = run_c_prog_unlocked(
            "t4_deadlines_h2",
            prog,
            sanitize,
            &[&ca_s, &p_h1_s, &p_slow_hs_s, &p_h2_s, &p_closed_s],
            &[("CAIMAN_DNS_SERVERS", &dns_env)],
            120,
        );
        stop_srv(s_h1);
        stop_srv(s_hs);
        stop_srv(s_h2);
        drop(_lock);

        let so = text(&out.stdout);
        assert!(so.contains("dl_dns DnsTimeout"), "{}", report(&out));
        assert!(so.contains("dl_conn ConnectTimeout"), "{}", report(&out));
        assert!(so.contains("dl_conn_refused ConnectFailed"), "{}", report(&out));
        assert!(so.contains("dl_hs HandshakeTimeout"), "{}", report(&out));
        assert!(so.contains("dl_resp ResponseTimeout"), "{}", report(&out));
        assert!(so.contains("h2_large_headers ok"), "{}", report(&out));
        assert!(so.contains("h2_pooled_reuse ok 1 1"), "{}", report(&out));
        assert!(so.contains("h2_live_zero 0"), "{}", report(&out));
    }

    drop(bh_udp);
}
