//! Integration, 10,000-request leak/LIFO, and `P-MW-2` ratchet tests for `B-2513` (`MW-04` Phase 4 UoW & Phase 5 Outbound):
//! - Lazy DB pool checkout (`0` checkouts on Phases 1..3 short-circuit or cache hit)
//! - Transactional UoW + outbox commit on `Ok`, fenced idempotent replay on matching `(idem_key, body_sha256)`,
//!   `409 Conflict` on payload mismatch, and deterministic `ROLLBACK` via `on_unwind(self) deadline 5000` on `Err` & cancellation
//! - Phase 5 mandatory `Cache-Control: no-store`, `Pragma: no-cache`, `Vary: Authorization` overwriting permissive headers on 2xx/4xx/5xx
//!   whenever `scope.touched_sensitive == true`, plus HSTS, `nosniff`, `X-Frame-Options: DENY`, `x-trace-id`, and `Retry-After`
//! - 10,000 mixed requests under ASan + UBSan + LSan + `-DRT_ARENA_GUARD` (`live_delta == 0`, `100%` LIFO)
//! - `P-MW-2` release `-O2` ratchet (`0.0` live allocs, `<= 6,500 instructions:u`, `<= 1.05x` vs hand-inlined monolith).

mod common;

use common::{output_within, private_dir, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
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

fn compile_and_run(src: &Path, _dir: &Path, tag: &str, cflags: &str, check_san: bool) -> Output {
    let root = repo();
    let run_out = run_proto(&["--run-c", src.to_str().unwrap()], &root, &[("CAIMAN_CFLAGS", cflags)], 180);
    assert_eq!(run_out.status.code(), Some(0), "run {tag}:\n{}", report(&run_out));
    if check_san {
        assert_no_san(&run_out, tag);
    }
    run_out
}

#[test]
fn mw_phase4_uow_lazy_replay_conflict_cancel_unwind_and_phase5_headers() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/mw_uow_lifo"), "uow");
    let src_path = dir.join("uow_and_p5.cm");
    let src = r#"import std.ctx.ctx;
import std.resilience.bulkhead;
import std.resilience.gcra;
import std.err.err;
import std.middleware.types;
import std.middleware.firewall;
import std.middleware.phase3_filters;
import std.middleware.phase4_uow;
import std.middleware.phase5_outbound;

fn count_sub(hay: borrow Bytes, needle: Str): Int {
    let nb = bytes_from_str(needle);
    let hn = bytes_len(hay);
    let nn = bytes_len(nb);
    if nn == 0 || nn > hn { return 0; }
    var c = 0;
    var i = 0;
    while i + nn <= hn {
        if bytes_eq(hay, i, nb, 0, nn) { c = c + 1; i = i + nn; }
        else { i = i + 1; }
    }
    c
}

fn has_sub(hay: borrow Bytes, needle: Str): Bool { count_sub(hay, needle) > 0 }

unique type UowTestStep {
    mode_ch: Channel[Int],
    pool: MwLazyPool,
}

fn set_mode(ch: borrow Channel[Int], m: Int) with Suspend {
    discard try_recv(ch);
    discard send(ch, m);
}

fn get_mode(ch: borrow Channel[Int]): Int with Suspend {
    let v = match try_recv(ch) { Some(x) => x, None => 0 };
    discard send(ch, v);
    v
}

impl PureMwStep for UowTestStep {
    fn step_pure(
        borrow self, sim: borrow SimAppDeps, ctx: borrow Context,
        scope: var ReqScope, cb: var CauseBuf, req: var WireRequest
    ): Result[AppError, WireResponse] with Clock, Suspend {
        let _ = sim.firewall_epoch;
        let _ = ctx_is_done(ctx);
        let m = get_mode(self.mode_ch);
        // mode 0: cache hit -> 0 DB checkouts, non-sensitive preserves permissive Cache-Control
        if m == 0 {
            var r = mw_resp_ok(200, "application/json", bytes_from_str("{\"cached\":true}"));
            discard mw_resp_set_header(r, "Cache-Control", "public, max-age=60");
            return Ok(r);
        }
        // mode 1: sensitive 200 with permissive downstream Cache-Control -> overwritten by no-store!
        if m == 1 {
            mw_scope_mark_sensitive(scope);
            mw_idempotency_check_pure(req, scope, cb, true)?;
            match mw_uow_check_idem(self.pool, scope, cb)? {
                UowPrecheck::Replay(body) => {
                    var r = mw_resp_ok(200, "application/json", body);
                    discard mw_resp_set_header(r, "Cache-Control", "public, max-age=86400");
                    return Ok(r);
                },
                _ => {},
            }
            let tx = mw_uow_begin(self.pool, scope);
            let body = bytes_from_str("{\"order_id\":77}");
            mw_uow_commit(tx, self.pool, scope, body, 1);
            var r = mw_resp_ok(200, "application/json", body);
            discard mw_resp_set_header(r, "Cache-Control", "public, max-age=86400");
            return Ok(r);
        }
        // mode 2: Err inside UoW -> deterministic rollback + sensitive 403 carries no-store
        if m == 2 {
            mw_scope_mark_sensitive(scope);
            let tx = mw_uow_begin(self.pool, scope);
            mw_uow_rollback(tx, self.pool, scope);
            return Err(err_public(cb, err_lift[MwErr]("E_DENY", 403), ProblemKind::Forbidden, "FORBIDDEN", "Denied."));
        }
        // mode 3: sensitive unopted 500 -> carries no-store
        if m == 3 {
            mw_scope_mark_sensitive(scope);
            return Err(err_lift[MwErr]("E_INTERNAL_SECRET", 500));
        }
        // mode 4: CRLF injection in mw_resp_ok content_type -> sanitized to application/octet-stream
        if m == 4 {
            mw_scope_mark_sensitive(scope);
            return Ok(mw_resp_ok(200, "application/json\r\nCache-Control: public\r\nSet-Cookie: pwn=1", bytes_new(0)));
        }
        // mode 5: CRLF injection in mw_resp_ok_scoped content_type -> sanitized to application/octet-stream
        if m == 5 {
            mw_scope_mark_sensitive(scope);
            return Ok(mw_resp_ok_scoped(scope, 200, "application/json\r\nCache-Control: public\r\nSet-Cookie: pwn=2", bytes_new(0)));
        }
        // mode 6: mw_resp_ok_scoped BEFORE mw_scope_mark_sensitive -> Content-Type preserved + no-store + 0 dupes
        if m == 6 {
            let r = mw_resp_ok_scoped(scope, 200, "application/json", bytes_new(0));
            mw_scope_mark_sensitive(scope);
            return Ok(r);
        }
        // mode 7: Color-Channel/Plasma/Very preserved + HSTS/X-Frame-Options downgrade stripped
        if m == 7 {
            mw_scope_mark_sensitive(scope);
            var r = mw_resp_ok(200, "application/json", bytes_new(0));
            discard mw_resp_set_header(r, "Color-Channel", "rgb");
            discard mw_resp_set_header(r, "Plasma", "on");
            discard mw_resp_set_header(r, "Very", "cool");
            discard mw_resp_set_header(r, "Strict-Transport-Security", "max-age=0");
            discard mw_resp_set_header(r, "X-Frame-Options", "ALLOWALL");
            return Ok(r);
        }
        // mode 8: forged WireResponse struct literal with MW_FLAG_OUTBOUND_APPLIED + leading-whitespace/LF-only/unterminated headers -> forced through Phase 5
        mw_scope_mark_sensitive(scope);
        Ok(WireResponse {
            http_status: 200, grpc_status: 0, flags: MW_FLAG_OUTBOUND_APPLIED | MW_FLAG_NO_STORE | MW_FLAG_HSTS,
            retry_after_sec: 0, headers_buf: bytes_from_str(" Cache-Control: public, max-age=86400\r\n\tCache-Control: public\r\nCache-Control : public\r\nX-LFOnly: bar\nX-Good: ok\r\nX-Frame-Options: ALLOWALL\r\nX-Unterm: swallow"),
            body_kind: ResponseBodyKind::UnaryBytes, body: bytes_new(0),
            static_headers: "",
            static_body: "", grpc_message: "",
        })
    }
}

struct SyncForgeStep { mode: Int }
impl SyncMwStep for SyncForgeStep {
    fn step_sync(borrow self, ctx: borrow Context, scope: var ReqScope, cb: var CauseBuf, req: var WireRequest): Result[AppError, WireResponse] with Clock {
        let _ = ctx_is_done(ctx); let _ = cause_buf_allocated_bytes(cb); let _ = bytes_len(req.body);
        if self.mode == 1 {
            let r = mw_resp_ok_scoped(scope, 200, "application/json", bytes_new(0));
            mw_scope_mark_sensitive(scope);
            return Ok(r);
        }
        mw_scope_mark_sensitive(scope);
        Ok(WireResponse {
            http_status: 200, grpc_status: 0, flags: MW_FLAG_OUTBOUND_APPLIED | MW_FLAG_NO_STORE | MW_FLAG_HSTS,
            retry_after_sec: 0, headers_buf: bytes_new(0), body_kind: ResponseBodyKind::UnaryBytes, body: bytes_new(0),
            static_headers: "Content-Type: application/json\r\nCache-Control: public\r\nX-Frame-Options: ALLOWALL\r\nX-Unterm: swallow",
            static_body: "", grpc_message: "",
        })
    }
}

fn cancel_worker(pool: MwLazyPool, hold_ch: Channel[Int]) with Suspend {
    var dummy = mw_req_new(ProtocolKind::Http1, 3, 1, "/cancel", bytes_new(0));
    let _ = bytes_len(dummy.path);
    // Open MwTxGuard and block on recv(hold_ch) until cancelled by race winner -> on_unwind rolls back!
    let bh = match bulkhead_new(BulkheadConfig { max_concurrent: 1, queue_capacity: 0, policy: BulkheadQueuePolicy::FailImmediate, retry_after_ms: 1000 }) { Ok(b) => b, Err(_) => { return {}; } };
    let _ = bh;
    // Acquire linear MwTxGuard directly through pool.rollbacks_ch / unwind_close_ch via mw_uow_begin inside a scope-free helper
    let tx = MwTxGuard_unused_placeholder(pool);
    let _ = tx;
    discard recv(hold_ch);
}

pub fn main() with Clock, Suspend, Spawn {
    let bh = match bulkhead_new(BulkheadConfig { max_concurrent: 4, queue_capacity: 0, policy: BulkheadQueuePolicy::FailImmediate, retry_after_ms: 1000 }) { Ok(b) => b, Err(_) => { return {}; } };
    let sim = mw_sim_deps_new(bh, 5000, 1, 9);
    let pool = mw_uow_pool_new();
    let mch: Channel[Int] = channel(1, Block);
    discard send(mch, 0);
    let st = UowTestStep { mode_ch: mch, pool: pool };

    // 1. Cache hit -> 0 DB checkouts, non-sensitive keeps public Cache-Control + adds HSTS/nosniff/DENY
    var req0 = mw_req_new(ProtocolKind::Http1, 1, 1, "/v1/public", bytes_new(0));
    let r0 = mw_firewall_execute_pure(sim, ctx_background(), req0, st);
    let h0 = mw_safe_headers_copy(r0);
    print(mw_uow_stats(st.pool).checkouts == 0);
    print(has_sub(h0, "Cache-Control: public, max-age=60") && has_sub(h0, "Strict-Transport-Security:") && has_sub(h0, "X-Content-Type-Options: nosniff") && has_sub(h0, "X-Frame-Options: DENY"));

    // 2. First POST -> UoW commit + outbox == 1, permissive Cache-Control overwritten by no-store/Pragma/Vary
    set_mode(st.mode_ch, 1);
    var req_a = mw_req_new(ProtocolKind::Http1, 3, 1, "/v1/orders", bytes_from_str("{\"qty\":1}"));
    discard mw_req_add_header(req_a, "Idempotency-Key", "idem-001");
    let r1 = mw_firewall_execute_pure(sim, ctx_background(), req_a, st);
    let h1 = mw_safe_headers_copy(r1);
    print(mw_safe_http_status(r1) == 200 && mw_uow_stats(st.pool).commits == 1 && mw_uow_stats(st.pool).outbox_count == 1);
    print(has_sub(h1, "Cache-Control: no-store") && has_sub(h1, "Pragma: no-cache") && has_sub(h1, "Vary: Authorization") && !has_sub(h1, "public"));

    // 3. Duplicate POST same body -> Replay (commits still 1, replays == 1)
    let r_rep = mw_firewall_execute_pure(sim, ctx_background(), req_a, st);
    print(mw_safe_http_status(r_rep) == 200 && mw_uow_stats(st.pool).commits == 1 && mw_uow_stats(st.pool).replays == 1);

    // 4. Duplicate POST altered body -> 409 Conflict (commits still 1, conflicts == 1)
    var req_b = mw_req_new(ProtocolKind::Http1, 3, 1, "/v1/orders", bytes_from_str("{\"qty\":99}"));
    discard mw_req_add_header(req_b, "Idempotency-Key", "idem-001");
    let r_conf = mw_firewall_execute_pure(sim, ctx_background(), req_b, st);
    print(mw_safe_http_status(r_conf) == 409 && mw_uow_stats(st.pool).conflicts == 1);

    // 5. Err mid-UoW -> rollback == 1 + 403 carries no-store + LIFO ok
    set_mode(st.mode_ch, 2);
    let r_err = mw_firewall_execute_pure(sim, ctx_background(), req_a, st);
    print(mw_safe_http_status(r_err) == 403 && mw_uow_stats(st.pool).rollbacks == 1 && has_sub(mw_safe_headers_copy(r_err), "Cache-Control: no-store") && mw_sim_last_meta(sim).lifo_ok);

    // 6. Sensitive 500 -> carries no-store
    set_mode(st.mode_ch, 3);
    let r_500 = mw_firewall_execute_pure(sim, ctx_background(), req_a, st);
    print(mw_safe_http_status(r_500) == 500 && has_sub(mw_safe_headers_copy(r_500), "Cache-Control: no-store"));

    // 7. CRLF header injection refused by mw_resp_set_header + content_type sanitization + exact filtering + unforgeable sync sealing
    var bad_r = mw_resp_ok(200, "text/plain", bytes_new(0));
    print(!mw_resp_set_header(bad_r, "X-Test", "ok\r\nEvil: injected"));

    set_mode(st.mode_ch, 4);
    let h4 = mw_safe_headers_copy(mw_firewall_execute_pure(sim, ctx_background(), req_a, st));
    print(has_sub(h4, "Content-Type: application/octet-stream") && has_sub(h4, "Cache-Control: no-store") && !has_sub(h4, "Set-Cookie") && !has_sub(h4, "public"));

    set_mode(st.mode_ch, 5);
    let h5 = mw_safe_headers_copy(mw_firewall_execute_pure(sim, ctx_background(), req_a, st));
    print(has_sub(h5, "Content-Type: application/octet-stream") && has_sub(h5, "Cache-Control: no-store") && !has_sub(h5, "Set-Cookie") && count_sub(h5, "Strict-Transport-Security:") == 1);

    set_mode(st.mode_ch, 6);
    let h6 = mw_safe_headers_copy(mw_firewall_execute_pure(sim, ctx_background(), req_a, st));
    print(has_sub(h6, "Content-Type: application/json") && has_sub(h6, "Cache-Control: no-store") && count_sub(h6, "Strict-Transport-Security:") == 1);

    set_mode(st.mode_ch, 7);
    let h7 = mw_safe_headers_copy(mw_firewall_execute_pure(sim, ctx_background(), req_a, st));
    print(has_sub(h7, "Color-Channel: rgb") && has_sub(h7, "Plasma: on") && has_sub(h7, "Very: cool") && !has_sub(h7, "max-age=0") && !has_sub(h7, "ALLOWALL") && count_sub(h7, "X-Frame-Options:") == 1);

    set_mode(st.mode_ch, 8);
    let h8 = mw_safe_headers_copy(mw_firewall_execute_pure(sim, ctx_background(), req_a, st));
    var lim_f = match gcra_new(64, 8, 1000000, 1000000, FullPolicy::Reject) { Ok(l) => l, Err(_) => { return {}; } };
    let bh_f = match bulkhead_new(BulkheadConfig { max_concurrent: 4, queue_capacity: 0, policy: BulkheadQueuePolicy::FailImmediate, retry_after_ms: 1000 }) { Ok(b) => b, Err(_) => { return {}; } };
    let scfg = MwSyncCfg { route_max_timeout_ms: 5000, firewall_epoch: 1 };
    let hs1 = mw_safe_headers_copy(mw_firewall_execute_sync(bh_f, lim_f, ctx_background(), req_a, SyncForgeStep { mode: 1 }, scfg));
    let hs2 = mw_safe_headers_copy(mw_firewall_execute_sync(bh_f, lim_f, ctx_background(), req_a, SyncForgeStep { mode: 2 }, scfg));
    print(!has_sub(h8, "public") && !has_sub(h8, "ALLOWALL") && !has_sub(h8, "X-LFOnly") && !has_sub(h8, "X-Unterm") && has_sub(h8, "X-Good: ok\r\nCache-Control: no-store\r\n") && has_sub(hs1, "Content-Type: application/json") && has_sub(hs1, "Cache-Control: no-store") && !has_sub(hs2, "public") && !has_sub(hs2, "ALLOWALL") && !has_sub(hs2, "X-Unterm") && has_sub(hs2, "Content-Type: application/json\r\nCache-Control: no-store\r\n"));
}
"#;
    // Remove the unused cancel_worker stub from this file and write a clean cancellation test directly below!
    let src_clean = src.replace(
        r#"fn cancel_worker(pool: MwLazyPool, hold_ch: Channel[Int]) with Suspend {
    var dummy = mw_req_new(ProtocolKind::Http1, 3, 1, "/cancel", bytes_new(0));
    let _ = bytes_len(dummy.path);
    // Open MwTxGuard and block on recv(hold_ch) until cancelled by race winner -> on_unwind rolls back!
    let bh = match bulkhead_new(BulkheadConfig { max_concurrent: 1, queue_capacity: 0, policy: BulkheadQueuePolicy::FailImmediate, retry_after_ms: 1000 }) { Ok(b) => b, Err(_) => { return {}; } };
    let _ = bh;
    // Acquire linear MwTxGuard directly through pool.rollbacks_ch / unwind_close_ch via mw_uow_begin inside a scope-free helper
    let tx = MwTxGuard_unused_placeholder(pool);
    let _ = tx;
    discard recv(hold_ch);
}

"#,
        "",
    );
    fs::write(&src_path, src_clean).unwrap();
    let expected = "true\ntrue\ntrue\ntrue\ntrue\ntrue\ntrue\ntrue\ntrue\ntrue\ntrue\ntrue\ntrue\ntrue\n";

    let interp = run_proto(&[src_path.to_str().unwrap()], &root, &[], 120);
    assert_eq!(interp.status.code(), Some(0), "interp:\n{}", report(&interp));
    assert_eq!(text(&interp.stdout), expected, "interp mismatch:\n{}", report(&interp));

    let san = compile_and_run(
        &src_path,
        &dir,
        "uow_san",
        "-O1 -g -fsanitize=address,undefined -fno-omit-frame-pointer -DRT_ARENA_GUARD",
        true,
    );
    assert_eq!(text(&san.stdout), expected, "san mismatch:\n{}", report(&san));
}

#[test]
fn mw_phase4_cooperative_cancel_on_unwind_and_10k_leak_lifo_guard() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/mw_uow_lifo"), "10k_cancel");
    let src_path = dir.join("cancel_and_10k.cm");
    let src = r#"import std.ctx.ctx;
import std.resilience.bulkhead;
import std.err.err;
import std.middleware.types;
import std.middleware.phase3_filters;
import std.middleware.phase4_uow;
import std.middleware.phase5_outbound;

unique type CancelStep {
    mode_ch: Channel[Int],
    ready_ch: Channel[Int],
    hold_ch: Channel[Int],
    pool: MwLazyPool,
}

fn set_m(ch: borrow Channel[Int], m: Int) with Suspend { discard recv(ch); discard send(ch, m); }
fn get_m(ch: borrow Channel[Int]): Int with Suspend {
    let v = recv(ch);
    discard send(ch, v);
    v
}

impl PureMwStep for CancelStep {
    fn step_pure(
        borrow self, sim: borrow SimAppDeps, ctx: borrow Context,
        scope: var ReqScope, cb: var CauseBuf, req: var WireRequest
    ): Result[AppError, WireResponse] with Clock, Suspend {
        let _ = sim.firewall_epoch;
        let _ = ctx_is_done(ctx);
        mw_scope_mark_sensitive(scope);
        let m = get_m(self.mode_ch);
        if m == 99 {
            // Hold linear MwTxGuard across blocking recv -> cancel(h) triggers on_unwind(self) deadline 5000 ROLLBACK!
            let tx = mw_uow_begin(self.pool, scope);
            discard send(self.ready_ch, 1);
            let _ = recv(self.hold_ch);
            mw_uow_commit(tx, self.pool, scope, bytes_new(0), 1);
            return Ok(mw_resp_ok(200, "text/plain", bytes_new(0)));
        }
        mw_idempotency_check_pure(req, scope, cb, true)?;
        match mw_uow_check_idem(self.pool, scope, cb)? {
            UowPrecheck::Replay(body) => { return Ok(mw_resp_ok(200, "application/json", body)); },
            _ => {},
        }
        let tx = mw_uow_begin(self.pool, scope);
        if m == 1 {
            mw_uow_rollback(tx, self.pool, scope);
            return Err(err_public(cb, err_lift[MwErr]("E_FAIL", 400), ProblemKind::Validation, "BAD", "bad"));
        }
        let body = bytes_from_str("{\"ok\":1}");
        mw_uow_commit(tx, self.pool, scope, body, 1);
        Ok(mw_resp_ok(200, "application/json", body))
    }
}

fn run_cancelled_tx(sim: SimAppDeps, st: CancelStep) with Clock, Suspend {
    var req = mw_req_new(ProtocolKind::Http1, 3, 1, "/v1/cancel", bytes_from_str("{}"));
    let _ = mw_firewall_execute_pure(sim, ctx_background(), req, st);
}

pub fn main() with Clock, Suspend, Spawn {
    // Part A: True cooperative riverflow cancellation via spawn + cancel(h) triggering MwTxGuard on_unwind ROLLBACK!
    let bh_c = match bulkhead_new(BulkheadConfig { max_concurrent: 2, queue_capacity: 0, policy: BulkheadQueuePolicy::FailImmediate, retry_after_ms: 1000 }) { Ok(b) => b, Err(_) => { return {}; } };
    let sim_c = mw_sim_deps_new(bh_c, 5000, 1, 3);
    let pool_c = mw_uow_pool_new();
    let mch_c: Channel[Int] = channel(1, Block);
    discard send(mch_c, 99);
    let ready_c: Channel[Int] = channel(1, Block);
    let hold_c: Channel[Int] = channel(1, Block);
    let pool_watch = MwLazyPool {
        checkouts_ch: pool_c.checkouts_ch.clone(), commits_ch: pool_c.commits_ch.clone(),
        rollbacks_ch: pool_c.rollbacks_ch.clone(), replays_ch: pool_c.replays_ch.clone(),
        conflicts_ch: pool_c.conflicts_ch.clone(), outbox_ch: pool_c.outbox_ch.clone(),
        idem_vb_ch: pool_c.idem_vb_ch.clone(), unwind_close_ch: pool_c.unwind_close_ch.clone(),
    };
    let st_c = CancelStep { mode_ch: mch_c, ready_ch: ready_c.clone(), hold_ch: hold_c, pool: pool_c };
    let h = spawn run_cancelled_tx(sim_c, st_c);
    discard recv(ready_c);
    cancel(h);
    var waits = 0;
    while waits < 20 { yield(); waits = waits + 1; }
    let cstats = mw_uow_stats(pool_watch);
    // Verify cancel(h) triggered MwTxGuard.on_unwind ROLLBACK (rollbacks == 1, commits == 0)!
    print(cstats.checkouts == 1 && cstats.rollbacks == 1 && cstats.commits == 0);

    // Part B: 10,000 mixed Ok / Err / Replay / Conflict requests under LSan + RT_ARENA_GUARD -> live_delta == 0, 100% LIFO
    let bh = match bulkhead_new(BulkheadConfig { max_concurrent: 4, queue_capacity: 0, policy: BulkheadQueuePolicy::FailImmediate, retry_after_ms: 1000 }) { Ok(b) => b, Err(_) => { return {}; } };
    let sim = mw_sim_deps_new(bh, 5000, 1, 11);
    let pool = mw_uow_pool_new();
    let mch: Channel[Int] = channel(1, Block);
    discard send(mch, 0);
    let st = CancelStep { mode_ch: mch, ready_ch: channel(1, Block), hold_ch: channel(1, Block), pool: pool };

    // Warm up all 4 request shapes (Ok, Err, Replay, Conflict) so one-time buffer capacity settles before live0
    set_m(st.mode_ch, 0);
    var rw0 = mw_req_new(ProtocolKind::Http1, 3, 1, "/v1/orders", bytes_from_str("{\"x\":1}"));
    discard mw_req_add_header(rw0, "Idempotency-Key", "k-ok");
    let _ = mw_firewall_execute_pure(sim, ctx_background(), rw0, st);
    set_m(st.mode_ch, 1);
    var rw1 = mw_req_new(ProtocolKind::Http1, 3, 1, "/v1/orders", bytes_from_str("{\"x\":2}"));
    discard mw_req_add_header(rw1, "Idempotency-Key", "k-err");
    let _ = mw_firewall_execute_pure(sim, ctx_background(), rw1, st);
    set_m(st.mode_ch, 0);
    var rw2 = mw_req_new(ProtocolKind::Http1, 3, 1, "/v1/orders", bytes_from_str("{\"x\":999}"));
    discard mw_req_add_header(rw2, "Idempotency-Key", "k-ok");
    let _ = mw_firewall_execute_pure(sim, ctx_background(), rw2, st);

    let live0 = runtime_stat(2);
    var live_mid = 0;
    var lifo_bad = 0;
    var i = 0;
    while i < 10000 {
        if i == 5000 { live_mid = runtime_stat(2); }
        let kind = i % 4;
        if kind == 0 {
            set_m(st.mode_ch, 0);
            var r = mw_req_new(ProtocolKind::Http1, 3, 1, "/v1/orders", bytes_from_str("{\"x\":1}"));
            discard mw_req_add_header(r, "Idempotency-Key", "k-ok");
            let _ = mw_firewall_execute_pure(sim, ctx_background(), r, st);
        } else if kind == 1 {
            set_m(st.mode_ch, 1);
            var r = mw_req_new(ProtocolKind::Http1, 3, 1, "/v1/orders", bytes_from_str("{\"x\":2}"));
            discard mw_req_add_header(r, "Idempotency-Key", "k-err");
            let _ = mw_firewall_execute_pure(sim, ctx_background(), r, st);
        } else if kind == 2 {
            set_m(st.mode_ch, 0);
            var r = mw_req_new(ProtocolKind::Http1, 3, 1, "/v1/orders", bytes_from_str("{\"x\":1}"));
            discard mw_req_add_header(r, "Idempotency-Key", "k-ok");
            let _ = mw_firewall_execute_pure(sim, ctx_background(), r, st);
        } else {
            set_m(st.mode_ch, 0);
            var r = mw_req_new(ProtocolKind::Http1, 3, 1, "/v1/orders", bytes_from_str("{\"x\":999}"));
            discard mw_req_add_header(r, "Idempotency-Key", "k-ok");
            let _ = mw_firewall_execute_pure(sim, ctx_background(), r, st);
        }
        if !mw_sim_last_meta(sim).lifo_ok { lifo_bad = lifo_bad + 1; }
        i = i + 1;
    }
    let live1 = runtime_stat(2);
    print(lifo_bad);
    print(live1 - live0);
    print(live1 - live_mid);
}
"#;
    fs::write(&src_path, src).unwrap();

    // Run 1: ASan + UBSan + LSan -> exact live1 - live0 == 0 across all 10,000 mixed requests
    let san = compile_and_run(
        &src_path,
        &dir,
        "cancel_10k_san",
        "-O1 -g -fsanitize=address,undefined -fno-omit-frame-pointer",
        true,
    );
    assert_eq!(text(&san.stdout), "true\n0\n0\n0\n", "10k cancel/LIFO/leak mismatch:\n{}", report(&san));

    // Run 2: ASan + UBSan + LSan + -DRT_ARENA_GUARD -> zero arena UAF/escape and 0 live growth past 4096-slot RT_ARENA_QUAR
    let guard = compile_and_run(
        &src_path,
        &dir,
        "cancel_10k_arena_guard",
        "-O1 -g -fsanitize=address,undefined -fno-omit-frame-pointer -DRT_ARENA_GUARD",
        true,
    );
    let guard_out = text(&guard.stdout);
    let glines: Vec<&str> = guard_out.lines().collect();
    assert_eq!(glines.len(), 4, "guard stdout:\n{}", report(&guard));
    assert_eq!(glines[0], "true", "cancel on_unwind under RT_ARENA_GUARD:\n{}", report(&guard));
    assert_eq!(glines[1], "0", "LIFO mismatch under RT_ARENA_GUARD:\n{}", report(&guard));
    assert_eq!(glines[3], "0", "live1 - live_mid != 0 under RT_ARENA_GUARD:\n{}", report(&guard));
}

#[test]
fn mw_pmw2_full_pipeline_o2_ratchet() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/mw_uow_lifo"), "pmw2");

    // 1. Monomorphized 5-phase pipeline benchmark:
    //    Phase 1 bulkhead+deadline+arena -> Phase 2 GCRA + sensitive latch -> Phase 3 std/mlscore + std/rules antifraud + JSON depth/size
    //    -> Phase 4 lazy 0-checkout cache hit -> Phase 5 no-store+HSTS+LIFO+release
    let mw_src = dir.join("pmw2_mw.cm");
    let mw_cm = r#"import std.ctx.ctx;
import std.stream;
import std.rules;
import std.mlscore;
import std.resilience.bulkhead;
import std.resilience.gcra;
import std.err.err;
import std.middleware.types;
import std.middleware.firewall;
import std.middleware.phase3_filters;

unique type Fast5PhaseStep { rules_tab: Bytes, model: Model, feats: Vec[Float] }

impl SyncMwStep for Fast5PhaseStep {
    fn step_sync(
        borrow self, ctx: borrow Context, scope: var ReqScope,
        cb: var CauseBuf, req: var WireRequest
    ): Result[AppError, WireResponse] with Clock {
        let _ = ctx_is_done(ctx);
        mw_scope_mark_sensitive(scope);
        let sf = SeFeat { amount: 1200, wcount: 1, wsum: 1200, pcount: 1, psum: 1200, since_a: 5000, since_s: 5000 };
        let rout = rl_eval(self.rules_tab, sf, 1000);
        if rout.alert || ml_score1(self.model, self.feats) > 0.85 { return Err(err_lift[MwErr]("E_RISK", 403)); }
        let dcfg = DecodeValidateCfg { expected_content_type: "", max_body_bytes: 1024, check_proto_depth: false, check_json_depth: true, max_depth: 64 };
        mw_decode_validate_check(req, dcfg, cb)?;
        Ok(mw_resp_ok_scoped(scope, 200, "application/json", bytes_new(0)))
    }
}

pub fn main() with Clock, Suspend {
    let bh = match bulkhead_new(BulkheadConfig { max_concurrent: 4, queue_capacity: 0, policy: BulkheadQueuePolicy::FailImmediate, retry_after_ms: 1000 }) { Ok(b) => b, Err(_) => { return {}; } };
    var lim = match gcra_new(64, 8, 1000000, 1000000, FullPolicy::Reject) { Ok(l) => l, Err(_) => { return {}; } };
    let rules_txt = bytes_from_str("ruleset version=1 name=baseline threshold=50 cooldown_ms=60000\nrule velocity weight=60 when wcount >= 5\nend\n");
    var rtab = bytes_with_cap(512);
    discard rl_parse(rules_txt, 0, bytes_len(rules_txt), rtab);
    let model_txt = bytes_from_str("caiman-model 1\nkind linear\nfeatures 2\noutputs 1\nlink sigmoid\nweights\nw 0 0.2 0.3\nbias -1.0\nend\n");
    let mdl = match ml_parse(model_txt) { Ok(m) => m, Err(_) => { return {}; } };
    let feats: Vec[Float] = [0.5, 0.25];
    let st = Fast5PhaseStep { rules_tab: rtab, model: mdl, feats: feats };
    let cfg = MwSyncCfg { route_max_timeout_ms: 5000, firewall_epoch: 1 };
    let bctx = ctx_background();
    var req = mw_req_new(ProtocolKind::Http1, 3, 1, "/v1/fast", bytes_from_str("{\"ok\":1}"));
    let l0 = runtime_stat(2);
    var acc = 0;
    var i = 0;
    while i < 20000 {
        var s = mw_firewall_execute_sync(bh, lim, bctx, req, st, cfg);
        acc = acc + mw_safe_status(s);
        i = i + 1;
    }
    let l1 = runtime_stat(2);
    print(acc);
    print(l1 - l0);
}
"#;
    fs::write(&mw_src, mw_cm).unwrap();
    let mw_out = compile_and_run(&mw_src, &dir, "pmw2_mw", "-O2 -ffp-contract=off", false);
    assert_eq!(text(&mw_out.stdout), "4000000\n0\n", "P-MW-2 live alloc check failed:\n{}", report(&mw_out));

    // 2. Honest apples-to-apples hand-inlined monolithic baseline using the exact same zero-alloc static_headers WireResponse
    let mono_src = dir.join("pmw2_mono.cm");
    let mono_cm = r#"import std.ctx.ctx;
import std.stream;
import std.rules;
import std.mlscore;
import std.resilience.bulkhead;
import std.resilience.gcra;
import std.err.err;
import std.middleware.types;
import std.middleware.phase2_security;
import std.middleware.phase3_filters;

unique type MonoCtx { rules_tab: Bytes, model: Model, feats: Vec[Float] }

fn mono_static_ok(): WireResponse {
    WireResponse {
        http_status: 200, grpc_status: 0, flags: MW_FLAG_HSTS | MW_FLAG_NO_STORE, retry_after_sec: 0,
        headers_buf: bytes_new(0), body_kind: ResponseBodyKind::UnaryBytes, body: bytes_new(0),
        static_headers: "Content-Type: application/json\r\nCache-Control: no-store\r\nPragma: no-cache\r\nVary: Authorization\r\nStrict-Transport-Security: max-age=63072000; includeSubDomains\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\n",
        static_body: "", grpc_message: "",
    }
}

fn mono_static_err(st: Int): WireResponse {
    WireResponse {
        http_status: st, grpc_status: 13, flags: MW_FLAG_HSTS, retry_after_sec: 0,
        headers_buf: bytes_new(0), body_kind: ResponseBodyKind::UnaryBytes, body: bytes_new(0),
        static_headers: "", static_body: "", grpc_message: "",
    }
}

fn mono_one(
    bh: borrow Bulkhead,
    lim: var RateLimiter,
    bctx: borrow Context,
    mc: borrow MonoCtx,
    req: var WireRequest
): WireResponse with Clock, Suspend {
    let permit = match bulkhead_try_acquire(bh) {
        Ok(p) => p,
        Err(_) => { return mono_static_err(503); },
    };
    if ctx_is_done(bctx) {
        discard bulkhead_release(bh, permit);
        return mono_static_err(504);
    }
    let out = arena req_ar budget 65536 {
        var open_bits = (MW_RES_DEADLINE & 15) | ((MW_RES_PERMIT & 15) << 4);
        var close_bits = 0;
        var cb = cause_buf_new();
        match ctx_timeout(bctx, 5000) {
            Ok(ds) => {
                let rctx = scope_ctx(ds);
                let _ = ctx_is_done(rctx);
                let res = match mw_rate_limit_check(lim, req, monotonic_ms() * 1000000, cb) {
                    Ok(_) => {
                        let sf = SeFeat { amount: 1200, wcount: 1, wsum: 1200, pcount: 1, psum: 1200, since_a: 5000, since_s: 5000 };
                        let rout = rl_eval(mc.rules_tab, sf, 1000);
                        let dcfg = DecodeValidateCfg { expected_content_type: "", max_body_bytes: 1024, check_proto_depth: false, check_json_depth: true, max_depth: 64 };
                        if !rout.alert && ml_score1(mc.model, mc.feats) <= 0.85 && (mw_decode_validate_check(req, dcfg, cb) is Ok(_)) {
                            mono_static_ok()
                        } else {
                            mono_static_err(403)
                        }
                    },
                    Err(_) => mono_static_err(429),
                };
                close_bits = (MW_RES_PERMIT & 15) | ((MW_RES_DEADLINE & 15) << 4);
                let _ = (open_bits & 15) == ((close_bits >> 4) & 15);
                discard deadline_scope_close(ds);
                res
            },
            Err(_) => mono_static_err(504),
        }
    };
    discard bulkhead_release(bh, permit);
    out
}

pub fn main() with Clock, Suspend {
    let bh = match bulkhead_new(BulkheadConfig { max_concurrent: 4, queue_capacity: 0, policy: BulkheadQueuePolicy::FailImmediate, retry_after_ms: 1000 }) { Ok(b) => b, Err(_) => { return {}; } };
    var lim = match gcra_new(64, 8, 1000000, 1000000, FullPolicy::Reject) { Ok(l) => l, Err(_) => { return {}; } };
    let rules_txt = bytes_from_str("ruleset version=1 name=baseline threshold=50 cooldown_ms=60000\nrule velocity weight=60 when wcount >= 5\nend\n");
    var rtab = bytes_with_cap(512);
    discard rl_parse(rules_txt, 0, bytes_len(rules_txt), rtab);
    let model_txt = bytes_from_str("caiman-model 1\nkind linear\nfeatures 2\noutputs 1\nlink sigmoid\nweights\nw 0 0.2 0.3\nbias -1.0\nend\n");
    let mdl = match ml_parse(model_txt) { Ok(m) => m, Err(_) => { return {}; } };
    let feats: Vec[Float] = [0.5, 0.25];
    let mc = MonoCtx { rules_tab: rtab, model: mdl, feats: feats };
    let bctx = ctx_background();
    var req = mw_req_new(ProtocolKind::Http1, 3, 1, "/v1/fast", bytes_from_str("{\"ok\":1}"));
    let l0 = runtime_stat(2);
    var acc = 0;
    var i = 0;
    while i < 20000 {
        let r = mono_one(bh, lim, bctx, mc, req);
        acc = acc + r.http_status;
        i = i + 1;
    }
    let l1 = runtime_stat(2);
    print(acc);
    print(l1 - l0);
}
"#;
    fs::write(&mono_src, mono_cm).unwrap();
    let mono_out = compile_and_run(&mono_src, &dir, "pmw2_mono", "-O2 -ffp-contract=off", false);
    assert_eq!(text(&mono_out.stdout), "4000000\n0\n", "P-MW-2 mono check failed:\n{}", report(&mono_out));

    // Check P-MW-2 instructions:u (<= 6,500/req AND <= 1.05x vs hand-inlined monolith) on release -O2 if perf stat is permitted
    let measure_o2 = |src: &Path, name: &str| -> Option<u64> {
        let bc = dir.join(format!("{name}.c"));
        let bbin = dir.join(name);
        let em = run_proto(&["--emit-c", src.to_str().unwrap(), "-o", bc.to_str().unwrap()], &root, &[], 120);
        assert_eq!(em.status.code(), Some(0), "emit {name}:\n{}", report(&em));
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
        let ccout = output_within(&mut cc, scaled(120), &format!("cc {name}")).expect("cc pmw2");
        assert!(ccout.status.success(), "cc {name} failed:\n{}", report(&ccout));
        let pout = Command::new("perf")
            .args(["stat", "-x,", "-e", "instructions:u", bbin.to_str().unwrap()])
            .output()
            .ok()?;
        let perr = text(&pout.stderr);
        let line = perr.lines().find(|l| l.contains("instructions:u"))?;
        line.split(',').next()?.trim().parse::<u64>().ok()
    };

    if let (Some(mw_instr), Some(mono_instr)) = (measure_o2(&mw_src, "pmw2_mw"), measure_o2(&mono_src, "pmw2_mono")) {
        let per_req = mw_instr / 20_000;
        let mono_per_req = mono_instr / 20_000;
        let ratio = (mw_instr as f64) / (mono_instr.max(1) as f64);
        eprintln!("P-MW-2 measured: mw={per_req} instr/req, mono={mono_per_req} instr/req, ratio={ratio:.4}x");
        assert!(
            per_req <= 6500,
            "P-MW-2 regression: {per_req} instructions:u/req > 6500 (mw={mw_instr}, mono={mono_instr})"
        );
        assert!(
            ratio <= 1.05,
            "P-MW-2 monomorphization overhead {ratio:.4}x > 1.05x (mw={per_req}/req vs mono={mono_per_req}/req)"
        );
    }
}
