//! B-2516 & B-2517 (`std/h2_server/`):
//! - Zero `@foreign`, zero `allow:`, zero `// core:` comments, `[limits]` (`--lint-deny`).
//! - Opaque `E0706` (`H2Server`, `H2ResetBucket`, `H2StreamTx`, `H2StreamRx`) and `E0109`/`E1505` compliance.
//! - TLS 1.3 (`tls_version == 772`) + ALPN `"h2"` handshake + non-`"h2"` ALPN fail-closed + mTLS SPIFFE URI SAN (`std/acl`).
//! - `CleartextTrustedMesh` round-trip (`io_tcp_write_parts`), `accept: text/event-stream` (`H2SseMux`) delegation.
//! - `1 MiB` conn-window upgrade + thresholded `WINDOW_UPDATE` (`>= init_stream_window / 2` drained on `H2StreamRx`).
//! - Stalled outbound `send_window == 0` stream evicted with `RST_STREAM(H2_ERR_FLOW_CONTROL_ERROR = 3)`.
//! - Two-phase `GOAWAY(2^31-1)+PING` -> `GOAWAY(last_peer_sid)` drain via `drain_ch` -> `stop_ch` fan-out + `drain_budget_ms`
//!   cancellation + `tls_shutdown_send` flush + `tls_sessions_live() == 0` under `-O2` and ASan/UBSan/LSan (`detect_leaks=1`).

mod common;

use common::{free_ports, output_within, private_dir, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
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
    DIR.get_or_init(|| private_dir(&repo().join("scratch/h2_server_pkg"), "run"))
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

fn with_macos_homebrew_path(cmd: &mut Command) {
    if cfg!(target_os = "macos") {
        let mac_bin = repo().join("tools/macos/bin");
        if mac_bin.join("cc").exists() {
            let cur = std::env::var("PATH").unwrap_or_default();
            cmd.env("PATH", format!("{}:{}", mac_bin.display(), cur));
        }
    }
}

fn assert_clean_san(out: &Output, ctx: &str) {
    let err = text(&out.stderr);
    if let Some(msg) = common::sanitizer_setup_error(&err) {
        panic!("{ctx}: {msg}\n{}", report(out));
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

fn ensure_certs() -> PathBuf {
    static CERTS: OnceLock<PathBuf> = OnceLock::new();
    CERTS
        .get_or_init(|| {
            let dir = scratch().join("certs");
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("mkdir certs");
            let ec = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes"];

            fs::write(
                dir.join("srv.ext"),
                "subjectAltName=DNS:localhost,IP:127.0.0.1\nbasicConstraints=CA:FALSE\nkeyUsage=digitalSignature\nextendedKeyUsage=serverAuth\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n",
            )
            .unwrap();
            fs::write(
                dir.join("cli_ok.ext"),
                "subjectAltName=URI:spiffe://caiman.mesh/ns/prod/sa/gateway\nbasicConstraints=CA:FALSE\nkeyUsage=digitalSignature\nextendedKeyUsage=clientAuth\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n",
            )
            .unwrap();
            fs::write(
                dir.join("cli_bad.ext"),
                "subjectAltName=URI:spiffe://caiman.mesh/ns/prod/sa/rogue\nbasicConstraints=CA:FALSE\nkeyUsage=digitalSignature\nextendedKeyUsage=clientAuth\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n",
            )
            .unwrap();

            let mut ca_args = vec!["req", "-x509"];
            ca_args.extend(ec);
            ca_args.extend([
                "-keyout", "ca.key", "-out", "ca.pem", "-days", "2", "-subj", "/CN=Mesh CA",
                "-addext", "basicConstraints=critical,CA:TRUE",
                "-addext", "keyUsage=critical,keyCertSign",
                "-addext", "subjectKeyIdentifier=hash",
                "-addext", "authorityKeyIdentifier=keyid:always",
            ]);
            openssl_in(&dir, &ca_args);

            for (csr, key, cert, cn, ext) in [
                ("srv.csr", "srv.key", "srv.pem", "/CN=localhost", "srv.ext"),
                ("cli_ok.csr", "cli_ok.key", "cli_ok.pem", "/CN=gateway", "cli_ok.ext"),
                ("cli_bad.csr", "cli_bad.key", "cli_bad.pem", "/CN=rogue", "cli_bad.ext"),
            ] {
                let mut req = vec!["req", "-new"];
                req.extend(ec);
                req.extend(["-keyout", key, "-out", csr, "-subj", cn]);
                openssl_in(&dir, &req);
                openssl_in(
                    &dir,
                    &[
                        "x509", "-req", "-in", csr, "-CA", "ca.pem", "-CAkey", "ca.key",
                        "-CAcreateserial", "-out", cert, "-days", "2", "-extfile", ext,
                    ],
                );
            }
            dir
        })
        .clone()
}

fn run_bin(args: &[&str], envs: &[(&str, &str)], timeout_secs: u64) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(repo());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    output_within(&mut cmd, scaled(timeout_secs), &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn run_c_prog(name: &str, src: &str, sanitize: bool, args: &[&str], timeout_secs: u64) -> Output {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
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
        with_macos_homebrew_path(&mut cmd);
        cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    }
    let out = output_within(&mut cmd, scaled(timeout_secs), &format!("run-c {uid}"))
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.status.code(), Some(0), "{uid} failed:\n{}", report(&out));
    if sanitize {
        assert_clean_san(&out, &uid);
    }
    out
}

#[test]
fn t1_manifest_lint_and_zero_foreign_audit() {
    let root = repo();
    let manifest = fs::read_to_string(root.join("std/h2_server/caiman.toml")).expect("caiman.toml");
    for expected in [
        "package = \"h2_server\"",
        "layer = 3",
        "depends = [\"std\", \"h2\", \"tls\"]",
        "shared = [\"std\", \"h2\", \"tls\"]",
        "exposes = [\"*\"]",
        "opaque = [\"H2Server\", \"H2ResetBucket\", \"H2StreamTx\", \"H2StreamRx\"]",
        "max_exposed = 200",
        "max_fn_lines = 60",
        "max_nesting = 4",
        "max_params = 6",
        "max_file_lines = 500",
    ] {
        assert!(manifest.contains(expected), "missing `{expected}` in std/h2_server/caiman.toml");
    }
    assert!(!manifest.contains("[foreign."), "caiman.toml must not declare [foreign.*]");

    for f in ["stream_io.cm", "conn_driver.cm", "h2_server.cm"] {
        let s = fs::read_to_string(root.join("std/h2_server").join(f)).expect(f);
        assert!(!s.contains("@foreign"), "std/h2_server/{f} must have 0 @foreign");
        assert!(!s.contains("// allow:"), "std/h2_server/{f} must have 0 allow: overrides");
        assert!(!s.contains("// core:"), "std/h2_server/{f} must have 0 // core: comments");
        assert!(!s.to_ascii_lowercase().contains("fiber"), "std/h2_server/{f} must use riverflow terminology");
    }

    let lint = run_bin(
        &[
            "--lint-report",
            "--lint-deny",
            "std/h2_server/stream_io.cm",
            "std/h2_server/conn_driver.cm",
            "std/h2_server/h2_server.cm",
        ],
        &[],
        120,
    );
    assert!(lint.status.success(), "lint-deny failed\n{}", report(&lint));

    let audit = run_bin(&["--audit", "std/h2_server/h2_server.cm"], &[], 120);
    assert!(audit.status.success(), "audit failed\n{}", report(&audit));
    let ao = text(&audit.stdout);
    assert!(
        !ao.lines().any(|l| l.starts_with("audit: foreign h2_server")),
        "std/h2_server must emit 0 foreign rows in --audit:\n{ao}"
    );
}

#[test]
fn t2_dual_engine_unit_tests_and_opaque_e0706_e1505() {
    for (rel, min_units) in [
        ("std/h2_server/stream_io.cm", 2usize),
        ("std/h2_server/conn_driver.cm", 1usize),
    ] {
        let out = run_bin(&["test", "--engine", "both", rel], &[("CAIMAN_LINT", "deny")], 180);
        assert!(out.status.success(), "{rel}: test --engine both failed\n{}", report(&out));
        let so = text(&out.stdout);
        assert!(
            so.contains("0 failed; 0 todo; 0 errors; 0 engine diffs"),
            "{rel}: engine diff or failure\n{}",
            report(&out)
        );
        let passed: usize = so
            .split_whitespace()
            .zip(so.split_whitespace().skip(1))
            .find(|(_, w)| *w == "passed;")
            .and_then(|(n, _)| n.parse().ok())
            .unwrap_or(0);
        assert!(passed >= min_units, "{rel}: expected >= {min_units} passed, got {passed}\n{so}");
    }

    // Opaque E0706 compile-fail checks on H2ResetBucket, H2Server, H2StreamRx, H2StreamTx
    let cases = [
        (
            "e0706_bucket_ctor.cm",
            "import std.h2_server.stream_io;\npub fn main() {\n    let b = H2ResetBucket { tokens_milli: 1, last_refill_ms: 0, burst_cap: 1, rate_per_s: 1, trip_count: 0 };\n    discard b;\n}\n",
            "E0706",
        ),
        (
            "e0706_bucket_field.cm",
            "import std.h2_server.stream_io;\npub fn main() {\n    let b = h2_reset_bucket_new(2, 1, 0);\n    print(b.tokens_milli);\n}\n",
            "E0706",
        ),
        (
            "e0706_stream_tx_field.cm",
            "import std.h2_server.stream_io;\npub fn main() with Suspend {\n    let tx = h2_stream_tx_new(1, channel(1, Fail));\n    print(tx.stream_id);\n}\n",
            "E0706",
        ),
        (
            "e0109_struct_bytes.cm",
            "import std.data;\nstruct Bad { b: Bytes }\npub fn main() {}\n",
            "E0109",
        ),
    ];
    for (fname, src, code) in cases {
        let p = scratch().join(fname);
        fs::write(&p, src).unwrap();
        let out = run_bin(&[p.to_str().unwrap()], &[], 60);
        assert!(!out.status.success(), "{fname} should fail with {code}\n{}", report(&out));
        assert!(
            text(&out.stderr).contains(code),
            "{fname}: expected {code} in stderr\n{}",
            report(&out)
        );
    }
}

#[test]
fn t3_tls13_alpn_h2_mtls_spiffe_non_h2_refused_and_sse_o2_and_san() {
    let certs = ensure_certs();
    let ca = certs.join("ca.pem");
    let srv_cert = certs.join("srv.pem");
    let srv_key = certs.join("srv.key");
    let cli_ok_cert = certs.join("cli_ok.pem");
    let cli_ok_key = certs.join("cli_ok.key");
    let cli_bad_cert = certs.join("cli_bad.pem");
    let cli_bad_key = certs.join("cli_bad.key");

    let ports = free_ports(2);
    let p_tls = ports[0].to_string();
    let p_mtls = ports[1].to_string();

    let prog = r#"
import std.data;
import std.io;
import std.acl;
import std.tls.tls;
import std.h2.frame;
import std.h2.fsm;
import std.h2.hpack;
import std.h2.h2_sse;
import std.h2_server.stream_io;
import std.h2_server.conn_driver;
import std.h2_server.h2_server;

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

fn srv_worker(req_ch: Channel[H2StreamReq], sse_out: Channel[Int]) with Suspend {
    var sse_mux = h2_sse_mux_new(4, 200);
    var sse_fsm = h2_conn_new(false, 4, 65535);
    var enc = hpack_table_new(0, 8192);
    while true {
        let req = recv(req_ch);
        if req.stream_id <= 0 { break; }
        if req.is_sse {
            var sse_wire = bytes_with_cap(256);
            if h2_sse_delegate_request(sse_mux, sse_fsm, req, 1000, sse_wire) is Ok(_) {
                discard h2_sse_broadcast(sse_mux, 7, bytes_from_str("tick"), bytes_from_str("live"), 1000);
                discard h2_sse_flush(sse_mux, sse_fsm, 1000, sse_wire);
                discard h2_sse_close_stream(sse_mux, sse_fsm, req.stream_id, sse_wire);
                discard h2_stream_tx_push_wire(req.tx, sse_wire);
                discard send(sse_out, 1);
            }
        } else {
            var body = bytes_with_cap(64);
            while true {
                match h2_stream_rx_try_recv(req.rx) {
                    Some(c) => { bytes_push_copy(body, c, 0, bytes_len(c)); },
                    None => { break; },
                }
            }
            var ns = vb_new(64); var vs = vb_new(64);
            discard vb_push(ns, bytes_from_str(":status")); discard vb_push(vs, bytes_from_str("200"));
            var sp = bytes_with_cap(32);
            if bytes_len(req.peer_spiffe_id) > 0 { bytes_push_copy(sp, req.peer_spiffe_id, 0, bytes_len(req.peer_spiffe_id)); }
            else { bytes_push_copy(sp, bytes_from_str("none"), 0, 4); }
            discard vb_push(ns, bytes_from_str("x-spiffe"));
            discard vb_push(vs, sp);
            var hblk = bytes_with_cap(64);
            discard hpack_encode_headers(enc, ns, vs, hblk);
            var rep = bytes_with_cap(128);
            discard h2_send_response_parts(req.stream_id, hblk, body, true, rep);
            discard h2_stream_tx_push_wire(req.tx, rep);
        }
    }
}

fn srv_runner(srv: H2Server, port: Int, req_ch: Channel[H2StreamReq], ready_ch: Channel[Int], done_ch: Channel[Int]) with Foreign[Tls], Net, Suspend, Spawn, Clock {
    discard h2_server_listen_and_serve(srv, port, req_ch, ready_ch);
    h2_server_close(srv);
    discard send(done_ch, 1);
}

fn h2_client_roundtrip(port: Int, cli_ctx: Int, host: Str, want_sse: Bool): Int with Foreign[Tls], Net, Suspend, Clock {
    net_deadline(3000);
    let cr = tcp_connect_to("127.0.0.1", port);
    net_deadline(0);
    let c = match cr { Ok(x) => x, Err(_) => { return -1; } };
    let s = match tls_session_new(cli_ctx, host) { Some(x) => x, None => { discard c.close(); return -2; } };
    if tls_connect(c, s, 3000) is Err(_) { discard s.close(); discard c.close(); return -3; }
    if tls_version(s) != 772 { discard s.close(); discard c.close(); return -4; }
    var abuf = bytes_new(16);
    if tls_alpn_into(s, abuf) != 2 || !bytes_eq(abuf, 0, bytes_from_str("h2"), 0, 2) {
        discard tls_shutdown_send(c, s, 200); discard s.close(); discard c.close(); return -5;
    }
    var enc = hpack_table_new(0, 8192);
    var ns = vb_new(128); var vs = vb_new(128);
    discard vb_push(ns, bytes_from_str(":method")); discard vb_push(vs, bytes_from_str(if want_sse { "GET" } else { "POST" }));
    discard vb_push(ns, bytes_from_str(":scheme")); discard vb_push(vs, bytes_from_str("https"));
    discard vb_push(ns, bytes_from_str(":path")); discard vb_push(vs, bytes_from_str(if want_sse { "/ev" } else { "/rpc" }));
    if want_sse { discard vb_push(ns, bytes_from_str("accept")); discard vb_push(vs, bytes_from_str("text/event-stream")); }
    var hb = bytes_with_cap(64);
    discard hpack_encode_headers(enc, ns, vs, hb);
    var wire = bytes_with_cap(256);
    discard h2_encode_preface(wire);
    discard h2_encode_frame(wire, H2_SETTINGS, 0, 0, bytes_new(0));
    discard h2_encode_frame(wire, H2_HEADERS, H2_FLAG_END_HEADERS | (if want_sse { H2_FLAG_END_STREAM } else { 0 }), 1, hb);
    if !want_sse {
        discard h2_encode_frame(wire, H2_DATA, H2_FLAG_END_STREAM, 1, bytes_from_str("ping_h2"));
    }
    if !tls_write_all(c, s, wire, 3000) { discard s.close(); discard c.close(); return -6; }

    var rx = bytes_with_cap(4096);
    var tmp = bytes_new(16384);
    var got_end = false;
    var got_win_1m = false;
    var got_body_ok = false;
    var steps = 0;
    while !got_end && steps < 40 {
        steps = steps + 1;
        match tls_recv(c, s, tmp, 250) {
            Ok(n) => { bytes_push_copy(rx, tmp, 0, n); },
            Err(TlsError::Timeout) => {},
            Err(_) => { break; },
        }
        var pos = 0;
        while pos + 9 <= bytes_len(rx) {
            let hdr = match h2_frame_decode_header(rx, pos, H2_MAX_FRAME_SIZE_CAP) { Ok(h) => h, Err(_) => { break; } };
            if pos + 9 + hdr.length > bytes_len(rx) { break; }
            if hdr.frame_type == H2_WINDOW_UPDATE && hdr.stream_id == 0 {
                if bytes_get_be(rx, pos + 9, 4) == 1048576 - 65535 { got_win_1m = true; }
            } else if hdr.frame_type == H2_DATA && hdr.stream_id == 1 {
                let pay = bd_sub(rx, pos + 9, hdr.length);
                if !want_sse && bytes_eq_str(pay, "ping_h2") { got_body_ok = true; }
                if want_sse && bd_find(pay, bytes_from_str("data:live"), 0) >= 0 { got_body_ok = true; }
                if (hdr.flags & H2_FLAG_END_STREAM) != 0 { got_end = true; }
            }
            pos = pos + 9 + hdr.length;
        }
        if pos > 0 { io_compact(rx, pos); }
    }
    discard tls_shutdown_send(c, s, 200);
    discard s.close();
    discard c.close();
    if got_end && got_win_1m && got_body_ok { 0 } else { -7 }
}

fn h2_client_expect_reject(port: Int, cli_ctx: Int, host: Str): Bool with Foreign[Tls], Net, Suspend, Clock {
    net_deadline(3000);
    let cr = tcp_connect_to("127.0.0.1", port);
    net_deadline(0);
    let c = match cr { Ok(x) => x, Err(_) => { return false; } };
    let s = match tls_session_new(cli_ctx, host) { Some(x) => x, None => { discard c.close(); return false; } };
    let hr = tls_connect(c, s, 3000);
    var rejected = false;
    if hr is Err(_) {
        rejected = true;
    } else {
        // Server closes immediately after ALPN/mTLS check; reading must fail or EOF
        var buf = bytes_new(1024);
        match tls_recv(c, s, buf, 1000) {
            Err(_) => { rejected = true; },
            Ok(_) => { rejected = false; },
        }
    }
    discard tls_shutdown_send(c, s, 100);
    discard s.close();
    discard c.close();
    rejected
}

pub fn main() with Foreign[Tls], Net, Suspend, Spawn, Clock {
    let ca = arg(0);
    let srv_cert = arg(1);
    let srv_key = arg(2);
    let cli_ok_cert = arg(3);
    let cli_ok_key = arg(4);
    let cli_bad_cert = arg(5);
    let cli_bad_key = arg(6);
    let p_tls = match parse_int(arg(7)) { Ok(p) => p, Err(_) => { exit(1); 0 } };
    let p_mtls = match parse_int(arg(8)) { Ok(p) => p, Err(_) => { exit(2); 0 } };

    // 1) TLS 1.3 + ALPN "h2" server + SSE delegation + non-"h2" ALPN reject
    let ctx_tls = match tls_ctx_server_opts(srv_cert, srv_key, TlsProfile::ManyIdle, false) {
        Ok(id) => { discard tls_ctx_set_alpn_h2(id, true); id },
        Err(_) => { exit(3); -1 },
    };
    let cfg_tls = h2_server_cfg_default(H2TransportMode::TlsAlpnH2);
    let srv1 = match h2_server_new(cfg_tls, ctx_tls, acl_tab_new()) { Ok(s) => s, Err(_) => { exit(4); return {}; } };
    let drain1 = h2_server_drain_ch(srv1);
    let req_ch1: Channel[H2StreamReq] = channel(32, Block);
    let rdy1: Channel[Int] = channel(1, Block);
    let done1: Channel[Int] = channel(1, Block);
    let sse_out: Channel[Int] = channel(4, Block);
    discard spawn srv_worker(req_ch1.clone(), sse_out.clone());
    discard spawn srv_runner(srv1, p_tls, req_ch1.clone(), rdy1, done1);
    discard recv(rdy1);

    let cli_h2 = match tls_ctx_client_opts(ca, TlsProfile::HighThroughput) {
        Ok(id) => { discard tls_ctx_set_alpn_h2(id, true); id },
        Err(_) => { exit(5); -1 },
    };
    let cli_h1 = match tls_ctx_client_opts(ca, TlsProfile::HighThroughput) {
        Ok(id) => { discard tls_ctx_set_alpn_h2(id, false); id },
        Err(_) => { exit(6); -1 },
    };

    if h2_client_roundtrip(p_tls, cli_h2, "localhost", false) != 0 { exit(7); }
    if h2_client_roundtrip(p_tls, cli_h2, "localhost", true) != 0 { exit(8); }
    if recv(sse_out) != 1 { exit(9); }
    if !h2_client_expect_reject(p_tls, cli_h1, "localhost") { exit(10); }
    print("tls_alpn_and_sse ok");

    // 2) mTLS SPIFFE SAN server: authorized URI passes, rogue URI rejected
    let ctx_mtls = match tls_ctx_server_mtls_opts(srv_cert, srv_key, ca, TlsProfile::HighThroughput, false) {
        Ok(id) => { discard tls_ctx_set_alpn_h2(id, true); id },
        Err(_) => { exit(11); -1 },
    };
    var acl = acl_tab_new();
    if !h2_server_acl_allow_spiffe(acl, bytes_from_str("spiffe://caiman.mesh/ns/prod/sa/gateway"), 1) { exit(12); }
    let cfg_mtls = h2_server_cfg_default(H2TransportMode::MtlsSpiffe);
    let srv2 = match h2_server_new(cfg_mtls, ctx_mtls, acl) { Ok(s) => s, Err(_) => { exit(13); return {}; } };
    let drain2 = h2_server_drain_ch(srv2);
    let req_ch2: Channel[H2StreamReq] = channel(32, Block);
    let rdy2: Channel[Int] = channel(1, Block);
    let done2: Channel[Int] = channel(1, Block);
    discard spawn srv_worker(req_ch2.clone(), sse_out.clone());
    discard spawn srv_runner(srv2, p_mtls, req_ch2.clone(), rdy2, done2);
    discard recv(rdy2);

    let cli_ok = match tls_ctx_client_mtls(ca, cli_ok_cert, cli_ok_key) {
        Ok(id) => { discard tls_ctx_set_alpn_h2(id, true); id },
        Err(_) => { exit(14); -1 },
    };
    let cli_bad = match tls_ctx_client_mtls(ca, cli_bad_cert, cli_bad_key) {
        Ok(id) => { discard tls_ctx_set_alpn_h2(id, true); id },
        Err(_) => { exit(15); -1 },
    };
    if h2_client_roundtrip(p_mtls, cli_ok, "localhost", false) != 0 { exit(16); }
    if !h2_client_expect_reject(p_mtls, cli_bad, "localhost") { exit(17); }
    print("mtls_spiffe ok");

    // Clean drain both servers + workers
    discard send(drain1, 1);
    discard send(drain2, 1);
    discard recv(done1);
    discard recv(done2);
    let rx0a = h2_stream_rx_new(0, 1, 65535);
    let tx0a = h2_stream_tx_new(0, channel(1, Fail));
    let stop_req = H2StreamReq {
        stream_id: 0, headers_vb: bytes_new(0),
        rx: rx0a, tx: tx0a,
        is_sse: false, peer_spiffe_id: bytes_new(0),
    };
    let rx0b = h2_stream_rx_new(0, 1, 65535);
    let tx0b = h2_stream_tx_new(0, channel(1, Fail));
    let stop_req2 = H2StreamReq {
        stream_id: 0, headers_vb: bytes_new(0),
        rx: rx0b, tx: tx0b,
        is_sse: false, peer_spiffe_id: bytes_new(0),
    };
    discard send(req_ch1, stop_req);
    discard send(req_ch2, stop_req2);
    if tls_sessions_live() != 0 { exit(18); }
    print("tls_sessions_live", tls_sessions_live());
}
"#;

    let ca_s = ca.to_string_lossy().into_owned();
    let sc_s = srv_cert.to_string_lossy().into_owned();
    let sk_s = srv_key.to_string_lossy().into_owned();
    let okc_s = cli_ok_cert.to_string_lossy().into_owned();
    let okk_s = cli_ok_key.to_string_lossy().into_owned();
    let badc_s = cli_bad_cert.to_string_lossy().into_owned();
    let badk_s = cli_bad_key.to_string_lossy().into_owned();

    for sanitize in [false, true] {
        let out = run_c_prog(
            "t3_tls_mtls_sse",
            prog,
            sanitize,
            &[&ca_s, &sc_s, &sk_s, &okc_s, &okk_s, &badc_s, &badk_s, &p_tls, &p_mtls],
            120,
        );
        let so = text(&out.stdout);
        assert!(so.contains("tls_alpn_and_sse ok"), "{}", report(&out));
        assert!(so.contains("mtls_spiffe ok"), "{}", report(&out));
        assert!(so.contains("tls_sessions_live 0"), "{}", report(&out));
    }
}

#[test]
fn t4_cleartext_mesh_write_parts_flow_control_stall_evict_and_2phase_drain_o2_and_san() {
    let certs = ensure_certs();
    let ca = certs.join("ca.pem");
    let srv_cert = certs.join("srv.pem");
    let srv_key = certs.join("srv.key");

    let ports = free_ports(2);
    let p_h2c = ports[0].to_string();
    let p_drain = ports[1].to_string();

    let prog = r#"
import std.data;
import std.io;
import std.acl;
import std.tls.tls;
import std.h2.frame;
import std.h2.fsm;
import std.h2.hpack;
import std.h2_server.stream_io;
import std.h2_server.conn_driver;
import std.h2_server.h2_server;

fn tcp_write_all(c: borrow Conn, b: borrow Bytes): Bool with Net, Suspend, Clock {
    var off = 0;
    let n = bytes_len(b);
    while off < n {
        net_deadline(2000);
        let wr = tcp_write(c, b, off, n - off);
        net_deadline(0);
        match wr { Ok(w) => { if w <= 0 { return false; } off = off + w; }, Err(_) => { return false; } }
    }
    true
}

fn h2c_worker(req_ch: Channel[H2StreamReq], inflight_ready: Channel[Int], allow_finish: Channel[Int]) with Suspend {
    var enc = hpack_table_new(0, 8192);
    while true {
        let req = recv(req_ch);
        if req.stream_id <= 0 { break; }
        let path_b = match h2_req_header(req.headers_vb, ":path") { Some(v) => v, None => bytes_new(0) };
        if bytes_eq_str(path_b, "/slow") {
            discard send(inflight_ready, req.stream_id);
            discard recv(allow_finish);
        }
        var body = bytes_with_cap(64);
        while true {
            match h2_stream_rx_try_recv(req.rx) {
                Some(c) => { bytes_push_copy(body, c, 0, bytes_len(c)); },
                None => { break; },
            }
        }
        var ns = vb_new(64); var vs = vb_new(64);
        discard vb_push(ns, bytes_from_str(":status")); discard vb_push(vs, bytes_from_str("200"));
        var hblk = bytes_with_cap(32);
        discard hpack_encode_headers(enc, ns, vs, hblk);
        var rep = bytes_with_cap(128);
        discard h2_send_response_parts(req.stream_id, hblk, body, true, rep);
        discard h2_stream_tx_push_wire(req.tx, rep);
    }
}

fn srv_runner(srv: H2Server, port: Int, req_ch: Channel[H2StreamReq], ready_ch: Channel[Int], stats_ch: Channel[H2DrainStats]) with Foreign[Tls], Net, Suspend, Spawn, Clock {
    let r = h2_server_listen_and_serve(srv, port, req_ch, ready_ch);
    h2_server_close(srv);
    match r {
        Ok(st) => { discard send(stats_ch, st); },
        Err(_) => { discard send(stats_ch, H2DrainStats { active_at_start: -1, phase1_ping_rtt_ms: 0, phase2_last_peer_sid: 0, completed_cleanly: false }); },
    }
}

fn check_flow_control_and_stall(): Bool with Suspend {
    let cfg = h2_server_cfg_default(H2TransportMode::CleartextTrustedMesh);
    var conn = match h2_conn_driver_new(cfg, 1000) { Ok(c) => c, Err(_) => { return false; } };
    var enc = hpack_table_new(0, 8192);
    var ns = vb_new(64); var vs = vb_new(64);
    discard vb_push(ns, bytes_from_str(":method")); discard vb_push(vs, bytes_from_str("POST"));
    discard vb_push(ns, bytes_from_str(":scheme")); discard vb_push(vs, bytes_from_str("http"));
    discard vb_push(ns, bytes_from_str(":path")); discard vb_push(vs, bytes_from_str("/upload"));
    var hb = bytes_with_cap(64);
    discard hpack_encode_headers(enc, ns, vs, hb);

    var w1 = bytes_with_cap(66000);
    discard h2_encode_preface(w1);
    discard h2_encode_frame(w1, H2_HEADERS, H2_FLAG_END_HEADERS, 1, hb);
    // Send 4 DATA frames totaling exactly 65,535 bytes without draining -> NO WINDOW_UPDATE emitted!
    var c16 = bytes_new(16384);
    var c15 = bytes_new(16383);
    discard h2_encode_frame(w1, H2_DATA, 0, 1, c16);
    discard h2_encode_frame(w1, H2_DATA, 0, 1, c16);
    discard h2_encode_frame(w1, H2_DATA, 0, 1, c16);
    discard h2_encode_frame(w1, H2_DATA, 0, 1, c15);

    var out = bytes_with_cap(256);
    var reqs = vb_new(64);
    if !(h2_conn_step_wire_chunk(conn, w1, 1000, out, reqs) is Ok(_)) { return false; }
    // Initial stream-0 WINDOW_UPDATE upgraded conn window by 983,041 -> conn recv win == 1_048_576 - 65535
    if h2_conn_recv_win(conn, 0) != 1048576 - 65535 { return false; }
    if h2_conn_recv_win(conn, 1) != 0 { return false; }

    // 1 extra byte before consumer drain MUST fail with FlowControlError
    var w_over = bytes_with_cap(32);
    discard h2_encode_frame(w_over, H2_DATA, 0, 1, bytes_from_str("x"));
    if !(h2_conn_step_wire_chunk(conn, w_over, 1001, out, reqs) is Err(FlowControlError)) { return false; }

    // Re-create clean conn and verify thresholded WINDOW_UPDATE triggers strictly at >= 65535/2 = 32767
    var conn2 = match h2_conn_driver_new(cfg, 1000) { Ok(c) => c, Err(_) => { return false; } };
    var out2 = bytes_with_cap(256); var reqs2 = vb_new(64);
    if !(h2_conn_step_wire_chunk(conn2, w1, 1000, out2, reqs2) is Ok(_)) { return false; }
    let req = match h2_conn_take_req(conn2, channel(1, Fail)) { Some(r) => r, None => { return false; } };
    bytes_clear(out2);
    // Pull 1st 16,384 B (< 32,767): NO WINDOW_UPDATE yet
    if h2_stream_rx_recv_and_credit(req.rx, conn2, out2) is None { return false; }
    if bytes_len(out2) != 0 { return false; }
    // Pull 2nd 16,384 B (total 32,768 >= 32,767): WINDOW_UPDATE(1, 32768) emitted!
    if h2_stream_rx_recv_and_credit(req.rx, conn2, out2) is None { return false; }
    let wu = match h2_frame_decode(out2, 0, H2_DEFAULT_MAX_FRAME_SIZE) { Ok(h) => h, Err(_) => { return false; } };
    if wu.frame_type != H2_WINDOW_UPDATE || wu.stream_id != 1 || bytes_get_be(out2, 9, 4) != 32768 { return false; }

    // Stalled outbound send_window == 0 past 15,000 ms evicted with RST_STREAM(FLOW_CONTROL_ERROR = 3)
    if !(h2_conn_consume_send_window(conn2, 1, 65535, 2000) is Ok(0)) { return false; }
    bytes_clear(out2);
    if h2_conn_evict_stalled(conn2, 17000, out2) != 0 { return false; }
    if h2_conn_evict_stalled(conn2, 17001, out2) != 1 { return false; }
    let rst = match h2_frame_decode(out2, 0, H2_DEFAULT_MAX_FRAME_SIZE) { Ok(h) => h, Err(_) => { return false; } };
    if rst.frame_type != H2_RST_STREAM || rst.stream_id != 1 || bytes_get_be(out2, 9, 4) != H2_ERR_FLOW_CONTROL_ERROR { return false; }
    h2_conn_telemetry(conn2).stalled_evicted == 1 && h2_conn_telemetry(conn2).open_streams == 0
}

fn check_2phase_goaway_live(p_drain: Int, ca: Str, srv_cert: Str, srv_key: Str): Bool with Foreign[Tls], Net, Suspend, Spawn, Clock {
    let ctx = match tls_ctx_server_opts(srv_cert, srv_key, TlsProfile::HighThroughput, false) {
        Ok(id) => { discard tls_ctx_set_alpn_h2(id, true); id },
        Err(_) => { return false; },
    };
    let cfg = h2_server_cfg_default(H2TransportMode::TlsAlpnH2);
    let srv = match h2_server_new(cfg, ctx, acl_tab_new()) { Ok(s) => s, Err(_) => { return false; } };
    let drain_srv = h2_server_drain_ch(srv);
    let req_ch: Channel[H2StreamReq] = channel(16, Block);
    let rdy: Channel[Int] = channel(1, Block);
    let stats_ch: Channel[H2DrainStats] = channel(1, Block);
    let inf_rdy: Channel[Int] = channel(4, Block);
    let allow_fin: Channel[Int] = channel(4, Block);
    discard spawn h2c_worker(req_ch.clone(), inf_rdy.clone(), allow_fin.clone());
    discard spawn srv_runner(srv, p_drain, req_ch.clone(), rdy, stats_ch);
    discard recv(rdy);

    let cli_ctx = match tls_ctx_client(ca) {
        Ok(id) => { discard tls_ctx_set_alpn_h2(id, true); id },
        Err(_) => { return false; },
    };
    net_deadline(3000); let cr = tcp_connect_to("127.0.0.1", p_drain); net_deadline(0);
    let c = match cr { Ok(x) => x, Err(_) => { return false; } };
    let s = match tls_session_new(cli_ctx, "localhost") { Some(x) => x, None => { discard c.close(); return false; } };
    if tls_connect(c, s, 3000) is Err(_) { discard s.close(); discard c.close(); return false; }

    var enc = hpack_table_new(0, 8192);
    var ns = vb_new(64); var vs = vb_new(64);
    discard vb_push(ns, bytes_from_str(":method")); discard vb_push(vs, bytes_from_str("GET"));
    discard vb_push(ns, bytes_from_str(":scheme")); discard vb_push(vs, bytes_from_str("https"));
    discard vb_push(ns, bytes_from_str(":path")); discard vb_push(vs, bytes_from_str("/slow"));
    var hb = bytes_with_cap(64); discard hpack_encode_headers(enc, ns, vs, hb);

    var w = bytes_with_cap(256);
    discard h2_encode_preface(w);
    discard h2_encode_frame(w, H2_SETTINGS, 0, 0, bytes_new(0));
    discard h2_encode_frame(w, H2_HEADERS, H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, 1, hb);
    discard tls_send(c, s, w, 0, bytes_len(w), 3000);
    if recv(inf_rdy) != 1 {
        discard tls_shutdown_send(c, s, 100); discard s.close(); discard c.close();
        discard send(drain_srv, 1); discard recv(stats_ch);
        return false;
    }

    // Trigger drain while stream 1 is in flight -> server emits Phase 1 GOAWAY(2^31-1) + PING
    discard send(drain_srv, 1);
    var rx = bytes_with_cap(2048); var tmp = bytes_new(16384);
    var saw_phase1 = false; var saw_phase2 = false; var saw_refused = false; var saw_s1_done = false;
    var steps = 0;
    while (!saw_s1_done || !saw_refused) && steps < 80 {
        steps = steps + 1;
        match tls_recv(c, s, tmp, 100) { Ok(n) => { bytes_push_copy(rx, tmp, 0, n); }, _ => {} }
        var pos = 0;
        while pos + 9 <= bytes_len(rx) {
            let hdr = match h2_frame_decode_header(rx, pos, H2_MAX_FRAME_SIZE_CAP) { Ok(h) => h, Err(_) => { break; } };
            if pos + 9 + hdr.length > bytes_len(rx) { break; }
            if hdr.frame_type == H2_GOAWAY {
                let lsid = bytes_get_be(rx, pos + 9, 4) & H2_MAX_WINDOW;
                if lsid == H2_MAX_WINDOW { saw_phase1 = true; }
                else if lsid == 1 {
                    saw_phase2 = true;
                    // Send new stream 3 > last_peer_sid(1) -> must get REFUSED_STREAM
                    var w3 = bytes_with_cap(128);
                    discard h2_encode_frame(w3, H2_HEADERS, H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, 3, hb);
                    discard tls_send(c, s, w3, 0, bytes_len(w3), 2000);
                    discard send(allow_fin, 1);
                }
            } else if hdr.frame_type == H2_PING && (hdr.flags & H2_FLAG_ACK) == 0 {
                let op = bd_sub(rx, pos + 9, 8);
                var pack = bytes_with_cap(24); discard h2_encode_ping(pack, true, op);
                discard tls_send(c, s, pack, 0, bytes_len(pack), 2000);
            } else if hdr.frame_type == H2_RST_STREAM && hdr.stream_id == 3 {
                if bytes_get_be(rx, pos + 9, 4) == H2_ERR_REFUSED_STREAM { saw_refused = true; }
            } else if hdr.stream_id == 1 && (hdr.flags & H2_FLAG_END_STREAM) != 0 {
                saw_s1_done = true;
            }
            pos = pos + 9 + hdr.length;
        }
        if pos > 0 { io_compact(rx, pos); }
    }
    discard tls_shutdown_send(c, s, 200);
    discard s.close();
    discard c.close();
    let dstats = recv(stats_ch);
    let rx_stop = h2_stream_rx_new(0, 1, 65535);
    let tx_stop = h2_stream_tx_new(0, channel(1, Fail));
    let stop_req = H2StreamReq {
        stream_id: 0, headers_vb: bytes_new(0),
        rx: rx_stop, tx: tx_stop,
        is_sse: false, peer_spiffe_id: bytes_new(0),
    };
    discard send(req_ch, stop_req);
    saw_phase1 && saw_phase2 && saw_refused && saw_s1_done && dstats.completed_cleanly && dstats.phase2_last_peer_sid == 1
}

pub fn main() with Foreign[Tls], Net, Suspend, Spawn, Clock {
    let ca = arg(0); let srv_cert = arg(1); let srv_key = arg(2);
    let p_h2c = match parse_int(arg(3)) { Ok(p) => p, Err(_) => { exit(1); 0 } };
    let p_drain = match parse_int(arg(4)) { Ok(p) => p, Err(_) => { exit(2); 0 } };

    if !check_flow_control_and_stall() { exit(3); }
    print("flow_control_and_stall ok");

    // CleartextTrustedMesh live io_tcp_write_parts round-trip
    let cfg_c = h2_server_cfg_default(H2TransportMode::CleartextTrustedMesh);
    let srv_c = match h2_server_new(cfg_c, 0, acl_tab_new()) { Ok(s) => s, Err(_) => { exit(4); return {}; } };
    let drain_c = h2_server_drain_ch(srv_c);
    let req_c: Channel[H2StreamReq] = channel(16, Block);
    let rdy_c: Channel[Int] = channel(1, Block);
    let stats_c: Channel[H2DrainStats] = channel(1, Block);
    let dummy_a: Channel[Int] = channel(1, Block); let dummy_b: Channel[Int] = channel(1, Block);
    discard spawn h2c_worker(req_c.clone(), dummy_a, dummy_b);
    discard spawn srv_runner(srv_c, p_h2c, req_c.clone(), rdy_c, stats_c);
    discard recv(rdy_c);

    net_deadline(3000); let cc = match tcp_connect_to("127.0.0.1", p_h2c) { Ok(x) => x, Err(_) => { exit(5); return {}; } }; net_deadline(0);
    var enc = hpack_table_new(0, 8192);
    var ns = vb_new(64); var vs = vb_new(64);
    discard vb_push(ns, bytes_from_str(":method")); discard vb_push(vs, bytes_from_str("POST"));
    discard vb_push(ns, bytes_from_str(":scheme")); discard vb_push(vs, bytes_from_str("http"));
    discard vb_push(ns, bytes_from_str(":path")); discard vb_push(vs, bytes_from_str("/mesh"));
    var hb = bytes_with_cap(64); discard hpack_encode_headers(enc, ns, vs, hb);
    var w = bytes_with_cap(256);
    discard h2_encode_preface(w);
    discard h2_encode_frame(w, H2_SETTINGS, 0, 0, bytes_new(0));
    discard h2_encode_frame(w, H2_HEADERS, H2_FLAG_END_HEADERS, 1, hb);
    discard h2_encode_frame(w, H2_DATA, H2_FLAG_END_STREAM, 1, bytes_from_str("mesh_ok"));
    if !tcp_write_all(cc, w) { exit(6); }
    var rx = bytes_with_cap(1024); var tmp = bytes_new(4096); var got_mesh = false; var st = 0;
    while !got_mesh && st < 40 {
        st = st + 1;
        net_deadline(100); let rr = tcp_read(cc, tmp, 0, 4096); net_deadline(0);
        match rr { Ok(n) => { if n > 0 { bytes_push_copy(rx, tmp, 0, n); } }, _ => {} }
        if bd_find(rx, bytes_from_str("mesh_ok"), 0) >= 0 { got_mesh = true; }
    }
    discard cc.close();
    if !got_mesh { exit(7); }
    discard send(drain_c, 1);
    discard recv(stats_c);
    let rx_c_stop = h2_stream_rx_new(0, 1, 65535);
    let tx_c_stop = h2_stream_tx_new(0, channel(1, Fail));
    let stop_c = H2StreamReq {
        stream_id: 0, headers_vb: bytes_new(0),
        rx: rx_c_stop, tx: tx_c_stop,
        is_sse: false, peer_spiffe_id: bytes_new(0),
    };
    discard send(req_c, stop_c);
    print("cleartext_mesh ok");

    if !check_2phase_goaway_live(p_drain, ca, srv_cert, srv_key) { exit(8); }
    print("two_phase_goaway_drain ok");
    if tls_sessions_live() != 0 { exit(9); }
    print("tls_sessions_live", tls_sessions_live());
}
"#;

    let ca_s = ca.to_string_lossy().into_owned();
    let sc_s = srv_cert.to_string_lossy().into_owned();
    let sk_s = srv_key.to_string_lossy().into_owned();

    for sanitize in [false, true] {
        let out = run_c_prog("t4_h2c_flow_drain", prog, sanitize, &[&ca_s, &sc_s, &sk_s, &p_h2c, &p_drain], 120);
        let so = text(&out.stdout);
        assert!(so.contains("flow_control_and_stall ok"), "{}", report(&out));
        assert!(so.contains("cleartext_mesh ok"), "{}", report(&out));
        assert!(so.contains("two_phase_goaway_drain ok"), "{}", report(&out));
        assert!(so.contains("tls_sessions_live 0"), "{}", report(&out));
    }
}

#[test]
fn t5_stop_fanout_sequential_connections_and_drain_budget_expiry_o2_and_san() {
    let certs = ensure_certs();
    let ca = certs.join("ca.pem");
    let srv_cert = certs.join("srv.pem");
    let srv_key = certs.join("srv.key");

    let ports = free_ports(2);
    let p_seq = ports[0].to_string();
    let p_exp = ports[1].to_string();

    let prog = r#"
import std.data;
import std.io;
import std.acl;
import std.tls.tls;
import std.h2.frame;
import std.h2.fsm;
import std.h2.hpack;
import std.h2_server.stream_io;
import std.h2_server.conn_driver;
import std.h2_server.h2_server;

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

fn worker_seq(req_ch: Channel[H2StreamReq], inf_rdy: Channel[Int], allow_fin: Channel[Int]) with Suspend {
    var enc = hpack_table_new(0, 8192);
    while true {
        let req = recv(req_ch);
        if req.stream_id <= 0 { break; }
        let path_b = match h2_req_header(req.headers_vb, ":path") { Some(v) => v, None => bytes_new(0) };
        if bytes_eq_str(path_b, "/slow") {
            discard send(inf_rdy, req.stream_id);
            discard recv(allow_fin);
        }
        var body = bytes_with_cap(64);
        while true {
            match h2_stream_rx_try_recv(req.rx) {
                Some(c) => { bytes_push_copy(body, c, 0, bytes_len(c)); },
                None => { break; },
            }
        }
        var ns = vb_new(64); var vs = vb_new(64);
        discard vb_push(ns, bytes_from_str(":status")); discard vb_push(vs, bytes_from_str("200"));
        var hblk = bytes_with_cap(32);
        discard hpack_encode_headers(enc, ns, vs, hblk);
        var rep = bytes_with_cap(128);
        discard h2_send_response_parts(req.stream_id, hblk, body, true, rep);
        discard h2_stream_tx_push_wire(req.tx, rep);
    }
}

fn srv_runner(srv: H2Server, port: Int, req_ch: Channel[H2StreamReq], ready_ch: Channel[Int], stats_ch: Channel[H2DrainStats]) with Foreign[Tls], Net, Suspend, Spawn, Clock {
    let r = h2_server_listen_and_serve(srv, port, req_ch, ready_ch);
    h2_server_close(srv);
    match r {
        Ok(st) => { discard send(stats_ch, st); },
        Err(_) => { discard send(stats_ch, H2DrainStats { active_at_start: -1, phase1_ping_rtt_ms: 0, phase2_last_peer_sid: 0, completed_cleanly: false }); },
    }
}

fn stop_worker(req_ch: Channel[H2StreamReq]) with Suspend {
    let rx0 = h2_stream_rx_new(0, 1, 65535);
    let tx0 = h2_stream_tx_new(0, channel(1, Fail));
    discard send(req_ch, H2StreamReq {
        stream_id: 0, headers_vb: bytes_new(0), rx: rx0, tx: tx0,
        is_sse: false, peer_spiffe_id: bytes_new(0),
    });
}

fn one_tls_rpc(port: Int, cli_ctx: Int): Bool with Foreign[Tls], Net, Suspend, Clock {
    net_deadline(3000); let cr = tcp_connect_to("127.0.0.1", port); net_deadline(0);
    let c = match cr { Ok(x) => x, Err(_) => { return false; } };
    let s = match tls_session_new(cli_ctx, "localhost") { Some(x) => x, None => { discard c.close(); return false; } };
    if tls_connect(c, s, 3000) is Err(_) { discard s.close(); discard c.close(); return false; }
    var enc = hpack_table_new(0, 4096);
    var ns = vb_new(64); var vs = vb_new(64);
    discard vb_push(ns, bytes_from_str(":method")); discard vb_push(vs, bytes_from_str("POST"));
    discard vb_push(ns, bytes_from_str(":scheme")); discard vb_push(vs, bytes_from_str("https"));
    discard vb_push(ns, bytes_from_str(":path")); discard vb_push(vs, bytes_from_str("/seq"));
    var hb = bytes_with_cap(64); discard hpack_encode_headers(enc, ns, vs, hb);
    var w = bytes_with_cap(256);
    discard h2_encode_preface(w);
    discard h2_encode_frame(w, H2_SETTINGS, 0, 0, bytes_new(0));
    discard h2_encode_frame(w, H2_HEADERS, H2_FLAG_END_HEADERS, 1, hb);
    discard h2_encode_frame(w, H2_DATA, H2_FLAG_END_STREAM, 1, bytes_from_str("seq_ok"));
    if !tls_write_all(c, s, w, 3000) { discard s.close(); discard c.close(); return false; }

    var rx = bytes_with_cap(1024); var tmp = bytes_new(4096);
    var got_end = false; var got_body = false; var steps = 0;
    while !got_end && steps < 40 {
        steps = steps + 1;
        match tls_recv(c, s, tmp, 200) { Ok(n) => { bytes_push_copy(rx, tmp, 0, n); }, Err(TlsError::Timeout) => {}, Err(_) => { break; } }
        var pos = 0;
        while pos + 9 <= bytes_len(rx) {
            let hdr = match h2_frame_decode_header(rx, pos, H2_MAX_FRAME_SIZE_CAP) { Ok(h) => h, Err(_) => { break; } };
            if pos + 9 + hdr.length > bytes_len(rx) { break; }
            if hdr.frame_type == H2_DATA && hdr.stream_id == 1 {
                if bytes_eq_str(bd_sub(rx, pos + 9, hdr.length), "seq_ok") { got_body = true; }
                if (hdr.flags & H2_FLAG_END_STREAM) != 0 { got_end = true; }
            }
            pos = pos + 9 + hdr.length;
        }
        if pos > 0 { io_compact(rx, pos); }
    }
    discard tls_shutdown_send(c, s, 200);
    discard s.close();
    discard c.close();
    got_end && got_body
}

fn check_24_sequential_conns(port: Int, ca: Str, srv_cert: Str, srv_key: Str): Bool with Foreign[Tls], Net, Suspend, Spawn, Clock {
    let ctx = match tls_ctx_server_opts(srv_cert, srv_key, TlsProfile::HighThroughput, false) {
        Ok(id) => { discard tls_ctx_set_alpn_h2(id, true); id },
        Err(_) => { return false; },
    };
    let c0 = h2_server_cfg_default(H2TransportMode::TlsAlpnH2);
    let cfg = H2ServerCfg {
        transport_mode: c0.transport_mode, max_conns: 4, max_global_streams: 128,
        max_concurrent_streams: 16, init_conn_window: 1048576, init_stream_window: 65535,
        max_frame_size: 16384, max_dyn_table_bytes: 4096, max_header_list_bytes: 16384,
        rapid_reset_capacity: 25, rapid_reset_refill_per_s: 25,
        stream_write_stall_ms: 15000, drain_budget_ms: 25000, io_timeout_ms: 5000,
        tls_profile: c0.tls_profile,
    };
    let srv = match h2_server_new(cfg, ctx, acl_tab_new()) { Ok(s) => s, Err(_) => { return false; } };
    let drain = h2_server_drain_ch(srv);
    let req_ch: Channel[H2StreamReq] = channel(16, Block);
    let rdy: Channel[Int] = channel(1, Block);
    let stats_ch: Channel[H2DrainStats] = channel(1, Block);
    let inf_rdy: Channel[Int] = channel(1, Block); let allow_fin: Channel[Int] = channel(1, Block);
    discard spawn worker_seq(req_ch.clone(), inf_rdy, allow_fin);
    discard spawn srv_runner(srv, port, req_ch.clone(), rdy, stats_ch);
    discard recv(rdy);

    let cli_ctx = match tls_ctx_client(ca) {
        Ok(id) => { discard tls_ctx_set_alpn_h2(id, true); id },
        Err(_) => { discard send(drain, 1); discard recv(stats_ch); stop_worker(req_ch); return false; },
    };
    var i = 0;
    while i < 24 {
        if !one_tls_rpc(port, cli_ctx) {
            discard send(drain, 1); discard recv(stats_ch); stop_worker(req_ch);
            return false;
        }
        i = i + 1;
    }
    discard send(drain, 1);
    let st = recv(stats_ch);
    stop_worker(req_ch);
    st.completed_cleanly
}

fn check_drain_budget_expiry(port: Int, ca: Str, srv_cert: Str, srv_key: Str): Bool with Foreign[Tls], Net, Suspend, Spawn, Clock {
    let ctx = match tls_ctx_server_opts(srv_cert, srv_key, TlsProfile::HighThroughput, false) {
        Ok(id) => { discard tls_ctx_set_alpn_h2(id, true); id },
        Err(_) => { return false; },
    };
    let c0 = h2_server_cfg_default(H2TransportMode::TlsAlpnH2);
    let cfg = H2ServerCfg {
        transport_mode: c0.transport_mode, max_conns: 8, max_global_streams: 128,
        max_concurrent_streams: 16, init_conn_window: 1048576, init_stream_window: 65535,
        max_frame_size: 16384, max_dyn_table_bytes: 4096, max_header_list_bytes: 16384,
        rapid_reset_capacity: 25, rapid_reset_refill_per_s: 25,
        stream_write_stall_ms: 15000, drain_budget_ms: 200, io_timeout_ms: 5000,
        tls_profile: c0.tls_profile,
    };
    let srv = match h2_server_new(cfg, ctx, acl_tab_new()) { Ok(s) => s, Err(_) => { return false; } };
    let drain = h2_server_drain_ch(srv);
    let req_ch: Channel[H2StreamReq] = channel(16, Block);
    let rdy: Channel[Int] = channel(1, Block);
    let stats_ch: Channel[H2DrainStats] = channel(1, Block);
    let inf_rdy: Channel[Int] = channel(4, Block); let allow_fin: Channel[Int] = channel(4, Block);
    discard spawn worker_seq(req_ch.clone(), inf_rdy.clone(), allow_fin.clone());
    discard spawn srv_runner(srv, port, req_ch.clone(), rdy, stats_ch);
    discard recv(rdy);

    let cli_ctx = match tls_ctx_client(ca) {
        Ok(id) => { discard tls_ctx_set_alpn_h2(id, true); id },
        Err(_) => { return false; },
    };
    net_deadline(3000); let cr = tcp_connect_to("127.0.0.1", port); net_deadline(0);
    let c = match cr { Ok(x) => x, Err(_) => { return false; } };
    let s = match tls_session_new(cli_ctx, "localhost") { Some(x) => x, None => { discard c.close(); return false; } };
    if tls_connect(c, s, 3000) is Err(_) { discard s.close(); discard c.close(); return false; }

    var enc = hpack_table_new(0, 4096);
    var ns = vb_new(64); var vs = vb_new(64);
    discard vb_push(ns, bytes_from_str(":method")); discard vb_push(vs, bytes_from_str("GET"));
    discard vb_push(ns, bytes_from_str(":scheme")); discard vb_push(vs, bytes_from_str("https"));
    discard vb_push(ns, bytes_from_str(":path")); discard vb_push(vs, bytes_from_str("/slow"));
    var hb = bytes_with_cap(64); discard hpack_encode_headers(enc, ns, vs, hb);
    var w = bytes_with_cap(256);
    discard h2_encode_preface(w);
    discard h2_encode_frame(w, H2_SETTINGS, 0, 0, bytes_new(0));
    discard h2_encode_frame(w, H2_HEADERS, H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, 1, hb);
    discard tls_write_all(c, s, w, 3000);
    if recv(inf_rdy) != 1 {
        discard s.close(); discard c.close();
        discard send(drain, 1); discard recv(stats_ch);
        discard send(allow_fin, 1); stop_worker(req_ch);
        return false;
    }

    // Trigger drain and ACK Phase 1 PING without allowing stream 1 to finish -> drain_budget_ms (200 ms) expires
    discard send(drain, 1);
    var rx = bytes_with_cap(2048); var tmp = bytes_new(4096);
    var saw_phase2 = false; var saw_cancel_rst = false; var steps = 0;
    while !saw_cancel_rst && steps < 60 {
        steps = steps + 1;
        match tls_recv(c, s, tmp, 80) { Ok(n) => { bytes_push_copy(rx, tmp, 0, n); }, _ => {} }
        var pos = 0;
        while pos + 9 <= bytes_len(rx) {
            let hdr = match h2_frame_decode_header(rx, pos, H2_MAX_FRAME_SIZE_CAP) { Ok(h) => h, Err(_) => { break; } };
            if pos + 9 + hdr.length > bytes_len(rx) { break; }
            if hdr.frame_type == H2_PING && (hdr.flags & H2_FLAG_ACK) == 0 {
                var pack = bytes_with_cap(24);
                discard h2_encode_ping(pack, true, bd_sub(rx, pos + 9, 8));
                discard tls_write_all(c, s, pack, 2000);
            } else if hdr.frame_type == H2_GOAWAY {
                let lsid = bytes_get_be(rx, pos + 9, 4) & H2_MAX_WINDOW;
                if lsid == 1 { saw_phase2 = true; }
            } else if hdr.frame_type == H2_RST_STREAM && hdr.stream_id == 1 {
                if bytes_get_be(rx, pos + 9, 4) == H2_ERR_CANCEL { saw_cancel_rst = true; }
            }
            pos = pos + 9 + hdr.length;
        }
        if pos > 0 { io_compact(rx, pos); }
    }
    discard tls_shutdown_send(c, s, 200);
    discard s.close();
    discard c.close();
    let dstats = recv(stats_ch);
    discard send(allow_fin, 1);
    stop_worker(req_ch);
    saw_phase2 && saw_cancel_rst && dstats.active_at_start == 1 && !dstats.completed_cleanly
}

pub fn main() with Foreign[Tls], Net, Suspend, Spawn, Clock {
    let ca = arg(0); let srv_cert = arg(1); let srv_key = arg(2);
    let p_seq = match parse_int(arg(3)) { Ok(p) => p, Err(_) => { exit(1); 0 } };
    let p_exp = match parse_int(arg(4)) { Ok(p) => p, Err(_) => { exit(2); 0 } };

    if !check_24_sequential_conns(p_seq, ca, srv_cert, srv_key) { exit(3); }
    print("seq_24_conns ok");
    if !check_drain_budget_expiry(p_exp, ca, srv_cert, srv_key) { exit(4); }
    print("drain_budget_expiry ok");
    if tls_sessions_live() != 0 { exit(5); }
    print("tls_sessions_live", tls_sessions_live());
}
"#;

    let ca_s = ca.to_string_lossy().into_owned();
    let sc_s = srv_cert.to_string_lossy().into_owned();
    let sk_s = srv_key.to_string_lossy().into_owned();

    for sanitize in [false, true] {
        let out = run_c_prog("t5_fanout_and_drain_budget", prog, sanitize, &[&ca_s, &sc_s, &sk_s, &p_seq, &p_exp], 120);
        let so = text(&out.stdout);
        assert!(so.contains("seq_24_conns ok"), "{}", report(&out));
        assert!(so.contains("drain_budget_expiry ok"), "{}", report(&out));
        assert!(so.contains("tls_sessions_live 0"), "{}", report(&out));
    }
}

#[test]
fn t6_pn3_live_rapid_reset_storm_o2_and_san() {
    // 1 server port + 3 idle delay ports (one per sibling worker riverflow)
    let ports = free_ports(4);
    let p_srv = ports[0].to_string();
    let w_ports: Vec<String> = ports[1..].iter().map(|p| p.to_string()).collect();

    let prog = r#"
import std.data;
import std.io;
import std.acl;
import std.tls.tls;
import std.h2.frame;
import std.h2.fsm;
import std.h2.hpack;
import std.h2_server.stream_io;
import std.h2_server.conn_driver;
import std.h2_server.h2_server;

fn tcp_write_all(c: borrow Conn, b: borrow Bytes): Bool with Net, Suspend, Clock {
    var off = 0;
    let n = bytes_len(b);
    while off < n {
        net_deadline(2000);
        let wr = tcp_write(c, b, off, n - off);
        net_deadline(0);
        match wr { Ok(w) => { if w <= 0 { return false; } off = off + w; }, Err(_) => { return false; } }
    }
    true
}

fn srv_worker(req_ch: Channel[H2StreamReq], idle_port: Int, atk_hits: Channel[Int], done_ch: Channel[Int]) with Net, Suspend, Clock {
    let idle_l = match tcp_listen(idle_port) { Ok(l) => l, Err(_) => { discard send(done_ch, -1); return {}; } };
    var enc = hpack_table_new(0, 8192);
    while true {
        let req = recv(req_ch);
        if req.stream_id <= 0 { break; }
        let path_b = match h2_req_header(req.headers_vb, ":path") { Some(v) => v, None => bytes_new(0) };
        if bytes_eq_str(path_b, "/atk") {
            discard send(atk_hits, 1);
        } else if bytes_eq_str(path_b, "/ok") {
            net_deadline(40);
            match tcp_accept(idle_l) { Ok(ac) => { discard ac.close(); }, Err(_) => {} }
            net_deadline(0);
        }
        var body = bytes_with_cap(32);
        while true {
            match h2_stream_rx_try_recv(req.rx) {
                Some(c) => { bytes_push_copy(body, c, 0, bytes_len(c)); },
                None => { break; },
            }
        }
        var ns = vb_new(64); var vs = vb_new(64);
        discard vb_push(ns, bytes_from_str(":status")); discard vb_push(vs, bytes_from_str("200"));
        var hblk = bytes_with_cap(32);
        discard hpack_encode_headers(enc, ns, vs, hblk);
        var rep = bytes_with_cap(128);
        discard h2_send_response_parts(req.stream_id, hblk, body, true, rep);
        discard h2_stream_tx_push_wire(req.tx, rep);
    }
    discard idle_l.close();
    discard send(done_ch, 1);
}

fn srv_runner(srv: H2Server, port: Int, req_ch: Channel[H2StreamReq], ready_ch: Channel[Int], stats_ch: Channel[H2DrainStats]) with Foreign[Tls], Net, Suspend, Spawn, Clock {
    let r = h2_server_listen_and_serve(srv, port, req_ch, ready_ch);
    h2_server_close(srv);
    match r {
        Ok(st) => { discard send(stats_ch, st); },
        Err(_) => { discard send(stats_ch, H2DrainStats { active_at_start: -1, phase1_ping_rtt_ms: 0, phase2_last_peer_sid: 0, completed_cleanly: false }); },
    }
}

fn mk_h2_hdr(path: Str): Bytes {
    var enc = hpack_table_new(0, 4096);
    var ns = vb_new(64); var vs = vb_new(64);
    discard vb_push(ns, bytes_from_str(":method")); discard vb_push(vs, bytes_from_str("POST"));
    discard vb_push(ns, bytes_from_str(":scheme")); discard vb_push(vs, bytes_from_str("https"));
    discard vb_push(ns, bytes_from_str(":path")); discard vb_push(vs, bytes_from_str(path));
    var hb = bytes_with_cap(64);
    discard hpack_encode_headers(enc, ns, vs, hb);
    hb
}

fn send_one_rpc(c: borrow Conn, sid: Int, hb: borrow Bytes, rx: var Bytes, tmp: var Bytes): Int with Net, Suspend, Clock {
    let t0 = monotonic_ms();
    var w = bytes_with_cap(128);
    discard h2_encode_frame(w, H2_HEADERS, H2_FLAG_END_HEADERS, sid, hb);
    discard h2_encode_frame(w, H2_DATA, H2_FLAG_END_STREAM, sid, bytes_from_str("ok"));
    if !tcp_write_all(c, w) { return -1; }
    var got_end = false; var got_body = false; var steps = 0;
    while !got_end && steps < 100 {
        steps = steps + 1;
        net_deadline(200); let rr = tcp_read(c, tmp, 0, 4096); net_deadline(0);
        match rr { Ok(n) => { if n > 0 { bytes_push_copy(rx, tmp, 0, n); } else { break; } }, Err(IoError::TimedOut) => {}, Err(_) => { break; } }
        var pos = 0;
        while pos + 9 <= bytes_len(rx) {
            let hdr = match h2_frame_decode_header(rx, pos, H2_MAX_FRAME_SIZE_CAP) { Ok(h) => h, Err(_) => { break; } };
            if pos + 9 + hdr.length > bytes_len(rx) { break; }
            if hdr.frame_type == H2_DATA && hdr.stream_id == sid {
                if bytes_eq_str(bd_sub(rx, pos + 9, hdr.length), "ok") { got_body = true; }
                if (hdr.flags & H2_FLAG_END_STREAM) != 0 { got_end = true; }
            }
            pos = pos + 9 + hdr.length;
        }
        if pos > 0 { io_compact(rx, pos); }
    }
    if !(got_end && got_body) { return -2; }
    monotonic_ms() - t0
}

fn sibling_worker(port: Int, n_rpcs: Int, hb_warm: Bytes, hb_ok: Bytes, ready_ch: Channel[Int], go_ch: Channel[Int], lat_ch: Channel[Int], done_ch: Channel[Int]) with Net, Suspend, Clock {
    net_deadline(3000); let cr = tcp_connect_to("127.0.0.1", port); net_deadline(0);
    let c = match cr { Ok(x) => x, Err(_) => { discard send(ready_ch, -1); discard send(done_ch, -1); return {}; } };
    var wp = bytes_with_cap(64);
    discard h2_encode_preface(wp);
    discard h2_encode_frame(wp, H2_SETTINGS, 0, 0, bytes_new(0));
    if !tcp_write_all(c, wp) { discard c.close(); discard send(ready_ch, -4); discard send(done_ch, -4); return {}; }
    var rx = bytes_with_cap(2048); var tmp = bytes_new(4096);
    if send_one_rpc(c, 1, hb_warm, rx, tmp) < 0 { discard c.close(); discard send(ready_ch, -5); discard send(done_ch, -5); return {}; }
    discard send(ready_ch, 1);
    discard recv(go_ch);

    var sid = 3;
    var i = 0;
    while i < n_rpcs {
        let dt = send_one_rpc(c, sid, hb_ok, rx, tmp);
        if dt < 0 { discard send(done_ch, -6); break; }
        discard send(lat_ch, dt);
        sid = sid + 2;
        i = i + 1;
    }
    discard c.close();
    discard send(done_ch, 0);
}

fn sort_and_p99(lat_ch: Channel[Int]): Int with Suspend {
    var lats: Vec[Int] = [];
    var i = 0;
    while i < 50 { vec_push(lats, recv(lat_ch)); i = i + 1; }
    var a = 0;
    while a < 50 {
        var b = a + 1;
        while b < 50 {
            if lats[b] < lats[a] { let t = lats[a]; lats[a] = lats[b]; lats[b] = t; }
            b = b + 1;
        }
        a = a + 1;
    }
    lats[48]
}

fn run_sibling_baseline(port: Int, hb_warm: borrow Bytes, hb_ok: borrow Bytes): Int with Net, Suspend, Spawn, Clock {
    let lat_ch: Channel[Int] = channel(64, Block);
    let done_ch: Channel[Int] = channel(8, Block);
    let rdy_ch: Channel[Int] = channel(8, Block);
    let go_ch: Channel[Int] = channel(8, Block);
    var k = 0;
    while k < 3 {
        let n_rpcs = if k == 0 { 16 } else { 17 };
        var hw = bytes_with_cap(bytes_len(hb_warm)); bytes_push_copy(hw, hb_warm, 0, bytes_len(hb_warm));
        var ho = bytes_with_cap(bytes_len(hb_ok)); bytes_push_copy(ho, hb_ok, 0, bytes_len(hb_ok));
        discard spawn sibling_worker(port, n_rpcs, hw, ho, rdy_ch.clone(), go_ch.clone(), lat_ch.clone(), done_ch.clone());
        k = k + 1;
    }
    k = 0;
    while k < 3 { if recv(rdy_ch) != 1 { return -1; } k = k + 1; }
    k = 0;
    while k < 3 { discard send(go_ch, 1); k = k + 1; }
    k = 0;
    while k < 3 { if recv(done_ch) != 0 { return -1; } k = k + 1; }
    sort_and_p99(lat_ch)
}

fn run_one_attacker(port: Int, hb_atk: borrow Bytes): Int with Net, Suspend, Clock {
    net_deadline(3000); let cr = tcp_connect_to("127.0.0.1", port); net_deadline(0);
    let c = match cr { Ok(x) => x, Err(_) => { return -1; } };

    var burst = bytes_with_cap(8192);
    discard h2_encode_preface(burst);
    discard h2_encode_frame(burst, H2_SETTINGS, 0, 0, bytes_new(0));
    var sid = 1;
    var j = 0;
    // 200 coalesced HEADERS+RST_STREAM pairs in one write (>= 10,000 resets/s burst)
    while j < 200 {
        discard h2_encode_frame(burst, H2_HEADERS, H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, sid, hb_atk);
        discard h2_encode_rst_stream(burst, sid, H2_ERR_CANCEL);
        sid = sid + 2;
        j = j + 1;
    }
    let t0 = monotonic_ms();
    if !tcp_write_all(c, burst) { discard c.close(); return -4; }

    var rx = bytes_with_cap(1024); var tmp = bytes_new(4096);
    var got_calm = false; var steps = 0;
    while !got_calm && steps < 40 {
        steps = steps + 1;
        net_deadline(50); let rr = tcp_read(c, tmp, 0, 4096); net_deadline(0);
        match rr { Ok(n) => { if n > 0 { bytes_push_copy(rx, tmp, 0, n); } else { break; } }, Err(IoError::TimedOut) => {}, Err(_) => { break; } }
        var pos = 0;
        while pos + 9 <= bytes_len(rx) {
            let hdr = match h2_frame_decode_header(rx, pos, H2_MAX_FRAME_SIZE_CAP) { Ok(h) => h, Err(_) => { break; } };
            if pos + 9 + hdr.length > bytes_len(rx) { break; }
            if hdr.frame_type == H2_GOAWAY && hdr.length >= 8 {
                if bytes_get_be(rx, pos + 13, 4) == H2_ERR_ENHANCE_YOUR_CALM { got_calm = true; }
            }
            pos = pos + 9 + hdr.length;
        }
        if pos > 0 { io_compact(rx, pos); }
    }
    let contain_ms = monotonic_ms() - t0;
    discard c.close();
    if !got_calm { return -5; }
    contain_ms
}

fn attacker_storm_task(port: Int, hb_atk: Bytes, stop_atk: Channel[Int], res_ch: Channel[Int]) with Net, Suspend, Clock {
    var max_contain = 0;
    var waves = 0;
    while try_recv(stop_atk) is None && waves < 3 {
        let dt = run_one_attacker(port, hb_atk);
        if dt < 0 { discard send(res_ch, dt); return {}; }
        if dt > max_contain { max_contain = dt; }
        waves = waves + 1;
    }
    discard send(res_ch, max_contain);
}

fn run_open_then_reset_attacker(port: Int, hb_open: borrow Bytes): Int with Net, Suspend, Clock {
    net_deadline(3000); let cr = tcp_connect_to("127.0.0.1", port); net_deadline(0);
    let c = match cr { Ok(x) => x, Err(_) => { return -1; } };
    var open_buf = bytes_with_cap(2048);
    discard h2_encode_preface(open_buf);
    discard h2_encode_frame(open_buf, H2_SETTINGS, 0, 0, bytes_new(0));
    var sid = 1;
    var j = 0;
    // Open 16 uncoalesced attacker streams (strictly <= 128), then flood RST_STREAMs
    while j < 16 {
        discard h2_encode_frame(open_buf, H2_HEADERS, H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, sid, hb_open);
        sid = sid + 2;
        j = j + 1;
    }
    if !tcp_write_all(c, open_buf) { discard c.close(); return -2; }

    var rst_buf = bytes_with_cap(4096);
    var rsid = 1;
    j = 0;
    while j < 16 {
        discard h2_encode_rst_stream(rst_buf, rsid, H2_ERR_CANCEL);
        rsid = rsid + 2;
        j = j + 1;
    }
    j = 0;
    while j < 40 {
        discard h2_encode_frame(rst_buf, H2_HEADERS, H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, sid, hb_open);
        discard h2_encode_rst_stream(rst_buf, sid, H2_ERR_CANCEL);
        sid = sid + 2;
        j = j + 1;
    }
    let t0 = monotonic_ms();
    if !tcp_write_all(c, rst_buf) { discard c.close(); return -3; }

    var rx = bytes_with_cap(1024); var tmp = bytes_new(4096);
    var got_calm = false; var steps = 0;
    while !got_calm && steps < 40 {
        steps = steps + 1;
        net_deadline(50); let rr = tcp_read(c, tmp, 0, 4096); net_deadline(0);
        match rr { Ok(n) => { if n > 0 { bytes_push_copy(rx, tmp, 0, n); } else { break; } }, Err(IoError::TimedOut) => {}, Err(_) => { break; } }
        var pos = 0;
        while pos + 9 <= bytes_len(rx) {
            let hdr = match h2_frame_decode_header(rx, pos, H2_MAX_FRAME_SIZE_CAP) { Ok(h) => h, Err(_) => { break; } };
            if pos + 9 + hdr.length > bytes_len(rx) { break; }
            if hdr.frame_type == H2_GOAWAY && hdr.length >= 8 {
                if bytes_get_be(rx, pos + 13, 4) == H2_ERR_ENHANCE_YOUR_CALM { got_calm = true; }
            }
            pos = pos + 9 + hdr.length;
        }
        if pos > 0 { io_compact(rx, pos); }
    }
    let dt = monotonic_ms() - t0;
    discard c.close();
    if !got_calm { return -4; }
    dt
}

pub fn main() with Foreign[Tls], Net, Suspend, Spawn, Clock {
    let p_srv = match parse_int(arg(0)) { Ok(p) => p, Err(_) => { exit(1); 0 } };
    let is_san = arg(4) == "san";
    let contain_bound = if is_san { 50 } else { 25 };
    let pct_bound = if is_san { 200 } else { 120 };

    let c0 = h2_server_cfg_default(H2TransportMode::CleartextTrustedMesh);
    let cfg = H2ServerCfg {
        transport_mode: c0.transport_mode, max_conns: 64, max_global_streams: 2048,
        max_concurrent_streams: 128, init_conn_window: 1048576, init_stream_window: 65535,
        max_frame_size: 16384, max_dyn_table_bytes: 4096, max_header_list_bytes: 16384,
        rapid_reset_capacity: 25, rapid_reset_refill_per_s: 25,
        stream_write_stall_ms: 15000, drain_budget_ms: 25000, io_timeout_ms: 5000,
        tls_profile: c0.tls_profile,
    };
    let srv = match h2_server_new(cfg, 0, acl_tab_new()) { Ok(s) => s, Err(_) => { exit(3); return {}; } };
    let drain = h2_server_drain_ch(srv);
    let req_ch: Channel[H2StreamReq] = channel(256, Block);
    let rdy: Channel[Int] = channel(1, Block);
    let stats_ch: Channel[H2DrainStats] = channel(1, Block);
    let atk_hits: Channel[Int] = channel(64, DropNewest);
    let w_done: Channel[Int] = channel(8, Block);
    var wi = 0;
    while wi < 3 {
        let wp = match parse_int(arg(1 + wi)) { Ok(p) => p, Err(_) => { exit(4); 0 } };
        discard spawn srv_worker(req_ch.clone(), wp, atk_hits.clone(), w_done.clone());
        wi = wi + 1;
    }
    discard spawn srv_runner(srv, p_srv, req_ch.clone(), rdy, stats_ch);
    discard recv(rdy);

    let hb_warm = mk_h2_hdr("/warm");
    let hb_ok = mk_h2_hdr("/ok");
    let hb_atk = mk_h2_hdr("/atk");

    // 1) Baseline p99 across 50 healthy sibling RPCs (3 concurrent connections: 16+17+17 = 50 RPCs)
    let base_p99 = run_sibling_baseline(p_srv, hb_warm, hb_ok);
    if base_p99 < 30 { exit(6); }

    // 2) Concurrent live P-N3 storm alongside 50 healthy sibling RPCs (pre-connect siblings so connect doesn't skew storm)
    let lat_ch: Channel[Int] = channel(64, Block);
    let done_ch: Channel[Int] = channel(8, Block);
    let rdy_ch: Channel[Int] = channel(8, Block);
    let go_ch: Channel[Int] = channel(8, Block);
    var k = 0;
    while k < 3 {
        let n_rpcs = if k == 0 { 16 } else { 17 };
        var hw = bytes_with_cap(bytes_len(hb_warm)); bytes_push_copy(hw, hb_warm, 0, bytes_len(hb_warm));
        var ho = bytes_with_cap(bytes_len(hb_ok)); bytes_push_copy(ho, hb_ok, 0, bytes_len(hb_ok));
        discard spawn sibling_worker(p_srv, n_rpcs, hw, ho, rdy_ch.clone(), go_ch.clone(), lat_ch.clone(), done_ch.clone());
        k = k + 1;
    }
    k = 0;
    while k < 3 { if recv(rdy_ch) != 1 { exit(7); } k = k + 1; }

    let stop_atk: Channel[Int] = channel(1, DropOldest);
    let atk_res: Channel[Int] = channel(1, Block);
    var hb_a2 = bytes_with_cap(bytes_len(hb_atk));
    bytes_push_copy(hb_a2, hb_atk, 0, bytes_len(hb_atk));
    discard spawn attacker_storm_task(p_srv, hb_a2, stop_atk.clone(), atk_res.clone());
    k = 0;
    while k < 3 { discard send(go_ch, 1); k = k + 1; }
    k = 0;
    while k < 3 { if recv(done_ch) != 0 { exit(7); } k = k + 1; }
    let storm_p99 = sort_and_p99(lat_ch);
    discard send(stop_atk, 1);
    let max_contain = recv(atk_res);

    if storm_p99 < 0 { exit(7); }
    if max_contain < 0 || max_contain >= contain_bound { exit(8); }
    if try_recv(atk_hits) is Some(_) { exit(9); }
    if storm_p99 > (base_p99 * pct_bound) / 100 { print("err_p99", base_p99, storm_p99, max_contain); exit(10); }

    // 3) Uncoalesced attacker stream bound check (active attacker streams <= 128, contained < contain_bound)
    let open_contain = run_open_then_reset_attacker(p_srv, hb_atk);
    if open_contain < 0 || open_contain >= contain_bound { exit(14); }
    var open_atk_cnt = 0;
    while try_recv(atk_hits) is Some(_) { open_atk_cnt = open_atk_cnt + 1; }
    if open_atk_cnt > 128 { exit(15); }

    discard send(drain, 1);
    let st = recv(stats_ch);
    if !st.completed_cleanly { exit(11); }
    wi = 0;
    while wi < 3 {
        let rx0 = h2_stream_rx_new(0, 1, 65535);
        let tx0 = h2_stream_tx_new(0, channel(1, Fail));
        discard send(req_ch, H2StreamReq {
            stream_id: 0, headers_vb: bytes_new(0), rx: rx0, tx: tx0,
            is_sse: false, peer_spiffe_id: bytes_new(0),
        });
        wi = wi + 1;
    }
    wi = 0;
    while wi < 3 { if recv(w_done) != 1 { exit(12); } wi = wi + 1; }
    if tls_sessions_live() != 0 { exit(13); }
    print("pn3_live_storm ok", base_p99, storm_p99, max_contain);
    print("tls_sessions_live", tls_sessions_live());
}
"#;

    for sanitize in [false, true] {
        let mode_arg = if sanitize { "san" } else { "o2" };
        let out = run_c_prog(
            "t6_pn3_live_storm",
            prog,
            sanitize,
            &[&p_srv, &w_ports[0], &w_ports[1], &w_ports[2], mode_arg],
            120,
        );
        let so = text(&out.stdout);
        assert!(so.contains("pn3_live_storm ok"), "{}", report(&out));
        assert!(so.contains("tls_sessions_live 0"), "{}", report(&out));
    }
}

#[test]
fn t7_protocol_violations_split_frames_and_drain_race() {
    let certs = ensure_certs();
    let ca = certs.join("ca.pem");
    let srv_cert = certs.join("srv.pem");
    let srv_key = certs.join("srv.key");

    let ports = free_ports(3);
    let p_tls = ports[0].to_string();
    let p_cap1 = ports[1].to_string();
    let p_cap2 = ports[2].to_string();

    let prog = r#"
import std.data;
import std.io;
import std.acl;
import std.tls.tls;
import std.h2.frame;
import std.h2.fsm;
import std.h2.hpack;
import std.h2_server.stream_io;
import std.h2_server.conn_driver;
import std.h2_server.h2_server;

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

fn tcp_write_all(c: borrow Conn, b: borrow Bytes): Bool with Net, Suspend, Clock {
    var off = 0; let n = bytes_len(b);
    while off < n {
        net_deadline(2000); let wr = tcp_write(c, b, off, n - off); net_deadline(0);
        match wr { Ok(w) => { if w <= 0 { return false; } off = off + w; }, Err(_) => { return false; } }
    }
    true
}

fn mk_hdrs(path: Str): Bytes {
    var enc = hpack_table_new(0, 4096);
    var ns = vb_new(64); var vs = vb_new(64);
    discard vb_push(ns, bytes_from_str(":method")); discard vb_push(vs, bytes_from_str("POST"));
    discard vb_push(ns, bytes_from_str(":scheme")); discard vb_push(vs, bytes_from_str("https"));
    discard vb_push(ns, bytes_from_str(":path")); discard vb_push(vs, bytes_from_str(path));
    var hb = bytes_with_cap(64);
    discard hpack_encode_headers(enc, ns, vs, hb);
    hb
}

fn has_goaway_code(wire: borrow Bytes, want_err: Int): Bool {
    var pos = 0; let total = bytes_len(wire);
    while pos + 9 <= total {
        let len = (widen(bytes_get(wire, pos)) << 16) | (widen(bytes_get(wire, pos + 1)) << 8) | widen(bytes_get(wire, pos + 2));
        let ft = widen(bytes_get(wire, pos + 3));
        if pos + 9 + len > total { break; }
        if ft == H2_GOAWAY && len >= 8 && bytes_get_be(wire, pos + 13, 4) == want_err { return true; }
        pos = pos + 9 + len;
    }
    false
}

fn has_rst_code(wire: borrow Bytes, want_sid: Int, want_err: Int): Bool {
    var pos = 0; let total = bytes_len(wire);
    while pos + 9 <= total {
        let len = (widen(bytes_get(wire, pos)) << 16) | (widen(bytes_get(wire, pos + 1)) << 8) | widen(bytes_get(wire, pos + 2));
        let ft = widen(bytes_get(wire, pos + 3));
        let sid = bytes_get_be(wire, pos + 5, 4) & H2_MAX_WINDOW;
        if pos + 9 + len > total { break; }
        if ft == H2_RST_STREAM && len == 4 && sid == want_sid && bytes_get_be(wire, pos + 9, 4) == want_err { return true; }
        pos = pos + 9 + len;
    }
    false
}

fn check_fsm_violations_and_splits(): Bool with Suspend {
    let c0 = h2_server_cfg_default(H2TransportMode::CleartextTrustedMesh);
    let cfg = H2ServerCfg {
        transport_mode: c0.transport_mode, max_conns: 8, max_global_streams: 64,
        max_concurrent_streams: 16, init_conn_window: 1048576, init_stream_window: 65535,
        max_frame_size: 16384, max_dyn_table_bytes: 4096, max_header_list_bytes: 16384,
        rapid_reset_capacity: 2, rapid_reset_refill_per_s: 0, stream_write_stall_ms: 15000,
        drain_budget_ms: 25000, io_timeout_ms: 5000, tls_profile: c0.tls_profile,
    };
    let hb = mk_hdrs("/ok");
    var ow = bytes_with_cap(256); var rq = vb_new(64);

    // 1. Bad preface / HTTP/1.1 downgrade
    var c1 = match h2_conn_driver_new(cfg, 1000) { Ok(c) => c, Err(_) => { return false; } };
    if !(h2_conn_step_wire_chunk(c1, bytes_from_str("GET / HTTP/1.1\r\n\r\n"), 1000, ow, rq) is Err(BadPreface)) { return false; }
    if !has_goaway_code(ow, H2_ERR_PROTOCOL_ERROR) { return false; }

    // 2. Odd stream ID regression (5 -> 3), even stream ID (2), post-close DATA
    var c2 = match h2_conn_driver_new(cfg, 1000) { Ok(c) => c, Err(_) => { return false; } };
    var w2 = bytes_with_cap(256);
    discard h2_encode_preface(w2); discard h2_encode_frame(w2, H2_SETTINGS, 0, 0, bytes_new(0));
    discard h2_encode_frame(w2, H2_HEADERS, H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, 5, hb);
    discard h2_encode_frame(w2, H2_HEADERS, H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, 3, hb);
    bytes_clear(ow); rq = vb_new(64);
    if !(h2_conn_step_wire_chunk(c2, w2, 1000, ow, rq) is Err(ProtocolError)) { return false; }

    var c3 = match h2_conn_driver_new(cfg, 1000) { Ok(c) => c, Err(_) => { return false; } };
    var w3 = bytes_with_cap(128);
    discard h2_encode_preface(w3); discard h2_encode_frame(w3, H2_SETTINGS, 0, 0, bytes_new(0));
    discard h2_encode_frame(w3, H2_HEADERS, H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, 2, hb);
    if !(h2_conn_step_wire_chunk(c3, w3, 1000, ow, rq) is Err(ProtocolError)) { return false; }

    var c4 = match h2_conn_driver_new(cfg, 1000) { Ok(c) => c, Err(_) => { return false; } };
    var w4 = bytes_with_cap(128);
    discard h2_encode_preface(w4); discard h2_encode_frame(w4, H2_SETTINGS, 0, 0, bytes_new(0));
    discard h2_encode_frame(w4, H2_HEADERS, H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, 1, hb);
    discard h2_encode_frame(w4, H2_DATA, 0, 1, bytes_from_str("x"));
    if !(h2_conn_step_wire_chunk(c4, w4, 1000, ow, rq) is Err(ProtocolError)) { return false; }

    // 3. Compressed >16 KiB decoded header list & HPACK dynamic table >4,096 B
    var c5 = match h2_conn_driver_new(cfg, 1000) { Ok(c) => c, Err(_) => { return false; } };
    var hbig = bytes_with_cap(2048); bytes_push_copy(hbig, hb, 0, bytes_len(hb));
    var k = 0; while k < 450 { bytes_push_be(hbig, 1, 0x0f); bytes_push_be(hbig, 1, 0x04); bytes_push_be(hbig, 1, 0x00); k = k + 1; }
    var w5 = bytes_with_cap(2048);
    discard h2_encode_preface(w5); discard h2_encode_frame(w5, H2_SETTINGS, 0, 0, bytes_new(0));
    discard h2_encode_frame(w5, H2_HEADERS, H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, 1, hbig);
    if !(h2_conn_step_wire_chunk(c5, w5, 1000, ow, rq) is Err(CompressionError)) { return false; }

    var c6 = match h2_conn_driver_new(cfg, 1000) { Ok(c) => c, Err(_) => { return false; } };
    var h_upd = bytes_with_cap(64); discard hpack_encode_int(h_upd, 5, 32, 4097); bytes_push_copy(h_upd, hb, 0, bytes_len(hb));
    var w6 = bytes_with_cap(128);
    discard h2_encode_preface(w6); discard h2_encode_frame(w6, H2_SETTINGS, 0, 0, bytes_new(0));
    discard h2_encode_frame(w6, H2_HEADERS, H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, 1, h_upd);
    if !(h2_conn_step_wire_chunk(c6, w6, 1000, ow, rq) is Err(CompressionError)) { return false; }

    // 4. 4B + 5B split frame header & <=50ms vs >50ms split RST_STREAM
    var cs = match h2_conn_driver_new(cfg, 1000) { Ok(c) => c, Err(_) => { return false; } };
    var f1 = bytes_with_cap(64); discard h2_encode_frame(f1, H2_HEADERS, H2_FLAG_END_HEADERS, 1, hb);
    var p1 = bytes_with_cap(128); discard h2_encode_preface(p1); discard h2_encode_frame(p1, H2_SETTINGS, 0, 0, bytes_new(0));
    bytes_push_copy(p1, f1, 0, 4);
    rq = vb_new(64);
    if !(h2_conn_step_wire_chunk(cs, p1, 1000, ow, rq) is Ok(_)) || vb_len(rq) != 0 { return false; }
    var rst1 = bytes_with_cap(16); discard h2_encode_rst_stream(rst1, 1, H2_ERR_CANCEL);
    var p2 = bytes_with_cap(128); bytes_push_copy(p2, f1, 4, bytes_len(f1) - 4); bytes_push_copy(p2, rst1, 0, 4);
    if !(h2_conn_step_wire_chunk(cs, p2, 1000, ow, rq) is Ok(_)) || vb_len(rq) != 1 { return false; }
    discard h2_conn_take_req(cs, channel(1, Fail));
    // Remainder arrives at +50ms (early -> 1,000 milli-tokens)
    if !(h2_conn_step_wire_chunk(cs, bd_sub(rst1, 4, 9), 1050, ow, rq) is Ok(_)) { return false; }
    // Open stream 3 at 1050, split RST_STREAM at 1101 (>50ms -> 250 milli-tokens), then stream 5 at 1152 (>50ms -> 250)
    var f3 = bytes_with_cap(64); discard h2_encode_frame(f3, H2_HEADERS, H2_FLAG_END_HEADERS, 3, hb);
    if !(h2_conn_step_wire_chunk(cs, f3, 1050, ow, rq) is Ok(_)) { return false; }
    discard h2_conn_take_req(cs, channel(1, Fail));
    var r3 = bytes_with_cap(16); discard h2_encode_rst_stream(r3, 3, H2_ERR_CANCEL);
    if !(h2_conn_step_wire_chunk(cs, bd_sub(r3, 0, 4), 1101, ow, rq) is Ok(_)) { return false; }
    if !(h2_conn_step_wire_chunk(cs, bd_sub(r3, 4, 9), 1101, ow, rq) is Ok(_)) { return false; }
    // 750 milli-tokens remain -> coalesced stream 5 (1,000) trips ENHANCE_YOUR_CALM!
    var f5 = bytes_with_cap(64); discard h2_encode_frame(f5, H2_HEADERS, H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, 5, hb);
    discard h2_encode_rst_stream(f5, 5, H2_ERR_CANCEL);
    bytes_clear(ow);
    if !(h2_conn_step_wire_chunk(cs, f5, 1101, ow, rq) is Err(RapidResetCalmed)) { return false; }
    if !has_goaway_code(ow, H2_ERR_ENHANCE_YOUR_CALM) { return false; }

    // 5. Exact 32,766 vs 32,767 WINDOW_UPDATE boundary
    var cw = match h2_conn_driver_new(c0, 1000) { Ok(c) => c, Err(_) => { return false; } };
    var ww = bytes_with_cap(34000);
    discard h2_encode_preface(ww); discard h2_encode_frame(ww, H2_SETTINGS, 0, 0, bytes_new(0));
    discard h2_encode_frame(ww, H2_HEADERS, H2_FLAG_END_HEADERS, 1, hb);
    discard h2_encode_frame(ww, H2_DATA, 0, 1, bytes_new(16384));
    discard h2_encode_frame(ww, H2_DATA, 0, 1, bytes_new(16382));
    discard h2_encode_frame(ww, H2_DATA, 0, 1, bytes_new(1));
    rq = vb_new(64);
    if !(h2_conn_step_wire_chunk(cw, ww, 1000, ow, rq) is Ok(_)) { return false; }
    let rwu = match h2_conn_take_req(cw, channel(1, Fail)) { Some(r) => r, None => { return false; } };
    bytes_clear(ow);
    discard h2_stream_rx_recv_and_credit(rwu.rx, cw, ow);
    discard h2_stream_rx_recv_and_credit(rwu.rx, cw, ow);
    if bytes_len(ow) != 0 { return false; }
    discard h2_stream_rx_recv_and_credit(rwu.rx, cw, ow);
    bytes_len(ow) > 0
}

fn srv_runner(srv: H2Server, port: Int, req_ch: Channel[H2StreamReq], ready_ch: Channel[Int], stats_ch: Channel[H2DrainStats]) with Foreign[Tls], Net, Suspend, Spawn, Clock {
    let r = h2_server_listen_and_serve(srv, port, req_ch, ready_ch);
    h2_server_close(srv);
    match r {
        Ok(st) => { discard send(stats_ch, st); },
        Err(_) => { discard send(stats_ch, H2DrainStats { active_at_start: -1, phase1_ping_rtt_ms: 0, phase2_last_peer_sid: 0, completed_cleanly: false }); },
    }
}

fn worker_loop(req_ch: Channel[H2StreamReq], hold_gate: Channel[Int], hold_release: Channel[Int]) with Suspend {
    var enc = hpack_table_new(0, 4096);
    while true {
        let req = recv(req_ch);
        if req.stream_id <= 0 { break; }
        let path_b = match h2_req_header(req.headers_vb, ":path") { Some(v) => v, None => bytes_new(0) };
        if bytes_eq_str(path_b, "/hold") {
            discard send(hold_gate, req.stream_id);
            discard recv(hold_release);
        }
        var ns = vb_new(64); var vs = vb_new(64);
        discard vb_push(ns, bytes_from_str(":status")); discard vb_push(vs, bytes_from_str("200"));
        var hblk = bytes_with_cap(32); discard hpack_encode_headers(enc, ns, vs, hblk);
        var rep = bytes_with_cap(128);
        discard h2_send_response_parts(req.stream_id, hblk, bytes_new(0), true, rep);
        discard h2_stream_tx_push_wire(req.tx, rep);
    }
}

fn stop_worker(req_ch: Channel[H2StreamReq]) with Suspend {
    let rx0 = h2_stream_rx_new(0, 1, 65535);
    let tx0 = h2_stream_tx_new(0, channel(1, Fail));
    discard send(req_ch, H2StreamReq {
        stream_id: 0, headers_vb: bytes_new(0), rx: rx0,
        tx: tx0, is_sse: false, peer_spiffe_id: bytes_new(0),
    });
}

fn check_live_tls_violations_and_drain_race(port: Int, ca: Str, srv_cert: Str, srv_key: Str): Bool with Foreign[Tls], Net, Suspend, Spawn, Clock {
    let ctx = match tls_ctx_server_opts(srv_cert, srv_key, TlsProfile::HighThroughput, false) {
        Ok(id) => { discard tls_ctx_set_alpn_h2(id, true); id }, Err(_) => { return false; },
    };
    let srv = match h2_server_new(h2_server_cfg_default(H2TransportMode::TlsAlpnH2), ctx, acl_tab_new()) { Ok(s) => s, Err(_) => { return false; } };
    let drain = h2_server_drain_ch(srv);
    let req_ch: Channel[H2StreamReq] = channel(32, Block);
    let rdy: Channel[Int] = channel(1, Block); let st_ch: Channel[H2DrainStats] = channel(1, Block);
    let hgate: Channel[Int] = channel(4, Block); let hrel: Channel[Int] = channel(4, Block);
    discard spawn worker_loop(req_ch.clone(), hgate.clone(), hrel.clone());
    discard spawn srv_runner(srv, port, req_ch.clone(), rdy, st_ch);
    discard recv(rdy);

    let cli_ctx = match tls_ctx_client(ca) { Ok(id) => { discard tls_ctx_set_alpn_h2(id, true); id }, Err(_) => { return false; } };
    net_deadline(2000); let c1 = match tcp_connect_to("127.0.0.1", port) { Ok(x) => x, Err(_) => { return false; } }; net_deadline(0);
    let s1 = match tls_session_new(cli_ctx, "localhost") { Some(x) => x, None => { discard c1.close(); return false; } };
    if tls_connect(c1, s1, 2000) is Err(_) { discard s1.close(); discard c1.close(); return false; }
    discard tls_write_all(c1, s1, bytes_from_str("GET / HTTP/1.1\r\nHost: localhost\r\n\r\n"), 2000);
    var rx1 = bytes_new(512);
    let saw_h1_goaway = match tls_recv(c1, s1, rx1, 500) { Ok(n) => has_goaway_code(bd_sub(rx1, 0, n), H2_ERR_PROTOCOL_ERROR), Err(_) => false };
    discard tls_shutdown_send(c1, s1, 100); discard s1.close(); discard c1.close();
    if !saw_h1_goaway { return false; }

    net_deadline(2000); let c3 = match tcp_connect_to("127.0.0.1", port) { Ok(x) => x, Err(_) => { return false; } }; net_deadline(0);
    let s3 = match tls_session_new(cli_ctx, "localhost") { Some(x) => x, None => { discard c3.close(); return false; } };
    if tls_connect(c3, s3, 2000) is Err(_) { discard s3.close(); discard c3.close(); return false; }
    var w3 = bytes_with_cap(256);
    discard h2_encode_preface(w3); discard h2_encode_frame(w3, H2_SETTINGS, 0, 0, bytes_new(0));
    discard h2_encode_frame(w3, H2_HEADERS, H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, 1, mk_hdrs("/hold"));
    discard tls_write_all(c3, s3, w3, 2000);
    if recv(hgate) != 1 { discard s3.close(); discard c3.close(); return false; }
    discard send(drain, 1);

    var rx3 = bytes_with_cap(2048); var tmp = bytes_new(4096);
    var saw_p1 = false; var saw_p2 = false; var saw_s1 = false; var saw_s3 = false; var saw_ref5 = false; var steps = 0;
    while (!saw_s1 || !saw_s3 || !saw_ref5) && steps < 80 {
        steps = steps + 1;
        match tls_recv(c3, s3, tmp, 80) { Ok(n) => { bytes_push_copy(rx3, tmp, 0, n); }, _ => {} }
        var pos = 0;
        while pos + 9 <= bytes_len(rx3) {
            let hdr = match h2_frame_decode_header(rx3, pos, H2_MAX_FRAME_SIZE_CAP) { Ok(h) => h, Err(_) => { break; } };
            if pos + 9 + hdr.length > bytes_len(rx3) { break; }
            if hdr.frame_type == H2_PING && (hdr.flags & H2_FLAG_ACK) == 0 {
                let op = bd_sub(rx3, pos + 9, 8);
                var ws3 = bytes_with_cap(128);
                discard h2_encode_frame(ws3, H2_HEADERS, H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, 3, mk_hdrs("/fast"));
                discard h2_encode_ping(ws3, true, op);
                discard tls_write_all(c3, s3, ws3, 2000);
            } else if hdr.frame_type == H2_GOAWAY {
                let lsid = bytes_get_be(rx3, pos + 9, 4) & H2_MAX_WINDOW;
                if lsid == H2_MAX_WINDOW { saw_p1 = true; }
                else if lsid == 3 {
                    saw_p2 = true;
                    var ws5 = bytes_with_cap(128);
                    discard h2_encode_frame(ws5, H2_HEADERS, H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, 5, mk_hdrs("/fast"));
                    discard tls_write_all(c3, s3, ws5, 2000);
                    discard send(hrel, 1);
                }
            } else if hdr.frame_type == H2_RST_STREAM && hdr.stream_id == 5 && bytes_get_be(rx3, pos + 9, 4) == H2_ERR_REFUSED_STREAM { saw_ref5 = true; }
            else if hdr.frame_type == H2_HEADERS && hdr.stream_id == 1 && (hdr.flags & H2_FLAG_END_STREAM) != 0 { saw_s1 = true; }
            else if hdr.frame_type == H2_HEADERS && hdr.stream_id == 3 && (hdr.flags & H2_FLAG_END_STREAM) != 0 { saw_s3 = true; }
            pos = pos + 9 + hdr.length;
        }
        if pos > 0 { io_compact(rx3, pos); }
    }
    discard tls_shutdown_send(c3, s3, 100); discard s3.close(); discard c3.close();
    let dstats = recv(st_ch);
    stop_worker(req_ch);
    saw_p1 && saw_p2 && saw_s1 && saw_s3 && saw_ref5 && dstats.completed_cleanly && dstats.phase2_last_peer_sid == 3
}

fn check_live_caps(p1: Int, p2: Int): Bool with Foreign[Tls], Net, Suspend, Spawn, Clock {
    let srv1 = match h2_server_new(h2_server_cfg_default(H2TransportMode::CleartextTrustedMesh), 0, acl_tab_new()) { Ok(s) => s, Err(_) => { return false; } };
    let d1 = h2_server_drain_ch(srv1); let rc1: Channel[H2StreamReq] = channel(256, Block);
    let rdy1: Channel[Int] = channel(1, Block); let st1: Channel[H2DrainStats] = channel(1, Block);
    discard spawn srv_runner(srv1, p1, rc1.clone(), rdy1, st1); discard recv(rdy1);
    net_deadline(2000); let c1 = match tcp_connect_to("127.0.0.1", p1) { Ok(x) => x, Err(_) => { return false; } }; net_deadline(0);
    let hb = mk_hdrs("/cap"); var w = bytes_with_cap(8192);
    discard h2_encode_preface(w); discard h2_encode_frame(w, H2_SETTINGS, 0, 0, bytes_new(0));
    var sid = 1; var i = 0; while i < 129 { discard h2_encode_frame(w, H2_HEADERS, H2_FLAG_END_HEADERS, sid, hb); sid = sid + 2; i = i + 1; }
    discard tcp_write_all(c1, w);
    var rx = bytes_with_cap(1024); var tmp = bytes_new(4096); var saw_ref257 = false; var steps = 0;
    while !saw_ref257 && steps < 40 {
        steps = steps + 1; net_deadline(50); let rr = tcp_read(c1, tmp, 0, 4096); net_deadline(0);
        match rr { Ok(n) => { if n > 0 { bytes_push_copy(rx, tmp, 0, n); } }, _ => {} }
        if has_rst_code(rx, 257, H2_ERR_REFUSED_STREAM) { saw_ref257 = true; }
    }
    var adm = 0; while try_recv(rc1) is Some(_) { adm = adm + 1; }
    discard c1.close(); discard send(d1, 1); discard recv(st1);
    if !saw_ref257 || adm != 128 { return false; }

    let c0 = h2_server_cfg_default(H2TransportMode::CleartextTrustedMesh);
    let cfg2 = H2ServerCfg {
        transport_mode: c0.transport_mode, max_conns: 8, max_global_streams: 2,
        max_concurrent_streams: 128, init_conn_window: 1048576, init_stream_window: 65535,
        max_frame_size: 16384, max_dyn_table_bytes: 4096, max_header_list_bytes: 16384,
        rapid_reset_capacity: 100, rapid_reset_refill_per_s: 50, stream_write_stall_ms: 15000,
        drain_budget_ms: 200, io_timeout_ms: 5000, tls_profile: c0.tls_profile,
    };
    let srv2 = match h2_server_new(cfg2, 0, acl_tab_new()) { Ok(s) => s, Err(_) => { return false; } };
    let d2 = h2_server_drain_ch(srv2); let rc2: Channel[H2StreamReq] = channel(16, Block);
    let rdy2: Channel[Int] = channel(1, Block); let st2: Channel[H2DrainStats] = channel(1, Block);
    discard spawn srv_runner(srv2, p2, rc2.clone(), rdy2, st2); discard recv(rdy2);
    net_deadline(2000); let ca = match tcp_connect_to("127.0.0.1", p2) { Ok(x) => x, Err(_) => { return false; } }; net_deadline(0);
    var wa = bytes_with_cap(512); discard h2_encode_preface(wa); discard h2_encode_frame(wa, H2_SETTINGS, 0, 0, bytes_new(0));
    discard h2_encode_frame(wa, H2_HEADERS, H2_FLAG_END_HEADERS, 1, hb);
    discard h2_encode_frame(wa, H2_HEADERS, H2_FLAG_END_HEADERS, 3, hb);
    discard tcp_write_all(ca, wa);
    discard recv(rc2); discard recv(rc2);
    net_deadline(2000); let cb = match tcp_connect_to("127.0.0.1", p2) { Ok(x) => x, Err(_) => { discard ca.close(); return false; } }; net_deadline(0);
    var wb = bytes_with_cap(256); discard h2_encode_preface(wb); discard h2_encode_frame(wb, H2_SETTINGS, 0, 0, bytes_new(0));
    discard h2_encode_frame(wb, H2_HEADERS, H2_FLAG_END_HEADERS, 1, hb);
    discard tcp_write_all(cb, wb);
    var rxb = bytes_with_cap(1024); var saw_gref = false; steps = 0;
    while !saw_gref && steps < 40 {
        steps = steps + 1; net_deadline(50); let rr = tcp_read(cb, tmp, 0, 4096); net_deadline(0);
        match rr { Ok(n) => { if n > 0 { bytes_push_copy(rxb, tmp, 0, n); } }, _ => {} }
        if has_rst_code(rxb, 1, H2_ERR_REFUSED_STREAM) { saw_gref = true; }
    }
    discard ca.close(); discard cb.close(); discard send(d2, 1); discard recv(st2);
    saw_gref
}

pub fn main() with Foreign[Tls], Net, Suspend, Spawn, Clock {
    let ca = arg(0); let srv_cert = arg(1); let srv_key = arg(2);
    let p_tls = match parse_int(arg(3)) { Ok(p) => p, Err(_) => { exit(1); 0 } };
    let p_c1 = match parse_int(arg(4)) { Ok(p) => p, Err(_) => { exit(2); 0 } };
    let p_c2 = match parse_int(arg(5)) { Ok(p) => p, Err(_) => { exit(3); 0 } };
    if !check_fsm_violations_and_splits() { exit(4); }
    if !check_live_tls_violations_and_drain_race(p_tls, ca, srv_cert, srv_key) { exit(5); }
    if !check_live_caps(p_c1, p_c2) { exit(6); }
    if tls_sessions_live() != 0 { exit(7); }
    print("violations_splits_caps_drain_race ok");
}
"#;

    let ca_s = ca.to_string_lossy().into_owned();
    let sc_s = srv_cert.to_string_lossy().into_owned();
    let sk_s = srv_key.to_string_lossy().into_owned();
    for sanitize in [false, true] {
        let out = run_c_prog("t7_violations_splits_drain", prog, sanitize, &[&ca_s, &sc_s, &sk_s, &p_tls, &p_cap1, &p_cap2], 120);
        assert!(text(&out.stdout).contains("violations_splits_caps_drain_race ok"), "{}", report(&out));
    }
}

#[test]
fn t8_slow_consumer_small_data_frames_no_hol_or_drain_deadlock() {
    let ports = free_ports(1);
    let p_srv = ports[0].to_string();

    let prog = r#"
import std.data;
import std.io;
import std.acl;
import std.tls.tls;
import std.h2.frame;
import std.h2.hpack;
import std.h2_server.stream_io;
import std.h2_server.h2_server;

fn tcp_write_all(c: borrow Conn, b: borrow Bytes): Bool with Net, Suspend, Clock {
    var off = 0; let n = bytes_len(b);
    while off < n {
        net_deadline(2000); let wr = tcp_write(c, b, off, n - off); net_deadline(0);
        match wr { Ok(w) => { if w <= 0 { return false; } off = off + w; }, Err(_) => { return false; } }
    }
    true
}

fn mk_hdrs(path: Str): Bytes {
    var enc = hpack_table_new(0, 4096);
    var ns = vb_new(64); var vs = vb_new(64);
    discard vb_push(ns, bytes_from_str(":method")); discard vb_push(vs, bytes_from_str("POST"));
    discard vb_push(ns, bytes_from_str(":scheme")); discard vb_push(vs, bytes_from_str("http"));
    discard vb_push(ns, bytes_from_str(":path")); discard vb_push(vs, bytes_from_str(path));
    var hb = bytes_with_cap(64);
    discard hpack_encode_headers(enc, ns, vs, hb);
    hb
}

fn srv_runner(srv: H2Server, port: Int, req_ch: Channel[H2StreamReq], ready_ch: Channel[Int], stats_ch: Channel[H2DrainStats]) with Foreign[Tls], Net, Suspend, Spawn, Clock {
    let r = h2_server_listen_and_serve(srv, port, req_ch, ready_ch);
    h2_server_close(srv);
    match r {
        Ok(st) => { discard send(stats_ch, st); },
        Err(_) => { discard send(stats_ch, H2DrainStats { active_at_start: -1, phase1_ping_rtt_ms: 0, phase2_last_peer_sid: 0, completed_cleanly: false }); },
    }
}

pub fn main() with Foreign[Tls], Net, Suspend, Spawn, Clock {
    let port = match parse_int(arg(0)) { Ok(p) => p, Err(_) => { exit(1); 0 } };
    let c0 = h2_server_cfg_default(H2TransportMode::CleartextTrustedMesh);
    let cfg = H2ServerCfg {
        transport_mode: c0.transport_mode, max_conns: 8, max_global_streams: 64,
        max_concurrent_streams: 16, init_conn_window: 1048576, init_stream_window: 65535,
        max_frame_size: 16384, max_dyn_table_bytes: 4096, max_header_list_bytes: 16384,
        rapid_reset_capacity: 100, rapid_reset_refill_per_s: 50, stream_write_stall_ms: 15000,
        drain_budget_ms: 150, io_timeout_ms: 5000, tls_profile: c0.tls_profile,
    };
    let srv = match h2_server_new(cfg, 0, acl_tab_new()) { Ok(s) => s, Err(_) => { exit(2); return {}; } };
    let drain = h2_server_drain_ch(srv);
    let req_ch: Channel[H2StreamReq] = channel(16, Block);
    let rdy: Channel[Int] = channel(1, Block);
    let stats_ch: Channel[H2DrainStats] = channel(1, Block);
    discard spawn srv_runner(srv, port, req_ch.clone(), rdy, stats_ch.clone());
    discard recv(rdy);

    net_deadline(2000); let cc = match tcp_connect_to("127.0.0.1", port) { Ok(x) => x, Err(_) => { exit(3); return {}; } }; net_deadline(0);
    var w = bytes_with_cap(2048);
    discard h2_encode_preface(w);
    discard h2_encode_frame(w, H2_SETTINGS, 0, 0, bytes_new(0));
    discard h2_encode_frame(w, H2_HEADERS, H2_FLAG_END_HEADERS, 1, mk_hdrs("/slow"));
    // Send 66 x 1-byte DATA frames (66 B << 65,535 B window) + PING before handler drains rx
    var i = 0; let b1 = bytes_new(1);
    while i < 66 { discard h2_encode_frame(w, H2_DATA, 0, 1, b1); i = i + 1; }
    discard h2_encode_ping(w, false, bytes_from_str("HOLPROBE"));
    discard tcp_write_all(cc, w);

    // PING ACK must still arrive without being stalled by stream 1's unread data_ch
    var rx = bytes_with_cap(512); var tmp = bytes_new(2048);
    var got_ping_ack = false; var st_i = 0;
    while !got_ping_ack && st_i < 6 {
        st_i = st_i + 1;
        net_deadline(50); let rr = tcp_read(cc, tmp, 0, 2048); net_deadline(0);
        match rr { Ok(n) => { if n > 0 { bytes_push_copy(rx, tmp, 0, n); } }, _ => {} }
        var pos = 0;
        while pos + 9 <= bytes_len(rx) {
            let hdr = match h2_frame_decode_header(rx, pos, H2_MAX_FRAME_SIZE_CAP) { Ok(h) => h, Err(_) => { break; } };
            if pos + 9 + hdr.length > bytes_len(rx) { break; }
            if hdr.frame_type == H2_PING && (hdr.flags & H2_FLAG_ACK) != 0 { got_ping_ack = true; }
            pos = pos + 9 + hdr.length;
        }
        if pos > 0 { io_compact(rx, pos); }
    }

    // Even if handler never drains req.rx, drain_budget_ms=150 must cancel & finish instead of deadlocking!
    let req = recv(req_ch);
    let _ = req;
    discard send(drain, 1);
    let st = recv(stats_ch);
    discard cc.close();
    if !got_ping_ack || st.completed_cleanly { exit(4); }
    print("no_hol_or_drain_deadlock ok");
}
"#;

    let out = run_c_prog("t8_slow_consumer_hol_drain", prog, false, &[&p_srv], 20);
    assert!(text(&out.stdout).contains("no_hol_or_drain_deadlock ok"), "{}", report(&out));
}
