//! Integration & compile-fail tests for `B-2510` (`MW-01`):
//! - `opaque` `SafeWireResponse` & `ReqScope` (`E0706`), linear single-send (`E0102`), unscrubbed `WireResponse` refusal (`E1401`)
//! - Phase 1 pre-arena 0-alloc `bulkhead_try_acquire` overload shed (`P-MW-1`: 0.0 allocs, 0 `rt_arena_new`, <= 1,500 instr:u)
//! - W3C `traceparent` extraction/validation/minting, `Context` deadlines (`grpc-timeout` / `Request-Timeout`), root `apm_span`
//! - Real `127.0.0.1` loopback (`free_ports`) HTTP/1.1, HTTP/2, SSE, and gRPC transport writers under ASan+UBSan+LSan.

mod common;

use common::{free_ports, output_within, private_dir, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_CFLAGS: &str = "-O1 -g -fsanitize=address,undefined -fno-omit-frame-pointer";
const O2_CFLAGS: &str = "-O2 -ffp-contract=off";
const SAN_MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "UndefinedBehaviorSanitizer",
    "runtime error:",
];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn path_with_macos_cc() -> String {
    let base = std::env::var("PATH").unwrap_or_default();
    let mac_bin = repo().join("tools/macos/bin");
    if cfg!(target_os = "macos") && mac_bin.join("cc").exists() {
        format!("{}:{}", mac_bin.display(), base)
    } else {
        base
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn report(out: &Output) -> String {
    format!(
        "status {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    )
}

fn assert_no_san(out: &Output, label: &str) {
    let err = text(&out.stderr);
    if let Some(msg) = common::sanitizer_setup_error(&err) {
        panic!("{label}: {msg}\n{}", report(out));
    }
    for m in SAN_MARKERS {
        assert!(!err.contains(m), "{label}: sanitizer reported `{m}`:\n{}", report(out));
    }
}

fn run_proto(args: &[&str], cwd: &Path, extra_env: &[(&str, &str)], secs: u64) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args)
        .current_dir(cwd)
        .env("PATH", path_with_macos_cc())
        .env("ASAN_OPTIONS", "detect_leaks=1");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    output_within(&mut cmd, scaled(secs), &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn run_c_san(src: &Path, _dir: &Path, tag: &str) -> Output {
    let root = repo();
    let run_out = run_proto(
        &["--run-c", src.to_str().unwrap()],
        &root,
        &[("CAIMAN_CFLAGS", SAN_CFLAGS)],
        180,
    );
    assert_eq!(run_out.status.code(), Some(0), "run {tag}:\n{}", report(&run_out));
    assert_no_san(&run_out, tag);
    run_out
}

#[test]
fn mw_compile_fail_opaque_forgery_double_send_and_unscrubbed_transports() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/mw_firewall_witness"), "cf");

    let cases: [(&str, &str, &str); 10] = [
        (
            "forge_safe_wire_response.cm",
            r#"import std.middleware.types;
pub fn main() {
    let w = mw_resp_ok(200, "application/json", bytes_new(0));
    let forged = SafeWireResponse { inner: w, firewall_epoch: 1, trace_id_hex: "" };
    print(mw_safe_http_status(forged));
}
"#,
            "error[E0706]:",
        ),
        (
            "read_safe_wire_field.cm",
            r#"import std.ctx.ctx;
import std.resilience.bulkhead;
import std.err.err;
import std.middleware.types;
import std.middleware.phase5_outbound;
struct S { k: Int }
impl PureMwStep for S {
    fn step_pure(borrow self, sim: borrow SimAppDeps, ctx: borrow Context, scope: var ReqScope, cb: var CauseBuf, req: var WireRequest): Result[AppError, WireResponse] with Clock, Suspend {
        let _ = sim.firewall_epoch; let _ = ctx_is_done(ctx); let _ = mw_scope_is_sensitive(scope); let _ = cause_buf_allocated_bytes(cb); let _ = bytes_len(req.body);
        Ok(mw_resp_ok(200, "text/plain", bytes_new(0)))
    }
}
pub fn main() with Clock, Suspend {
    let bh = match bulkhead_new(BulkheadConfig { max_concurrent: 1, queue_capacity: 0, policy: BulkheadQueuePolicy::FailImmediate, retry_after_ms: 1000 }) { Ok(b) => b, Err(_) => { return {}; } };
    let sim = mw_sim_deps_new(bh, 1000, 1, 1);
    var req = mw_req_new(ProtocolKind::Http1, 1, 1, "/", bytes_new(0));
    let st = S { k: 1 };
    let safe = mw_firewall_execute_pure(sim, ctx_background(), req, st);
    print(safe.firewall_epoch);
}
"#,
            "error[E0706]:",
        ),
        (
            "forge_req_scope.cm",
            r#"import std.err.err;
import std.middleware.types;
pub fn main() {
    let forged = ReqScope {
        proto: ProtocolKind::Http1, touched_sensitive: false, has_principal: false, has_capability: false,
        obs_written: false, ext_buf: bytes_new(0), ext_spans: 0, antifraud_score_ppm: -1,
        trace_id_hex: "", lifo_open_bits: 0, lifo_open_n: 0, lifo_close_bits: 0, lifo_close_n: 0,
    };
    print(mw_scope_is_sensitive(forged));
}
"#,
            "error[E0706]:",
        ),
        (
            "double_send_safe_response.cm",
            r#"import std.ctx.ctx;
import std.resilience.bulkhead;
import std.err.err;
import std.middleware.types;
import std.middleware.phase5_outbound;
import std.middleware.transports;
struct S { k: Int }
impl PureMwStep for S {
    fn step_pure(borrow self, sim: borrow SimAppDeps, ctx: borrow Context, scope: var ReqScope, cb: var CauseBuf, req: var WireRequest): Result[AppError, WireResponse] with Clock, Suspend {
        let _ = sim.firewall_epoch; let _ = ctx_is_done(ctx); let _ = mw_scope_is_sensitive(scope); let _ = cause_buf_allocated_bytes(cb); let _ = bytes_len(req.body);
        Ok(mw_resp_grpc_ok(bytes_new(0)))
    }
}
pub fn main() with Clock, Suspend {
    let bh = match bulkhead_new(BulkheadConfig { max_concurrent: 1, queue_capacity: 0, policy: BulkheadQueuePolicy::FailImmediate, retry_after_ms: 1000 }) { Ok(b) => b, Err(_) => { return {}; } };
    let sim = mw_sim_deps_new(bh, 1000, 1, 1);
    var req = mw_req_new(ProtocolKind::Grpc, 3, 1, "/svc/M", bytes_new(0));
    let st = S { k: 1 };
    let safe = mw_firewall_execute_pure(sim, ctx_background(), req, st);
    var out1 = bytes_with_cap(128);
    var out2 = bytes_with_cap(128);
    discard mw_grpc_encode_safe(out1, 1, "", safe);
    discard mw_grpc_encode_safe(out2, 3, "", safe);
}
"#,
            "error[E0102]:",
        ),
        (
            "raw_wire_to_http1_send.cm",
            r#"import std.http;
import std.httpnet;
import std.middleware.types;
import std.middleware.transports;
fn bad(c: borrow Conn, st: borrow Bytes, lim: var Bytes) with Net, Clock, Suspend {
    let raw = mw_resp_ok(200, "text/plain", bytes_new(0));
    discard mw_http1_send(c, st, lim, raw);
}
pub fn main() {}
"#,
            "error[E1401]:",
        ),
        (
            "raw_wire_to_h2_send.cm",
            r#"import std.middleware.types;
import std.middleware.transports;
fn bad(c: borrow Conn, h2: var Bytes) with Net, Clock, Suspend {
    let raw = mw_resp_ok(200, "text/plain", bytes_new(0));
    discard mw_h2_send(1, h2, c, raw, 1000);
}
pub fn main() {}
"#,
            "error[E1401]:",
        ),
        (
            "raw_wire_to_sse_begin.cm",
            r#"import std.sse.hub;
import std.middleware.types;
import std.middleware.transports;
fn bad(c: borrow Conn, hub: borrow SseHub) with Net, Clock, Suspend {
    let raw = mw_resp_sse_stream(1);
    discard mw_sse_begin(c, hub, raw, 1000);
}
pub fn main() {}
"#,
            "error[E1401]:",
        ),
        (
            "raw_wire_to_grpc_send.cm",
            r#"import std.middleware.types;
import std.middleware.transports;
fn bad(c: borrow Conn, h2: var Bytes, rec: borrow Bytes) with Net, Clock, Suspend {
    let raw = mw_resp_grpc_ok(bytes_new(0));
    discard mw_grpc_send(1, h2, c, rec, raw, 1000);
}
pub fn main() {}
"#,
            "error[E1401]:",
        ),
        (
            "result_wire_to_http1_send.cm",
            r#"import std.err.err;
import std.middleware.types;
import std.middleware.transports;
fn bad(c: borrow Conn, st: borrow Bytes, lim: var Bytes) with Net, Clock, Suspend {
    let raw: Result[AppError, WireResponse] = Ok(mw_resp_ok(200, "text/plain", bytes_new(0)));
    discard mw_http1_send(c, st, lim, raw);
}
pub fn main() {}
"#,
            "error[E0106]:",
        ),
        (
            "result_wire_bind_safe.cm",
            r#"import std.err.err;
import std.middleware.types;
fn bad() {
    let raw: Result[AppError, WireResponse] = Ok(mw_resp_ok(200, "text/plain", bytes_new(0)));
    print(mw_safe_http_status(raw));
}
pub fn main() {}
"#,
            "error[E1401]:",
        ),
    ];

    for (name, src, want) in cases {
        let p = dir.join(name);
        fs::write(&p, src).unwrap();
        let out = run_proto(&[p.to_str().unwrap()], &root, &[], 60);
        assert_eq!(out.status.code(), Some(1), "{name} must fail:\n{}", report(&out));
        let err = text(&out.stderr);
        assert!(err.contains(want), "{name}: expected `{want}` in stderr:\n{err}");
    }
}

#[test]
fn mw_phase1_pmw1_shed_zero_alloc_traceparent_and_deadlines() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/mw_firewall_witness"), "pmw1");
    let src_path = dir.join("pmw1_and_p1.cm");
    let src = r#"import std.ctx.ctx;
import std.apm.apm;
import std.resilience.bulkhead;
import std.resilience.gcra;
import std.err.err;
import std.middleware.types;
import std.middleware.firewall;
import std.middleware.phase5_outbound;

unique type EchoStep { runs_ch: Channel[Int] }

fn bump_runs(ch: borrow Channel[Int]) with Suspend {
    let cur = recv(ch);
    discard send(ch, cur + 1);
}

fn read_runs(ch: borrow Channel[Int]): Int with Suspend {
    let cur = recv(ch);
    discard send(ch, cur);
    cur
}

impl MwStep for EchoStep {
    fn step(
        borrow self, app: borrow AppEdgeDeps, ctx: borrow Context,
        scope: var ReqScope, cb: var CauseBuf, req: var WireRequest
    ): Result[AppError, WireResponse] with Net, Disk, Clock, Rand, Suspend,
        Foreign[ApmClock], Foreign[Crypto], Foreign[CryptoExt], Foreign[Auth]
    {
        let _ = app.firewall_epoch;
        let _ = cause_buf_allocated_bytes(cb);
        let _ = mw_scope_is_sensitive(scope);
        let _ = bytes_len(req.body);
        bump_runs(self.runs_ch);
        let rem = match ctx_remaining_ms(ctx) { Some(v) => v, None => -1 };
        let b = bytes_from_str(int_str(rem));
        Ok(mw_resp_ok(200, "text/plain", b))
    }
}

impl PureMwStep for EchoStep {
    fn step_pure(
        borrow self, sim: borrow SimAppDeps, ctx: borrow Context,
        scope: var ReqScope, cb: var CauseBuf, req: var WireRequest
    ): Result[AppError, WireResponse] with Clock, Suspend
    {
        let _ = sim.firewall_epoch;
        let _ = cause_buf_allocated_bytes(cb);
        let _ = mw_scope_is_sensitive(scope);
        let _ = bytes_len(req.body);
        let _ = ctx_is_done(ctx);
        bump_runs(self.runs_ch);
        Ok(mw_resp_ok(200, "text/plain", bytes_from_str("RAN")))
    }
}

struct SyncMarkStep { tag: Int }
impl SyncMwStep for SyncMarkStep {
    fn step_sync(
        borrow self, ctx: borrow Context, scope: var ReqScope,
        cb: var CauseBuf, req: var WireRequest
    ): Result[AppError, WireResponse] with Clock
    {
        let _ = self.tag; let _ = ctx_is_done(ctx); let _ = mw_scope_is_sensitive(scope);
        let _ = cause_buf_allocated_bytes(cb); let _ = bytes_len(req.body);
        Ok(mw_resp_ok(200, "text/plain", bytes_from_str("SYNC_RAN")))
    }
}

fn contains_str(hay: borrow Bytes, needle: Str): Bool {
    let nb = bytes_from_str(needle);
    let hn = bytes_len(hay);
    let nn = bytes_len(nb);
    if nn == 0 || nn > hn { return false; }
    var i = 0;
    while i + nn <= hn {
        if bytes_eq(hay, i, nb, 0, nn) { return true; }
        i = i + 1;
    }
    false
}

pub fn main() with Net, Disk, Clock, Rand, Suspend,
    Foreign[ApmClock], Foreign[Crypto], Foreign[CryptoExt], Foreign[Auth]
{
    let cfg = BulkheadConfig { max_concurrent: 1, queue_capacity: 0, policy: BulkheadQueuePolicy::FailImmediate, retry_after_ms: 1000 };
    let bh = match bulkhead_new(cfg) { Ok(b) => b, Err(_) => { return {}; } };
    let bh_p = match bulkhead_new(cfg) { Ok(b) => b, Err(_) => { return {}; } };
    let bh_s = match bulkhead_new(cfg) { Ok(b) => b, Err(_) => { return {}; } };
    let app = mw_edge_deps_new(bh, apm_recorder_new(32), 2000, 7);
    let sim = mw_sim_deps_new(bh_p, 2000, 7, 1);
    var lim = match gcra_new(64, 8, 1000000, 1000000, FullPolicy::Reject) { Ok(l) => l, Err(_) => { return {}; } };
    let scfg = MwSyncCfg { route_max_timeout_ms: 2000, firewall_epoch: 7 };
    let rch: Channel[Int] = channel(1, Block);
    discard send(rch, 0);
    let st = EchoStep { runs_ch: rch };
    let sst = SyncMarkStep { tag: 1 };

    // 1. P-MW-1: saturate bulkhead and measure 5,000 non-suspending mw_firewall_try_admit sheds (0 total allocs!)
    //    AND 5,000 full mw_firewall_execute sheds (0 live allocs, 0 APM spans, 0 rt_arena_new, 503 + Retry-After: 1)
    let held = match bulkhead_try_acquire(app.edge_bulkhead) { Ok(p) => p, Err(_) => { return {}; } };
    var shed_req = mw_req_new(ProtocolKind::Http1, 1, 1, "/v1/orders", bytes_new(0));
    var shed_fast = 0;
    let a0 = runtime_stat(0);
    let l0 = runtime_stat(2);
    var fast_ok = 0;
    var j = 0;
    while j < 5000 {
        match mw_firewall_try_admit(app.edge_bulkhead, shed_fast) {
            Err(ov) => {
                let s = mw_firewall_shed_503(ov, shed_req.proto, app.firewall_epoch);
                if mw_safe_http_status(s) == 503 && mw_safe_grpc_status(s) == 14 && mw_safe_retry_after(s) == 1 {
                    fast_ok = fast_ok + 1;
                }
            },
            Ok(p) => { discard bulkhead_release(app.edge_bulkhead, p); },
        }
        j = j + 1;
    }
    let a1 = runtime_stat(0);
    let l1 = runtime_stat(2);
    var shed_ok = 0;
    var i = 0;
    while i < 5000 {
        let s = mw_firewall_execute(app, ctx_background(), shed_req, st);
        if mw_safe_http_status(s) == 503 && mw_safe_grpc_status(s) == 14 && mw_safe_retry_after(s) == 1 {
            shed_ok = shed_ok + 1;
        }
        i = i + 1;
    }
    let l2 = runtime_stat(2);
    print(fast_ok);
    print(a1 - a0);
    print(l1 - l0);
    print(shed_ok);
    print(l2 - l1);
    print(mw_edge_shed_total(app));
    print(mw_edge_apm_span_total(app));
    discard bulkhead_release(app.edge_bulkhead, held);

    // 2. W3C traceparent valid preservation
    var tp_req = mw_req_new(ProtocolKind::Http1, 1, 1, "/v1/orders", bytes_new(0));
    discard mw_req_add_header(tp_req, "traceparent", "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01");
    let r_tp = mw_firewall_execute(app, ctx_background(), tp_req, st);
    print(mw_safe_http_status(r_tp));
    print(mw_safe_trace_id(r_tp));

    // 3. Invalid version ff & all-zero traceparent rejected and fresh trace ID minted
    var bad_ff = mw_req_new(ProtocolKind::Http1, 1, 1, "/v1/orders", bytes_new(0));
    discard mw_req_add_header(bad_ff, "traceparent", "ff-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01");
    let r_ff = mw_firewall_execute(app, ctx_background(), bad_ff, st);
    print(mw_safe_trace_id(r_ff) != "4bf92f3577b34da6a3ce929d0e0e4736" && len(mw_safe_trace_id(r_ff)) == 32);

    var bad_zero = mw_req_new(ProtocolKind::Http1, 1, 1, "/v1/orders", bytes_new(0));
    discard mw_req_add_header(bad_zero, "traceparent", "00-00000000000000000000000000000000-00f067aa0ba902b7-01");
    let r_z = mw_firewall_execute(app, ctx_background(), bad_zero, st);
    print(mw_safe_trace_id(r_z) != "00000000000000000000000000000000" && len(mw_safe_trace_id(r_z)) == 32);

    // 4. Expired grpc-timeout (0m), HTTP Request-Timeout (0), and pre-cancelled Context short-circuit with 504 / gRPC 4 and 0 handler executions across PROD, PURE, and SYNC!
    let runs_before = read_runs(st.runs_ch);
    var g_exp = mw_req_new(ProtocolKind::Grpc, 3, 1, "/svc.Orders/Hold", bytes_new(0));
    discard mw_req_add_header(g_exp, "grpc-timeout", "0m");
    let r_gexp = mw_firewall_execute(app, ctx_background(), g_exp, st);
    let r_gexp_p = mw_firewall_execute_pure(sim, ctx_background(), g_exp, st);
    let r_gexp_s = mw_firewall_execute_sync(bh_s, lim, ctx_background(), g_exp, sst, scfg);
    print(mw_safe_http_status(r_gexp));
    print(mw_safe_grpc_status(r_gexp));
    print(mw_safe_http_status(r_gexp_p) == 504 && mw_safe_grpc_status(r_gexp_p) == 4);
    print(mw_safe_http_status(r_gexp_s) == 504 && mw_safe_grpc_status(r_gexp_s) == 4 && !contains_str(mw_safe_body_copy(r_gexp_s), "SYNC_RAN"));

    var h_exp = mw_req_new(ProtocolKind::Http1, 1, 1, "/v1/orders", bytes_new(0));
    discard mw_req_add_header(h_exp, "Request-Timeout", "0");
    let r_hexp = mw_firewall_execute(app, ctx_background(), h_exp, st);
    let r_hexp_p = mw_firewall_execute_pure(sim, ctx_background(), h_exp, st);
    let r_hexp_s = mw_firewall_execute_sync(bh_s, lim, ctx_background(), h_exp, sst, scfg);
    print(mw_safe_http_status(r_hexp));
    print(contains_str(mw_safe_body_copy(r_hexp), "DEADLINE_EXCEEDED"));
    print(mw_safe_http_status(r_hexp_p) == 504 && contains_str(mw_safe_body_copy(r_hexp_p), "DEADLINE_EXCEEDED"));
    print(mw_safe_http_status(r_hexp_s) == 504 && contains_str(mw_safe_body_copy(r_hexp_s), "DEADLINE_EXCEEDED") && !contains_str(mw_safe_body_copy(r_hexp_s), "SYNC_RAN"));

    match ctx_with_cancel(ctx_background()) {
        Ok(cs) => {
            cancel_scope_trigger(cs);
            let cctx = cancel_scope_ctx(cs);
            var rc = mw_req_new(ProtocolKind::Http1, 1, 1, "/v1/cancel", bytes_new(0));
            let c_prod = mw_firewall_execute(app, cctx, rc, st);
            let c_pure = mw_firewall_execute_pure(sim, cctx, rc, st);
            let c_sync = mw_firewall_execute_sync(bh_s, lim, cctx, rc, sst, scfg);
            print(mw_safe_http_status(c_prod) == 504 && mw_safe_http_status(c_pure) == 504 && mw_safe_http_status(c_sync) == 504 && !contains_str(mw_safe_body_copy(c_sync), "SYNC_RAN"));
            discard cancel_scope_close(cs);
        },
        Err(_) => { print(false); },
    }
    print(read_runs(st.runs_ch) - runs_before);
    print(mw_edge_apm_span_total(app));

    // 5. Steady-state live allocs delta == 0 over 200 normal APM-traced requests
    let sl0 = runtime_stat(2);
    var k = 0;
    while k < 200 {
        var r2 = mw_req_new(ProtocolKind::Http1, 1, 1, "/v1/orders", bytes_new(0));
        let okr = mw_firewall_execute(app, ctx_background(), r2, st);
        let _ = mw_safe_http_status(okr);
        k = k + 1;
    }
    let sl1 = runtime_stat(2);
    print(sl1 - sl0);
}
"#;
    fs::write(&src_path, src).unwrap();

    let san_out = run_c_san(&src_path, &dir, "pmw1_san");
    let expected = "\
5000
0
0
5000
0
5000
0
200
4bf92f3577b34da6a3ce929d0e0e4736
true
true
504
4
true
true
504
true
true
true
true
0
6
0
";
    assert_eq!(text(&san_out.stdout), expected, "P-MW-1 / Phase 1 output mismatch:\n{}", report(&san_out));

    // Check emitted C confirms bulkhead_try_acquire runs BEFORE rt_arena_new in mw_firewall_execute.
    let c_path = dir.join("pmw1_check.c");
    let em_chk = run_proto(&["--emit-c", src_path.to_str().unwrap(), "-o", c_path.to_str().unwrap()], &root, &[], 120);
    assert_eq!(em_chk.status.code(), Some(0), "emit pmw1_check:\n{}", report(&em_chk));
    let c_text = fs::read_to_string(&c_path).unwrap();
    let fn_pos = c_text.find("mw_firewall_execute").expect("mw_firewall_execute in C");
    let fn_slice = &c_text[fn_pos..];
    let bh_pos = fn_slice.find("bulkhead_try_acquire").expect("bulkhead_try_acquire in C");
    let ar_pos = fn_slice.find("rt_arena_new").expect("rt_arena_new in C");
    assert!(bh_pos < ar_pos, "Phase 1 must call bulkhead_try_acquire before rt_arena_new");

    // Measure P-MW-1 instructions:u on release -O2 if perf stat is permitted on this Linux host.
    let bench_src = dir.join("pmw1_bench.cm");
    let bench_cm = r#"import std.ctx.ctx;
import std.apm.apm;
import std.resilience.bulkhead;
import std.err.err;
import std.middleware.types;
import std.middleware.firewall;
struct S { k: Int }
impl MwStep for S {
    fn step(borrow self, app: borrow AppEdgeDeps, ctx: borrow Context, scope: var ReqScope, cb: var CauseBuf, req: var WireRequest): Result[AppError, WireResponse] with Net, Disk, Clock, Rand, Suspend, Foreign[ApmClock], Foreign[Crypto], Foreign[CryptoExt], Foreign[Auth] {
        let _ = app.firewall_epoch; let _ = ctx_is_done(ctx); let _ = mw_scope_is_sensitive(scope); let _ = cause_buf_allocated_bytes(cb); let _ = bytes_len(req.body);
        Ok(mw_resp_ok(200, "text/plain", bytes_new(0)))
    }
}
pub fn main() with Net, Disk, Clock, Rand, Suspend, Foreign[ApmClock], Foreign[Crypto], Foreign[CryptoExt], Foreign[Auth] {
    let cfg = BulkheadConfig { max_concurrent: 1, queue_capacity: 0, policy: BulkheadQueuePolicy::FailImmediate, retry_after_ms: 1000 };
    let bh = match bulkhead_new(cfg) { Ok(b) => b, Err(_) => { return {}; } };
    let app = mw_edge_deps_new(bh, apm_recorder_new(8), 1000, 1);
    let held = match bulkhead_try_acquire(app.edge_bulkhead) { Ok(p) => p, Err(_) => { return {}; } };
    var req = mw_req_new(ProtocolKind::Http1, 1, 1, "/v1/x", bytes_new(0));
    var shed_total = 0;
    let a0 = runtime_stat(0);
    var acc = 0;
    var i = 0;
    while i < 100000 {
        match mw_firewall_try_admit(app.edge_bulkhead, shed_total) {
            Err(ov) => {
                let s = mw_firewall_shed_503(ov, req.proto, app.firewall_epoch);
                acc = acc + mw_safe_http_status(s);
            },
            Ok(p) => { discard bulkhead_release(app.edge_bulkhead, p); },
        }
        i = i + 1;
    }
    let a1 = runtime_stat(0);
    discard bulkhead_release(app.edge_bulkhead, held);
    print(acc);
    print(a1 - a0);
}
"#;
    fs::write(&bench_src, bench_cm).unwrap();
    let bout = run_proto(&["--run-c", bench_src.to_str().unwrap()], &root, &[("CAIMAN_CFLAGS", O2_CFLAGS)], 120);
    assert_eq!(bout.status.code(), Some(0), "run pmw1_bench -O2:\n{}", report(&bout));
    assert_eq!(text(&bout.stdout), "50300000\n0\n");

    let bc = dir.join("pmw1_bench.c");
    let bbin = dir.join("pmw1_bench");
    let em = run_proto(&["--emit-c", bench_src.to_str().unwrap(), "-o", bc.to_str().unwrap()], &root, &[], 120);
    assert_eq!(em.status.code(), Some(0), "emit pmw1_bench:\n{}", report(&em));
    let mut cc = Command::new("cc");
    cc.args(["-std=gnu11", "-O2", "-ffp-contract=off", "-o"])
        .arg(&bbin)
        .arg(&bc)
        .arg(root.join("std/apm/cm_apm_clock.c"))
        .arg(root.join("std/auth/cm_auth.c"))
        .arg(root.join("std/crypto/cm_crypto.c"))
        .arg(root.join("std/crypto/cm_crypto_ext.c"))
        .arg("-lm")
        .arg("-lcrypto");
    let ccout = output_within(&mut cc, scaled(120), "cc pmw1_bench").expect("cc pmw1_bench");
    assert!(ccout.status.success(), "cc pmw1_bench failed:\n{}", report(&ccout));
    if let Ok(pout) = Command::new("perf")
        .args(["stat", "-x,", "-e", "instructions:u", bbin.to_str().unwrap()])
        .output()
    {
        let perr = text(&pout.stderr);
        if let Some(line) = perr.lines().find(|l| l.contains("instructions:u")) {
            if let Some(cnt_s) = line.split(',').next() {
                if let Ok(total_instr) = cnt_s.trim().parse::<u64>() {
                    let per_shed = total_instr / 100_000;
                    eprintln!("P-MW-1 measured: {per_shed} instructions:u/shed (total {total_instr})");
                    assert!(
                        per_shed <= 1500,
                        "P-MW-1 regression: {per_shed} instructions:u/shed > 1500 (total {total_instr})"
                    );
                }
            }
        }
    }
}

#[test]
fn mw_loopback_http1_h2_sse_grpc_transports_san() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/mw_firewall_witness"), "loopback");
    let ports = free_ports(4);
    let (p_h1, p_h2, p_sse, p_grpc) = (ports[0], ports[1], ports[2], ports[3]);

    let src = format!(
        r#"import std.http;
import std.httpnet;
import std.h2.frame;
import std.h2.fsm;
import std.sse.codec;
import std.sse.hub;
import std.grpc_ipc.grpc_wire;
import std.ctx.ctx;
import std.apm.apm;
import std.resilience.bulkhead;
import std.err.err;
import std.middleware.types;
import std.middleware.firewall;
import std.middleware.transports;

enum LoopErr {{ SecretBoom }}
impl Error for LoopErr {{ code: "E_LOOP_SECRET", personal: true }}

struct ProtoStep {{ mode: Int }}
impl MwStep for ProtoStep {{
    fn step(
        borrow self, app: borrow AppEdgeDeps, ctx: borrow Context,
        scope: var ReqScope, cb: var CauseBuf, req: var WireRequest
    ): Result[AppError, WireResponse] with Net, Disk, Clock, Rand, Suspend,
        Foreign[ApmClock], Foreign[Crypto], Foreign[CryptoExt], Foreign[Auth]
    {{
        let _ = app.firewall_epoch;
        let _ = ctx_is_done(ctx);
        let _ = bytes_len(req.body);
        mw_scope_mark_sensitive(scope);
        if self.mode == 1 {{
            return Ok(mw_resp_ok(200, "application/json", bytes_from_str("{{\"via\":\"h1\"}}")));
        }}
        if self.mode == 2 {{
            return Ok(mw_resp_ok(200, "application/json", bytes_from_str("{{\"via\":\"h2\"}}")));
        }}
        if self.mode == 3 {{
            // SSE error path: unopted secret error -> fail-closed 500 SSE terminal problem
            let e = err_context(cb, err_lift[LoopErr]("E_LOOP_SECRET", 99), "sse.auth", 42);
            return Err(e);
        }}
        Ok(mw_resp_grpc_ok(bytes_from_str("grpc-ok")))
    }}
}}

fn read_all_some(c: borrow Conn): Bytes with Net, Clock, Suspend {{
    var out = bytes_with_cap(512);
    var tmp = bytes_new(512);
    var rounds = 0;
    while rounds < 4 {{
        match tcp_read(c, tmp, 0, 512) {{
            Ok(n) => {{
                if n <= 0 {{ return out; }}
                bytes_push_copy(out, tmp, 0, n);
            }},
            Err(_) => {{ return out; }},
        }}
        rounds = rounds + 1;
    }}
    out
}}

fn has_sub(hay: borrow Bytes, needle: Str): Bool {{
    let nb = bytes_from_str(needle);
    let hn = bytes_len(hay);
    let nn = bytes_len(nb);
    if nn == 0 || nn > hn {{ return false; }}
    var i = 0;
    while i + nn <= hn {{
        if bytes_eq(hay, i, nb, 0, nn) {{ return true; }}
        i = i + 1;
    }}
    false
}}

fn serve_one_h1(l: Listener, app: AppEdgeDeps, done: Channel[Int]) with Net, Disk, Clock, Rand, Suspend, Foreign[ApmClock], Foreign[Crypto], Foreign[CryptoExt], Foreign[Auth] {{
    match tcp_accept(l) {{
        Ok(c) => {{
            var st = http_new(0, 4096, 4096, 32, 4096, 0);
            var body = bytes_with_cap(64);
            var lim = hn_lim_new(2000, 2000, 2000, 2000, 2000, 1);
            discard hn_read_request(c, st, body, lim);
            var req = mw_req_new(ProtocolKind::Http1, 1, 1, "/v1/h1", body);
            let step = ProtoStep {{ mode: 1 }};
            let safe = mw_firewall_execute(app, ctx_background(), req, step);
            discard mw_http1_send(c, st, lim, safe);
            discard c.close();
        }},
        Err(_) => {{}},
    }}
    discard l.close();
    discard send(done, 1);
}}

fn serve_one_h2(l: Listener, app: AppEdgeDeps, done: Channel[Int]) with Net, Disk, Clock, Rand, Suspend, Foreign[ApmClock], Foreign[Crypto], Foreign[CryptoExt], Foreign[Auth] {{
    match tcp_accept(l) {{
        Ok(c) => {{
            var h2 = h2_conn_new(false, 16, H2_DEFAULT_INIT_WINDOW);
            var req = mw_req_new(ProtocolKind::Http2, 1, 1, "/v1/h2", bytes_new(0));
            let step = ProtoStep {{ mode: 2 }};
            let safe = mw_firewall_execute(app, ctx_background(), req, step);
            discard mw_h2_send(1, h2, c, safe, 2000);
            discard c.close();
        }},
        Err(_) => {{}},
    }}
    discard l.close();
    discard send(done, 2);
}}

fn serve_one_sse(l: Listener, app: AppEdgeDeps, done: Channel[Int]) with Net, Disk, Clock, Rand, Suspend, Spawn, Foreign[ApmClock], Foreign[Crypto], Foreign[CryptoExt], Foreign[Auth] {{
    let hub = sse_hub_new(4);
    match tcp_accept(l) {{
        Ok(c) => {{
            var req = mw_req_new(ProtocolKind::Sse, 1, 1, "/v1/events", bytes_new(0));
            let step = ProtoStep {{ mode: 3 }};
            let safe = mw_firewall_execute(app, ctx_background(), req, step);
            discard mw_sse_begin(c, hub, safe, 2000);
            discard c.close();
        }},
        Err(_) => {{}},
    }}
    sse_hub_stop(hub);
    discard l.close();
    discard send(done, 3);
}}

fn serve_one_grpc(l: Listener, app: AppEdgeDeps, done: Channel[Int]) with Net, Disk, Clock, Rand, Suspend, Foreign[ApmClock], Foreign[Crypto], Foreign[CryptoExt], Foreign[Auth] {{
    match tcp_accept(l) {{
        Ok(c) => {{
            var h2 = h2_conn_new(false, 16, H2_DEFAULT_INIT_WINDOW);
            var req = mw_req_new(ProtocolKind::Grpc, 3, 1, "/svc.Pay/Go", bytes_new(0));
            let step = ProtoStep {{ mode: 4 }};
            let safe = mw_firewall_execute(app, ctx_background(), req, step);
            discard mw_grpc_send(1, h2, c, bytes_new(0), safe, 2000);
            discard c.close();
        }},
        Err(_) => {{}},
    }}
    discard l.close();
    discard send(done, 4);
}}

fn mk_app(): Result[IoError, AppEdgeDeps] with Suspend {{
    let cfg = BulkheadConfig {{ max_concurrent: 4, queue_capacity: 0, policy: BulkheadQueuePolicy::FailImmediate, retry_after_ms: 1000 }};
    match bulkhead_new(cfg) {{
        Ok(bh) => Ok(mw_edge_deps_new(bh, apm_recorder_new(16), 2000, 1)),
        Err(_) => Err(IoError::Closed),
    }}
}}

pub fn main() with Net, Disk, Clock, Rand, Suspend, Spawn,
    Foreign[ApmClock], Foreign[Crypto], Foreign[CryptoExt], Foreign[Auth]
{{
    let done: Channel[Int] = channel(4, Block);
    let l1 = match tcp_listen({p_h1}) {{ Ok(l) => l, Err(_) => {{ return {{}}; }} }};
    let l2 = match tcp_listen({p_h2}) {{ Ok(l) => l, Err(_) => {{ discard l1.close(); return {{}}; }} }};
    let l3 = match tcp_listen({p_sse}) {{ Ok(l) => l, Err(_) => {{ discard l1.close(); discard l2.close(); return {{}}; }} }};
    let l4 = match tcp_listen({p_grpc}) {{ Ok(l) => l, Err(_) => {{ discard l1.close(); discard l2.close(); discard l3.close(); return {{}}; }} }};
    let a1 = match mk_app() {{ Ok(a) => a, Err(_) => {{ discard l1.close(); discard l2.close(); discard l3.close(); discard l4.close(); return {{}}; }} }};
    let a2 = match mk_app() {{ Ok(a) => a, Err(_) => {{ discard l1.close(); discard l2.close(); discard l3.close(); discard l4.close(); return {{}}; }} }};
    let a3 = match mk_app() {{ Ok(a) => a, Err(_) => {{ discard l1.close(); discard l2.close(); discard l3.close(); discard l4.close(); return {{}}; }} }};
    let a4 = match mk_app() {{ Ok(a) => a, Err(_) => {{ discard l1.close(); discard l2.close(); discard l3.close(); discard l4.close(); return {{}}; }} }};

    spawn serve_one_h1(l1, a1, done.clone());
    spawn serve_one_h2(l2, a2, done.clone());
    spawn serve_one_sse(l3, a3, done.clone());
    spawn serve_one_grpc(l4, a4, done.clone());

    // 1. HTTP/1.1 client
    match tcp_connect_to("127.0.0.1", {p_h1}) {{
        Ok(c1) => {{
            discard hn_write_all(c1, bytes_from_str("GET /v1/h1 HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"), 2000);
            let r1 = read_all_some(c1);
            print(has_sub(r1, "HTTP/1.1 200 OK") && has_sub(r1, "Cache-Control: no-store") && has_sub(r1, "\"via\":\"h1\""));
            discard c1.close();
        }},
        Err(_) => {{ print(false); }},
    }}

    // 2. HTTP/2 client
    match tcp_connect_to("127.0.0.1", {p_h2}) {{
        Ok(c2) => {{
            let r2 = read_all_some(c2);
            print(bytes_len(r2) > 9 && has_sub(r2, "\"via\":\"h2\""));
            discard c2.close();
        }},
        Err(_) => {{ print(false); }},
    }}

    // 3. SSE error client (scrubbed 500 event: problem, 0 E_LOOP_SECRET)
    match tcp_connect_to("127.0.0.1", {p_sse}) {{
        Ok(c3) => {{
            let r3 = read_all_some(c3);
            print(has_sub(r3, "HTTP/1.1 500") && has_sub(r3, "event: problem") && has_sub(r3, "INTERNAL_ERROR") && !has_sub(r3, "E_LOOP_SECRET"));
            discard c3.close();
        }},
        Err(_) => {{ print(false); }},
    }}

    // 4. gRPC unary client
    match tcp_connect_to("127.0.0.1", {p_grpc}) {{
        Ok(c4) => {{
            let r4 = read_all_some(c4);
            print(bytes_len(r4) > 14 && has_sub(r4, "grpc-ok"));
            discard c4.close();
        }},
        Err(_) => {{ print(false); }},
    }}

    discard recv(done); discard recv(done); discard recv(done); discard recv(done);
}}
"#
    );

    let src_path = dir.join("loopback_all4.cm");
    fs::write(&src_path, src).unwrap();
    let out = run_c_san(&src_path, &dir, "loopback_all4");
    assert_eq!(text(&out.stdout), "true\ntrue\ntrue\ntrue\n", "loopback 4-proto mismatch:\n{}", report(&out));
}
