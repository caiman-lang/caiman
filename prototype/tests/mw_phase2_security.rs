//! Integration tests for `B-2511` (`MW-02` Phase 2 ReqScope security):
//! - Zero-alloc GCRA rate limiting (`429` / gRPC `8` + ceiling `Retry-After`)
//! - `std/auth` PASETO v4.local + hardened EdDSA JWT + `ReplayRing` + RFC 8705 mTLS thumbprint binding -> `401` (0 echoed token bytes)
//! - `std/authz` `opaque Capability` + 32-byte `tenant_digest` (`403` on policy/tenant mismatch)
//! - Fail-closed `CAIMAUD1` `AuditSink` (`503` / `UNAVAILABLE`, 0 Capabilities minted when closed or saturated)
//! - 30-day `--test-clock` forward/backward skew probes confirming dual-clock expiration safety on both `interp` and `C`.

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

// RFC 8032 Test Vector 1 Ed25519 public key + real OpenSSL-signed EdDSA JWTs (aligned to --test-clock seed 0 wall0 = 1716658607535 ms).
const ED25519_PUB_HEX: &str = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
const JWT_ALICE_T1: &str = "eyJhbGciOiJFZERTQSIsInR5cCI6IkpXVCJ9.eyJpc3MiOiJodHRwczovL2lkcC5iYW5rLmV4YW1wbGUiLCJhdWQiOiJjYWltYW4tYXV0aHoiLCJzdWIiOiJhbGljZUBiYW5rLmV4YW1wbGUiLCJ0ZW5hbnRfaWQiOiJ0ZW5hbnQtYSIsInNjb3BlIjoiYmFuazpyZWFkIGJhbms6d3JpdGUiLCJqdGkiOiJqdGktYWxpY2UtMDAxIiwiaWF0IjoxNzE2NjU4NjAwLCJleHAiOjE3MTY2NjIyMDd9.UJxx9SEW7IUZ3pahmoevrC6WdpHMQfW5LCrAmfJIeg7zwMIIDjOPiyFWig37HykqKjrOceX1ARNGzPOYDjS3Bw";
const JWT_CAROL_T2: &str = "eyJhbGciOiJFZERTQSIsInR5cCI6IkpXVCJ9.eyJpc3MiOiJodHRwczovL2lkcC5iYW5rLmV4YW1wbGUiLCJhdWQiOiJjYWltYW4tYXV0aHoiLCJzdWIiOiJjYXJvbEBiYW5rLmV4YW1wbGUiLCJ0ZW5hbnRfaWQiOiJ0ZW5hbnQtYiIsInNjb3BlIjoiYmFuazpyZWFkIiwianRpIjoianRpLWNhcm9sLTAwMSIsImlhdCI6MTcxNjY1ODYwMCwiZXhwIjoxNzE2NjYyMjA3fQ.iym7TznmBP8_ti6mBD04MQQnzz1NUsAX8GMYRqHAyYSyInPv1R542oYF4S1DkwK-gu7f5v6qFY4cZKBEOOrSBA";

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

fn compile_and_run_san(src: &Path, _dir: &Path, tag: &str, test_clock: bool) -> Output {
    let root = repo();
    let mut args = vec!["--run-c"];
    if test_clock {
        args.push("--test-clock");
    }
    args.push(src.to_str().unwrap());
    let run_out = run_proto(&args, &root, &[("CAIMAN_CFLAGS", SAN_CFLAGS)], 180);
    assert_eq!(run_out.status.code(), Some(0), "run {tag}:\n{}", report(&run_out));
    assert_no_san(&run_out, tag);
    run_out
}

#[test]
fn mw_phase2_gcra_0alloc_and_30day_clock_skew_dual_engine() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/mw_phase2_security"), "skew");
    let src_path = dir.join("gcra_and_skew.cm");
    let src = r#"import std.ctx.ctx;
import std.resilience.bulkhead;
import std.resilience.gcra;
import std.authz.authz;
import std.err.err;
import std.middleware.types;
import std.middleware.phase2_security;
import std.middleware.phase5_outbound;

fn mk32(seed: Int): Bytes {
    var b = bytes_new(32);
    var i = 0;
    while i < 32 { bytes_put_be(b, i, 1, (seed * 19 + i * 7 + 3) & 255); i = i + 1; }
    b
}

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

unique type Phase2PureStep {
    stores: AuthzStores,
    sa: Bytes,
    ta: Bytes,
    sp: Bytes,
    exp_wall: Int,
    audit_seq: Int,
    target_dig: Bytes,
}

impl PureMwStep for Phase2PureStep {
    fn step_pure(
        borrow self, sim: borrow SimAppDeps, ctx: borrow Context,
        scope: var ReqScope, cb: var CauseBuf, req: var WireRequest
    ): Result[AppError, WireResponse] with Clock, Suspend {
        let _ = sim.firewall_epoch;
        let _ = ctx_is_done(ctx);
        let _ = bytes_len(req.body);
        let inp = PureAuthzInput {
            sub_raw: "subj:alice-01", tenant_id: "tenant-a", workload_uri: "spiffe://prod/pay",
            sub_digest: bytes_slice_copy(self.sa, 0, 32), tenant_digest: bytes_slice_copy(self.ta, 0, 32),
            workload_digest: bytes_slice_copy(self.sp, 0, 32), target_digest: bytes_slice_copy(self.target_dig, 0, 32),
            req_spiffe_digest: bytes_slice_copy(self.sp, 0, 32), token_exp_wall_ms: self.exp_wall,
            perm_bit: 1, audit_seq: self.audit_seq,
        };
        let rq = AuthzRequest { target_tenant: "tenant-a", target_resource_id: 42, env: EnvStage::Prod, required_clearance: 1, expected_spiffe_uri: "", ticket_id: 0 };
        let cap = mw_authz_pure_check(self.stores, inp, rq, scope, cb)?;
        let _ = authz_cap_perm(cap);
        Ok(mw_resp_ok(200, "application/json", bytes_from_str("{\"ok\":true}")))
    }
}

fn bytes_slice_copy(src: borrow Bytes, off: Int, n: Int): Bytes {
    var out = bytes_with_cap(n);
    bytes_push_copy(out, src, off, n);
    out
}

pub fn main() with Clock, Suspend {
    // 1. GCRA burst 1 (allows 2 requests at t0, rejects 3rd) -> 429 + ceiling Retry-After + 0 steady-state live allocs
    var lim = match gcra_new(64, 32, 1, 1, FullPolicy::Reject) { Ok(l) => l, Err(_) => { return {}; } };
    var req = mw_req_new(ProtocolKind::Http1, 3, 1, "/v1/pay", bytes_new(0));
    mw_req_set_peer_cert(req, mk32(9));
    var cb = cause_buf_new();
    let t0 = 10000000000;
    let r1 = mw_rate_limit_check(lim, req, t0, cb);
    let r2 = mw_rate_limit_check(lim, req, t0, cb);
    let r3 = mw_rate_limit_check(lim, req, t0, cb);
    print(r1 is Ok(_));
    print(r2 is Ok(_));
    match r3 {
        Err(e) => {
            print(err_kind(e) is ProblemKind::RateLimited);
            print(err_retry_after(e) >= 1000);
        },
        Ok(_) => { print(false); print(false); },
    }
    // 500 steady-state GCRA checks -> 0 live alloc growth
    let l0 = runtime_stat(2);
    var i = 0;
    while i < 500 {
        discard mw_rate_limit_check(lim, req, t0 + (i + 5) * 1000000000, cb);
        i = i + 1;
    }
    let l1 = runtime_stat(2);
    print(l1 - l0);

    // 1b. Variable-length path ("/v1/secret", len 10) with empty peer_cert_sha256 works on both key_width=8 and key_width=32 limiters (never 503 InvalidConfig)
    var lim8 = match gcra_new(64, 8, 1, 1, FullPolicy::Reject) { Ok(l) => l, Err(_) => { return {}; } };
    var req_vlen = mw_req_new(ProtocolKind::Http1, 1, 1, "/v1/secret", bytes_new(0));
    let v8_ok1 = mw_rate_limit_check(lim8, req_vlen, t0, cb) is Ok(_);
    let v8_ok2 = mw_rate_limit_check(lim8, req_vlen, t0, cb) is Ok(_);
    let v8_429 = match mw_rate_limit_check(lim8, req_vlen, t0, cb) { Err(e) => err_kind(e) is ProblemKind::RateLimited, Ok(_) => false };
    let v32_ok = mw_rate_limit_check(lim, req_vlen, t0 + 600000000000, cb) is Ok(_);
    print(v8_ok1 && v8_ok2 && v8_429 && v32_ok);

    // 2. Dual-clock 30-day forward & backward skew probes via --test-clock + test_clock_advance
    let bh = match bulkhead_new(BulkheadConfig { max_concurrent: 4, queue_capacity: 0, policy: BulkheadQueuePolicy::FailImmediate, retry_after_ms: 1000 }) { Ok(b) => b, Err(_) => { return {}; } };
    let sim = mw_sim_deps_new(bh, 5000, 1, 1);
    let sa = mk32(1); let ta = mk32(2); let tb = mk32(3); let sp = mk32(4);
    var pol = match authz_pure_policy_new(1) { Ok(p) => p, Err(_) => { return {}; } };
    var reg = match authz_pure_registry_new(1) { Ok(r) => r, Err(_) => { return {}; } };
    discard authz_pure_registry_upsert(reg, sa, ta, sp, 1, 5);
    discard authz_pure_policy_allow_bit(pol, 0, 1);
    let rule = AbacRule { perm_bit: 1, require_same_tenant: true, allow_cross_tenant: false, min_clearance: 1, prod_only: true, require_spiffe_match: false, expected_spiffe_uri: "", require_sod_approval: false, ttl_ms: 60000 };
    discard authz_pure_policy_set_rule(pol, rule, sp);
    let stores = mw_authz_stores_new(pol, reg);
    let exp_w = wall_clock_ms() + 10000;

    // 2a. Valid at t0 -> 200 + Cache-Control: no-store
    let st_ok = Phase2PureStep { stores: stores, sa: bytes_slice_copy(sa, 0, 32), ta: bytes_slice_copy(ta, 0, 32), sp: bytes_slice_copy(sp, 0, 32), exp_wall: exp_w, audit_seq: 1, target_dig: bytes_slice_copy(ta, 0, 32) };
    let ok_resp = mw_firewall_execute_pure(sim, ctx_background(), req, st_ok);
    print(mw_safe_http_status(ok_resp));
    print(has_sub(mw_safe_headers_copy(ok_resp), "Cache-Control: no-store"));

    // 2b. Tenant mismatch -> 403
    let Phase2PureStep { stores, sa, ta, sp, exp_wall, audit_seq, target_dig } = st_ok;
    let _ = exp_wall; let _ = audit_seq; let _ = target_dig;
    let st_t = Phase2PureStep { stores: stores, sa: bytes_slice_copy(sa, 0, 32), ta: bytes_slice_copy(ta, 0, 32), sp: bytes_slice_copy(sp, 0, 32), exp_wall: exp_w, audit_seq: 1, target_dig: bytes_slice_copy(tb, 0, 32) };
    let r_t = mw_firewall_execute_pure(sim, ctx_background(), req, st_t);
    print(mw_safe_http_status(r_t));

    // 2c. AuditSink saturated (audit_seq = 0) -> fail-closed 503 UNAVAILABLE
    let Phase2PureStep { stores, sa, ta, sp, exp_wall, audit_seq, target_dig } = st_t;
    let _ = exp_wall; let _ = audit_seq; let _ = target_dig;
    let st_a = Phase2PureStep { stores: stores, sa: bytes_slice_copy(sa, 0, 32), ta: bytes_slice_copy(ta, 0, 32), sp: bytes_slice_copy(sp, 0, 32), exp_wall: exp_w, audit_seq: 0, target_dig: bytes_slice_copy(ta, 0, 32) };
    let r_a = mw_firewall_execute_pure(sim, ctx_background(), req, st_a);
    print(mw_safe_http_status(r_a));
    print(mw_safe_grpc_status(r_a));

    // 2d. Advance test clock +30 days (2,592,000,000 ms) -> 401 Expired + GCRA stays valid across +30d jump
    let pr_before = match authz_pure_proof_bind(st_a.stores.reg, "subj:alice-01", "tenant-a", "spiffe://prod/pay", sa, ta, sp, exp_w) { Ok(p) => p, Err(_) => { return {}; } };
    test_clock_advance(2592000000);
    let r_fwd = mw_firewall_execute_pure(sim, ctx_background(), req, st_a);
    print(mw_safe_http_status(r_fwd));
    let rq2 = AuthzRequest { target_tenant: "tenant-a", target_resource_id: 42, env: EnvStage::Prod, required_clearance: 1, expected_spiffe_uri: "", ticket_id: 0 };
    print(authz_pure_eval(st_a.stores.policy, st_a.stores.reg, pr_before, 1, rq2, ta, sp, 2) is Err(Expired));

    // 2e. 30-day backward wall-clock skew safety:
    // (i) token whose exp is 30d behind wall clock is rejected (Expired);
    // (ii) token whose exp is 30d ahead of wall clock (simulating -30d NTP wall jump) still expires on monotonic TTL (60s)!
    let past_30d = wall_clock_ms() - 2592000000;
    let far_30d = wall_clock_ms() + 2592000000;
    let past_rej = authz_pure_proof_bind(st_a.stores.reg, "subj:alice-01", "tenant-a", "spiffe://prod/pay", sa, ta, sp, past_30d) is Err(Expired);
    let pr_far = match authz_pure_proof_bind(st_a.stores.reg, "subj:alice-01", "tenant-a", "spiffe://prod/pay", sa, ta, sp, far_30d) { Ok(p) => p, Err(_) => { return {}; } };
    let cap_far = match authz_pure_eval(st_a.stores.policy, st_a.stores.reg, pr_far, 1, rq2, ta, sp, 3) { Ok(c) => c, Err(_) => { return {}; } };
    test_clock_advance(61000);
    let mono_exp = authz_pure_require_bit(cap_far, 1, ta, 42, EnvStage::Prod, st_a.stores.policy, st_a.stores.reg) is Err(Expired);
    let gcra_30d = mw_rate_limit_check(lim, req, t0 + 2592000000000000, cb) is Ok(_);
    print(past_rej && mono_exp && gcra_30d);
}
"#;
    fs::write(&src_path, src).unwrap();
    let expected = "true\ntrue\ntrue\ntrue\n0\ntrue\n200\ntrue\n403\n503\n14\n401\ntrue\ntrue\n";

    // Engine 1: Interpreter with --test-clock
    let interp = run_proto(&["--test-clock", src_path.to_str().unwrap()], &root, &[], 120);
    assert_eq!(interp.status.code(), Some(0), "interp:\n{}", report(&interp));
    assert_eq!(text(&interp.stdout), expected, "interp mismatch:\n{}", report(&interp));

    // Engine 2: C with ASan+UBSan+LSan and --test-clock
    let san = compile_and_run_san(&src_path, &dir, "gcra_skew_san", true);
    assert_eq!(text(&san.stdout), expected, "C san mismatch:\n{}", report(&san));
}

#[test]
fn mw_phase2_live_jwt_replay_mtls_and_fail_closed_auditsink() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/mw_phase2_security"), "live_auth");
    let audit_dir = dir.join("audit_logs");
    fs::create_dir_all(&audit_dir).unwrap();
    let audit_dir_str = audit_dir.to_str().unwrap();

    let src = format!(
        r#"import std.acl;
import std.crypto.crypto;
import std.auth.auth;
import std.authz.authz;
import std.ctx.ctx;
import std.apm.apm;
import std.resilience.bulkhead;
import std.err.err;
import std.middleware.types;
import std.middleware.firewall;
import std.middleware.phase2_security;
import std.middleware.phase5_outbound;

enum BankPerm {{ Read, Write }}
impl Permission for BankPerm {{
    fn bit(self): Int {{ match self {{ BankPerm::Read => 1, BankPerm::Write => 2 }} }}
}}
enum BankRole {{ Analyst }}
impl Role for BankRole {{
    fn bit(self): Int {{ match self {{ BankRole::Analyst => 0 }} }}
}}

fn hex_nib(c: Int): Int {{
    if c >= 48 && c <= 57 {{ c - 48 }}
    else if c >= 97 && c <= 102 {{ c - 87 }}
    else if c >= 65 && c <= 70 {{ c - 55 }}
    else {{ 0 }}
}}

fn from_hex(s: Str): Bytes {{
    let b = bytes_from_str(s);
    let n = bytes_len(b);
    var out = bytes_with_cap(n / 2);
    var i = 0;
    while i + 1 < n {{
        bytes_push_be(out, 1, hex_nib(widen(bytes_get(b, i))) * 16 + hex_nib(widen(bytes_get(b, i + 1))));
        i = i + 2;
    }}
    out
}}

fn fill32(v: Int): Bytes {{
    var b = bytes_new(32);
    var i = 0;
    while i < 32 {{ bytes_put_be(b, i, 1, (v + i) & 255); i = i + 1; }}
    b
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

unique type AuthnFwStep {{
    env: AuthnKeyEnv,
    replay_ch: Channel[ReplayRing],
}}

impl MwStep for AuthnFwStep {{
    fn step(
        borrow self, app: borrow AppEdgeDeps, ctx: borrow Context,
        scope: var ReqScope, cb: var CauseBuf, req: var WireRequest
    ): Result[AppError, WireResponse] with Net, Disk, Clock, Rand, Suspend,
        Foreign[ApmClock], Foreign[Crypto], Foreign[CryptoExt], Foreign[Auth]
    {{
        let _ = app.firewall_epoch;
        let _ = ctx_is_done(ctx);
        var ring = recv(self.replay_ch);
        let res = mw_authn_verify_key(self.env, ring, req, scope, cb);
        discard send(self.replay_ch, ring);
        match res {{
            Ok(p) => {{
                let _ = principal_tenant(p);
                Ok(mw_resp_ok(200, "application/json", bytes_from_str("{{\"authn\":true}}")))
            }},
            Err(e) => Err(e),
        }}
    }}
}}

unique type PasetoLocalFwStep {{
    env: PasetoLocalEnv,
    replay_ch: Channel[ReplayRing],
}}

impl MwStep for PasetoLocalFwStep {{
    fn step(
        borrow self, app: borrow AppEdgeDeps, ctx: borrow Context,
        scope: var ReqScope, cb: var CauseBuf, req: var WireRequest
    ): Result[AppError, WireResponse] with Net, Disk, Clock, Rand, Suspend,
        Foreign[ApmClock], Foreign[Crypto], Foreign[CryptoExt], Foreign[Auth]
    {{
        let _ = app.firewall_epoch;
        let _ = ctx_is_done(ctx);
        var raw_k = bytes_new(32);
        var ki = 0;
        while ki < 32 {{ bytes_put_be(raw_k, ki, 1, 112 + ki); ki = ki + 1; }}
        var ring = recv(self.replay_ch);
        let res = match paseto_local_key_from_bytes(raw_k) {{
            Ok(lk) => {{
                let out = mw_authn_paseto_local(self.env, lk, ring, req, scope, cb);
                discard lk.close();
                out
            }},
            Err(_) => Err(err_lift[MwErr]("E_KEY", 500)),
        }};
        discard send(self.replay_ch, ring);
        match res {{
            Ok(p) => {{
                let _ = principal_tenant(p);
                let sens_s = if mw_scope_is_sensitive(scope) {{ "true" }} else {{ "false" }};
                Ok(mw_resp_ok(200, "application/json", bytes_from_str("{{\"sens\":" + sens_s + "}}")))
            }},
            Err(e) => Err(e),
        }}
    }}
}}

pub fn main() with Net, Disk, Clock, Rand, Suspend, Spawn,
    Foreign[ApmClock], Foreign[Crypto], Foreign[CryptoExt], Foreign[Auth]
{{
    let pub_key = match verify_key_ed25519(from_hex("{ED25519_PUB_HEX}")) {{ Ok(k) => k, Err(_) => {{ return {{}}; }} }};
    let pol_v = match verify_policy_default("https://idp.bank.example", "caiman-authz", 60) {{ Ok(p) => p, Err(_) => {{ return {{}}; }} }};
    let cfg_plain = AuthnConfig {{ expected_kid: "", expected_cert_sha256_hex: "", require_mtls_thumbprint: false, implicit_assertion: bytes_new(0) }};
    let aenv = mw_authn_key_env_new(pub_key, pol_v, cfg_plain);
    let rch: Channel[ReplayRing] = channel(1, Block);
    let ring0 = match replay_ring_new(64) {{ Ok(r) => r, Err(_) => {{ return {{}}; }} }};
    discard send(rch, ring0);
    let astep = AuthnFwStep {{ env: aenv, replay_ch: rch }};

    let bh = match bulkhead_new(BulkheadConfig {{ max_concurrent: 4, queue_capacity: 0, policy: BulkheadQueuePolicy::FailImmediate, retry_after_ms: 1000 }}) {{ Ok(b) => b, Err(_) => {{ return {{}}; }} }};
    let app = mw_edge_deps_new(bh, apm_recorder_new(16), 5000, 1);

    // 1. Valid EdDSA JWT through firewall -> 200 + Cache-Control: no-store
    var req_ok = mw_req_new(ProtocolKind::Http1, 1, 1, "/v1/accounts", bytes_new(0));
    discard mw_req_add_header(req_ok, "Authorization", "Bearer {JWT_ALICE_T1}");
    let r_ok = mw_firewall_execute(app, ctx_background(), req_ok, astep);
    print(mw_safe_http_status(r_ok) == 200 && has_sub(mw_safe_headers_copy(r_ok), "Cache-Control: no-store"));

    // 2. Replayed EdDSA JWT -> 401 with 0 echoed token bytes
    let r_rep = mw_firewall_execute(app, ctx_background(), req_ok, astep);
    print(mw_safe_http_status(r_rep) == 401 && !has_sub(mw_safe_body_copy(r_rep), "UJxx9SEW"));

    // 3. Invalid bearer carrying CANARY_RAW_SECRET_TOKEN -> 401 with 0 canary bytes in wire & obs
    var req_bad = mw_req_new(ProtocolKind::Http1, 1, 1, "/v1/accounts", bytes_new(0));
    discard mw_req_add_header(req_bad, "Authorization", "Bearer CANARY_RAW_SECRET_TOKEN");
    let r_bad = mw_firewall_execute(app, ctx_background(), req_bad, astep);
    print(mw_safe_http_status(r_bad) == 401 && !has_sub(mw_safe_body_copy(r_bad), "CANARY_") && !has_sub(mw_edge_last_obs(app), "CANARY_"));

    // 4. RFC 8705 mTLS thumbprint mismatch -> 401; matching thumbprint -> 200 + Cache-Control: no-store
    let pub2 = match verify_key_ed25519(from_hex("{ED25519_PUB_HEX}")) {{ Ok(k) => k, Err(_) => {{ return {{}}; }} }};
    let pol2 = match verify_policy_default("https://idp.bank.example", "caiman-authz", 60) {{ Ok(p) => p, Err(_) => {{ return {{}}; }} }};
    let cfg_mtls = AuthnConfig {{
        expected_kid: "",
        expected_cert_sha256_hex: "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
        require_mtls_thumbprint: true,
        implicit_assertion: bytes_new(0),
    }};
    let rch2: Channel[ReplayRing] = channel(1, Block);
    let ring2 = match replay_ring_new(64) {{ Ok(r) => r, Err(_) => {{ return {{}}; }} }};
    discard send(rch2, ring2);
    let mstep = AuthnFwStep {{ env: mw_authn_key_env_new(pub2, pol2, cfg_mtls), replay_ch: rch2 }};
    var req_carol = mw_req_new(ProtocolKind::Http1, 1, 1, "/v1/accounts", bytes_new(0));
    discard mw_req_add_header(req_carol, "Authorization", "Bearer {JWT_CAROL_T2}");
    mw_req_set_peer_cert(req_carol, fill32(99));
    let r_mtls_bad = mw_firewall_execute(app, ctx_background(), req_carol, mstep);
    mw_req_set_peer_cert(req_carol, fill32(0));
    let r_mtls_ok = mw_firewall_execute(app, ctx_background(), req_carol, mstep);
    print(mw_safe_http_status(r_mtls_bad) == 401 && mw_safe_http_status(r_mtls_ok) == 200 && has_sub(mw_safe_headers_copy(r_mtls_ok), "Cache-Control: no-store"));

    // 4b. Live mw_authn_paseto_local (valid v4.local -> 200 + touched_sensitive + no-store; replay/tampered -> 401 + 0 echoed token bytes)
    let pol_loc = match verify_policy_default("https://idp.example", "api.caiman", 60) {{ Ok(p) => p, Err(_) => {{ return {{}}; }} }};
    let cfg_loc = AuthnConfig {{ expected_kid: "", expected_cert_sha256_hex: "", require_mtls_thumbprint: false, implicit_assertion: bytes_from_str("ctx-v1") }};
    let rch_loc: Channel[ReplayRing] = channel(1, Block);
    let ring_loc = match replay_ring_new(64) {{ Ok(r) => r, Err(_) => {{ return {{}}; }} }};
    discard send(rch_loc, ring_loc);
    let lstep = PasetoLocalFwStep {{ env: mw_paseto_local_env_new(pol_loc, cfg_loc), replay_ch: rch_loc }};
    let tok_local = "v4.local.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQArOuOm0YRaTIY-9gYIE4Gc6Cn8cehwFx6kYAVBa8ggtefKMbEpb3Y9M8ncDcYpNGsyBpH7Gpr4rJGFIZQQueDbNP6y2UVOot4JC7G5bSciUs0XwBZB4IZbOm0fPW7lcGdwuW-DQ4U6dllmKw9V6TNRWT5HK-H8BxxUcwTkPrdhGPBuHGGS-_9nqLzP4P45sr3SdUfn89EWowpk-M4i0F94l1509CIg0xDqlrhU2cPZlXvjS1Xlo2b7xluZMHhX4YB1LvPH-v3Eu4qQuS4Oebnaka.eyJraWQiOiJrMSJ9";
    let tok_tampered = "v4.local.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQArOuOm0YRaTIY-9gYIE4Gc6Cn8cehwFx6kYAVBa8ggtefKMbEpb3Y9M8ncDcYpNGsyBpH7Gpr4rJGFIZQQueDbNP6y2UVOot4JC7G5bSciUs0XwBZB4IZbOm0fPW7lcGdwuW-DQ4U6dllmKw9V6TNRWT5HK-H8BxxUcwTkPrdhGPBuHGGS-_9nqLzP4P45sr3SdUfn89EWowpk-M4i0F94l1509CIg0xDqlrhU2cPZlXvjS1Xlo2b7xluZMHhX4YB1LvPH-v3Eu4qQuS4Oebnakb.eyJraWQiOiJrMSJ9";
    var req_loc = mw_req_new(ProtocolKind::Http1, 1, 1, "/v1/local", bytes_new(0));
    discard mw_req_add_header(req_loc, "Authorization", "Bearer " + tok_local);
    let r_loc_ok = mw_firewall_execute(app, ctx_background(), req_loc, lstep);
    let r_loc_rep = mw_firewall_execute(app, ctx_background(), req_loc, lstep);
    var req_ltamp = mw_req_new(ProtocolKind::Http1, 1, 1, "/v1/local", bytes_new(0));
    discard mw_req_add_header(req_ltamp, "Authorization", "Bearer " + tok_tampered);
    let r_loc_tamp = mw_firewall_execute(app, ctx_background(), req_ltamp, lstep);
    print(mw_safe_http_status(r_loc_ok) == 200 && has_sub(mw_safe_body_copy(r_loc_ok), "\"sens\":true") && has_sub(mw_safe_headers_copy(r_loc_ok), "Cache-Control: no-store"));
    print(mw_safe_http_status(r_loc_rep) == 401 && !has_sub(mw_safe_body_copy(r_loc_rep), "ArOuOm0Y") && mw_safe_http_status(r_loc_tamp) == 401 && !has_sub(mw_safe_body_copy(r_loc_tamp), "ArOuOm0Y"));

    // 5. Live std/authz PolicyStore + SubjectRegistry + CAIMAUD1 AuditSink (200 ok, 403 wrong tenant, 503 fail-closed audit)
    var pep_raw = fill32(77);
    let pepper = match paseto_local_key_from_bytes(pep_raw) {{ Ok(k) => k, Err(_) => {{ return {{}}; }} }};
    let pub3 = match verify_key_ed25519(from_hex("{ED25519_PUB_HEX}")) {{ Ok(k) => k, Err(_) => {{ discard pepper.close(); return {{}}; }} }};
    let pol3 = match verify_policy_default("https://idp.bank.example", "caiman-authz", 60) {{ Ok(p) => p, Err(_) => {{ discard pepper.close(); return {{}}; }} }};
    var ring3 = match replay_ring_new(64) {{ Ok(r) => r, Err(_) => {{ discard pepper.close(); return {{}}; }} }};
    let p_alice = match jwt_verify_token("{JWT_ALICE_T1}", pub3, pol3, ring3) {{
        Ok(vt) => principal_from_token(vt),
        Err(_) => {{ discard pepper.close(); return {{}}; }},
    }};
    let alice_h = match principal_sub_hmac(p_alice, pepper) {{ Ok(h) => h, Err(_) => {{ discard pepper.close(); return {{}}; }} }};
    var az_pol = match authz_policy_new(1) {{ Ok(p) => p, Err(_) => {{ discard pepper.close(); return {{}}; }} }};
    discard authz_policy_allow(az_pol, BankRole::Analyst, BankPerm::Read);
    let r1 = AbacRule {{ perm_bit: 1, require_same_tenant: true, allow_cross_tenant: false, min_clearance: 1, prod_only: true, require_spiffe_match: false, expected_spiffe_uri: "", require_sod_approval: false, ttl_ms: 60000 }};
    discard authz_policy_set_rule(az_pol, r1);
    var az_reg = match authz_registry_new(1) {{ Ok(r) => r, Err(_) => {{ discard pepper.close(); return {{}}; }} }};
    discard authz_registry_upsert(az_reg, alice_h, "tenant-a", "", 1, 5);
    let stores = mw_authz_stores_new(az_pol, az_reg);
    let sink = match authz_audit_spawn("{audit_dir_str}", 65536) {{ Ok(s) => s, Err(_) => {{ discard pepper.close(); return {{}}; }} }};
    var cb = cause_buf_new();
    let pr_ok = match mw_authz_bind_proof(stores.reg, p_alice, pepper, sink, "", cb) {{
        Ok(pr) => pr,
        Err(_) => {{ discard authz_audit_close(sink); discard pepper.close(); return {{}}; }},
    }};
    let az_ok = AuthzStepConfig {{
        workload_uri: "",
        az_req: AuthzRequest {{ target_tenant: "tenant-a", target_resource_id: 10, env: EnvStage::Prod, required_clearance: 1, expected_spiffe_uri: "", ticket_id: 0 }},
        deadline_ms: 5000,
    }};
    print(mw_authz_authorize(stores, pr_ok, sink, az_ok, BankPerm::Read, cb) is Ok(_));
    let az_bad = AuthzStepConfig {{
        workload_uri: "",
        az_req: AuthzRequest {{ target_tenant: "tenant-b", target_resource_id: 10, env: EnvStage::Prod, required_clearance: 1, expected_spiffe_uri: "", ticket_id: 0 }},
        deadline_ms: 5000,
    }};
    match mw_authz_authorize(stores, pr_ok, sink, az_bad, BankPerm::Read, cb) {{
        Err(e) => {{ print(err_kind(e) is ProblemKind::Forbidden); }},
        Ok(_) => {{ print(false); }},
    }}
    // Fail-closed AuditSink: past deadline (0 ms) -> 503 Unavailable, 0 Capabilities minted
    let az_dl = AuthzStepConfig {{
        workload_uri: "",
        az_req: AuthzRequest {{ target_tenant: "tenant-a", target_resource_id: 10, env: EnvStage::Prod, required_clearance: 1, expected_spiffe_uri: "", ticket_id: 0 }},
        deadline_ms: 0,
    }};
    match mw_authz_authorize(stores, pr_ok, sink, az_dl, BankPerm::Read, cb) {{
        Err(e) => {{ print(err_kind(e) is ProblemKind::Unavailable); }},
        Ok(_) => {{ print(false); }},
    }}
    discard authz_audit_close(sink);
    discard pepper.close();
    // 6. Expired PASETO v4.local after test_clock_advance past exp (year 2096) -> 401 + 0 echoed token bytes
    test_clock_advance(2300000000000);
    let rch_loc2: Channel[ReplayRing] = channel(1, Block);
    let ring_loc2 = match replay_ring_new(64) {{ Ok(r) => r, Err(_) => {{ return {{}}; }} }};
    discard send(rch_loc2, ring_loc2);
    let pol_loc2 = match verify_policy_default("https://idp.example", "api.caiman", 60) {{ Ok(p) => p, Err(_) => {{ return {{}}; }} }};
    let cfg_loc2 = AuthnConfig {{ expected_kid: "", expected_cert_sha256_hex: "", require_mtls_thumbprint: false, implicit_assertion: bytes_from_str("ctx-v1") }};
    let lstep2 = PasetoLocalFwStep {{ env: mw_paseto_local_env_new(pol_loc2, cfg_loc2), replay_ch: rch_loc2 }};
    let r_loc_exp = mw_firewall_execute(app, ctx_background(), req_loc, lstep2);
    print(mw_safe_http_status(r_loc_exp) == 401 && !has_sub(mw_safe_body_copy(r_loc_exp), "ArOuOm0Y"));
    print("LIVE_OK");
}}
"#
    );
    let src_path = dir.join("live_phase2.cm");
    fs::write(&src_path, src).unwrap();

    let out = compile_and_run_san(&src_path, &dir, "live_phase2", true);
    assert_eq!(text(&out.stdout), "true\ntrue\ntrue\ntrue\ntrue\ntrue\ntrue\ntrue\ntrue\ntrue\nLIVE_OK\n", "live phase2 mismatch:\n{}", report(&out));
}
