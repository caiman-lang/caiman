//! B-2388 (`std/grpc_ipc/`) + Cross-Package E2E (`std/apm` + `std/uds_tls` + `std/grpc_ipc`):
//! 1. Pure-Caiman proto3 + gRPC over `std/h2` + structured APM trailer unit parity (`interp` & `c`, `live == 0`).
//! 2. Cross-module `interp` vs `--run-c --from-mir` parity.
//! 3. E2E unary & server-streaming Protobuf RPCs over `AF_UNIX` `0600` + TLS 1.3 `mTLS` ALPN `h2` carrying real
//!    `std/apm` span telemetry (`live_delta == 0`), 0 `AF_INET`/`AF_INET6` sockets, `uds_tls_live() == 0`,
//!    and 0 ASan/UBSan/LSan leaks.
//! 4. E2E `AES-256-GCM` encrypted pipe (`uds_pipe_fds` + `uds_pipe_mtls_h2` + `aes256_gcm_seal`/`open`) carrying
//!    proto3 + gRPC + `traceparent` + `std/apm` telemetry (`live_delta == 0`), `uds_tls_live() == 0`, and 0 leaks.

mod common;

use common::{output_within, private_dir, scaled};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_FLAGS: &str = "-O0 -g -fsanitize=undefined,address -fno-omit-frame-pointer";
const MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];

static RUN_C: Mutex<()> = Mutex::new(());

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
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

fn no_findings(out: &Output) {
    let err = text(&out.stderr);
    if let Some(msg) = common::sanitizer_setup_error(&err) {
        panic!("{msg}\n{}", report(out));
    }
    for marker in MARKERS {
        assert!(!err.contains(marker), "sanitized run reported `{marker}`\n{}", report(out));
    }
}

fn cc_path() -> String {
    let macos_wrapper = repo_root().join("tools/macos/bin");
    if cfg!(target_os = "macos") && macos_wrapper.join("cc").is_file() {
        let cur = std::env::var("PATH").unwrap_or_default();
        format!("{}:{cur}", macos_wrapper.display())
    } else {
        std::env::var("PATH").unwrap_or_default()
    }
}

fn fresh_e2e_dir(label: &str) -> PathBuf {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    let root = ROOT.get_or_init(|| private_dir(&repo_root().join("scratch/grpc_uds_mtls_apm"), "e2e"));
    let dir = root.join(label);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("cannot create {}: {e}", dir.display()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
            .expect("chmod 0700 scratch dir");
    }
    dir
}

fn openssl_in(dir: &Path, args: &[&str]) {
    let out = Command::new("openssl")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("openssl command must be installed");
    assert!(
        out.status.success(),
        "openssl {} failed with {:?}: {}",
        args[0],
        out.status.code(),
        text(&out.stderr)
    );
}

fn make_mtls_certs(dir: &Path) {
    let ec = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes"];
    fs::write(
        dir.join("leaf.ext"),
        "subjectAltName=DNS:localhost\nbasicConstraints=CA:FALSE\nkeyUsage=digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth,clientAuth\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n",
    )
    .expect("write leaf.ext");

    let mut ca_args = vec!["req", "-x509"];
    ca_args.extend(ec);
    ca_args.extend([
        "-keyout",
        "ca.key",
        "-out",
        "ca.pem",
        "-days",
        "2",
        "-subj",
        "/CN=GrpcUdsMtls Test CA",
        "-addext",
        "basicConstraints=critical,CA:TRUE",
        "-addext",
        "keyUsage=critical,keyCertSign",
        "-addext",
        "subjectKeyIdentifier=hash",
        "-addext",
        "authorityKeyIdentifier=keyid:always",
    ]);
    openssl_in(dir, &ca_args);

    for (cert, key, cn) in [
        ("srv.pem", "srv.key", "/CN=localhost"),
        ("cli.pem", "cli.key", "/CN=client"),
    ] {
        let mut req_args = vec!["req", "-new"];
        req_args.extend(ec);
        req_args.extend(["-keyout", key, "-out", "leaf.csr", "-subj", cn]);
        openssl_in(dir, &req_args);
        openssl_in(
            dir,
            &[
                "x509",
                "-req",
                "-in",
                "leaf.csr",
                "-CA",
                "ca.pem",
                "-CAkey",
                "ca.key",
                "-CAcreateserial",
                "-out",
                cert,
                "-days",
                "2",
                "-extfile",
                "leaf.ext",
            ],
        );
    }
}

fn count_inet_sockets_for_pid(pid: u32) -> usize {
    #[cfg(target_os = "macos")]
    {
        if !Path::new("/usr/sbin/lsof").exists() {
            return 0;
        }
        let out = Command::new("/usr/sbin/lsof")
            .args(["-n", "-P", "-a", "-p", &pid.to_string(), "-i"])
            .output()
            .expect("run lsof");
        let s = text(&out.stdout);
        s.lines().skip(1).filter(|l| !l.trim().is_empty()).count()
    }
    #[cfg(target_os = "linux")]
    {
        let mut inodes = Vec::new();
        if let Ok(rd) = fs::read_dir(format!("/proc/{pid}/fd")) {
            for entry in rd.flatten() {
                if let Ok(link) = fs::read_link(entry.path()) {
                    let s = link.to_string_lossy();
                    if let Some(rest) = s.strip_prefix("socket:[") {
                        if let Some(ino) = rest.strip_suffix(']') {
                            inodes.push(ino.to_string());
                        }
                    }
                }
            }
        }
        let mut hits = 0usize;
        for table in ["tcp", "tcp6", "udp", "udp6"] {
            if let Ok(content) = fs::read_to_string(format!("/proc/{pid}/net/{table}")) {
                for line in content.lines().skip(1) {
                    let cols: Vec<&str> = line.split_whitespace().collect();
                    if let Some(ino) = cols.get(9) {
                        if inodes.iter().any(|i| i == ino) {
                            hits += 1;
                        }
                    }
                }
            }
        }
        hits
    }
}

fn write_e2e_pkg(dir: &Path, main_cm: &str) {
    fs::write(
        dir.join("caiman.toml"),
        "package = \"grpc_e2e_app\"\nlayer = 4\ndepends = [\"std\", \"apm\", \"uds_tls\", \"grpc_ipc\"]\n",
    )
    .expect("write caiman.toml");
    fs::write(dir.join("main.cm"), main_cm).expect("write main.cm");
}

fn run_caiman_test_json(rel_path: &str, limit: Duration) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(["test", "--json", rel_path]).current_dir(repo_root());
    output_within(&mut cmd, limit, &format!("caiman-proto test --json {rel_path}"))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn assert_all_units_pass_both_engines(rel_path: &str, min_units: usize) {
    let out = run_caiman_test_json(rel_path, scaled(300));
    let stdout = text(&out.stdout);
    let stderr = text(&out.stderr);
    assert!(
        out.status.success(),
        "{rel_path}: caiman-proto test --json failed (exit {:?})\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.status.code()
    );
    let mut interp_pass = 0usize;
    let mut c_pass = 0usize;
    for line in stdout.lines().filter(|l| l.starts_with('{')) {
        assert!(
            line.contains("\"verdict\":\"pass\"") && line.contains("\"agree\":true"),
            "{rel_path}: unit did not pass or engines disagreed:\n{line}"
        );
        if line.contains("\"engine\":\"interp\"") {
            interp_pass += 1;
        } else if line.contains("\"engine\":\"c\"") {
            assert!(
                line.contains("\"live\":0"),
                "{rel_path}: C unit leaked live blocks:\n{line}"
            );
            c_pass += 1;
        }
    }
    assert!(
        interp_pass >= min_units && c_pass >= min_units && interp_pass == c_pass,
        "{rel_path}: expected >= {min_units} passing units on both engines, got interp={interp_pass} c={c_pass}\nstdout:\n{stdout}"
    );
}

#[test]
fn protobuf_wire_and_depth_guards_pass_both_engines() {
    assert_all_units_pass_both_engines("std/grpc_ipc/protobuf.cm", 11);
}

#[test]
fn grpc_wire_framing_limits_and_deadlines_pass_both_engines() {
    assert_all_units_pass_both_engines("std/grpc_ipc/grpc_wire.cm", 11);
}

#[test]
fn apm_trailer_codec_passes_both_engines() {
    assert_all_units_pass_both_engines("std/grpc_ipc/apm_trailer.cm", 2);
}

#[test]
fn grpc_ipc_cross_module_interp_and_from_mir_c_agree() {
    let scratch = private_dir(&repo_root().join("scratch/grpc_uds_mtls_apm"), "mir");
    let prog = scratch.join("driver.cm");
    let src = r#"
import std.data;
import std.grpc_ipc.protobuf;
import std.grpc_ipc.grpc_wire;
import std.grpc_ipc.apm_trailer;

pub fn main() {
    var spans = grpc_apm_spans_new(2);
    let sp = GrpcApmSpan {
        span_id: 7, parent_span_id: 0, trace_id_hi: 1, trace_id_lo: 2,
        duration_ns: 4200, cpu_user_ns: 1100, allocs_delta: 0, bytes_new_delta: 0,
        live_delta: 0, flags: 1,
    };
    let pushed = grpc_apm_spans_push(spans, sp);
    let hex_trailer = match grpc_apm_pack_hex(spans) { Ok(s) => s, Err(_) => "err" };

    var req = bytes_with_cap(512);
    let pref_ok = grpc_h2_client_preface(req);
    var body = bytes_with_cap(64);
    let enc_ok = proto_encode_str(body, 1, "ping-e2e");
    let meta = GrpcCallMeta {
        method_path: "/apm.Collector/Report",
        authority: "localhost",
        traceparent: "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        timeout_ns: 250000000,
        max_msg_len: 4096,
    };
    let call_ok = grpc_ipc_encode_unary(req, 1, meta, body) is Ok(_);
    let dec_req = grpc_ipc_decode_request(req, 0, 4096, 1000);
    let req_path = match dec_req { Ok(d) => d.method_path, Err(_) => "err" };
    let exp_code = match grpc_ipc_decode_request(req, 0, 4096, 250000000) {
        Err(e) => grpc_status_code(e),
        Ok(_) => -1,
    };
    let big_code = match grpc_ipc_decode_request(req, 0, 4, 1000) {
        Err(e) => grpc_status_code(e),
        Ok(_) => -1,
    };

    var resp = bytes_with_cap(512);
    let spref_ok = grpc_h2_server_preface(resp);
    let r_ok = grpc_ipc_encode_unary_response(resp, 1, GrpcStatus::Ok, bytes_from_str("pong"), hex_trailer, 4096) is Ok(_);
    let rdec = grpc_ipc_decode_unary_deadline(resp, 0, 4096, 250000000, 1000);
    var out_spans = grpc_apm_spans_new(2);
    let unpacked = match rdec {
        Ok(r) => match grpc_apm_unpack_hex(r.apm_trailer, out_spans) { Ok(n) => n, Err(_) => -1 },
        Err(_) => -1,
    };
    let live_sum = grpc_apm_sum_live_delta(out_spans);

    print(pushed, pref_ok, enc_ok, call_ok, req_path, exp_code, big_code, spref_ok, r_ok, unpacked, live_sum);
}
"#;
    fs::write(&prog, src).expect("write driver.cm");

    let mut interp_cmd = Command::new(BIN);
    interp_cmd.arg(&prog).current_dir(repo_root());
    let interp = output_within(&mut interp_cmd, scaled(120), "caiman-proto interp driver.cm")
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(interp.status.success(), "interp failed: {}", text(&interp.stderr));
    let interp_out = text(&interp.stdout).trim().to_string();
    assert_eq!(
        interp_out,
        "true true true true /apm.Collector/Report 4 8 true true 1 0"
    );

    let mut mir_cmd = Command::new(BIN);
    mir_cmd
        .args(["--run-c", "--from-mir"])
        .arg(&prog)
        .current_dir(repo_root());
    let mir = output_within(&mut mir_cmd, scaled(120), "caiman-proto --run-c --from-mir driver.cm")
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(mir.status.success(), "--run-c --from-mir failed: {}", text(&mir.stderr));
    let mir_out = text(&mir.stdout).trim().to_string();
    assert_eq!(mir_out, interp_out, "--run-c --from-mir vs interp mismatch");
}

#[test]
fn e2e_af_unix_mtls_h2_unary_and_streaming_with_apm_telemetry() {
    let program = r#"import std.data;
import std.apm.apm;
import std.uds_tls.uds_tls;
import std.grpc_ipc.protobuf;
import std.grpc_ipc.grpc_wire;
import std.grpc_ipc.apm_trailer;

fn send_all(conn: borrow UdsTlsConn, buf: borrow Bytes): Bool with Foreign[UdsTls], Suspend, Clock {
    var off = 0;
    let total = bytes_len(buf);
    while off < total {
        match uds_tls_send(conn, buf, off, total - off, 5000) {
            Ok(n) => {
                if n <= 0 { return false; }
                off = off + n;
            },
            Err(_) => { return false; },
        }
    }
    true
}

fn h2_has_end_stream(wire: borrow Bytes, start_pos: Int, expect_preface: Bool): Bool {
    var p = start_pos;
    let total = bytes_len(wire);
    if expect_preface {
        if total < p + 24 { return false; }
        p = p + 24;
    }
    while p + 9 <= total {
        let flen = bytes_get_be(wire, p, 3);
        let ftype = widen(bytes_get(wire, p + 3));
        let flags = widen(bytes_get(wire, p + 4));
        if p + 9 + flen > total { return false; }
        p = p + 9 + flen;
        if ftype != 4 && ftype != 6 && ftype != 8 && (flags & 1) != 0 {
            return true;
        }
    }
    false
}

fn recv_h2_message(conn: borrow UdsTlsConn, wire: var Bytes, expect_preface: Bool): Bool with Foreign[UdsTls], Suspend, Clock {
    bytes_clear(wire);
    var scratch = bytes_new(16384);
    var steps = 0;
    while steps < 256 {
        if h2_has_end_stream(wire, 0, expect_preface) { return true; }
        match uds_tls_recv(conn, scratch, 5000) {
            Ok(n) => { bytes_push_copy(wire, scratch, 0, n); },
            Err(_) => { return false; },
        }
        steps = steps + 1;
    }
    false
}

fn record_proto_handler_span(rec: var Bytes, tp: ApmTraceparent, name: borrow Bytes, out_resp: var Bytes, req_bytes: borrow Bytes, msg_off: Int, msg_len: Int): Int with Foreign[ApmClock], Clock {
    let sh = apm_span_begin_trace(rec, tp, name);
    bytes_clear(out_resp);
    arena a budget 1024 {
        var tmp = bytes_new_in(a, 128);
        bytes_clear(tmp);
        if msg_len > 0 {
            let tg = proto_decode_tag(req_bytes, msg_off);
            if tg is Ok(t) {
                let sp = proto_decode_len_span(req_bytes, t.next_pos);
                if sp is Ok(s) {
                    let z = proto_span_slice(req_bytes, s.off, s.len);
                    discard proto_encode_bytes(tmp, 1, z);
                }
            }
        }
        if bytes_len(tmp) == 0 {
            discard proto_encode_str(tmp, 1, "stream-ok");
        }
        bytes_push_copy(out_resp, tmp, 0, bytes_len(tmp));
    }
    discard apm_span_end(rec, sh);
    sh
}

fn build_apm_hex(rec: borrow Bytes, sh: Int): Str {
    var spans = grpc_apm_spans_new(2);
    match apm_span_summary(rec, sh) {
        Some(sum) => {
            let gs = GrpcApmSpan {
                span_id: sum.span_id,
                parent_span_id: sum.parent_span_id,
                trace_id_hi: sum.trace_hi,
                trace_id_lo: sum.trace_lo,
                duration_ns: sum.duration_ns,
                cpu_user_ns: sum.cpu_user_ns_delta,
                allocs_delta: sum.allocs_delta,
                bytes_new_delta: sum.bytes_new_delta,
                live_delta: sum.live_delta,
                flags: sum.flags,
            };
            discard grpc_apm_spans_push(spans, gs);
        },
        None => {},
    }
    match grpc_apm_pack_hex(spans) { Ok(h) => h, Err(_) => "" }
}

fn handle_unary(conn: borrow UdsTlsConn, rec: var Bytes, wire: borrow Bytes) with Foreign[UdsTls], Foreign[ApmClock], Suspend, Clock {
    match grpc_ipc_decode_request(wire, 0, 4096, 1000) {
        Ok(req) => {
            let tp = match apm_parse_traceparent_str(req.traceparent) {
                Some(t) => t,
                None => ApmTraceparent { trace_hi: 1, trace_lo: 1, span_id: 1, flags: 1 },
            };
            var resp_proto = bytes_with_cap(256);
            let sname = bytes_from_str("unary_echo");
            let sh = record_proto_handler_span(rec, tp, sname, resp_proto, wire, req.msg_off, req.msg_len);
            let hex_t = build_apm_hex(rec, sh);
            var out = bytes_with_cap(1024);
            discard grpc_h2_server_preface(out);
            discard grpc_ipc_encode_unary_response(out, 1, GrpcStatus::Ok, resp_proto, hex_t, 4096);
            discard send_all(conn, out);
        },
        Err(_) => {
            var err_out = bytes_with_cap(256);
            discard grpc_ipc_encode_trailers_only(err_out, 1, GrpcStatus::InvalidArgument, "bad unary", "");
            discard send_all(conn, err_out);
        },
    }
}

fn handle_stream(conn: borrow UdsTlsConn, rec: var Bytes, wire: borrow Bytes) with Foreign[UdsTls], Foreign[ApmClock], Suspend, Clock {
    match grpc_ipc_decode_request(wire, 0, 4096, 1000) {
        Ok(req) => {
            let tp = match apm_parse_traceparent_str(req.traceparent) {
                Some(t) => t,
                None => ApmTraceparent { trace_hi: 1, trace_lo: 2, span_id: 2, flags: 1 },
            };
            var resp_proto = bytes_with_cap(256);
            let sname = bytes_from_str("stream_metrics");
            let sh = record_proto_handler_span(rec, tp, sname, resp_proto, wire, req.msg_off, req.msg_len);
            let hex_t = build_apm_hex(rec, sh);
            var out = bytes_with_cap(2048);
            discard grpc_ipc_encode_response_headers(out, 3);
            var i = 0;
            while i < 3 {
                var c_msg = bytes_with_cap(64);
                discard proto_encode_str(c_msg, 1, "metric-" + int_str(i));
                discard grpc_ipc_encode_data_frame(out, 3, false, c_msg, 4096);
                i = i + 1;
            }
            discard grpc_ipc_encode_trailers(out, 3, GrpcStatus::Ok, "", hex_t);
            discard send_all(conn, out);
        },
        Err(_) => {},
    }
}

fn srv_task(sctx: Int, ready: Channel[Str], done: Channel[Int]) with Foreign[UdsTls], Foreign[ApmClock], Suspend, Clock {
    match uds_listen_0600("safe/grpc.sock", 8) {
        Ok(l) => {
            discard send(ready, "LISTENING");
            match uds_accept_mtls_h2(sctx, l, -1, 5000) {
                Ok(c) => {
                    var rec = apm_recorder_new(16);
                    var wire = bytes_with_cap(8192);
                    if recv_h2_message(c, wire, true) {
                        handle_unary(c, rec, wire);
                    }
                    if recv_h2_message(c, wire, false) {
                        handle_stream(c, rec, wire);
                    }
                    discard uds_tls_shutdown(c, 5000);
                    discard c.close();
                },
                Err(_) => {},
            }
            discard l.close();
        },
        Err(_) => { discard send(ready, "LISTEN_ERR"); },
    }
    discard send(done, 1);
}

fn check_stream_resp(wire: borrow Bytes, len_before: Int) with Foreign[UdsTls] {
    // Skip server response HEADERS frame at 0
    let p0 = 9 + bytes_get_be(wire, 0, 3);
    var p = p0;
    var chunks = 0;
    while chunks < 3 {
        match grpc_ipc_decode_stream_chunk(wire, p, 4096) {
            Ok(gf) => {
                let tg = proto_decode_tag(wire, gf.msg_off);
                if tg is Ok(t) {
                    let sp = proto_decode_len_span(wire, t.next_pos);
                    if sp is Ok(s) {
                        let txt = proto_decode_str(wire, s.off, s.len);
                        if txt is Ok(val) {
                            if val == "metric-" + int_str(chunks) { chunks = chunks + 1; }
                        }
                    }
                }
                p = gf.next_pos;
            },
            Err(_) => { break; },
        }
    }
    // Decode trailing HEADERS containing grpc-status + x-caiman-apm
    var dummy = bytes_with_cap(256);
    discard grpc_ipc_encode_response_headers(dummy, 3);
    bytes_push_copy(dummy, wire, p, len_before - p);
    var spans = grpc_apm_spans_new(4);
    match grpc_ipc_decode_unary(dummy, 0, 4096, 1000) {
        Ok(rm) => {
            let cnt = match grpc_apm_unpack_hex(rm.apm_trailer, spans) { Ok(n) => n, Err(_) => -1 };
            let sum_live = grpc_apm_sum_live_delta(spans);
            var dur_ok = false;
            if grpc_apm_spans_get(spans, 0) is Ok(sp0) { dur_ok = sp0.duration_ns >= 0; }
            print("stream_chunks", chunks, "status", grpc_status_code(rm.grpc_status), "spans", cnt, "live_delta", sum_live, "dur_ok", dur_ok);
        },
        Err(_) => { print("stream_decode_err"); },
    }
}

pub fn main() with Foreign[UdsTls], Foreign[ApmClock], Spawn, Suspend, Clock, Disk {
    let sctx = match uds_tls_ctx_server("srv.pem", "srv.key", "ca.pem") { Ok(i) => i, Err(_) => -1 };
    let cctx = match uds_tls_ctx_client("ca.pem", "cli.pem", "cli.key") { Ok(i) => i, Err(_) => -1 };
    let ready = channel(4, Block);
    let done = channel(2, Block);
    spawn srv_task(sctx, ready.clone(), done.clone());
    discard recv(ready);

    match uds_connect_mtls_h2(cctx, "safe/grpc.sock", "localhost", -1, 5000) {
        Ok(c) => {
            print("OPEN_HOLD");
            var hold = bytes_new(8);
            discard stdin_read(hold, 0, 8);

            // 1) Unary RPC with W3C traceparent
            let tp = ApmTraceparent { trace_hi: 123456789, trace_lo: 987654321, span_id: 4242, flags: 1 };
            let tp_str = apm_format_traceparent_str(tp);
            var req1 = bytes_with_cap(512);
            discard grpc_h2_client_preface(req1);
            var pb1 = bytes_with_cap(64);
            discard proto_encode_str(pb1, 1, "hello-mtls-h2");
            let meta1 = GrpcCallMeta { method_path: "/apm.Collector/UnaryEcho", authority: "localhost", traceparent: tp_str, timeout_ns: 500000000, max_msg_len: 4096 };
            discard grpc_ipc_encode_unary(req1, 1, meta1, pb1);
            discard send_all(c, req1);

            var rwire = bytes_with_cap(4096);
            if recv_h2_message(c, rwire, false) {
                var spans1 = grpc_apm_spans_new(4);
                match grpc_ipc_decode_unary(rwire, 0, 4096, 1000) {
                    Ok(rm) => {
                        let cnt = match grpc_apm_unpack_hex(rm.apm_trailer, spans1) { Ok(n) => n, Err(_) => -1 };
                        let sum_live = grpc_apm_sum_live_delta(spans1);
                        var dur_ok = false;
                        var parent_ok = false;
                        if grpc_apm_spans_get(spans1, 0) is Ok(sp0) {
                            dur_ok = sp0.duration_ns >= 0;
                            parent_ok = sp0.parent_span_id == 4242 && sp0.trace_id_hi == 123456789;
                        }
                        var echo = "";
                        if proto_decode_tag(rwire, rm.msg_off) is Ok(tg) {
                            if proto_decode_len_span(rwire, tg.next_pos) is Ok(ls) {
                                if proto_decode_str(rwire, ls.off, ls.len) is Ok(s) { echo = s; }
                            }
                        }
                        print("unary_echo", echo, "status", grpc_status_code(rm.grpc_status), "spans", cnt, "live_delta", sum_live, "dur_ok", dur_ok, "parent_ok", parent_ok);
                    },
                    Err(_) => { print("unary_err"); },
                }
            }

            // 2) Server-streaming RPC over the same mTLS h2 connection
            var req2 = bytes_with_cap(512);
            var pb2 = bytes_with_cap(64);
            discard proto_encode_str(pb2, 1, "metrics");
            let meta2 = GrpcCallMeta { method_path: "/apm.Collector/StreamMetrics", authority: "localhost", traceparent: tp_str, timeout_ns: 500000000, max_msg_len: 4096 };
            discard grpc_ipc_encode_unary(req2, 3, meta2, pb2);
            discard send_all(c, req2);
            if recv_h2_message(c, rwire, false) {
                check_stream_resp(rwire, bytes_len(rwire));
            }
            discard uds_tls_shutdown(c, 5000);
            discard c.close();
        },
        Err(_) => { print("connect_err"); },
    }
    discard recv(done);
    print("uds_live", uds_tls_live());
}
"#;
    let dir = fresh_e2e_dir("af_unix_e2e");
    make_mtls_certs(&dir);
    let safe_dir = dir.join("safe");
    fs::create_dir_all(&safe_dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&safe_dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
    write_e2e_pkg(&dir, program);

    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    let mut cmd = Command::new(BIN);
    cmd.args(["--run-c", "main.cm"])
        .current_dir(&dir)
        .env("PATH", cc_path())
        .env("CAIMAN_CFLAGS", SAN_FLAGS)
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn e2e af_unix");
    let mut rd = BufReader::new(child.stdout.take().unwrap());
    let mut err_pipe = child.stderr.take().unwrap();
    let mut line = String::new();
    let mut seen = Vec::new();
    loop {
        line.clear();
        let n = rd.read_line(&mut line).expect("read stdout");
        if n == 0 {
            let mut e = String::new();
            err_pipe.read_to_string(&mut e).ok();
            panic!("child exited early: {seen:?}\nstderr:\n{e}");
        }
        let trimmed = line.trim().to_string();
        if trimmed == "OPEN_HOLD" {
            break;
        }
        seen.push(trimmed);
    }

    let inet = count_inet_sockets_for_pid(child.id());
    assert_eq!(inet, 0, "expected 0 AF_INET/AF_INET6 sockets, found {inet}");

    {
        let mut stdin = child.stdin.take().unwrap();
        let _ = stdin.write_all(b"\n");
    }
    let mut rest = String::new();
    rd.read_to_string(&mut rest).unwrap();
    let mut err = String::new();
    err_pipe.read_to_string(&mut err).unwrap();
    let status = child.wait().unwrap();
    let out = Output {
        status,
        stdout: format!("{}\n{rest}", seen.join("\n")).into_bytes(),
        stderr: err.into_bytes(),
    };
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_findings(&out);
    let stdout = text(&out.stdout);
    for want in [
        "unary_echo hello-mtls-h2 status 0 spans 1 live_delta 0 dur_ok true parent_ok true",
        "stream_chunks 3 status 0 spans 1 live_delta 0 dur_ok true",
        "uds_live 0",
    ] {
        assert!(stdout.lines().any(|l| l == want), "missing `{want}`\n{}", report(&out));
    }
}

#[test]
fn e2e_pipe_aes256_gcm_grpc_with_apm_telemetry() {
    let program = r#"import std.data;
import std.apm.apm;
import std.uds_tls.uds_tls;
import std.grpc_ipc.protobuf;
import std.grpc_ipc.grpc_wire;
import std.grpc_ipc.apm_trailer;

fn send_gcm_frame(conn: borrow UdsTlsConn, key: borrow Bytes, nonce: borrow Bytes, aad: borrow Bytes, pt: borrow Bytes): Bool with Foreign[UdsTls], Suspend, Clock {
    match aes256_gcm_seal(key, nonce, aad, pt) {
        Ok(ct_tag) => {
            var pkt = bytes_with_cap(4 + bytes_len(ct_tag));
            bytes_push_be(pkt, 4, bytes_len(ct_tag));
            bytes_push_copy(pkt, ct_tag, 0, bytes_len(ct_tag));
            var off = 0;
            let total = bytes_len(pkt);
            while off < total {
                match uds_tls_send(conn, pkt, off, total - off, 5000) {
                    Ok(n) => { if n <= 0 { return false; } off = off + n; },
                    Err(_) => { return false; },
                }
            }
            true
        },
        Err(_) => false,
    }
}

fn recv_exact(conn: borrow UdsTlsConn, out: var Bytes, need: Int): Bool with Foreign[UdsTls], Suspend, Clock {
    var scratch = bytes_new(16384);
    while bytes_len(out) < need {
        match uds_tls_recv(conn, scratch, 5000) {
            Ok(n) => { bytes_push_copy(out, scratch, 0, n); },
            Err(_) => { return false; },
        }
    }
    true
}

fn recv_gcm_frame(conn: borrow UdsTlsConn, key: borrow Bytes, nonce: borrow Bytes, aad: borrow Bytes, out_pt: var Bytes): Bool with Foreign[UdsTls], Suspend, Clock {
    var raw = bytes_with_cap(4096);
    if !recv_exact(conn, raw, 4) { return false; }
    let ct_len = bytes_get_be(raw, 0, 4);
    if ct_len < 16 || ct_len > 65536 { return false; }
    if !recv_exact(conn, raw, 4 + ct_len) { return false; }
    var ct_tag = bytes_with_cap(ct_len);
    bytes_push_copy(ct_tag, raw, 4, ct_len);
    match aes256_gcm_open(key, nonce, aad, ct_tag) {
        Ok(pt) => {
            bytes_clear(out_pt);
            bytes_push_copy(out_pt, pt, 0, bytes_len(pt));
            true
        },
        Err(_) => false,
    }
}

fn handler_span_zero_live(rec: var Bytes, tp: ApmTraceparent, req_wire: borrow Bytes, msg_off: Int, msg_len: Int, resp_proto: var Bytes): Int with Foreign[ApmClock], Clock {
    let sname = bytes_from_str("pipe_gcm_rpc");
    let sh = apm_span_begin_trace(rec, tp, sname);
    bytes_clear(resp_proto);
    arena a budget 1024 {
        var tmp = bytes_new_in(a, 128);
        bytes_clear(tmp);
        if msg_len > 0 {
            if proto_decode_tag(req_wire, msg_off) is Ok(tg) {
                if proto_decode_len_span(req_wire, tg.next_pos) is Ok(ls) {
                    discard proto_encode_bytes(tmp, 1, proto_span_slice(req_wire, ls.off, ls.len));
                }
            }
        }
        bytes_push_copy(resp_proto, tmp, 0, bytes_len(tmp));
    }
    discard apm_span_end(rec, sh);
    sh
}

fn pipe_srv_task(sctx: Int, sr: Int, sw: Int, done: Channel[Int]) with Foreign[UdsTls], Foreign[ApmClock], Suspend, Clock {
    let key = bytes_from_str("0123456789abcdef0123456789abcdef");
    let nonce_req = bytes_from_str("nonce-req-01");
    let nonce_resp = bytes_from_str("nonce-rsp-02");
    let aad = bytes_from_str("grpc-pipe-aes256-gcm");
    match uds_pipe_mtls_h2(sctx, sr, sw, "", -1, 5000) {
        Ok(c) => {
            var req_wire = bytes_with_cap(4096);
            if recv_gcm_frame(c, key, nonce_req, aad, req_wire) {
                match grpc_ipc_decode_request(req_wire, 0, 4096, 1000) {
                    Ok(req) => {
                        var rec = apm_recorder_new(8);
                        let tp = match apm_parse_traceparent_str(req.traceparent) {
                            Some(t) => t,
                            None => ApmTraceparent { trace_hi: 1, trace_lo: 1, span_id: 1, flags: 1 },
                        };
                        var resp_proto = bytes_with_cap(256);
                        let sh = handler_span_zero_live(rec, tp, req_wire, req.msg_off, req.msg_len, resp_proto);
                        var spans = grpc_apm_spans_new(2);
                        if apm_span_summary(rec, sh) is Some(sum) {
                            discard grpc_apm_spans_push(spans, GrpcApmSpan {
                                span_id: sum.span_id, parent_span_id: sum.parent_span_id,
                                trace_id_hi: sum.trace_hi, trace_id_lo: sum.trace_lo,
                                duration_ns: sum.duration_ns, cpu_user_ns: sum.cpu_user_ns_delta,
                                allocs_delta: sum.allocs_delta, bytes_new_delta: sum.bytes_new_delta,
                                live_delta: sum.live_delta, flags: sum.flags,
                            });
                        }
                        let hex_t = match grpc_apm_pack_hex(spans) { Ok(h) => h, Err(_) => "" };
                        var resp_wire = bytes_with_cap(1024);
                        discard grpc_h2_server_preface(resp_wire);
                        discard grpc_ipc_encode_unary_response(resp_wire, 1, GrpcStatus::Ok, resp_proto, hex_t, 4096);
                        discard send_gcm_frame(c, key, nonce_resp, aad, resp_wire);
                    },
                    Err(_) => {},
                }
            }
            discard uds_tls_shutdown(c, 5000);
            discard c.close();
        },
        Err(_) => {},
    }
    discard send(done, 1);
}

pub fn main() with Foreign[UdsTls], Foreign[ApmClock], Spawn, Suspend, Clock {
    let sctx = match uds_tls_ctx_server("srv.pem", "srv.key", "ca.pem") { Ok(i) => i, Err(_) => -1 };
    let cctx = match uds_tls_ctx_client("ca.pem", "cli.pem", "cli.key") { Ok(i) => i, Err(_) => -1 };
    let key = bytes_from_str("0123456789abcdef0123456789abcdef");
    let nonce_req = bytes_from_str("nonce-req-01");
    let nonce_resp = bytes_from_str("nonce-rsp-02");
    let aad = bytes_from_str("grpc-pipe-aes256-gcm");

    var pfds = bytes_new(32);
    if uds_pipe_fds(pfds) is Ok(_) {
        let sr = uds_fd_at(pfds, 0);
        let sw = uds_fd_at(pfds, 1);
        let cr = uds_fd_at(pfds, 2);
        let cw = uds_fd_at(pfds, 3);
        let done = channel(2, Block);
        spawn pipe_srv_task(sctx, sr, sw, done.clone());

        match uds_pipe_mtls_h2(cctx, cr, cw, "localhost", -1, 5000) {
            Ok(c) => {
                let tp = ApmTraceparent { trace_hi: 777, trace_lo: 888, span_id: 99, flags: 1 };
                let tp_str = apm_format_traceparent_str(tp);
                var req_wire = bytes_with_cap(512);
                discard grpc_h2_client_preface(req_wire);
                var pb = bytes_with_cap(64);
                discard proto_encode_str(pb, 1, "pipe-gcm-secret");
                let meta = GrpcCallMeta { method_path: "/apm.Collector/PipeUnary", authority: "localhost", traceparent: tp_str, timeout_ns: 500000000, max_msg_len: 4096 };
                discard grpc_ipc_encode_unary(req_wire, 1, meta, pb);
                discard send_gcm_frame(c, key, nonce_req, aad, req_wire);

                var resp_wire = bytes_with_cap(2048);
                if recv_gcm_frame(c, key, nonce_resp, aad, resp_wire) {
                    var spans = grpc_apm_spans_new(4);
                    match grpc_ipc_decode_unary(resp_wire, 0, 4096, 1000) {
                        Ok(rm) => {
                            let cnt = match grpc_apm_unpack_hex(rm.apm_trailer, spans) { Ok(n) => n, Err(_) => -1 };
                            let sum_live = grpc_apm_sum_live_delta(spans);
                            var dur_ok = false;
                            var parent_ok = false;
                            if grpc_apm_spans_get(spans, 0) is Ok(sp0) {
                                dur_ok = sp0.duration_ns >= 0;
                                parent_ok = sp0.parent_span_id == 99 && sp0.trace_id_hi == 777;
                            }
                            var echo = "";
                            if proto_decode_tag(resp_wire, rm.msg_off) is Ok(tg) {
                                if proto_decode_len_span(resp_wire, tg.next_pos) is Ok(ls) {
                                    if proto_decode_str(resp_wire, ls.off, ls.len) is Ok(s) { echo = s; }
                                }
                            }
                            print("pipe_echo", echo, "status", grpc_status_code(rm.grpc_status), "spans", cnt, "live_delta", sum_live, "dur_ok", dur_ok, "parent_ok", parent_ok);
                        },
                        Err(_) => { print("pipe_decode_err"); },
                    }
                }
                discard uds_tls_shutdown(c, 5000);
                discard c.close();
            },
            Err(_) => { print("pipe_conn_err"); },
        }
        discard recv(done);
    }
    print("uds_live", uds_tls_live());
}
"#;
    let dir = fresh_e2e_dir("pipe_gcm_e2e");
    make_mtls_certs(&dir);
    write_e2e_pkg(&dir, program);

    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    let mut cmd = Command::new(BIN);
    cmd.args(["--run-c", "main.cm"])
        .current_dir(&dir)
        .env("PATH", cc_path())
        .env("CAIMAN_CFLAGS", SAN_FLAGS)
        .env("ASAN_OPTIONS", "detect_leaks=1");
    let out = output_within(&mut cmd, scaled(300), "caiman-proto --run-c main.cm (pipe aes256-gcm)")
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_findings(&out);
    let stdout = text(&out.stdout);
    for want in [
        "pipe_echo pipe-gcm-secret status 0 spans 1 live_delta 0 dur_ok true parent_ok true",
        "uds_live 0",
    ] {
        assert!(stdout.lines().any(|l| l == want), "missing `{want}`\n{}", report(&out));
    }
}
