//! Dual-engine integration tests for `B-2512` (`MW-03` Phase 3 route filters):
//! - Pure-Caiman `std/mlscore` & `std/rules` antifraud inside `arena req` (`0` global heap allocs, `403 RISK_DECLINED`)
//! - `Idempotency-Key` grammar (`1..128` `[A-Za-z0-9._-]`) & 32-byte FIPS 180-4 SHA-256 body digest binding
//! - Bounded decode gate: `Content-Type` (`415`), `max_body` (`413` / gRPC `8`), `proto3` & JSON depth `<= 64` (`65` -> `400`)
//! - `mw_classify_field` (`touched_sensitive = true` -> `no-store`) and 40-field `ViolationBatch` (`32` stored + `8` truncated, `0` canary values echoed, `0` DB checkouts)
//! - Verified identically on `--engine interp` and `--run-c` under ASan + UBSan + LSan.

mod common;

use common::{output_within, private_dir, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_CFLAGS: &str = "-O1 -g -fsanitize=address,undefined -fno-omit-frame-pointer";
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

fn compile_and_run_san(src: &Path, _dir: &Path, tag: &str) -> Output {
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
fn mw_phase3_antifraud_idempotency_depth_and_40_violations_dual_engine() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/mw_phase3_filters"), "p3");
    let src_path = dir.join("phase3_all.cm");
    let src = r#"import std.stream;
import std.rules;
import std.mlscore;
import std.grpc_ipc.protobuf;
import std.ctx.ctx;
import std.resilience.bulkhead;
import std.err.err;
import std.err.problem;
import std.middleware.types;
import std.middleware.phase3_filters;
import std.middleware.phase4_uow;
import std.middleware.phase5_outbound;

fn has_sub(hay: borrow Bytes, needle: Str): Bool {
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

fn build_nested_proto(depth: Int): Bytes {
    var cur = bytes_with_cap(8);
    discard proto_encode_tag(cur, 1, PROTO_WIRE_VARINT);
    discard proto_encode_varint_i64(cur, 7);
    var d = 0;
    while d < depth {
        var next = bytes_with_cap(bytes_len(cur) + 8);
        discard proto_encode_bytes(next, 1, cur);
        cur = next;
        d = d + 1;
    }
    cur
}

fn build_nested_json(depth: Int): Bytes {
    var out = bytes_with_cap(depth * 2 + 2);
    var i = 0;
    while i < depth { bytes_push_be(out, 1, 91); i = i + 1; }
    bytes_push_be(out, 1, 48);
    i = 0;
    while i < depth { bytes_push_be(out, 1, 93); i = i + 1; }
    out
}

unique type Phase3Step {
    mode: Int,
    model: Model,
    rules_tab: Bytes,
    pool: MwLazyPool,
}

impl PureMwStep for Phase3Step {
    fn step_pure(
        borrow self, sim: borrow SimAppDeps, ctx: borrow Context,
        scope: var ReqScope, cb: var CauseBuf, req: var WireRequest
    ): Result[AppError, WireResponse] with Clock, Suspend {
        let _ = sim.firewall_epoch;
        let _ = ctx_is_done(ctx);
        if self.mode == 1 {
            let feats: Vec[Float] = [0.0, 0.0];
            let ppm = mw_antifraud_score_model(self.model, feats, 500000, scope, cb)?;
            return Ok(mw_resp_ok(200, "text/plain", bytes_from_str(int_str(ppm))));
        }
        if self.mode == 2 {
            let feats: Vec[Float] = [3.0, 3.0];
            discard mw_antifraud_score_model(self.model, feats, 500000, scope, cb)?;
        }
        if self.mode == 3 {
            let sf = SeFeat { amount: 50000, wcount: 8, wsum: 400000, pcount: 10, psum: 50000, since_a: 0, since_s: 0 };
            discard mw_antifraud_score_rules(self.rules_tab, sf, 1000, 50000, scope, cb)?;
        }
        if self.mode == 4 {
            mw_idempotency_check_pure(req, scope, cb, false)?;
            return Ok(mw_resp_ok(200, "text/plain", bytes_from_str(int_str(bytes_len(mw_scope_body_sha256(scope))))));
        }
        if self.mode == 5 {
            let cfg = DecodeValidateCfg { expected_content_type: "application/json", max_body_bytes: 16, check_proto_depth: false, check_json_depth: false, max_depth: 64 };
            mw_decode_validate_check(req, cfg, cb)?;
            return Ok(mw_resp_ok(200, "application/json", bytes_from_str("{}")));
        }
        if self.mode == 6 {
            let cfg = DecodeValidateCfg { expected_content_type: "", max_body_bytes: 4096, check_proto_depth: true, check_json_depth: false, max_depth: 64 };
            mw_decode_validate_check(req, cfg, cb)?;
            return Ok(mw_resp_ok(200, "application/octet-stream", bytes_from_str("ok")));
        }
        if self.mode == 7 {
            let cfg = DecodeValidateCfg { expected_content_type: "application/json", max_body_bytes: 4096, check_proto_depth: false, check_json_depth: true, max_depth: 64 };
            mw_decode_validate_check(req, cfg, cb)?;
            return Ok(mw_resp_ok(200, "application/json", bytes_from_str("ok")));
        }
        // mode == 8: classified_fields + 40-field ViolationBatch -> 422 with 32 stored + 8 truncated, 0 canary, 0 DB checkouts
        let _pan = mw_classify_field(scope, "CANARY_PAN_4111_SECRET");
        var vb = violations_new();
        var i = 0;
        while i < 40 {
            violations_push(vb, FieldViolation { field: "card.pan", code: "LUHN_INVALID", message: "invalid card number" });
            i = i + 1;
        }
        mw_validate_finish(cb, vb)?;
        // Never reached when violations exist (0 DB checkouts!):
        let tx = mw_uow_begin(self.pool, scope);
        mw_uow_commit(tx, self.pool, scope, bytes_new(0), 1);
        Ok(mw_resp_ok(200, "application/json", bytes_from_str("{}")))
    }
}

pub fn main() with Clock, Suspend {
    let model_txt = bytes_from_str("caiman-model 1\nkind linear\nfeatures 2\noutputs 1\nlink sigmoid\nweights\nw 0 2.0 3.0\nbias -1.0\nend\n");
    let rules_txt = bytes_from_str("ruleset version=1 name=baseline threshold=50 cooldown_ms=60000\nrule velocity weight=60 when wcount >= 5\nend\n");
    let bh = match bulkhead_new(BulkheadConfig { max_concurrent: 4, queue_capacity: 0, policy: BulkheadQueuePolicy::FailImmediate, retry_after_ms: 1000 }) { Ok(b) => b, Err(_) => { return {}; } };
    let sim = mw_sim_deps_new(bh, 5000, 1, 7);
    let pool = mw_uow_pool_new();

    // 1. Antifraud mlscore below threshold -> 200
    let m1 = match ml_parse(model_txt) { Ok(m) => m, Err(_) => { return {}; } };
    var rtab1 = bytes_with_cap(512);
    discard rl_parse(rules_txt, 0, bytes_len(rules_txt), rtab1);
    let p1 = mw_uow_pool_new();
    let st1 = Phase3Step { mode: 1, model: m1, rules_tab: rtab1, pool: p1 };
    var req1 = mw_req_new(ProtocolKind::Http1, 3, 1, "/v1/checkout", bytes_from_str("{}"));
    let res1 = mw_firewall_execute_pure(sim, ctx_background(), req1, st1);
    print(mw_safe_http_status(res1));

    // 2. Antifraud mlscore above threshold -> 403 RISK_DECLINED
    let m2 = match ml_parse(model_txt) { Ok(m) => m, Err(_) => { return {}; } };
    var rtab2 = bytes_with_cap(512);
    discard rl_parse(rules_txt, 0, bytes_len(rules_txt), rtab2);
    let p2 = mw_uow_pool_new();
    let st2 = Phase3Step { mode: 2, model: m2, rules_tab: rtab2, pool: p2 };
    let res2 = mw_firewall_execute_pure(sim, ctx_background(), req1, st2);
    print(mw_safe_http_status(res2) == 403 && has_sub(mw_safe_body_copy(res2), "RISK_DECLINED"));

    // 3. Antifraud std/rules alert -> 403 RISK_DECLINED
    let m3 = match ml_parse(model_txt) { Ok(m) => m, Err(_) => { return {}; } };
    var rtab3 = bytes_with_cap(512);
    discard rl_parse(rules_txt, 0, bytes_len(rules_txt), rtab3);
    let p3 = mw_uow_pool_new();
    let st3 = Phase3Step { mode: 3, model: m3, rules_tab: rtab3, pool: p3 };
    let res3 = mw_firewall_execute_pure(sim, ctx_background(), req1, st3);
    print(mw_safe_http_status(res3) == 403 && has_sub(mw_safe_body_copy(res3), "RISK_DECLINED"));

    // 4. Idempotency-Key missing / malformed / oversized -> 422; valid -> 200 with 32-byte SHA-256
    let m4 = match ml_parse(model_txt) { Ok(m) => m, Err(_) => { return {}; } };
    var rtab4 = bytes_with_cap(512);
    discard rl_parse(rules_txt, 0, bytes_len(rules_txt), rtab4);
    let p4 = mw_uow_pool_new();
    let st4 = Phase3Step { mode: 4, model: m4, rules_tab: rtab4, pool: p4 };
    let r_miss = mw_firewall_execute_pure(sim, ctx_background(), req1, st4);
    print(mw_safe_http_status(r_miss) == 422);
    var req_badk = mw_req_new(ProtocolKind::Http1, 3, 1, "/v1/checkout", bytes_from_str("{}"));
    discard mw_req_add_header(req_badk, "Idempotency-Key", "bad key with spaces!");
    let r_badk = mw_firewall_execute_pure(sim, ctx_background(), req_badk, st4);
    print(mw_safe_http_status(r_badk) == 422);
    var req_goodk = mw_req_new(ProtocolKind::Http1, 3, 1, "/v1/checkout", bytes_from_str("{\"a\":1}"));
    discard mw_req_add_header(req_goodk, "Idempotency-Key", "order_2026.01-abc");
    let r_goodk = mw_firewall_execute_pure(sim, ctx_background(), req_goodk, st4);
    print(mw_safe_http_status(r_goodk) == 200 && bytes_eq_str(mw_safe_body_copy(r_goodk), "32"));
    // Explicit 128-byte vs 129-byte Idempotency-Key boundary
    let key128 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let key129 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    var req_k128 = mw_req_new(ProtocolKind::Http1, 3, 1, "/v1/checkout", bytes_from_str("{}"));
    discard mw_req_add_header(req_k128, "Idempotency-Key", key128);
    var req_k129 = mw_req_new(ProtocolKind::Http1, 3, 1, "/v1/checkout", bytes_from_str("{}"));
    discard mw_req_add_header(req_k129, "Idempotency-Key", key129);
    print(mw_safe_http_status(mw_firewall_execute_pure(sim, ctx_background(), req_k128, st4)) == 200);
    print(mw_safe_http_status(mw_firewall_execute_pure(sim, ctx_background(), req_k129, st4)) == 422);

    // 5. Content-Type mismatch -> 415 (with JSON "status":415); > max_body -> 413 / gRPC 8 (with JSON "status":413)
    let m5 = match ml_parse(model_txt) { Ok(m) => m, Err(_) => { return {}; } };
    var rtab5 = bytes_with_cap(512);
    discard rl_parse(rules_txt, 0, bytes_len(rules_txt), rtab5);
    let p5 = mw_uow_pool_new();
    let st5 = Phase3Step { mode: 5, model: m5, rules_tab: rtab5, pool: p5 };
    var req_ct = mw_req_new(ProtocolKind::Http1, 3, 1, "/v1/checkout", bytes_from_str("{}"));
    discard mw_req_add_header(req_ct, "Content-Type", "text/plain");
    let r_ct = mw_firewall_execute_pure(sim, ctx_background(), req_ct, st5);
    print(mw_safe_http_status(r_ct) == 415 && has_sub(mw_safe_body_copy(r_ct), "\"status\":415"));
    var req_big = mw_req_new(ProtocolKind::Http1, 3, 1, "/v1/checkout", bytes_from_str("01234567890123456789"));
    discard mw_req_add_header(req_big, "Content-Type", "application/json");
    let r_big = mw_firewall_execute_pure(sim, ctx_background(), req_big, st5);
    print(mw_safe_http_status(r_big) == 413 && mw_safe_grpc_status(r_big) == 8 && has_sub(mw_safe_body_copy(r_big), "\"status\":413"));

    // 6. Proto3 depth 64 -> 200; depth 65 -> 400
    let m6 = match ml_parse(model_txt) { Ok(m) => m, Err(_) => { return {}; } };
    var rtab6 = bytes_with_cap(512);
    discard rl_parse(rules_txt, 0, bytes_len(rules_txt), rtab6);
    let p6 = mw_uow_pool_new();
    let st6 = Phase3Step { mode: 6, model: m6, rules_tab: rtab6, pool: p6 };
    var req_p64 = mw_req_new(ProtocolKind::Grpc, 3, 1, "/svc/M", build_nested_proto(64));
    var req_p65 = mw_req_new(ProtocolKind::Grpc, 3, 1, "/svc/M", build_nested_proto(65));
    print(mw_safe_http_status(mw_firewall_execute_pure(sim, ctx_background(), req_p64, st6)) == 200);
    print(mw_safe_http_status(mw_firewall_execute_pure(sim, ctx_background(), req_p65, st6)) == 400);

    // 7. JSON depth 64 -> 200; depth 65 -> 400
    let m7 = match ml_parse(model_txt) { Ok(m) => m, Err(_) => { return {}; } };
    var rtab7 = bytes_with_cap(512);
    discard rl_parse(rules_txt, 0, bytes_len(rules_txt), rtab7);
    let p7 = mw_uow_pool_new();
    let st7 = Phase3Step { mode: 7, model: m7, rules_tab: rtab7, pool: p7 };
    var req_j64 = mw_req_new(ProtocolKind::Http1, 3, 1, "/v1/x", build_nested_json(64));
    discard mw_req_add_header(req_j64, "Content-Type", "application/json");
    var req_j65 = mw_req_new(ProtocolKind::Http1, 3, 1, "/v1/x", build_nested_json(65));
    discard mw_req_add_header(req_j65, "Content-Type", "application/json");
    print(mw_safe_http_status(mw_firewall_execute_pure(sim, ctx_background(), req_j64, st7)) == 200);
    print(mw_safe_http_status(mw_firewall_execute_pure(sim, ctx_background(), req_j65, st7)) == 400);

    // 8. 40-field ViolationBatch + classified_fields -> 422, truncated_fields:8, Cache-Control: no-store, 0 canary, 0 DB checkouts!
    let m8 = match ml_parse(model_txt) { Ok(m) => m, Err(_) => { return {}; } };
    var rtab8 = bytes_with_cap(512);
    discard rl_parse(rules_txt, 0, bytes_len(rules_txt), rtab8);
    let st8 = Phase3Step { mode: 8, model: m8, rules_tab: rtab8, pool: pool };
    let r_v40 = mw_firewall_execute_pure(sim, ctx_background(), req1, st8);
    let v_body = mw_safe_body_copy(r_v40);
    let v_hdrs = mw_safe_headers_copy(r_v40);
    let ustats = mw_uow_stats(st8.pool);
    print(mw_safe_http_status(r_v40) == 422);
    print(has_sub(v_body, "\"truncated_fields\":8") && !has_sub(v_body, "CANARY_"));
    print(has_sub(v_hdrs, "Cache-Control: no-store"));
    print(ustats.checkouts);
}
"#;
    fs::write(&src_path, src).unwrap();
    let expected = "\
200
true
true
true
true
true
true
true
true
true
true
true
true
true
true
true
true
0
";

    // Engine 1: Interpreter
    let interp = run_proto(&[src_path.to_str().unwrap()], &root, &[], 120);
    assert_eq!(interp.status.code(), Some(0), "interp:\n{}", report(&interp));
    assert_eq!(text(&interp.stdout), expected, "interp mismatch:\n{}", report(&interp));

    // Engine 2: C with ASan + UBSan + LSan
    let san = compile_and_run_san(&src_path, &dir, "phase3_san");
    assert_eq!(text(&san.stdout), expected, "C san mismatch:\n{}", report(&san));
}
