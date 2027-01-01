//! B-2520 (`std/grpc_net/client_pool.cm`): multiplexed TLS 1.3 H2 channel pool, P2C, GOAWAY drain,
//! jittered backoff, keepalive PING, CircuitBreaker + Bulkhead, IdempotentReadWitness E0706/E0408, and docs.

mod common;

use common::{free_ports, output_within, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const O2_FLAGS: &str = "-O2 -ffp-contract=off";
const SAN_FLAGS: &str = "-fsanitize=address,undefined -fno-omit-frame-pointer -O2 -ffp-contract=off";

static SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("caiman_grpc_pool_{tag}_{}_{}", std::process::id(), n));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create tempdir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn assert_ok(out: &Output, label: &str) {
    assert!(
        out.status.success(),
        "{label} failed with {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    );
}

fn cc_path_with_san_env(root: &Path) -> (String, Option<String>) {
    let cur = std::env::var("PATH").unwrap_or_default();
    let hb = root.join("tools/macos/bin");
    if cfg!(target_os = "macos") && hb.join("cc").exists() {
        (format!("{}:{}", hb.display(), cur), Some(hb.join("cc").display().to_string()))
    } else {
        (cur, None)
    }
}

fn run_bin(args: &[&str], sanitize: bool, stats: bool) -> Output {
    let root = repo_root();
    let (path_val, cc_val) = cc_path_with_san_env(&root);
    let mut cmd = Command::new(BIN);
    cmd.args(args)
        .current_dir(&root)
        .env("PATH", path_val)
        .env("CAIMAN_LINT", "deny")
        .env("CAIMAN_CFLAGS", if sanitize { SAN_FLAGS } else { O2_FLAGS });
    if let Some(cc) = cc_val {
        if sanitize {
            cmd.env("CC", cc);
            cmd.env("ASAN_OPTIONS", "detect_leaks=1");
        }
    } else if sanitize {
        cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    }
    if stats {
        cmd.env("CAIMAN_STATS", "1");
    }
    output_within(&mut cmd, scaled(45), &format!("caiman-proto {:?}", args)).unwrap_or_else(|e| panic!("{e}"))
}

fn generate_certs(dir: &Path) -> (PathBuf, PathBuf, PathBuf, PathBuf, PathBuf) {
    let ca_key = dir.join("ca.key");
    let ca_crt = dir.join("ca.crt");
    let srv_key = dir.join("srv.key");
    let srv_csr = dir.join("srv.csr");
    let srv_crt = dir.join("srv.crt");
    let cli_key = dir.join("cli.key");
    let cli_csr = dir.join("cli.csr");
    let cli_crt = dir.join("cli.crt");
    let srv_ext = dir.join("srv.ext");
    let cli_ext = dir.join("cli.ext");

    fs::write(
        &srv_ext,
        "basicConstraints=CA:FALSE\nkeyUsage=digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\nsubjectAltName=IP:127.0.0.1,DNS:localhost\n",
    )
    .expect("write srv.ext");
    fs::write(
        &cli_ext,
        "basicConstraints=CA:FALSE\nkeyUsage=digitalSignature\nextendedKeyUsage=clientAuth\nsubjectAltName=URI:spiffe://local/client\n",
    )
    .expect("write cli.ext");

    let run_ssl = |args: &[&str]| {
        let out = Command::new("openssl").args(args).output().expect("openssl");
        assert_ok(&out, "openssl");
    };

    run_ssl(&["genrsa", "-out", ca_key.to_str().unwrap(), "2048"]);
    run_ssl(&[
        "req", "-x509", "-new", "-nodes", "-key", ca_key.to_str().unwrap(),
        "-sha256", "-days", "2", "-subj", "/CN=CaimanTestCA",
        "-out", ca_crt.to_str().unwrap(),
    ]);

    run_ssl(&["genrsa", "-out", srv_key.to_str().unwrap(), "2048"]);
    run_ssl(&[
        "req", "-new", "-key", srv_key.to_str().unwrap(),
        "-subj", "/CN=127.0.0.1", "-out", srv_csr.to_str().unwrap(),
    ]);
    run_ssl(&[
        "x509", "-req", "-in", srv_csr.to_str().unwrap(),
        "-CA", ca_crt.to_str().unwrap(), "-CAkey", ca_key.to_str().unwrap(), "-CAcreateserial",
        "-out", srv_crt.to_str().unwrap(), "-days", "2", "-sha256",
        "-extfile", srv_ext.to_str().unwrap(),
    ]);

    run_ssl(&["genrsa", "-out", cli_key.to_str().unwrap(), "2048"]);
    run_ssl(&[
        "req", "-new", "-key", cli_key.to_str().unwrap(),
        "-subj", "/CN=client", "-out", cli_csr.to_str().unwrap(),
    ]);
    run_ssl(&[
        "x509", "-req", "-in", cli_csr.to_str().unwrap(),
        "-CA", ca_crt.to_str().unwrap(), "-CAkey", ca_key.to_str().unwrap(), "-CAcreateserial",
        "-out", cli_crt.to_str().unwrap(), "-days", "2", "-sha256",
        "-extfile", cli_ext.to_str().unwrap(),
    ]);

    (ca_crt, srv_crt, srv_key, cli_crt, cli_key)
}

#[test]
fn grpc_pool_manifest_docs_and_limits() {
    let root = repo_root();
    let spec = fs::read_to_string(root.join("docs/spec/STD_GRPC_NET.md")).expect("STD_GRPC_NET.md");
    assert!(spec.contains("Status: current"));
    assert!(spec.contains("Area: std"));
    assert!(spec.contains("Covers: std/grpc_net/, prototype/src/proto_gen.rs"));

    let map = fs::read_to_string(root.join("DOCS_MAP.md")).expect("DOCS_MAP.md");
    assert!(map.contains("`docs/spec/STD_GRPC_NET.md`"));

    for rel in ["std/grpc_net/client_pool.cm", "std/grpc_net/loopback.cm"] {
        let s = fs::read_to_string(root.join(rel)).expect(rel);
        assert!(!s.contains("@foreign"), "{rel} must have 0 @foreign");
        assert!(!s.contains("// allow:"), "{rel} must have 0 // allow: overrides");
        assert!(!s.contains("// core:"), "{rel} must have 0 // core: comments");
        assert!(!s.to_ascii_lowercase().contains("fiber"), "{rel} must use riverflow terminology");
    }

    let lint = run_bin(&["--lint-report", "--lint-deny", "std/grpc_net/client_pool.cm", "std/grpc_net/loopback.cm"], false, false);
    assert_ok(&lint, "lint-deny client_pool & loopback");

    let doc_lint = Command::new("python3").args(["tools/docs_lint.py"]).current_dir(&root).output().expect("docs_lint");
    assert_ok(&doc_lint, "docs_lint.py");
    let doc_chk = Command::new("python3").args(["tools/docs_check.py"]).current_dir(&root).output().expect("docs_check");
    assert_ok(&doc_chk, "docs_check.py");
}

#[test]
fn grpc_pool_unit_tests_and_witness_compile_fail() {
    let both = run_bin(&["test", "--engine", "both", "std/grpc_net/client_pool.cm"], false, false);
    assert_ok(&both, "caiman-proto test --engine both std/grpc_net/client_pool.cm");

    let tmp = TempDir::new("witness_neg");
    let forge_cm = tmp.path().join("forge.cm");
    fs::write(
        &forge_cm,
        r#"
import std.resilience.types;
fn main(): Int {
    let w = IdempotentReadWitness { digest: 42 };
    hedge_witness_digest(w)
}
"#,
    )
    .expect("write forge.cm");
    let out_forge = run_bin(&["--run-c", forge_cm.to_str().unwrap()], false, false);
    assert!(!out_forge.status.success(), "forging IdempotentReadWitness must fail");
    let err_forge = format!("{}{}", text(&out_forge.stdout), text(&out_forge.stderr));
    assert!(err_forge.contains("E0706"), "expected E0706 on forged witness, got:\n{err_forge}");

    let non_idem_cm = tmp.path().join("non_idem.cm");
    fs::write(
        &non_idem_cm,
        r#"
import std.data;
import std.io;
import std.resilience.types;
idempotent fn bad_witness(req: borrow Bytes): IdempotentReadWitness {
    let _t = monotonic_ms();
    hedge_read_witness(req)
}
fn main(): Int {
    let w = bad_witness(bytes_from_str("x"));
    hedge_witness_digest(w)
}
"#,
    )
    .expect("write non_idem.cm");
    let out_idem = run_bin(&["--run-c", non_idem_cm.to_str().unwrap()], false, false);
    assert!(!out_idem.status.success(), "non-idempotent witness helper must fail");
    let err_idem = format!("{}{}", text(&out_idem.stdout), text(&out_idem.stderr));
    assert!(err_idem.contains("E0408"), "expected E0408 on clock-calling idempotent fn, got:\n{err_idem}");
}

#[test]
fn grpc_pool_multiplex_64_streams_tls_and_clean_close() {
    let ports = free_ports(1);
    let port = ports[0];
    let tmp = TempDir::new("tls64");
    let (ca_crt, srv_crt, srv_key, cli_crt, cli_key) = generate_certs(tmp.path());

    let prog = tmp.path().join("pool_64.cm");
    fs::write(
        &prog,
        format!(
            r#"
import std.data;
import std.io;
import std.acl;
import std.ctx.ctx;
import std.ctx.drain;
import std.tls.tls;
import std.dns.cache;
import std.dns.resolve;
import std.resilience.types;
import std.resilience.breaker;
import std.resilience.bulkhead;
import std.grpc_ipc.grpc_wire;
import std.h2_server.stream_io;
import std.h2_server.h2_server;
import std.grpc_net.status;
import std.grpc_net.streaming;
import std.grpc_net.middleware;
import std.grpc_net.client_pool;

struct EchoHandler {{ tag: Int }}

impl GrpcByteHandler for EchoHandler {{
    fn method_shape(borrow self, path: Str): Int {{
        if path == "/echo.Echo/Say" {{ 0 }} else {{ -1 }}
    }}
    fn handle_unary(borrow self, ctx: borrow Context, method: Str, req_proto: borrow Bytes): Result[GrpcSafeStatus, Bytes] with Suspend, Clock {{
        let _ = self.tag; let _ = ctx; let _ = method;
        var out = bytes_with_cap(bytes_len(req_proto) + 3);
        bytes_push_copy(out, bytes_from_str("ok:"), 0, 3);
        bytes_push_copy(out, req_proto, 0, bytes_len(req_proto));
        Ok(out)
    }}
    fn handle_server_stream(borrow self, ctx: borrow Context, method: Str, req_proto: borrow Bytes, tx: borrow GrpcServerSendStream): Result[GrpcSafeStatus, GrpcStreamSummary] with Suspend, Clock {{
        let _ = self.tag; let _ = ctx; let _ = method; let _ = req_proto; let _ = tx;
        Err(grpc_safe_status(GrpcStatus::Unimplemented, "unimplemented", 0))
    }}
    fn handle_client_stream(borrow self, ctx: borrow Context, method: Str, rx: borrow GrpcServerRecvStream): Result[GrpcSafeStatus, Bytes] with Suspend, Clock {{
        let _ = self.tag; let _ = ctx; let _ = method; let _ = rx;
        Err(grpc_safe_status(GrpcStatus::Unimplemented, "unimplemented", 0))
    }}
    fn handle_bidi_stream(borrow self, ctx: borrow Context, method: Str, rx: borrow GrpcServerRecvStream, tx: borrow GrpcServerSendStream): Result[GrpcSafeStatus, GrpcStreamSummary] with Suspend, Clock {{
        let _ = self.tag; let _ = ctx; let _ = method; let _ = rx; let _ = tx;
        Err(grpc_safe_status(GrpcStatus::Unimplemented, "unimplemented", 0))
    }}
}}

fn srv_worker(req_ch: Channel[H2StreamReq], stop_ch: Channel[Int], mw: GrpcMiddlewareHandle, cfg: GrpcServerCfg, done_ch: Channel[Int]) with Suspend, Clock {{
    let h = EchoHandler {{ tag: 1 }};
    let root = ctx_background();
    while true {{
        let got = select {{
            req <- recv(req_ch) => {{ discard grpc_server_dispatch_req(req, mw, cfg, root, h); 1 }},
            _s <- recv(stop_ch) => 0,
        }};
        if got == 0 {{ break; }}
    }}
    discard send(done_ch, 1);
}}

fn srv_accept_loop(own srv: GrpcServer, dh: DrainHandle, port: Int, rch: Channel[Int], mw: GrpcMiddlewareHandle, cfg: GrpcServerCfg, sd_ch: Channel[Int]) with Foreign[Tls], Net, Suspend, Spawn, Clock {{
    let req_ch: Channel[H2StreamReq] = channel(128, Block);
    let stop_ch: Channel[Int] = channel(8, Block);
    let wdone: Channel[Int] = channel(8, Block);
    var w = 0;
    while w < 4 {{
        discard spawn srv_worker(req_ch.clone(), stop_ch.clone(), mw, cfg, wdone.clone());
        w = w + 1;
    }}
    discard grpc_server_listen_and_serve(srv, req_ch, dh, port, rch);
    var j = 0;
    while j < 4 {{ discard send(stop_ch, 1); j = j + 1; }}
    j = 0;
    while j < 4 {{ discard recv(wdone); j = j + 1; }}
    grpc_server_close(srv);
    discard send(sd_ch, 1);
}}

fn rpc_batch(pool: GrpcChannelPool, base: Int, count: Int, ok_ch: Channel[Int]) with Net, Suspend, Clock, Foreign[Tls] {{
    var i = 0;
    var passed = 0;
    let ds = match ctx_timeout(ctx_background(), 5000) {{ Ok(s) => s, Err(_) => {{ discard send(ok_ch, 0); return {{}}; }} }};
    let ctx = scope_ctx(ds);
    while i < count {{
        let msg = bytes_from_str("p-" + int_str(base + i));
        match grpc_pool_call_unary(pool, ctx, "/echo.Echo/Say", msg) {{
            Ok(resp) => {{ if bytes_eq_str(resp, "ok:p-" + int_str(base + i)) {{ passed = passed + 1; }} }},
            Err(_) => {{}},
        }}
        i = i + 1;
    }}
    discard deadline_scope_close(ds);
    discard send(ok_ch, passed);
}}

fn main(): Int with Foreign[Tls], Foreign[Dns], Foreign[Crypto], Foreign[CryptoExt], Net, Suspend, Spawn, Clock {{
    let sctx = match tls_ctx_server_mtls("{srv_crt}", "{srv_key}", "{ca_crt}") {{ Ok(c) => c, Err(_) => {{ return 10; }} }};
    let cctx = match tls_ctx_client_mtls("{ca_crt}", "{cli_crt}", "{cli_key}") {{ Ok(c) => c, Err(_) => {{ return 11; }} }};
    discard tls_ctx_set_alpn_h2(sctx, true);
    discard tls_ctx_set_alpn_h2(cctx, true);
    let scfg = grpc_server_cfg_default(H2TransportMode::MtlsSpiffe);
    var acl = acl_tab_new();
    discard acl_tab_add(acl, bytes_from_str("spiffe://local/client"), 1, 1);
    let srv = match grpc_server_new(scfg, sctx, acl) {{ Ok(s) => s, Err(_) => {{ return 12; }} }};
    let mw = grpc_mw_actor_spawn(grpc_mw_cfg_default());
    let dh = match drain_install(2000) {{ Ok(d) => d, Err(_) => {{ return 18; }} }};
    let ready: Channel[Int] = channel(1, Block);
    let sd_ch: Channel[Int] = channel(1, Block);
    discard spawn srv_accept_loop(srv, dh, {port}, ready.clone(), mw, scfg, sd_ch.clone());
    let bound = recv(ready);
    if bound <= 0 {{ print("p64_bind_err\n"); return 13; }}

    var dcache = dns_cache_new();
    let br = match breaker_new(breaker_config_default()) {{ Ok(b) => b, Err(_) => {{ print("p64_br_err\n"); return 19; }} }};
    let bh = match bulkhead_new(BulkheadConfig {{ max_concurrent: 128, queue_capacity: 0, policy: BulkheadQueuePolicy::FailImmediate, retry_after_ms: 50 }}) {{ Ok(b) => b, Err(_) => {{ print("p64_bh_err\n"); return 20; }} }};
    let pcfg = grpc_pool_cfg_default("127.0.0.1", {port}, H2TransportMode::MtlsSpiffe, cctx);
    let pool = match grpc_pool_connect(pcfg, dcache, br, bh) {{ Ok(p) => p, Err(_) => {{ print("p64_conn_err\n"); return 14; }} }};
    if grpc_pool_active_conns(pool) != 4 {{ print("p64_act_err\n"); return 15; }}

    let ok_ch: Channel[Int] = channel(8, Block);
    var k = 0;
    while k < 8 {{
        discard spawn rpc_batch(pool, k * 8, 8, ok_ch.clone());
        k = k + 1;
    }}
    var total_ok = 0;
    k = 0;
    while k < 8 {{ total_ok = total_ok + recv(ok_ch); k = k + 1; }}
    if total_ok != 64 {{ print("p64_tot:" + int_str(total_ok) + "\n"); return 16; }}

    discard grpc_pool_close(pool);
    if !(grpc_pool_call_unary(pool, ctx_background(), "/t.Svc/Ping", bytes_from_str("after")) is Err(_)) {{ return 25; }}
    drain_trigger(dh, 200);
    discard recv(sd_ch);
    grpc_mw_actor_close(mw);
    if tls_sessions_live() != 0 {{ print("p64_live_err:" + int_str(tls_sessions_live()) + "\n"); return 17; }}
    print("POOL_TLS_64_OK\n");
    0
}}
"#,
            srv_crt = srv_crt.display(),
            srv_key = srv_key.display(),
            ca_crt = ca_crt.display(),
            cli_crt = cli_crt.display(),
            cli_key = cli_key.display(),
            port = port,
        ),
    )
    .expect("write pool_64.cm");

    let o2 = run_bin(&["--run-c", prog.to_str().unwrap()], false, false);
    assert_ok(&o2, "pool_64 O2");
    assert!(text(&o2.stdout).contains("POOL_TLS_64_OK"), "stdout:\n{}", text(&o2.stdout));

    let san = run_bin(&["--run-c", prog.to_str().unwrap()], true, true);
    assert_ok(&san, "pool_64 ASan+UBSan+LSan");
    assert!(text(&san.stdout).contains("POOL_TLS_64_OK"));
}

#[test]
fn grpc_pool_goaway_drain_keepalive_breaker_bulkhead_and_hedge() {
    let ports = free_ports(1);
    let port = ports[0];
    let tmp = TempDir::new("goaway_hedge");
    let prog = tmp.path().join("goaway_hedge.cm");

    fs::write(
        &prog,
        format!(
            r#"
import std.data;
import std.io;
import std.ctx.ctx;
import std.dns.cache;
import std.dns.resolve;
import std.resilience.types;
import std.resilience.types;
import std.resilience.breaker;
import std.resilience.bulkhead;
import std.h2.frame;
import std.h2.fsm;
import std.h2.hpack;
import std.h2_server.stream_io;
import std.grpc_ipc.grpc_wire;
import std.grpc_net.status;
import std.grpc_net.client_pool;

fn _srv_write_all(c: borrow Conn, b: borrow Bytes) with Net, Suspend, Clock {{
    let n = bytes_len(b); var off = 0;
    while off < n {{
        match tcp_write(c, b, off, n - off) {{ Ok(w) => {{ if w <= 0 {{ return {{}}; }} off = off + w; }}, Err(_) => {{ return {{}}; }} }}
    }}
}}

fn _srv_send_unary(c: borrow Conn, sid: Int, body: borrow Bytes) with Net, Suspend, Clock {{
    var wire = bytes_with_cap(128 + bytes_len(body));
    var names = vb_new(64); var vals = vb_new(64);
    discard vb_push(names, bytes_from_str(":status")); discard vb_push(vals, bytes_from_str("200"));
    discard vb_push(names, bytes_from_str("content-type")); discard vb_push(vals, bytes_from_str("application/grpc+proto"));
    var henc = hpack_table_new(4096, 8192); var hb = bytes_with_cap(64);
    discard hpack_encode_headers(henc, names, vals, hb);
    discard h2_encode_frame(wire, H2_HEADERS, H2_FLAG_END_HEADERS, sid, hb);
    var framed = bytes_with_cap(5 + bytes_len(body));
    discard grpc_frame_encode(framed, false, body, 65536);
    discard h2_encode_frame(wire, H2_DATA, 0, sid, framed);
    var tn = vb_new(64); var tv = vb_new(64);
    discard vb_push(tn, bytes_from_str("grpc-status")); discard vb_push(tv, bytes_from_str("0"));
    var tb = bytes_with_cap(32); discard hpack_encode_headers(henc, tn, tv, tb);
    discard h2_encode_frame(wire, H2_HEADERS, H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, sid, tb);
    _srv_write_all(c, wire);
}}

fn _mock_conn(own c: Conn, send_goaway_on_req: Int, delay_first_ms: Int) with Net, Suspend, Clock {{
    var tmp = bytes_new(4096); var rx = bytes_with_cap(4096);
    var pref = bytes_with_cap(32); discard h2_encode_frame(pref, H2_SETTINGS, 0, 0, bytes_new(0));
    _srv_write_all(c, pref);
    var skipped_preface = false; var reqs = 0;
    let t_end = monotonic_ms() + 3000;
    while monotonic_ms() < t_end {{
        net_deadline(15); let rr = tcp_read(c, tmp, 0, 4096); net_deadline(0);
        match rr {{
            Ok(k) => {{
                if k <= 0 {{ break; }}
                bytes_push_copy(rx, tmp, 0, k);
                if !skipped_preface {{
                    if bytes_len(rx) < 24 {{ continue; }}
                    io_compact(rx, 24); skipped_preface = true;
                }}
                var pos = 0;
                while pos + 9 <= bytes_len(rx) {{
                    let hdr = match h2_frame_decode_header(rx, pos, H2_MAX_FRAME_SIZE_CAP) {{ Ok(h) => h, Err(_) => {{ break; }} }};
                    if pos + 9 + hdr.length > bytes_len(rx) {{ break; }}
                    let ftype = hdr.frame_type; let flags = hdr.flags; let sid = hdr.stream_id;
                    pos = pos + 9 + hdr.length;
                    if ftype == H2_PING && (flags & H2_FLAG_ACK) == 0 {{
                        var pk = bytes_with_cap(24); discard h2_encode_ping(pk, true, bytes_from_str("12345678"));
                        _srv_write_all(c, pk);
                    }} else if ftype == H2_DATA && (flags & H2_FLAG_END_STREAM) != 0 {{
                        reqs = reqs + 1;
                        if delay_first_ms > 0 && reqs == 1 {{
                            let t0 = monotonic_ms(); while monotonic_ms() - t0 < delay_first_ms {{ yield(); }}
                        }}
                        _srv_send_unary(c, sid, bytes_from_str("pong"));
                        if send_goaway_on_req > 0 && reqs == send_goaway_on_req {{
                            var go = bytes_with_cap(32); discard h2_encode_goaway(go, sid, H2_ERR_NO_ERROR);
                            _srv_write_all(c, go);
                        }}
                    }}
                }}
                if pos > 0 {{ io_compact(rx, pos); }}
            }},
            Err(IoError::TimedOut) => {{}},
            Err(_) => {{ break; }},
        }}
    }}
    discard c.close();
}}

fn _mock_accept(port: Int, rch: Channel[Int], stop_ch: Channel[Int], done_ch: Channel[Int]) with Net, Suspend, Spawn, Clock {{
    let l = match tcp_listen(port) {{ Ok(x) => x, Err(_) => {{ discard send(rch, -1); discard send(done_ch, 1); return {{}}; }} }};
    discard send(rch, port);
    var idx = 0;
    while try_recv(stop_ch) is None && idx < 4 {{
        net_deadline(20); let ac = tcp_accept(l); net_deadline(0);
        if ac is Ok(c) {{
            let goaway_req = if idx == 0 {{ 2 }} else {{ 0 }};
            let delay_ms = if idx == 0 {{ 35 }} else {{ 0 }};
            discard spawn _mock_conn(c, goaway_req, delay_ms);
            idx = idx + 1;
        }}
    }}
    discard l.close();
    discard send(done_ch, 1);
}}

fn _run_hedge_and_goaway(pool: borrow GrpcChannelPool, ctx: borrow Context): Int with Net, Suspend, Spawn, Clock, Foreign[Tls] {{
    let req = bytes_from_str("hello");
    let w = hedge_read_witness(req);
    let r1 = match grpc_pool_call_unary_hedged(pool, ctx, w, 5, "/t.Svc/Read", req) {{ Ok(b) => b, Err(_) => {{ print("err1\n"); return 12; }} }};
    if !bytes_eq_str(r1, "pong") {{ print("err13\n"); return 13; }}
    let tw = monotonic_ms();
    while monotonic_ms() - tw < 50 {{ yield(); }}

    var i = 0;
    while i < 6 {{
        let r = match grpc_pool_call_unary(pool, ctx, "/t.Svc/Ping", req) {{ Ok(b) => b, Err(_) => {{ print("err_loop:" + int_str(i) + "\n"); return 14; }} }};
        if !bytes_eq_str(r, "pong") {{ print("err15\n"); return 15; }}
        let tw2 = monotonic_ms();
        while monotonic_ms() - tw2 < 10 {{ yield(); }}
        i = i + 1;
    }}

    0
}}

fn main(): Int with Foreign[Dns], Foreign[Tls], Net, Suspend, Spawn, Clock {{
    let rch: Channel[Int] = channel(1, Block);
    let stop_ch: Channel[Int] = channel(2, Block);
    let done_ch: Channel[Int] = channel(1, Block);
    discard spawn _mock_accept({port}, rch.clone(), stop_ch.clone(), done_ch.clone());
    let bound = recv(rch);
    if bound <= 0 {{ print("gh_bind_err\n"); return 10; }}

    var dcache = dns_cache_new();
    let br = match breaker_new(breaker_config_default()) {{ Ok(b) => b, Err(_) => {{ print("gh_br_err\n"); return 20; }} }};
    let bh = match bulkhead_new(BulkheadConfig {{ max_concurrent: 8, queue_capacity: 0, policy: BulkheadQueuePolicy::FailImmediate, retry_after_ms: 50 }}) {{ Ok(b) => b, Err(_) => {{ print("gh_bh_err\n"); return 21; }} }};
    var pcfg = grpc_pool_cfg_default("127.0.0.1", bound, H2TransportMode::CleartextTrustedMesh, 0);
    pcfg.conns_per_endpoint = 2;
    let pool = match grpc_pool_connect(pcfg, dcache, br, bh) {{ Ok(p) => p, Err(_) => {{ print("gh_conn_err\n"); return 11; }} }};

    let ds = match ctx_timeout(ctx_background(), 3000) {{ Ok(s) => s, Err(_) => {{ print("gh_ctx_err\n"); return 19; }} }};
    let ctx = scope_ctx(ds);
    let rc = _run_hedge_and_goaway(pool, ctx);
    discard deadline_scope_close(ds);
    discard grpc_pool_close(pool);
    if !(grpc_pool_call_unary(pool, ctx_background(), "/t.Svc/Ping", bytes_from_str("after")) is Err(_)) {{ return 25; }}
    discard send(stop_ch, 1);
    discard recv(done_ch);
    if rc != 0 {{ print("fail_rc:" + int_str(rc) + "\n"); return rc; }}
    print("POOL_GOAWAY_HEDGE_OK\n");
    0
}}
"#,
            port = port,
        ),
    )
    .expect("write goaway_hedge.cm");

    let san = run_bin(&["--run-c", prog.to_str().unwrap()], true, true);
    assert_ok(&san, "goaway_hedge ASan+UBSan+LSan");
    assert!(text(&san.stdout).contains("POOL_GOAWAY_HEDGE_OK"), "stdout:\n{}\nstderr:\n{}", text(&san.stdout), text(&san.stderr));
}
