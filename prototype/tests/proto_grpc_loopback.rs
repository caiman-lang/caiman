//! B-2521 (`prototype/src/proto_gen.rs` + `std/grpc_net/loopback.cm`):
//! - `(caiman.method).idempotent = true` & `(caiman.idempotent) = true` + `P0012` checks
//! - Non-service proto manifests remain `layer = 4`; service manifests emit `layer = 6` + sharded `<stem>_grpc.cm`
//! - `trait <Service>`, router, dispatchers, `<Service>Client`, `IdempotentReadWitness` helpers, `--check`
//! - All 4 RPC modes + 5-phase middleware across `--engine both` with 0 OS sockets and 0 steady-state heap growth
//! - 200-seed Suite S2 fault-injection parity (`trace-hash:`) between `--engine interp` and `--run-c` `ASan+UBSan+LSan`.

mod common;

use common::{output_within, scaled};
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
        let dir = std::env::temp_dir().join(format!("caiman_proto_grpc_{tag}_{}_{}", std::process::id(), n));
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

const ECHO_PROTO: &str = r#"syntax = "proto3";
package echo.v1;

message PingReq {
    string msg = 1;
    int32 seq = 2;
}

message PingResp {
    string reply = 1;
    int32 seq = 2;
}

service EchoSvc {
    rpc GetPing (PingReq) returns (PingResp) {
        option (caiman.method).idempotent = true;
    }
    rpc ReadLegacy (PingReq) returns (PingResp) {
        option (caiman.idempotent) = true;
    }
    rpc MutatePing (PingReq) returns (PingResp);
    rpc WatchPings (PingReq) returns (stream PingResp);
    rpc PushPings (stream PingReq) returns (PingResp);
    rpc ChatPings (stream PingReq) returns (stream PingResp);
}
"#;

#[test]
fn proto_idempotent_option_and_p0012() {
    let tmp = TempDir::new("p0012");
    let non_bool = tmp.path().join("non_bool.proto");
    fs::write(
        &non_bool,
        r#"syntax = "proto3";
package bad.v1;
message M { int32 x = 1; }
service S {
    rpc R (M) returns (M) {
        option (caiman.method).idempotent = "yes";
    }
}
"#,
    )
    .expect("write non_bool.proto");
    let out1 = run_bin(&["proto", "check", non_bool.to_str().unwrap()], false, false);
    assert!(!out1.status.success(), "non-bool (caiman.method).idempotent must fail");
    let msg1 = format!("{}{}", text(&out1.stdout), text(&out1.stderr));
    assert!(msg1.contains("P0012"), "expected P0012, got:\n{msg1}");

    let on_svc = tmp.path().join("on_svc.proto");
    fs::write(
        &on_svc,
        r#"syntax = "proto3";
package bad.v1;
message M { int32 x = 1; }
service S {
    option (caiman.method).idempotent = true;
    rpc R (M) returns (M);
}
"#,
    )
    .expect("write on_svc.proto");
    let out2 = run_bin(&["proto", "check", on_svc.to_str().unwrap()], false, false);
    assert!(!out2.status.success(), "(caiman.method).idempotent on service must fail");
    let msg2 = format!("{}{}", text(&out2.stdout), text(&out2.stderr));
    assert!(msg2.contains("P0012"), "expected P0012 on service, got:\n{msg2}");
}

#[test]
fn proto_codegen_non_service_unchanged_and_service_layout() {
    let tmp = TempDir::new("layout");
    let plain_proto = tmp.path().join("plain.proto");
    let plain_out = tmp.path().join("plain_pkg");
    fs::write(
        &plain_proto,
        "syntax = \"proto3\";\npackage p.v1;\nmessage Item { int32 id = 1; string name = 2; }\n",
    )
    .expect("write plain.proto");
    let g_plain = run_bin(
        &[
            "proto", "generate",
            "--pkg", "plain_pkg",
            "--out-dir", plain_out.to_str().unwrap(),
            plain_proto.to_str().unwrap(),
        ],
        false,
        false,
    );
    assert_ok(&g_plain, "generate plain_pkg");
    let plain_toml = fs::read_to_string(plain_out.join("caiman.toml")).expect("plain caiman.toml");
    assert!(plain_toml.contains("layer = 4"), "non-service manifest must stay layer = 4:\n{plain_toml}");
    assert!(plain_toml.contains("depends = [\"std\", \"grpc_ipc\"]"));
    assert!(!plain_out.join("plain_grpc.cm").exists());

    let echo_proto = tmp.path().join("echo.proto");
    let echo_out = tmp.path().join("echo_pkg");
    fs::write(&echo_proto, ECHO_PROTO).expect("write echo.proto");
    let g_echo = run_bin(
        &[
            "proto", "generate",
            "--pkg", "echo_pkg",
            "--out-dir", echo_out.to_str().unwrap(),
            echo_proto.to_str().unwrap(),
        ],
        false,
        false,
    );
    assert_ok(&g_echo, "generate echo_pkg");

    let echo_toml = fs::read_to_string(echo_out.join("caiman.toml")).expect("echo caiman.toml");
    assert!(echo_toml.contains("layer = 6"), "service manifest must upgrade to layer = 6:\n{echo_toml}");
    assert!(echo_toml.contains("depends = [\"std\", \"ctx\", \"resilience\", \"grpc_ipc\", \"grpc_net\"]"));

    let grpc_cm = fs::read_to_string(echo_out.join("echo_grpc.cm")).expect("echo_grpc.cm");
    assert!(grpc_cm.starts_with("// @generated by caiman proto generate — DO NOT EDIT"));
    assert!(!grpc_cm.contains("@foreign"));
    assert!(!grpc_cm.contains("// allow:"));
    assert!(grpc_cm.contains("trait EchoSvc {"));
    assert!(grpc_cm.contains("pub fn echo_svc_method_routes(): Vec[Str]"));
    assert!(grpc_cm.contains("pub fn echo_svc_dispatch_unary[S: EchoSvc]"));
    assert!(grpc_cm.contains("struct EchoSvcClient {"));
    assert!(grpc_cm.contains("idempotent pub fn echo_svc_get_ping_witness(req_wire: borrow Bytes): IdempotentReadWitness"));
    assert!(grpc_cm.contains("pub fn echo_svc_get_ping_hedged("));
    assert!(grpc_cm.contains("idempotent pub fn echo_svc_read_legacy_witness(req_wire: borrow Bytes): IdempotentReadWitness"));
    assert!(!grpc_cm.contains("echo_svc_mutate_ping_witness"), "non-idempotent RPC must not emit witness");
    assert!(grpc_cm.contains("pub fn echo_svc_client_loopback[S: EchoSvc]"));

    let chk = run_bin(
        &[
            "proto", "generate", "--check",
            "--pkg", "echo_pkg",
            "--out-dir", echo_out.to_str().unwrap(),
            echo_proto.to_str().unwrap(),
        ],
        false,
        false,
    );
    assert_ok(&chk, "proto generate --check");

    let lint = run_bin(&["--lint-report", "--lint-deny", echo_out.join("echo_grpc.cm").to_str().unwrap()], false, false);
    assert_ok(&lint, "lint-deny generated echo_grpc.cm");
}

fn write_echo_harness(pkg_dir: &Path, include_200_seeds: bool) -> PathBuf {
    let main_cm = pkg_dir.join("main.cm");
    let extra = if include_200_seeds {
        r#"
fn run_200_seeds(): Int with Spawn, Suspend, Clock, Foreign[Crypto], Foreign[CryptoExt] {
    let svc = MyEcho { tag: 7 };
    var seed = 1;
    while seed <= 200 {
        let split = if seed % 5 == 0 { 1 } else if seed % 5 == 1 { 3 } else if seed % 5 == 2 { 7 } else if seed % 5 == 3 { 19 } else { 64 };
        let drop = if seed % 7 == 0 { 150000 } else if seed % 3 == 0 { 50000 } else { 0 };
        let rst = if seed % 11 == 0 { 1 } else { 0 };
        let rtt = if seed % 17 == 0 { 60 } else { 2 };
        let mtls = seed % 2 == 0;
        let sim = GrpcLoopbackSimConfig {
            seed: seed, chunk_split: split, drop_rate_ppm: drop,
            inject_rst_at_msg: rst, rtt_ms: rtt, deadline_ms: 50, is_mtls: mtls,
        };
        var lb = grpc_loopback_new(sim);
        let mw = grpc_mw_cfg_default();
        let ds = match ctx_timeout(ctx_background(), 200) { Ok(s) => s, Err(_) => { return 1; } };
        let ctx = scope_ctx(ds);
        discard echo_svc_client_loopback(lb, svc, mw, ctx);
        discard deadline_scope_close(ds);
        let h = grpc_loopback_trace_hash(lb);
        print("trace-hash:" + int_str(seed) + ":" + int_str(h) + "\n");
        seed = seed + 1;
    }
    0
}
"#
    } else {
        r#"
fn run_200_seeds(): Int with Spawn, Suspend, Clock, Foreign[Crypto], Foreign[CryptoExt] {
    let svc = MyEcho { tag: 10 };
    let mw = grpc_mw_cfg_default();
    let ds = match ctx_timeout(ctx_background(), 2000) { Ok(s) => s, Err(_) => { return 1; } };
    let ctx = scope_ctx(ds);
    let sim = GrpcLoopbackSimConfig { seed: 42, chunk_split: 5, drop_rate_ppm: 0, inject_rst_at_msg: 0, rtt_ms: 1, deadline_ms: 100, is_mtls: true };
    var it = 0;
    var ok = 1;
    while it < 80 {
        var lb = grpc_loopback_new(sim);
        if !(echo_svc_client_loopback(lb, svc, mw, ctx) is Ok(_)) { ok = 0; break; }
        it = it + 1;
    }
    discard deadline_scope_close(ds);
    if ok == 0 { return 2; }
    print("LOOPBACK_STEADY_OK\n");
    0
}
"#
    };

    fs::write(
        &main_cm,
        format!(
            r#"
import std.data;
import std.io;
import std.ctx.ctx;
import std.resilience.types;
import std.resilience.gcra;
import std.grpc_ipc.grpc_wire;
import std.grpc_net.status;
import std.grpc_net.streaming;
import std.grpc_net.middleware;
import std.grpc_net.loopback;
import echo_types;
import echo_codec;
import echo_grpc;

struct MyEcho {{ tag: Int }}

impl EchoSvc for MyEcho {{
    fn get_ping(borrow self, ctx: borrow Context, req: borrow PingReq): Result[GrpcSafeStatus, PingResp] with Suspend, Clock {{
        let _ = ctx;
        Ok(PingResp {{ reply: "get:" + req.msg, seq: req.seq + self.tag }})
    }}
    fn read_legacy(borrow self, ctx: borrow Context, req: borrow PingReq): Result[GrpcSafeStatus, PingResp] with Suspend, Clock {{
        let _ = ctx;
        Ok(PingResp {{ reply: "leg:" + req.msg, seq: req.seq + self.tag }})
    }}
    fn mutate_ping(borrow self, ctx: borrow Context, req: borrow PingReq): Result[GrpcSafeStatus, PingResp] with Suspend, Clock {{
        let _ = ctx;
        Ok(PingResp {{ reply: "mut:" + req.msg, seq: req.seq + self.tag }})
    }}
    fn watch_pings(borrow self, ctx: borrow Context, req: borrow PingReq, tx: borrow GrpcServerSendStream): Result[GrpcSafeStatus, GrpcStreamSummary] with Suspend, Clock {{
        let _ = self.tag;
        var obs = bytes_new(0);
        var i = 0;
        while i < 2 {{
            let r = PingResp {{ reply: "w:" + req.msg + ":" + int_str(i), seq: req.seq + i }};
            if echo_svc_watch_pings_send(tx, ctx, r) is Err(e) {{ return Err(grpc_safe_from_net_err(e, obs)); }}
            i = i + 1;
        }}
        Ok(grpc_server_send_summary(tx))
    }}
    fn push_pings(borrow self, ctx: borrow Context, rx: borrow GrpcServerRecvStream): Result[GrpcSafeStatus, PingResp] with Suspend, Clock {{
        let _ = self.tag;
        var sum = 0;
        while true {{
            let it = match grpc_server_recv_bytes(rx, ctx) {{ Ok(x) => x, Err(_) => {{ return Err(grpc_safe_status(GrpcStatus::Internal, "rx", 0)); }} }};
            if !it.has_msg {{ break; }}
            match ping_req_decode(it.msg) {{ Ok(req) => {{ sum = sum + req.seq; }}, Err(_) => {{ return Err(grpc_safe_status(GrpcStatus::InvalidArgument, "bad", 0)); }} }}
        }}
        Ok(PingResp {{ reply: "pushed", seq: sum }})
    }}
    fn chat_pings(borrow self, ctx: borrow Context, rx: borrow GrpcServerRecvStream, tx: borrow GrpcServerSendStream): Result[GrpcSafeStatus, GrpcStreamSummary] with Suspend, Clock {{
        let _ = self.tag;
        var obs = bytes_new(0);
        while true {{
            let it = match grpc_server_recv_bytes(rx, ctx) {{ Ok(x) => x, Err(_) => {{ return Err(grpc_safe_status(GrpcStatus::Internal, "rx", 0)); }} }};
            if !it.has_msg {{ break; }}
            let req = match ping_req_decode(it.msg) {{ Ok(r) => r, Err(_) => {{ return Err(grpc_safe_status(GrpcStatus::InvalidArgument, "bad", 0)); }} }};
            let resp = PingResp {{ reply: "chat:" + req.msg, seq: req.seq + 1 }};
            if echo_svc_chat_pings_send(tx, ctx, resp) is Err(e) {{ return Err(grpc_safe_from_net_err(e, obs)); }}
        }}
        Ok(grpc_server_send_summary(tx))
    }}
}}

{extra}

test "generated service routes dispatchers witness and 4-mode loopback" {{
    let routes = echo_svc_method_routes();
    check vec_len(routes) == 6;
    check echo_svc_method_shape("/echo.v1.EchoSvc/GetPing") == 0;
    check echo_svc_method_shape("/echo.v1.EchoSvc/WatchPings") == 1;
    check echo_svc_method_shape("/echo.v1.EchoSvc/PushPings") == 2;
    check echo_svc_method_shape("/echo.v1.EchoSvc/ChatPings") == 3;

    let svc = MyEcho {{ tag: 10 }};
    let mw = grpc_mw_cfg_default();
    let ds = match ctx_timeout(ctx_background(), 2000) {{ Ok(s) => s, Err(_) => {{ check false; return {{}}; }} }};
    let ctx = scope_ctx(ds);
    let sim = GrpcLoopbackSimConfig {{ seed: 42, chunk_split: 5, drop_rate_ppm: 0, inject_rst_at_msg: 0, rtt_ms: 1, deadline_ms: 100, is_mtls: true }};
    var lb = grpc_loopback_new(sim);

    let r1 = match echo_svc_loopback_get_ping(lb, svc, mw, ctx, PingReq {{ msg: "hi", seq: 7 }}) {{ Ok(v) => v, Err(_) => {{ check false; PingResp {{ reply: "", seq: 0 }} }} }};
    check r1.reply == "get:hi" && r1.seq == 17;

    let ss_slab = match echo_svc_loopback_watch_pings(lb, svc, mw, ctx, PingReq {{ msg: "s", seq: 3 }}) {{ Ok(b) => b, Err(_) => {{ check false; vb_new(0) }} }};
    check vb_len(ss_slab) == 2;

    var cs_reqs = vb_new(64);
    let _p1 = match ping_req_encode(PingReq {{ msg: "a", seq: 5 }}) {{ Ok(b) => vb_push(cs_reqs, b), Err(_) => false }};
    let _p2 = match ping_req_encode(PingReq {{ msg: "b", seq: 9 }}) {{ Ok(b) => vb_push(cs_reqs, b), Err(_) => false }};
    let cs_r = match echo_svc_loopback_push_pings(lb, svc, mw, ctx, cs_reqs) {{ Ok(v) => v, Err(_) => {{ check false; PingResp {{ reply: "", seq: 0 }} }} }};
    check cs_r.reply == "pushed" && cs_r.seq == 14;

    let bs_slab = match echo_svc_loopback_chat_pings(lb, svc, mw, ctx, cs_reqs) {{ Ok(b) => b, Err(_) => {{ check false; vb_new(0) }} }};
    check vb_len(bs_slab) == 2;

    let full_h = match echo_svc_client_loopback(lb, svc, mw, ctx) {{ Ok(h) => h, Err(_) => {{ check false; -1 }} }};
    check full_h > 0;

    let req_wire = match ping_req_encode(PingReq {{ msg: "w", seq: 3 }}) {{ Ok(b) => b, Err(_) => {{ check false; bytes_new(0) }} }};
    let w = echo_svc_get_ping_witness(req_wire);
    check hedge_witness_digest(w) != 0;
    let du = echo_svc_dispatch_unary(svc, ctx, "/echo.v1.EchoSvc/GetPing", req_wire);
    check du is Ok(_);
    let ss_disp = echo_svc_dispatch_unary(svc, ctx, "/echo.v1.EchoSvc/Unknown", req_wire);
    check ss_disp is Err(_);

    // Phase 1 GCRA shed returns ResourceExhausted when quota exhausted
    match gcra_new(16, 8, 1, 0, FullPolicy::Reject) {{
        Err(_) => {{ check false; }},
        Ok(gcra) => {{
            let mw_shed = grpc_mw_with_gcra(grpc_mw_cfg_default(), gcra);
            check echo_svc_loopback_get_ping(lb, svc, mw_shed, ctx, PingReq {{ msg: "1", seq: 1 }}) is Ok(_);
            check echo_svc_loopback_get_ping(lb, svc, mw_shed, ctx, PingReq {{ msg: "2", seq: 2 }}) is Err(Status(_, _));
        }},
    }}

    // Steady-state warmup + loop with 0 OS sockets
    var it = 0;
    while it < 30 {{
        var lbi = grpc_loopback_new(sim);
        discard echo_svc_client_loopback(lbi, svc, mw, ctx);
        it = it + 1;
    }}
    discard deadline_scope_close(ds);
}}

fn main(): Int with Spawn, Suspend, Clock, Foreign[Crypto], Foreign[CryptoExt] {{
    run_200_seeds()
}}
"#
        ),
    )
    .expect("write main.cm");
    main_cm
}

#[test]
fn proto_generated_loopback_all_modes_and_zero_steady_state_heap() {
    let tmp = TempDir::new("loopback_modes");
    let echo_proto = tmp.path().join("echo.proto");
    let echo_out = tmp.path().join("echo_pkg");
    fs::write(&echo_proto, ECHO_PROTO).expect("write echo.proto");

    let gen = run_bin(
        &["proto", "generate", "--pkg", "echo_pkg", "--out-dir", echo_out.to_str().unwrap(), echo_proto.to_str().unwrap()],
        false,
        false,
    );
    assert_ok(&gen, "generate echo_pkg");

    let main_cm = write_echo_harness(&echo_out, false);
    let both = run_bin(&["test", "--engine", "both", main_cm.to_str().unwrap()], false, true);
    assert_ok(&both, "caiman-proto test --engine both generated loopback");
    let both_out = format!("{}{}", text(&both.stdout), text(&both.stderr));
    assert!(both_out.contains("0 engine diffs"), "expected 0 engine diffs:\n{both_out}");

    // Sanitized C steady-state check (0 sockets, 0 steady-state growth, 0 LSan leaks)
    let san = run_bin(&["--run-c", main_cm.to_str().unwrap()], true, true);
    assert_ok(&san, "sanitized C steady-state loopback");
    assert!(text(&san.stdout).contains("LOOPBACK_STEADY_OK"), "stdout:\n{}", text(&san.stdout));
    let san_err = text(&san.stderr);
    assert!(san_err.contains("alloc_grow=0"), "expected alloc_grow=0 in stats:\n{san_err}");
    assert!(san_err.contains("sys_accept=0"), "expected 0 socket accepts in loopback:\n{san_err}");
    assert!(san_err.contains("sys_open=0"), "expected 0 socket/file opens in loopback:\n{san_err}");
}

#[test]
fn proto_loopback_200_seed_fault_injection_parity() {
    let tmp = TempDir::new("s2_200");
    let echo_proto = tmp.path().join("echo.proto");
    let echo_out = tmp.path().join("echo_pkg");
    fs::write(&echo_proto, ECHO_PROTO).expect("write echo.proto");

    let gen = run_bin(
        &["proto", "generate", "--pkg", "echo_pkg", "--out-dir", echo_out.to_str().unwrap(), echo_proto.to_str().unwrap()],
        false,
        false,
    );
    assert_ok(&gen, "generate echo_pkg for 200 seeds");

    let main_cm = write_echo_harness(&echo_out, true);
    let interp = run_bin(&[main_cm.to_str().unwrap()], false, false);
    assert_ok(&interp, "200-seed interp");

    let san_c = run_bin(&["--run-c", main_cm.to_str().unwrap()], true, false);
    assert_ok(&san_c, "200-seed ASan+UBSan+LSan");

    let i_out = text(&interp.stdout);
    let i_hashes: Vec<&str> = i_out.lines().filter(|l| l.starts_with("trace-hash:")).collect();
    let c_out = text(&san_c.stdout);
    let c_hashes: Vec<&str> = c_out.lines().filter(|l| l.starts_with("trace-hash:")).collect();

    assert_eq!(i_hashes.len(), 200, "expected 200 interp trace hashes");
    assert_eq!(c_hashes.len(), 200, "expected 200 sanitized-C trace hashes");
    assert_eq!(i_hashes, c_hashes, "trace-hash parity mismatch between interp and sanitized C");
}
