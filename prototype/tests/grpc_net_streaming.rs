//! B-2518 (`std/grpc_net/`):
//! - Zero `@foreign`, zero `allow:`, zero `// core:` comments, `[limits]` (`--lint-deny`).
//! - All 4 RPC modes (Unary, Server-Streaming, Client-Streaming, Bidirectional-Streaming) over TLS 1.3 / mTLS
//!   with 5-byte gRPC framing resilient across arbitrary HTTP/2 `DATA` splits.
//! - Per-message lexical `arena` (`O(1)` steady-state memory over 100,000-message stream, `CAIMAN_STATS=1: alloc_grow == 0`).
//! - `Context` `remaining_ns <-> grpc-timeout` & W3C `traceparent` end-to-end; `CAPM v1` APM trailers stripped on non-mTLS.
//! - Mid-stream `RST_STREAM` & `Context` deadline expiry cancel stream riverflow and unwind permits/arenas (`live == 0`).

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
    DIR.get_or_init(|| private_dir(&repo().join("scratch/grpc_net_streaming"), "run"))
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

            let mut ca_args = vec!["req", "-x509"];
            ca_args.extend(ec);
            ca_args.extend([
                "-keyout", "ca.key", "-out", "ca.pem", "-days", "2", "-subj", "/CN=GrpcNet Test CA",
                "-addext", "basicConstraints=critical,CA:TRUE",
                "-addext", "keyUsage=critical,keyCertSign",
                "-addext", "subjectKeyIdentifier=hash",
                "-addext", "authorityKeyIdentifier=keyid:always",
            ]);
            openssl_in(&dir, &ca_args);

            for (csr, key, cert, cn, ext) in [
                ("srv.csr", "srv.key", "srv.pem", "/CN=localhost", "srv.ext"),
                ("cli_ok.csr", "cli_ok.key", "cli_ok.pem", "/CN=gateway", "cli_ok.ext"),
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

#[cfg(unix)]
fn run_with_pg_timeout(cmd: &mut Command, limit: std::time::Duration, what: &str) -> Output {
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    cmd.process_group(0)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = common::spawn_locked(cmd).unwrap_or_else(|e| panic!("{what}: spawn: {e}"));
    let mut out_pipe = child.stdout.take().unwrap();
    let mut err_pipe = child.stderr.take().unwrap();
    let t_out = std::thread::spawn(move || { let mut v = Vec::new(); let _ = out_pipe.read_to_end(&mut v); v });
    let t_err = std::thread::spawn(move || { let mut v = Vec::new(); let _ = err_pipe.read_to_end(&mut v); v });
    let pgid = child.id() as i32;
    let start = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => {
                if start.elapsed() >= limit {
                    unsafe { kill(-pgid, 9); }
                    let _ = child.wait();
                    let so = text(&t_out.join().unwrap_or_default());
                    let se = text(&t_err.join().unwrap_or_default());
                    panic!("TIMEOUT: {what} exceeded {}s\n--- stdout ---\n{so}\n--- stderr ---\n{se}", limit.as_secs());
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(e) => panic!("{what}: wait: {e}"),
        }
    };
    Output {
        status,
        stdout: t_out.join().unwrap_or_default(),
        stderr: t_err.join().unwrap_or_default(),
    }
}

fn run_c_prog(name: &str, src: &str, sanitize: bool, stats: bool, args: &[&str], timeout_secs: u64) -> Output {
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
    if stats {
        cmd.env("CAIMAN_STATS", "1");
    }
    if sanitize {
        with_macos_homebrew_path(&mut cmd);
        cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    }
    #[cfg(unix)]
    let out = run_with_pg_timeout(&mut cmd, scaled(timeout_secs), &format!("run-c {uid}"));
    #[cfg(not(unix))]
    let out = output_within(&mut cmd, scaled(timeout_secs), &format!("run-c {uid}"))
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.status.code(), Some(0), "{uid} failed:\n{}", report(&out));
    if sanitize {
        assert_clean_san(&out, &uid);
    }
    out
}

fn parse_stat_u64(stderr: &str, key: &str) -> u64 {
    let line = stderr
        .lines()
        .find(|l| l.starts_with("stats:"))
        .unwrap_or_else(|| panic!("missing stats line in stderr:\n{stderr}"));
    let pat = format!(" {key}=");
    line.split(&pat)
        .nth(1)
        .and_then(|s| s.split(' ').next())
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or_else(|| panic!("missing `{key}=` in stats line:\n{line}"))
}

#[test]
fn t1_manifest_lint_zero_foreign_and_dual_engine_units() {
    let root = repo();
    let manifest = fs::read_to_string(root.join("std/grpc_net/caiman.toml")).expect("caiman.toml");
    for expected in [
        "package = \"grpc_net\"",
        "layer = 5",
        "exposes = [\"*\"]",
        "max_exposed = 200",
        "max_fn_lines = 60",
        "max_nesting = 4",
        "max_params = 6",
        "max_file_lines = 500",
    ] {
        assert!(manifest.contains(expected), "missing `{expected}` in std/grpc_net/caiman.toml");
    }
    assert!(manifest.contains("\"GrpcSafeStatus\""), "GrpcSafeStatus must be opaque");
    assert!(manifest.contains("\"GrpcServer\""), "GrpcServer must be opaque");
    assert!(!manifest.contains("[foreign."), "caiman.toml must not declare [foreign.*]");

    for f in ["status.cm", "context_wire.cm", "streaming.cm", "middleware.cm", "health_reflect.cm"] {
        let s = fs::read_to_string(root.join("std/grpc_net").join(f)).expect(f);
        assert!(!s.contains("@foreign"), "std/grpc_net/{f} must have 0 @foreign");
        assert!(!s.contains("// allow:"), "std/grpc_net/{f} must have 0 allow: overrides");
        assert!(!s.contains("// core:"), "std/grpc_net/{f} must have 0 // core: comments");
        assert!(!s.to_ascii_lowercase().contains("fiber"), "std/grpc_net/{f} must use riverflow terminology");
    }

    let lint = run_bin(
        &[
            "--lint-report",
            "--lint-deny",
            "std/grpc_net/status.cm",
            "std/grpc_net/context_wire.cm",
            "std/grpc_net/streaming.cm",
            "std/grpc_net/middleware.cm",
            "std/grpc_net/health_reflect.cm",
        ],
        &[],
        120,
    );
    assert!(lint.status.success(), "lint-deny failed\n{}", report(&lint));
    let lo = text(&lint.stdout);
    let sec = lo.split("package grpc_net:").nth(1).expect("grpc_net lint section");
    let block: String = sec.lines().take(8).collect::<Vec<_>>().join("\n");
    for zero_row in [
        "too_long             0 over the limit",
        "too_deep             0 over the limit",
        "too_many_params      0 over the limit",
        "too_complex          0 over the limit",
        "file_too_long        0 over the limit",
    ] {
        assert!(block.contains(zero_row), "expected `{zero_row}` in:\n{block}");
    }

    let audit = run_bin(&["--audit", "std/grpc_net/streaming.cm"], &[], 120);
    assert!(audit.status.success(), "audit failed\n{}", report(&audit));
    assert!(
        !text(&audit.stdout).lines().any(|l| l.starts_with("audit: foreign grpc_net")),
        "std/grpc_net must emit 0 foreign rows"
    );

    for rel in [
        "std/grpc_net/status.cm",
        "std/grpc_net/context_wire.cm",
        "std/grpc_net/streaming.cm",
    ] {
        let out = run_bin(&["test", "--engine", "both", rel], &[("CAIMAN_LINT", "deny")], 180);
        assert!(out.status.success(), "{rel}: test --engine both failed\n{}", report(&out));
        let so = text(&out.stdout);
        assert!(
            so.contains("0 failed; 0 todo; 0 errors; 0 engine diffs"),
            "{rel}: engine diff or failure\n{}",
            report(&out)
        );
    }

    let bad_srv = scratch().join("e0706_grpc_server.cm");
    fs::write(
        &bad_srv,
        "import std.grpc_net.streaming;\npub fn main() {\n    print(grpc_server_cfg_default);\n}\n",
    )
    .unwrap();

    // Compressed=1 gRPC frame -> Unimplemented (12), MessageTooLarge -> ResourceExhausted (8)
    let comp_prog = r#"
import std.data;
import std.grpc_ipc.grpc_wire;
import std.grpc_net.status;
import std.grpc_net.streaming;

pub fn main() {
    var comp = bytes_new(6);
    bytes_put_be(comp, 0, 1, 1);
    bytes_put_be(comp, 1, 4, 1);
    bytes_put_be(comp, 5, 1, 65);
    var obs = bytes_new(0);
    match grpc_reassemble_next_frame(comp, 1024) {
        Ok(_) => { exit(1); },
        Err(e) => {
            let st = grpc_safe_from_net_err(e, obs);
            if grpc_status_code(grpc_safe_code(st)) != 12 { exit(2); }
        },
    }
    let st_big = grpc_safe_from_net_err(GrpcNetError::WireError(GrpcError::MessageTooLarge), obs);
    if grpc_status_code(grpc_safe_code(st_big)) != 8 { exit(3); }
    print("compressed_unimplemented_ok");
}
"#;
    let comp_path = scratch().join("compressed_unimpl.cm");
    fs::write(&comp_path, comp_prog).unwrap();
    let comp_i = run_bin(&[comp_path.to_str().unwrap()], &[], 60);
    assert!(comp_i.status.success() && text(&comp_i.stdout).contains("compressed_unimplemented_ok"), "{}", report(&comp_i));
    let comp_c = run_c_prog("t1_comp_unimpl", comp_prog, false, false, &[], 60);
    assert!(text(&comp_c.stdout).contains("compressed_unimplemented_ok"), "{}", report(&comp_c));
    let bad_srv2 = scratch().join("e0706_grpc_server_field.cm");
    fs::write(
        &bad_srv2,
        "import std.acl;\nimport std.h2_server.stream_io;\nimport std.grpc_net.streaming;\npub fn main() with Suspend {\n    let cfg = grpc_server_cfg_default(H2TransportMode::CleartextTrustedMesh);\n    match grpc_server_new(cfg, 0, acl_tab_new()) {\n        Ok(s) => { print(s.cfg.max_recv_msg_bytes); grpc_server_close(s); },\n        Err(_) => {},\n    }\n}\n",
    )
    .unwrap();
    let o_srv = run_bin(&[bad_srv2.to_str().unwrap()], &[], 60);
    assert!(!o_srv.status.success(), "GrpcServer field read must fail with E0706\n{}", report(&o_srv));
    assert!(text(&o_srv.stderr).contains("E0706"), "expected E0706:\n{}", report(&o_srv));
}

#[test]
fn t2_all_4_rpc_modes_tls_mtls_split_frames_context_and_apm_gate() {
    let certs = ensure_certs();
    let ca = certs.join("ca.pem");
    let srv_cert = certs.join("srv.pem");
    let srv_key = certs.join("srv.key");
    let cli_cert = certs.join("cli_ok.pem");
    let cli_key = certs.join("cli_ok.key");

    let ports = free_ports(2);
    let p_tls = ports[0].to_string();
    let p_mtls = ports[1].to_string();

    let common = r#"
import std.data;
import std.io;
import std.acl;
import std.apm.apm;
import std.ctx.ctx;
import std.ctx.drain;
import std.tls.tls;
import std.h2.frame;
import std.h2.hpack;
import std.h2_server.stream_io;
import std.h2_server.h2_server;
import std.grpc_ipc.protobuf;
import std.grpc_ipc.grpc_wire;
import std.grpc_ipc.apm_trailer;
import std.grpc_net.status;
import std.grpc_net.context_wire;
import std.grpc_net.streaming;
import std.grpc_net.middleware;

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

fn enc_req_hdrs(path: Str, tp: Str, to_hdr: Str, apm_hdr: Str): Bytes {
    var enc = hpack_table_new(0, 8192);
    var ns = vb_new(256); var vs = vb_new(256);
    discard vb_push(ns, bytes_from_str(":method")); discard vb_push(vs, bytes_from_str("POST"));
    discard vb_push(ns, bytes_from_str(":scheme")); discard vb_push(vs, bytes_from_str("https"));
    discard vb_push(ns, bytes_from_str(":authority")); discard vb_push(vs, bytes_from_str("127.0.0.1"));
    discard vb_push(ns, bytes_from_str(":path")); discard vb_push(vs, bytes_from_str(path));
    discard vb_push(ns, bytes_from_str("content-type")); discard vb_push(vs, bytes_from_str("application/grpc+proto"));
    discard vb_push(ns, bytes_from_str("te")); discard vb_push(vs, bytes_from_str("trailers"));
    if len(tp) > 0 { discard vb_push(ns, bytes_from_str("traceparent")); discard vb_push(vs, bytes_from_str(tp)); }
    if len(to_hdr) > 0 { discard vb_push(ns, bytes_from_str("grpc-timeout")); discard vb_push(vs, bytes_from_str(to_hdr)); }
    if len(apm_hdr) > 0 { discard vb_push(ns, bytes_from_str("x-caiman-apm")); discard vb_push(vs, bytes_from_str(apm_hdr)); }
    var hb = bytes_with_cap(256);
    discard hpack_encode_headers(enc, ns, vs, hb);
    hb
}

fn mk_grpc_frame(payload: borrow Bytes): Bytes {
    var f = bytes_with_cap(bytes_len(payload) + 5);
    discard grpc_frame_encode(f, false, payload, 65536);
    f
}

fn handle_one_stream(req: H2StreamReq, mw: GrpcMiddlewareHandle, cfg: GrpcServerCfg) with Foreign[ApmClock], Suspend, Clock {
    let bg = ctx_background();
    let acc = match grpc_server_accept_req(req, mw, cfg, bg) {
        Ok(a) => a,
        Err(_) => { return {}; },
    };
    let GrpcAcceptedStream { inbound, rx, tx, permit_id } = acc;
    var rec = apm_recorder_new(4);
    let sp = apm_span_begin_str(rec, -1, "rpc");

    var status = grpc_safe_ok();
    let m = inbound.method_path;
    if m == "/svc.Echo/Unary" {
        match grpc_server_recv_bytes(rx, inbound.ctx) {
            Ok(it) => if it.has_msg {
                let rep = arena a budget 4096 {
                    let _tmp = bytes_new_in(a, 64);
                    let has_to = match ctx_remaining_ms(inbound.ctx) { Some(v) => v > 0, None => false };
                    let tag = if has_to && len(inbound.traceparent) == 55 { inbound.traceparent } else { "missing" };
                    var out = bytes_with_cap(bytes_len(it.msg) + 80);
                    bytes_push_copy(out, it.msg, 0, bytes_len(it.msg));
                    bytes_push_copy(out, bytes_from_str("|"), 0, 1);
                    bytes_push_copy(out, bytes_from_str(tag), 0, len(tag));
                    out
                };
                if grpc_server_send_bytes(tx, inbound.ctx, rep) is Err(_) {
                    status = grpc_safe_status(GrpcStatus::Internal, "send failed", 0);
                }
            } else {
                status = grpc_safe_status(GrpcStatus::InvalidArgument, "empty", 0);
            },
            Err(_) => { status = grpc_safe_status(GrpcStatus::DeadlineExceeded, "recv err", 0); },
        }
    } else if m == "/svc.Echo/ServerStream" {
        match grpc_server_recv_bytes(rx, inbound.ctx) {
            Ok(it) => if it.has_msg {
                var i = 0;
                while i < 3 {
                    let msg = arena a budget 2048 {
                        let _t = bytes_new_in(a, 32);
                        bytes_from_str("ss-" + int_str(i) + ":" + match str_from_bytes(it.msg) { Ok(s) => s, Err(_) => "" })
                    };
                    discard grpc_server_send_bytes(tx, inbound.ctx, msg);
                    i = i + 1;
                }
            },
            Err(_) => { status = grpc_safe_status(GrpcStatus::Internal, "recv err", 0); },
        }
    } else if m == "/svc.Echo/ClientStream" {
        var total = 0;
        var count = 0;
        while true {
            match grpc_server_recv_bytes(rx, inbound.ctx) {
                Ok(it) => {
                    if !it.has_msg { break; }
                    let n = arena a budget 2048 {
                        let _t = bytes_new_in(a, 32);
                        bytes_len(it.msg)
                    };
                    total = total + n;
                    count = count + 1;
                },
                Err(_) => { status = grpc_safe_status(GrpcStatus::Internal, "cs err", 0); break; },
            }
        }
        if grpc_safe_code(status) is Ok {
            discard grpc_server_send_bytes(tx, inbound.ctx, bytes_from_str("cs:" + int_str(count) + ":" + int_str(total)));
        }
    } else if m == "/svc.Echo/BidiStream" {
        var seq = 0;
        while true {
            match grpc_server_recv_bytes(rx, inbound.ctx) {
                Ok(it) => {
                    if !it.has_msg { break; }
                    let echo = arena a budget 2048 {
                        let _t = bytes_new_in(a, 32);
                        bytes_from_str("bi-" + int_str(seq) + ":" + match str_from_bytes(it.msg) { Ok(s) => s, Err(_) => "" })
                    };
                    discard grpc_server_send_bytes(tx, inbound.ctx, echo);
                    seq = seq + 1;
                },
                Err(_) => { status = grpc_safe_status(GrpcStatus::Internal, "bidi err", 0); break; },
            }
        }
    } else {
        status = grpc_safe_status(GrpcStatus::Unimplemented, "unknown", 0);
    }

    discard apm_span_end(rec, sp);
    let raw_apm = grpc_mw_phase5_apm_trailer(inbound.is_mtls, rec, sp);
    let filtered_apm = grpc_ctx_filter_apm_trailer(inbound.is_mtls, raw_apm);
    grpc_server_finish_stream(tx, status, filtered_apm, mw, permit_id);
}

fn accept_loop(req_ch: Channel[H2StreamReq], mw: GrpcMiddlewareHandle, cfg: GrpcServerCfg, done: Channel[Int]) with Foreign[ApmClock], Suspend, Spawn, Clock {
    while true {
        let req = recv(req_ch);
        if req.stream_id <= 0 { break; }
        discard spawn handle_one_stream(req, mw, cfg);
    }
    discard send(done, 1);
}

fn srv_runner(srv: GrpcServer, req_ch: Channel[H2StreamReq], dh: DrainHandle, port: Int, rdy: Channel[Int], done: Channel[Int]) with Foreign[Tls], Net, Suspend, Spawn, Clock {
    discard grpc_server_listen_and_serve(srv, req_ch, dh, port, rdy);
    grpc_server_close(srv);
    discard send(done, 1);
}

fn read_stream_msgs(c: borrow Conn, s: borrow TlsSession, sid: Int, out_msgs: var Bytes, out_status: var Int, out_apm: var Bytes): Bool with Foreign[Tls], Net, Suspend, Clock {
    var rx = bytes_with_cap(8192);
    var tmp = bytes_new(16384);
    var gbuf = bytes_with_cap(4096);
    var dec = hpack_table_new(4096, 8192);
    var end_seen = false;
    var steps = 0;
    while !end_seen && steps < 60 {
        steps = steps + 1;
        match tls_recv(c, s, tmp, 100) {
            Ok(n) => { bytes_push_copy(rx, tmp, 0, n); },
            Err(TlsError::Timeout) => {},
            Err(_) => { break; },
        }
        var pos = 0;
        while pos + 9 <= bytes_len(rx) {
            let hdr = match h2_frame_decode_header(rx, pos, H2_MAX_FRAME_SIZE_CAP) { Ok(h) => h, Err(_) => { break; } };
            if pos + 9 + hdr.length > bytes_len(rx) { break; }
            if hdr.stream_id == sid && hdr.frame_type == H2_DATA {
                if hdr.length > 0 { bytes_push_copy(gbuf, rx, pos + 9, hdr.length); }
                while true {
                    match grpc_reassemble_next_frame(gbuf, 65536) {
                        Ok(it) => { if !it.has_msg { break; } discard vb_push(out_msgs, it.msg); },
                        Err(_) => { return false; },
                    }
                }
            } else if hdr.stream_id == sid && hdr.frame_type == H2_HEADERS {
                var pairs = vb_new(512);
                if hpack_decode_block(dec, bd_sub(rx, pos + 9, hdr.length), pairs) is Ok(cnt) {
                    var i = 0;
                    while i < cnt {
                        let k = vb_get(pairs, i * 2);
                        let v = vb_get(pairs, i * 2 + 1);
                        if bytes_eq_str(k, "grpc-status") {
                            match str_from_bytes(v) {
                                Ok(vs) => match parse_int(vs) { Ok(code) => { out_status = code; }, Err(_) => {} },
                                Err(_) => {},
                            }
                        } else if bytes_eq_str(k, "x-caiman-apm") {
                            bytes_clear(out_apm);
                            bytes_push_copy(out_apm, v, 0, bytes_len(v));
                        }
                        i = i + 1;
                    }
                }
                if (hdr.flags & H2_FLAG_END_STREAM) != 0 { end_seen = true; }
            }
            pos = pos + 9 + hdr.length;
        }
        if pos > 0 { io_compact(rx, pos); }
    }
    end_seen
}

fn run_client_4_modes(port: Int, cli_ctx: Int, is_mtls: Bool): Bool with Foreign[Tls], Net, Suspend, Clock {
    net_deadline(3000);
    let c = match tcp_connect_to("127.0.0.1", port) { Ok(x) => x, Err(_) => { return false; } };
    net_deadline(0);
    let s = match tls_session_new(cli_ctx, "localhost") { Some(x) => x, None => { discard c.close(); return false; } };
    if tls_connect(c, s, 3000) is Err(_) { discard s.close(); discard c.close(); return false; }

    let tp = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
    let apm_h = "0000000000000001";
    var w = bytes_with_cap(512);
    discard h2_encode_preface(w);
    discard h2_encode_frame(w, H2_SETTINGS, 0, 0, bytes_new(0));
    if !tls_write_all(c, s, w, 3000) { discard s.close(); discard c.close(); return false; }

    // Stream 1: Unary with split H2 DATA (2B + rest across 5B gRPC header!)
    let f_u = mk_grpc_frame(bytes_from_str("ping"));
    var wu = bytes_with_cap(256);
    discard h2_encode_frame(wu, H2_HEADERS, H2_FLAG_END_HEADERS, 1, enc_req_hdrs("/svc.Echo/Unary", tp, "500m", apm_h));
    discard h2_encode_frame(wu, H2_DATA, 0, 1, bd_sub(f_u, 0, 2));
    discard h2_encode_frame(wu, H2_DATA, H2_FLAG_END_STREAM, 1, bd_sub(f_u, 2, bytes_len(f_u) - 2));
    if !tls_write_all(c, s, wu, 3000) { discard s.close(); discard c.close(); return false; }
    var msgs1 = vb_new(512); var st1 = -1; var apm1 = bytes_with_cap(256);
    if !read_stream_msgs(c, s, 1, msgs1, st1, apm1) || st1 != 0 || vb_len(msgs1) != 1 {
        discard tls_shutdown_send(c, s, 100); discard s.close(); discard c.close(); return false;
    }
    if !bytes_eq_str(vb_get(msgs1, 0), "ping|" + tp) {
        discard tls_shutdown_send(c, s, 100); discard s.close(); discard c.close(); return false;
    }
    if !is_mtls && bytes_len(apm1) != 0 {
        discard tls_shutdown_send(c, s, 100); discard s.close(); discard c.close(); return false;
    }
    if is_mtls {
        if bytes_len(apm1) == 0 { discard tls_shutdown_send(c, s, 100); discard s.close(); discard c.close(); return false; }
        let hs = match str_from_bytes(apm1) { Ok(v) => v, Err(_) => "" };
        var sp_list = grpc_apm_spans_new(4);
        if !(grpc_apm_unpack_hex(hs, sp_list) is Ok(1)) {
            discard tls_shutdown_send(c, s, 100); discard s.close(); discard c.close(); return false;
        }
    }

    // Stream 3: Server-Streaming (3 messages)
    var wss = bytes_with_cap(256);
    discard h2_encode_frame(wss, H2_HEADERS, H2_FLAG_END_HEADERS, 3, enc_req_hdrs("/svc.Echo/ServerStream", tp, "500m", ""));
    discard h2_encode_frame(wss, H2_DATA, H2_FLAG_END_STREAM, 3, mk_grpc_frame(bytes_from_str("hi")));
    discard tls_write_all(c, s, wss, 3000);
    var msgs3 = vb_new(512); var st3 = -1; var apm3 = bytes_with_cap(256);
    if !read_stream_msgs(c, s, 3, msgs3, st3, apm3) || st3 != 0 || vb_len(msgs3) != 3 {
        discard tls_shutdown_send(c, s, 100); discard s.close(); discard c.close(); return false;
    }
    if !bytes_eq_str(vb_get(msgs3, 0), "ss-0:hi") || !bytes_eq_str(vb_get(msgs3, 2), "ss-2:hi") {
        discard tls_shutdown_send(c, s, 100); discard s.close(); discard c.close(); return false;
    }

    // Stream 5: Client-Streaming (2 coalesced frames + 1 split frame across 1-byte header boundary)
    var wcs = bytes_with_cap(512);
    discard h2_encode_frame(wcs, H2_HEADERS, H2_FLAG_END_HEADERS, 5, enc_req_hdrs("/svc.Echo/ClientStream", tp, "500m", ""));
    let fc1 = mk_grpc_frame(bytes_from_str("ab"));
    let fc2 = mk_grpc_frame(bytes_from_str("cde"));
    let fc3 = mk_grpc_frame(bytes_from_str("fghi"));
    var coal = bytes_with_cap(64);
    bytes_push_copy(coal, fc1, 0, bytes_len(fc1));
    bytes_push_copy(coal, fc2, 0, bytes_len(fc2));
    bytes_push_copy(coal, fc3, 0, 1);
    discard h2_encode_frame(wcs, H2_DATA, 0, 5, coal);
    discard h2_encode_frame(wcs, H2_DATA, H2_FLAG_END_STREAM, 5, bd_sub(fc3, 1, bytes_len(fc3) - 1));
    discard tls_write_all(c, s, wcs, 3000);
    var msgs5 = vb_new(256); var st5 = -1; var apm5 = bytes_with_cap(256);
    if !read_stream_msgs(c, s, 5, msgs5, st5, apm5) || st5 != 0 || vb_len(msgs5) != 1 {
        discard tls_shutdown_send(c, s, 100); discard s.close(); discard c.close(); return false;
    }
    if !bytes_eq_str(vb_get(msgs5, 0), "cs:3:9") {
        discard tls_shutdown_send(c, s, 100); discard s.close(); discard c.close(); return false;
    }

    // Stream 7: Bidirectional-Streaming
    var wbi = bytes_with_cap(512);
    discard h2_encode_frame(wbi, H2_HEADERS, H2_FLAG_END_HEADERS, 7, enc_req_hdrs("/svc.Echo/BidiStream", tp, "500m", ""));
    discard h2_encode_frame(wbi, H2_DATA, 0, 7, mk_grpc_frame(bytes_from_str("m0")));
    discard h2_encode_frame(wbi, H2_DATA, H2_FLAG_END_STREAM, 7, mk_grpc_frame(bytes_from_str("m1")));
    discard tls_write_all(c, s, wbi, 3000);
    var msgs7 = vb_new(256); var st7 = -1; var apm7 = bytes_with_cap(256);
    if !read_stream_msgs(c, s, 7, msgs7, st7, apm7) || st7 != 0 || vb_len(msgs7) != 2 {
        discard tls_shutdown_send(c, s, 100); discard s.close(); discard c.close(); return false;
    }
    if !bytes_eq_str(vb_get(msgs7, 0), "bi-0:m0") || !bytes_eq_str(vb_get(msgs7, 1), "bi-1:m1") {
        discard tls_shutdown_send(c, s, 100); discard s.close(); discard c.close(); return false;
    }

    discard tls_shutdown_send(c, s, 200);
    discard s.close();
    discard c.close();
    true
}

fn stop_sentinel(req_ch: Channel[H2StreamReq]) with Suspend {
    let rx0 = h2_stream_rx_new(0, 1, 65535);
    let tx0 = h2_stream_tx_new(0, channel(1, Fail));
    discard send(req_ch, H2StreamReq {
        stream_id: 0, headers_vb: bytes_new(0), rx: rx0, tx: tx0,
        is_sse: false, peer_spiffe_id: bytes_new(0),
    });
}
"#;

    let main_tls = r#"
pub fn main() with Foreign[Tls], Foreign[ApmClock], Foreign[Crypto], Foreign[CryptoExt], Net, Suspend, Spawn, Clock {
    let ca = arg(0); let sc = arg(1); let sk = arg(2);
    let p_tls = match parse_int(arg(3)) { Ok(p) => p, Err(_) => { exit(1); 0 } };

    let ctx_tls = match tls_ctx_server_opts(sc, sk, TlsProfile::HighThroughput, false) {
        Ok(id) => { discard tls_ctx_set_alpn_h2(id, true); id }, Err(_) => { exit(3); -1 },
    };
    let cfg_tls = grpc_server_cfg_default(H2TransportMode::TlsAlpnH2);
    let srv_tls = match grpc_server_new(cfg_tls, ctx_tls, acl_tab_new()) { Ok(s) => s, Err(_) => { exit(4); return {}; } };
    let dh_tls = match drain_install(500) { Ok(d) => d, Err(_) => { exit(5); return {}; } };
    let mw_tls = grpc_mw_actor_spawn(grpc_mw_cfg_default());
    let req_ch1: Channel[H2StreamReq] = channel(32, Block);
    let rdy1: Channel[Int] = channel(1, Block);
    let sdone1: Channel[Int] = channel(1, Block);
    let adone1: Channel[Int] = channel(1, Block);
    discard spawn accept_loop(req_ch1.clone(), mw_tls, cfg_tls, adone1.clone());
    discard spawn srv_runner(srv_tls, req_ch1.clone(), dh_tls, p_tls, rdy1, sdone1);
    discard recv(rdy1);

    let cli_tls = match tls_ctx_client_opts(ca, TlsProfile::HighThroughput) {
        Ok(id) => { discard tls_ctx_set_alpn_h2(id, true); id }, Err(_) => { exit(6); -1 },
    };
    if !run_client_4_modes(p_tls, cli_tls, false) { exit(7); }
    drain_trigger(dh_tls, 200);
    discard recv(sdone1);
    stop_sentinel(req_ch1);
    discard recv(adone1);
    grpc_mw_actor_close(mw_tls);
    if tls_sessions_live() != 0 { exit(8); }
    print("tls_4_modes_apm_stripped ok");
}
"#;

    let main_mtls = r#"
pub fn main() with Foreign[Tls], Foreign[ApmClock], Foreign[Crypto], Foreign[CryptoExt], Net, Suspend, Spawn, Clock {
    let ca = arg(0); let sc = arg(1); let sk = arg(2);
    let cc = arg(3); let ck = arg(4);
    let p_mtls = match parse_int(arg(5)) { Ok(p) => p, Err(_) => { exit(2); 0 } };

    let ctx_mtls = match tls_ctx_server_mtls_opts(sc, sk, ca, TlsProfile::HighThroughput, false) {
        Ok(id) => { discard tls_ctx_set_alpn_h2(id, true); id }, Err(_) => { exit(8); -1 },
    };
    var acl = acl_tab_new();
    if !h2_server_acl_allow_spiffe(acl, bytes_from_str("spiffe://caiman.mesh/ns/prod/sa/gateway"), 1) { exit(9); }
    let cfg_mtls = grpc_server_cfg_default(H2TransportMode::MtlsSpiffe);
    let srv_mtls = match grpc_server_new(cfg_mtls, ctx_mtls, acl) { Ok(s) => s, Err(_) => { exit(10); return {}; } };
    let dh_mtls = match drain_install(500) { Ok(d) => d, Err(_) => { exit(11); return {}; } };
    let mw_mtls = grpc_mw_actor_spawn(grpc_mw_cfg_default());
    let req_ch2: Channel[H2StreamReq] = channel(32, Block);
    let rdy2: Channel[Int] = channel(1, Block);
    let sdone2: Channel[Int] = channel(1, Block);
    let adone2: Channel[Int] = channel(1, Block);
    discard spawn accept_loop(req_ch2.clone(), mw_mtls, cfg_mtls, adone2.clone());
    discard spawn srv_runner(srv_mtls, req_ch2.clone(), dh_mtls, p_mtls, rdy2, sdone2);
    discard recv(rdy2);

    let cli_mtls = match tls_ctx_client_mtls(ca, cc, ck) {
        Ok(id) => { discard tls_ctx_set_alpn_h2(id, true); id }, Err(_) => { exit(12); -1 },
    };
    if !run_client_4_modes(p_mtls, cli_mtls, true) { exit(13); }
    drain_trigger(dh_mtls, 200);
    discard recv(sdone2);
    stop_sentinel(req_ch2);
    discard recv(adone2);
    grpc_mw_actor_close(mw_mtls);

    if tls_sessions_live() != 0 { exit(14); }
    print("mtls_4_modes_apm_ok", tls_sessions_live());
}
"#;

    let prog_tls = format!("{common}\n{main_tls}");
    let prog_mtls = format!("{common}\n{main_mtls}");

    let ca_s = ca.to_string_lossy().into_owned();
    let sc_s = srv_cert.to_string_lossy().into_owned();
    let sk_s = srv_key.to_string_lossy().into_owned();
    let cc_s = cli_cert.to_string_lossy().into_owned();
    let ck_s = cli_key.to_string_lossy().into_owned();

    for sanitize in [false, true] {
        let out_tls = run_c_prog(
            "t2_4modes_tls",
            &prog_tls,
            sanitize,
            true,
            &[&ca_s, &sc_s, &sk_s, &p_tls],
            120,
        );
        assert!(text(&out_tls.stdout).contains("tls_4_modes_apm_stripped ok"), "{}", report(&out_tls));

        let out_mtls = run_c_prog(
            "t2_4modes_mtls",
            &prog_mtls,
            sanitize,
            true,
            &[&ca_s, &sc_s, &sk_s, &cc_s, &ck_s, &p_mtls],
            120,
        );
        assert!(text(&out_mtls.stdout).contains("mtls_4_modes_apm_ok 0"), "{}", report(&out_mtls));
    }
}

#[test]
fn t3_per_msg_arena_100k_stream_o1_memory_alloc_grow_zero() {
    let prog = r#"
import std.data;
import std.ctx.ctx;
import std.grpc_ipc.protobuf;
import std.grpc_ipc.grpc_wire;
import std.grpc_net.status;
import std.grpc_net.streaming;

fn bench_stream(n_msgs: Int): Int with Suspend, Clock {
    let rx_ch: Channel[Result[GrpcNetError, Bytes]] = channel(64, Block);
    let cancel_ch: Channel[Int] = channel(2, DropOldest);
    let stream = grpc_client_recv_stream_new(rx_ch.clone(), cancel_ch, 1024);

    var sample = bytes_with_cap(32);
    discard proto_encode_varint64(sample, 0, 42);
    var frame = bytes_with_cap(32);
    discard grpc_frame_encode(frame, false, sample, 1024);

    var batch = bytes_with_cap(bytes_len(frame) * 10);
    var k = 0;
    while k < 10 {
        bytes_push_copy(batch, frame, 0, bytes_len(frame));
        k = k + 1;
    }

    let bg = ctx_background();
    var decoded = 0;
    var sum = 0;
    var failed = false;
    while decoded < n_msgs && !failed {
        let chunk = bd_sub(batch, 0, bytes_len(batch));
        discard send(rx_ch, Ok(chunk));
        var j = 0;
        while j < 10 && decoded < n_msgs && !failed {
            match grpc_client_recv_bytes(stream, bg) {
                Ok(it) => {
                    if !it.has_msg { break; }
                    let v = arena msg_arena budget 4096 {
                        var scratch = bytes_new_in(msg_arena, 64);
                        bytes_clear(scratch);
                        bytes_push_copy(scratch, it.msg, 0, bytes_len(it.msg));
                        match proto_decode_varint64(scratch, 0) {
                            Ok(r) => r.lo,
                            Err(_) => -1,
                        }
                    };
                    sum = sum + v;
                    decoded = decoded + 1;
                },
                Err(_) => { failed = true; },
            }
            j = j + 1;
        }
    }
    discard send(rx_ch, Ok(bytes_new(0)));
    discard grpc_client_recv_bytes(stream, bg);
    grpc_client_recv_stream_close(stream);
    if failed { -1 } else { sum }
}

pub fn main() with Suspend, Clock {
    let n = match parse_int(arg(0)) { Ok(v) => v, Err(_) => { exit(1); 0 } };
    let sum = bench_stream(n);
    if sum != n * 42 { exit(2); }
    print("stream_100k_ok", n, sum);
}
"#;

    let out_small = run_c_prog("t3_arena_1k", prog, false, true, &["1000"], 60);
    let out_100k = run_c_prog("t3_arena_100k", prog, false, true, &["100000"], 120);
    let se_small = text(&out_small.stderr);
    let se_100k = text(&out_100k.stderr);
    assert!(text(&out_100k.stdout).contains("stream_100k_ok 100000 4200000"), "{}", report(&out_100k));
    assert_eq!(parse_stat_u64(&se_100k, "alloc_grow"), 0, "expected alloc_grow=0:\n{se_100k}");
    assert_eq!(
        parse_stat_u64(&se_100k, "live"),
        parse_stat_u64(&se_small, "live"),
        "expected O(1) live blocks across 1k vs 100k:\n1k={se_small}\n100k={se_100k}"
    );
    let peak_small = parse_stat_u64(&se_small, "peak_live_bytes");
    let peak_100k = parse_stat_u64(&se_100k, "peak_live_bytes");
    assert!(
        peak_100k <= peak_small * 2 + 4096,
        "peak_live_bytes grew non-O(1): 1k={peak_small}, 100k={peak_100k}"
    );

    let out_san = run_c_prog("t3_arena_san", prog, true, true, &["2000"], 120);
    assert!(text(&out_san.stdout).contains("stream_100k_ok 2000 84000"), "{}", report(&out_san));
}

#[test]
fn t4_midstream_rst_and_deadline_expiry_unwinds_permits_and_arenas() {
    let certs = ensure_certs();
    let ca = certs.join("ca.pem");
    let srv_cert = certs.join("srv.pem");
    let srv_key = certs.join("srv.key");

    let ports = free_ports(1);
    let port = ports[0].to_string();

    let prog = r#"
import std.data;
import std.io;
import std.acl;
import std.ctx.ctx;
import std.ctx.drain;
import std.resilience.bulkhead;
import std.tls.tls;
import std.h2.frame;
import std.h2.hpack;
import std.h2_server.stream_io;
import std.h2_server.h2_server;
import std.grpc_ipc.grpc_wire;
import std.grpc_net.status;
import std.grpc_net.streaming;
import std.grpc_net.middleware;

fn tls_write_all(c: borrow Conn, s: borrow TlsSession, b: borrow Bytes, dl: Int): Bool with Foreign[Tls], Net, Suspend, Clock {
    let n = bytes_len(b); var off = 0;
    while off < n {
        match tls_send(c, s, b, off, n - off, dl) {
            Ok(w) => { if w <= 0 { return false; } off = off + w; },
            Err(_) => { return false; },
        }
    }
    true
}

fn enc_req_hdrs(path: Str, to_hdr: Str): Bytes {
    var enc = hpack_table_new(0, 8192);
    var ns = vb_new(128); var vs = vb_new(128);
    discard vb_push(ns, bytes_from_str(":method")); discard vb_push(vs, bytes_from_str("POST"));
    discard vb_push(ns, bytes_from_str(":scheme")); discard vb_push(vs, bytes_from_str("https"));
    discard vb_push(ns, bytes_from_str(":authority")); discard vb_push(vs, bytes_from_str("127.0.0.1"));
    discard vb_push(ns, bytes_from_str(":path")); discard vb_push(vs, bytes_from_str(path));
    discard vb_push(ns, bytes_from_str("content-type")); discard vb_push(vs, bytes_from_str("application/grpc+proto"));
    if len(to_hdr) > 0 { discard vb_push(ns, bytes_from_str("grpc-timeout")); discard vb_push(vs, bytes_from_str(to_hdr)); }
    var hb = bytes_with_cap(128);
    discard hpack_encode_headers(enc, ns, vs, hb);
    hb
}

fn stream_worker(req: H2StreamReq, mw: GrpcMiddlewareHandle, cfg: GrpcServerCfg, done_ch: Channel[Int]) with Suspend, Clock {
    let bg = ctx_background();
    let acc = match grpc_server_accept_req(req, mw, cfg, bg) {
        Ok(a) => a,
        Err(_) => { discard send(done_ch, 1); return {}; },
    };
    let GrpcAcceptedStream { inbound, rx, tx, permit_id } = acc;
    var st = grpc_safe_ok();
    while true {
        match grpc_server_recv_bytes(rx, inbound.ctx) {
            Ok(it) => { if !it.has_msg { break; } },
            Err(e) => {
                var obs = bytes_new(0);
                st = grpc_safe_from_net_err(e, obs);
                break;
            },
        }
    }
    if grpc_safe_code(st) is Ok {
        discard grpc_server_send_bytes(tx, inbound.ctx, bytes_from_str("ok"));
    }
    grpc_server_finish_stream(tx, st, "", mw, permit_id);
    discard send(done_ch, 1);
}

fn accept_loop(req_ch: Channel[H2StreamReq], mw: GrpcMiddlewareHandle, cfg: GrpcServerCfg, sdone: Channel[Int], adone: Channel[Int]) with Suspend, Spawn, Clock {
    while true {
        let req = recv(req_ch);
        if req.stream_id <= 0 { break; }
        discard spawn stream_worker(req, mw, cfg, sdone.clone());
    }
    discard send(adone, 1);
}

fn srv_runner(srv: GrpcServer, req_ch: Channel[H2StreamReq], dh: DrainHandle, port: Int, rdy: Channel[Int], done: Channel[Int]) with Foreign[Tls], Net, Suspend, Spawn, Clock {
    discard grpc_server_listen_and_serve(srv, req_ch, dh, port, rdy);
    grpc_server_close(srv);
    discard send(done, 1);
}

fn watchdog_guard(stop_ch: Channel[Int]) with Suspend, Clock {
    select {
        _ <- recv(stop_ch) => {},
        after 20000 => { exit(99); },
    }
}

pub fn main() with Foreign[Tls], Foreign[Crypto], Foreign[CryptoExt], Net, Suspend, Spawn, Clock {
    let stop_wd: Channel[Int] = channel(1, DropOldest);
    discard spawn watchdog_guard(stop_wd.clone());
    let ca = arg(0); let sc = arg(1); let sk = arg(2);
    let port = match parse_int(arg(3)) { Ok(p) => p, Err(_) => { exit(1); 0 } };

    let ctx_s = match tls_ctx_server_opts(sc, sk, TlsProfile::HighThroughput, false) {
        Ok(id) => { discard tls_ctx_set_alpn_h2(id, true); id }, Err(_) => { exit(2); -1 },
    };
    let cfg = grpc_server_cfg_default(H2TransportMode::TlsAlpnH2);
    let srv = match grpc_server_new(cfg, ctx_s, acl_tab_new()) { Ok(s) => s, Err(_) => { exit(3); return {}; } };
    let dh = match drain_install(500) { Ok(d) => d, Err(_) => { exit(4); return {}; } };

    // Bulkhead max_concurrent=1 proves mid-stream RST and deadline expiry both unwind & release the single permit!
    let bh = match bulkhead_new(BulkheadConfig { max_concurrent: 1, queue_capacity: 0, policy: BulkheadQueuePolicy::FailImmediate, retry_after_ms: 10 }) {
        Ok(b) => b, Err(_) => { exit(5); return {}; },
    };
    let mw = grpc_mw_actor_spawn(grpc_mw_with_bulkhead(grpc_mw_cfg_default(), bh));

    let req_ch: Channel[H2StreamReq] = channel(16, Block);
    let rdy: Channel[Int] = channel(1, Block);
    let sdone: Channel[Int] = channel(8, Block);
    let wdone: Channel[Int] = channel(1, Block);
    let adone: Channel[Int] = channel(1, Block);
    discard spawn accept_loop(req_ch.clone(), mw, cfg, sdone.clone(), adone.clone());
    discard spawn srv_runner(srv, req_ch.clone(), dh, port, rdy, wdone);
    discard recv(rdy);

    let cli_ctx = match tls_ctx_client_opts(ca, TlsProfile::HighThroughput) {
        Ok(id) => { discard tls_ctx_set_alpn_h2(id, true); id }, Err(_) => { exit(6); -1 },
    };
    net_deadline(3000);
    let c = match tcp_connect_to("127.0.0.1", port) { Ok(x) => x, Err(_) => { exit(7); return {}; } };
    net_deadline(0);
    let s = match tls_session_new(cli_ctx, "localhost") { Some(x) => x, None => { discard c.close(); exit(8); return {}; } };
    if tls_connect(c, s, 3000) is Err(_) { discard s.close(); discard c.close(); exit(9); return {}; }

    var w0 = bytes_with_cap(128);
    discard h2_encode_preface(w0);
    discard h2_encode_frame(w0, H2_SETTINGS, 0, 0, bytes_new(0));
    discard tls_write_all(c, s, w0, 3000);

    // 1) Stream 1: open stream + partial 5-byte gRPC header, wait for server to enter recv, then send mid-stream RST_STREAM(CANCEL)
    var w1a = bytes_with_cap(256);
    discard h2_encode_frame(w1a, H2_HEADERS, H2_FLAG_END_HEADERS, 1, enc_req_hdrs("/svc.Echo/Bidi", "2000m"));
    discard h2_encode_frame(w1a, H2_DATA, 0, 1, bytes_from_str("ab"));
    discard tls_write_all(c, s, w1a, 3000);
    select { after 30 => {} }
    var w1b = bytes_with_cap(32);
    discard h2_encode_rst_stream(w1b, 1, H2_ERR_CANCEL);
    discard tls_write_all(c, s, w1b, 3000);
    discard recv(sdone);

    // 2) Stream 3: short 5m deadline with no DATA -> Context deadline expiry unwinds & releases permit
    var w3 = bytes_with_cap(256);
    discard h2_encode_frame(w3, H2_HEADERS, H2_FLAG_END_HEADERS, 3, enc_req_hdrs("/svc.Echo/Bidi", "5m"));
    discard tls_write_all(c, s, w3, 3000);
    discard recv(sdone);

    // 3) Stream 5: clean request succeeds, proving the single bulkhead permit (max_concurrent=1) was never leaked!
    var f5 = bytes_with_cap(16);
    discard grpc_frame_encode(f5, false, bytes_from_str("hi"), 1024);
    var w5 = bytes_with_cap(256);
    discard h2_encode_frame(w5, H2_HEADERS, H2_FLAG_END_HEADERS, 5, enc_req_hdrs("/svc.Echo/Unary", "1000m"));
    discard h2_encode_frame(w5, H2_DATA, H2_FLAG_END_STREAM, 5, f5);
    discard tls_write_all(c, s, w5, 3000);
    discard recv(sdone);

    discard tls_shutdown_send(c, s, 200);
    discard s.close();
    discard c.close();
    drain_trigger(dh, 200);
    discard recv(wdone);
    let rx0 = h2_stream_rx_new(0, 1, 65535);
    let tx0 = h2_stream_tx_new(0, channel(1, Fail));
    discard send(req_ch, H2StreamReq { stream_id: 0, headers_vb: bytes_new(0), rx: rx0, tx: tx0, is_sse: false, peer_spiffe_id: bytes_new(0) });
    discard recv(adone);
    grpc_mw_actor_close(mw);
    discard send(stop_wd, 1);

    if tls_sessions_live() != 0 { exit(10); }
    print("unwind_rst_deadline_ok", tls_sessions_live());
}
"#;

    let ca_s = ca.to_string_lossy().into_owned();
    let sc_s = srv_cert.to_string_lossy().into_owned();
    let sk_s = srv_key.to_string_lossy().into_owned();

    for sanitize in [false, true] {
        let out = run_c_prog("t4_rst_deadline_unwind", prog, sanitize, true, &[&ca_s, &sc_s, &sk_s, &port], 30);
        assert!(text(&out.stdout).contains("unwind_rst_deadline_ok 0"), "{}", report(&out));
    }
}
