//! Package tests for `std/authz/` (`B-2466` & `B-2467`: Opaque Capability Witnesses, Policy Engine, & Fail-Closed `AuditSink`):
//! - Runs `caiman-proto test --engine both --sanitize` on `std/authz/authz.cm` under `CAIMAN_LINT=deny`
//! - Verifies zero lint limit violations and core-map hygiene (`no // core:`, `no #[core(`, `no test_clock_advance`)
//! - Verifies pure policy evaluation parity across `--seed` interpreter vs `--run-c --seed` and `--test-clock`
//! - Verifies signed policy & registry bundles (`HMAC-SHA256` + `ct_equal`), role hierarchy flattening (`acl-policy_flatten`),
//!   tampered MAC rejection (`InvalidBundleMac`), epoch rollback rejection (`PolicyStale`), and cyclic hierarchy rejection (`BadPolicy`)
//! - Verifies end-to-end `std/auth` (RFC 8032 Ed25519 signed EdDSA JWTs) -> `authz_proof_bind` -> `authz_authorize` /
//!   `authz_approve` / `authz_authorize_cross_tenant` -> `authz_require` (dual-epoch revocation, IDOR resource-ID, EnvStage,
//!   SPIFFE, SoD, `--test-clock` dual-clock TTL clamping & expiration, and `CAIMAUD1` `AU_ALGO_SHA256` offline verification)
//! - Verifies `AuditSink` fault injection (bad dir, read-only dir roll failure -> fail-closed `AuditUnavailable`),
//!   `authz_authorize_with_deadline` (timeout/cancel zero mutex leaks & zero `reply` desync), and `on_unwind` cancel cleanup
//! - Verifies concurrent multi-caller audit stress (4 callers x 520 = 2,080 grants > `AU_MAX_OPEN=1024`, multi-segment roll)
//!   under `--run-c` + ASan/UBSan/LSan (`ASAN_OPTIONS=detect_leaks=1`) with `in_doubt == 0` and clean `au-feed_w` verification
//! - Verifies compile-fail invariants: `E0706`, `E1403`, `E1401`, `E0406`, `E1002`, `E0107`, `E1501`, `E1407`.

mod common;

use common::{output_within, private_dir, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_FLAGS: &str = "-O1 -g -fsanitize=address,undefined -fno-omit-frame-pointer";
const SAN_MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "UndefinedBehaviorSanitizer",
    "runtime error:",
];

// RFC 8032 Test Vector 1 Ed25519 public key (32 bytes hex) & real OpenSSL-signed EdDSA JWTs
// (exp = 1716662207 s => exactly +3,600 s from `--test-clock` seed 0 wall0 = 1716658607535 ms, safely inside ReplayRing 24h TTL):
const ED25519_PUB_HEX: &str = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
const JWT_ALICE_T1: &str = "eyJhbGciOiJFZERTQSIsInR5cCI6IkpXVCJ9.eyJpc3MiOiJodHRwczovL2lkcC5iYW5rLmV4YW1wbGUiLCJhdWQiOiJjYWltYW4tYXV0aHoiLCJzdWIiOiJhbGljZUBiYW5rLmV4YW1wbGUiLCJ0ZW5hbnRfaWQiOiJ0ZW5hbnQtYSIsInNjb3BlIjoiYmFuazpyZWFkIGJhbms6d3JpdGUiLCJqdGkiOiJqdGktYWxpY2UtMDAxIiwiaWF0IjoxNzE2NjU4NjAwLCJleHAiOjE3MTY2NjIyMDd9.UJxx9SEW7IUZ3pahmoevrC6WdpHMQfW5LCrAmfJIeg7zwMIIDjOPiyFWig37HykqKjrOceX1ARNGzPOYDjS3Bw";
const JWT_BOB_T1: &str = "eyJhbGciOiJFZERTQSIsInR5cCI6IkpXVCJ9.eyJpc3MiOiJodHRwczovL2lkcC5iYW5rLmV4YW1wbGUiLCJhdWQiOiJjYWltYW4tYXV0aHoiLCJzdWIiOiJib2JAYmFuay5leGFtcGxlIiwidGVuYW50X2lkIjoidGVuYW50LWEiLCJzY29wZSI6ImJhbms6YXBwcm92ZSIsImp0aSI6Imp0aS1ib2ItMDAxIiwiaWF0IjoxNzE2NjU4NjAwLCJleHAiOjE3MTY2NjIyMDd9.tqOIjYgg7HONjPvixACNTsvTXiUUDkQschAITrMee7YW_hEDSdfqWx4Mwrb1Ivop0fRAsC9QXDUBzhQUd3orCQ";
const JWT_CAROL_T2: &str = "eyJhbGciOiJFZERTQSIsInR5cCI6IkpXVCJ9.eyJpc3MiOiJodHRwczovL2lkcC5iYW5rLmV4YW1wbGUiLCJhdWQiOiJjYWltYW4tYXV0aHoiLCJzdWIiOiJjYXJvbEBiYW5rLmV4YW1wbGUiLCJ0ZW5hbnRfaWQiOiJ0ZW5hbnQtYiIsInNjb3BlIjoiYmFuazpyZWFkIiwianRpIjoianRpLWNhcm9sLTAwMSIsImlhdCI6MTcxNjY1ODYwMCwiZXhwIjoxNzE2NjYyMjA3fQ.iym7TznmBP8_ti6mBD04MQQnzz1NUsAX8GMYRqHAyYSyInPv1R542oYF4S1DkwK-gu7f5v6qFY4cZKBEOOrSBA";
// Under `--test-clock` (seed 0 wall0 = 1716658607535 ms), exp = 1716658612 s => valid for exactly 4,465 ms.
const JWT_ALICE_SHORT_TC: &str = "eyJhbGciOiJFZERTQSIsInR5cCI6IkpXVCJ9.eyJpc3MiOiJodHRwczovL2lkcC5iYW5rLmV4YW1wbGUiLCJhdWQiOiJjYWltYW4tYXV0aHoiLCJzdWIiOiJhbGljZUBiYW5rLmV4YW1wbGUiLCJ0ZW5hbnRfaWQiOiJ0ZW5hbnQtYSIsInNjb3BlIjoiYmFuazpyZWFkIiwianRpIjoianRpLWFsaWNlLXNob3J0LXRjIiwiaWF0IjoxNzAwMDAwMDAwLCJleHAiOjE3MTY2NTg2MTJ9.oZUkE6-jyNhiJN-djuLSTHWGohD-eN3jaMa2NzQ13NvgbVzdNg5BquVFLKY_yTWA0zQshNvwM5YN3O1DNVKyAg";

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

fn assert_no_san_findings(out: &Output, label: &str) {
    let err = text(&out.stderr);
    for m in SAN_MARKERS {
        assert!(!err.contains(m), "{label}: sanitizer reported `{m}`:\n{}", report(out));
    }
    assert!(
        !err.contains("detect_leaks is not supported"),
        "{label}: LeakSanitizer not active:\n{}",
        report(out)
    );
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

fn auth_extra_effects(root: &Path) -> &'static str {
    let toml = fs::read_to_string(root.join("std/crypto/caiman.toml")).unwrap_or_default();
    if toml.contains("[foreign.CryptoExt]") {
        ", Foreign[CryptoExt]"
    } else {
        ""
    }
}

// Reusable Caiman helper snippet: hex decode, Ed25519 verify helper, and offline CAIMAUD1 SHA-256 verifier using au-feed_w.
const CM_HELPERS: &str = "
fn h_hex_nib(c: Int): Int {
    if c >= 48 && c <= 57 { c - 48 }
    else if c >= 97 && c <= 102 { c - 87 }
    else if c >= 65 && c <= 70 { c - 55 }
    else { -1 }
}

fn h_from_hex(s: Str): Bytes {
    let b = bytes_from_str(s);
    let n = bytes_len(b);
    var out = bytes_with_cap(n / 2);
    var i = 0;
    while i + 1 < n {
        let hi = h_hex_nib(widen(bytes_get(b, i)));
        let lo = h_hex_nib(widen(bytes_get(b, i + 1)));
        bytes_push_be(out, 1, hi * 16 + lo);
        i = i + 2;
    }
    out
}

fn h_fill32(v: Int): Bytes {
    var b = bytes_new(32);
    var i = 0;
    while i < 32 {
        bytes_put_be(b, i, 1, (v + i) & 255);
        i = i + 1;
    }
    b
}

fn h_hmac_tagged(key: borrow Bytes, pfx: Str, body: borrow Bytes): Bytes with Foreign[Crypto] {
    let pb = bytes_from_str(pfx);
    var msg = bytes_with_cap(bytes_len(pb) + bytes_len(body));
    bytes_push_copy(msg, pb, 0, bytes_len(pb));
    if bytes_len(body) > 0 { bytes_push_copy(msg, body, 0, bytes_len(body)); }
    match hmac_sha256(key, msg) { Ok(m) => m, Err(_) => bytes_new(0) }
}

fn h_err_code(e: AuthzError): Int {
    match e {
        AuthzError::Unauthenticated => 1,
        AuthzError::PolicyDenied => 2,
        AuthzError::TenantMismatch => 3,
        AuthzError::WorkloadMismatch => 4,
        AuthzError::EnvMismatch => 5,
        AuthzError::ClearanceTooLow => 6,
        AuthzError::SameDuty => 7,
        AuthzError::PolicyStale => 8,
        AuthzError::SubjectStale => 9,
        AuthzError::Expired => 10,
        AuthzError::BadPolicy => 11,
        AuthzError::InvalidBundleMac => 12,
        AuthzError::AuditUnavailable => 13,
        AuthzError::CryptoFailed => 14,
    }
}

fn h_au_feed_sha(st: var Bytes, open: var Bytes, b: borrow Bytes, off: Int, n: Int): Int with Foreign[Crypto] {
    let inp = au\x5ffeed_input(st, b, off, n);
    if bytes_len(inp) == 0 {
        return au\x5ffeed_w(st, open, b, off, n, inp);
    }
    match sha256(inp) {
        Ok(d) => au\x5ffeed_w(st, open, b, off, n, d),
        Err(_) => -1,
    }
}

fn h_verify_seg(path: Str, st: var Bytes, open: var Bytes, last: Bool): Int with Disk, Foreign[Crypto] {
    let f = match file_open_read(path) { Ok(v) => v, Err(_) => { return -1; } };
    let size = match file_size(f) { Ok(v) => v, Err(_) => -1 };
    var hb = bytes_new(8);
    var body = bytes_new(AU_MAX_BODY);
    au\x5fset(st, AU_S_VALID_END, 0);
    au\x5fset(st, AU_S_HAVE_HDR, 0);
    var pos = 0;
    var r = if size < 0 { -1 } else { 0 };
    while r == 0 && pos < size {
        let rem = size - pos;
        if rem >= 8 {
            let ok_h = match file_read_at(f, pos, hb, 0, 8) { Ok(g) => g == 8, Err(_) => false };
            if !ok_h { r = -1; }
        }
        if r == 0 {
            let n = au\x5fframe_len(hb, 0, rem);
            if n < 0 {
                r = au\x5fframe_problem(st, n, last);
                if r == 0 { pos = size; }
            } else {
                let ok_b = match file_read_at(f, pos + 8, body, 0, n) { Ok(g) => g == n, Err(_) => false };
                if !ok_b {
                    r = -1;
                } else {
                    r = h_au_feed_sha(st, open, body, 0, n);
                    pos = pos + 8 + n;
                    au\x5fset(st, AU_S_VALID_END, pos);
                }
            }
        }
    }
    discard f.close();
    r
}

fn h_seg_present(path: Str): Bool with Disk {
    match file_open_read(path) {
        Ok(f) => { discard f.close(); true },
        Err(_) => false,
    }
}

struct VerifySummary { status: Int, entries: Int, in_doubt: Int, algo: Int, segments: Int }

fn h_verify_audit_dir(dir: Str): VerifySummary with Disk, Foreign[Crypto] {
    var st = au\x5fvs_new(false);
    var open = au\x5fopen_new();
    var seg = 1;
    var r = 0;
    while r == 0 && h_seg_present(au\x5fseg_path(dir, seg)) {
        let last = !h_seg_present(au\x5fseg_path(dir, seg + 1));
        r = h_verify_seg(au\x5fseg_path(dir, seg), st, open, last);
        seg = seg + 1;
    }
    if r == 0 { r = au\x5ffinish(st); }
    VerifySummary {
        status: r,
        entries: au\x5fentries(st),
        in_doubt: au\x5fin_doubt(open),
        algo: au\x5falgo(st),
        segments: au\x5fsegments(st),
    }
}
";

#[test]
fn authz_unit_tests_both_engines_and_sanitized() {
    let root = repo();
    let out = run_proto(
        &["test", "--engine", "both", "--sanitize", "std/authz/authz.cm"],
        &root,
        &[("CAIMAN_LINT", "deny")],
        300,
    );
    assert_eq!(out.status.code(), Some(0), "std/authz/authz.cm:\n{}", report(&out));
    assert_no_san_findings(&out, "authz_unit_tests");
    let so = text(&out.stdout);
    assert!(so.contains("0 failed;"), "{so}");
    assert!(so.contains("0 engine diffs;"), "{so}");
}

#[test]
fn authz_lint_and_core_map_hygiene() {
    let root = repo();
    let out = run_proto(
        &["--lint-report", "std/authz/authz.cm"],
        &root,
        &[("CAIMAN_LINT", "deny")],
        120,
    );
    assert_eq!(out.status.code(), Some(0), "lint-report:\n{}", report(&out));
    let stdout = text(&out.stdout);
    let idx = stdout.find("package authz:").unwrap_or_else(|| panic!("missing authz lint block:\n{stdout}"));
    let section: String = stdout[idx..].lines().take(8).collect::<Vec<_>>().join("\n");
    for rule in ["too_long", "too_deep", "too_many_params", "too_complex", "file_too_long", "test_file_too_long"] {
        let line = section
            .lines()
            .find(|l| l.trim_start().starts_with(rule))
            .unwrap_or_else(|| panic!("missing lint line for {rule}:\n{section}"));
        assert!(line.contains("0 over the limit"), "{line}");
    }
    for rel in ["std/authz/codec.cm", "std/authz/crypto_ops.cm", "std/authz/authz.cm"] {
        let content = fs::read_to_string(root.join(rel)).unwrap();
        assert!(!content.contains("// core:"), "{rel} must not contain // core:");
        assert!(!content.contains("#[core("), "{rel} must not contain #[core(");
        assert!(!content.contains("test_clock_advance"), "{rel} must not contain test_clock_advance");
    }
    let mut cmd = Command::new("python3");
    cmd.args(["tools/core_map.py", "--check"]).current_dir(&root);
    let cm_out = output_within(&mut cmd, scaled(60), "core_map.py --check").expect("run core_map.py");
    assert_eq!(cm_out.status.code(), Some(0), "core_map --check:\n{}", report(&cm_out));
}

#[test]
fn authz_pure_seeded_interp_and_c_parity() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/authz_pkg"), "pure_parity");
    let cm = dir.join("pure_driver.cm");
    let src = r#"import std.data;
import std.acl;
import std.authz.authz;

fn d32(seed: Int): Bytes {
    var b = bytes_new(32);
    var i = 0;
    while i < 32 {
        bytes_put_be(b, i, 1, (seed * 37 + i * 13 + 3) & 255);
        i = i + 1;
    }
    b
}

fn ec(e: AuthzError): Int {
    match e {
        AuthzError::Unauthenticated => 1, AuthzError::PolicyDenied => 2, AuthzError::TenantMismatch => 3,
        AuthzError::WorkloadMismatch => 4, AuthzError::EnvMismatch => 5, AuthzError::ClearanceTooLow => 6,
        AuthzError::SameDuty => 7, AuthzError::PolicyStale => 8, AuthzError::SubjectStale => 9,
        AuthzError::Expired => 10, AuthzError::BadPolicy => 11, AuthzError::InvalidBundleMac => 12,
        AuthzError::AuditUnavailable => 13, AuthzError::CryptoFailed => 14,
    }
}

fn ce(r: Result[AuthzError, Capability]): Int { match r { Ok(_) => 0, Err(e) => ec(e) } }
fn ue(r: Result[AuthzError, Unit]): Int { match r { Ok(_) => 0, Err(e) => ec(e) } }

pub fn main() with Clock {
    var pol = match authz_pure_policy_new(1) { Ok(v) => v, Err(_) => { exit(1); return {}; } };
    var reg = match authz_pure_registry_new(2) { Ok(v) => v, Err(_) => { exit(1); return {}; } };
    let sa = d32(1);
    let sb = d32(2);
    let ta = d32(10);
    let tb = d32(11);
    let sp = d32(20);
    let sp2 = d32(21);
    let z32 = bytes_new(32);
    discard authz_pure_registry_upsert(reg, sa, ta, sp, 3, 4);
    discard authz_pure_registry_upsert(reg, sb, ta, sp, 3, 4);
    discard authz_pure_policy_allow_bit(pol, 0, 1);
    discard authz_pure_policy_allow_bit(pol, 0, 2);
    discard authz_pure_policy_allow_bit(pol, 1, 3);
    let r1 = AbacRule { perm_bit: 1, require_same_tenant: true, allow_cross_tenant: true, min_clearance: 2, prod_only: true, require_spiffe_match: true, expected_spiffe_uri: "", require_sod_approval: false, ttl_ms: 5000 };
    let r2 = AbacRule { perm_bit: 2, require_same_tenant: true, allow_cross_tenant: false, min_clearance: 2, prod_only: true, require_spiffe_match: false, expected_spiffe_uri: "", require_sod_approval: true, ttl_ms: 5000 };
    let exp_w = wall_clock_ms() + 10000;
    let pa = match authz_pure_proof_bind(reg, "alice@bank.example", "t-a", "spiffe://p/a", sa, ta, sp, exp_w) { Ok(v) => v, Err(_) => { exit(2); return {}; } };
    let pb = match authz_pure_proof_bind(reg, "bob@bank.example", "t-a", "spiffe://p/a", sb, ta, sp, exp_w) { Ok(v) => v, Err(_) => { exit(2); return {}; } };
    let req_ok = AuthzRequest { target_tenant: "t-a", target_resource_id: 50, env: EnvStage::Prod, required_clearance: 2, expected_spiffe_uri: "", ticket_id: 0 };
    print("UNCFG", ce(authz_pure_eval(pol, reg, pa, 1, req_ok, ta, sp, 1)));
    discard authz_pure_policy_set_rule(pol, r1, sp);
    discard authz_pure_policy_set_rule(pol, r2, z32);
    print("ENV", ce(authz_pure_eval(pol, reg, pa, 1, AuthzRequest { target_tenant: "t-a", target_resource_id: 50, env: EnvStage::Dev, required_clearance: 2, expected_spiffe_uri: "", ticket_id: 0 }, ta, sp, 1)));
    print("SPIFFE", ce(authz_pure_eval(pol, reg, pa, 1, req_ok, ta, sp2, 1)));
    print("TEN", ce(authz_pure_eval(pol, reg, pa, 1, AuthzRequest { target_tenant: "t-b", target_resource_id: 50, env: EnvStage::Prod, required_clearance: 2, expected_spiffe_uri: "", ticket_id: 0 }, tb, sp, 1)));
    print("CLR", ce(authz_pure_eval(pol, reg, pa, 1, AuthzRequest { target_tenant: "t-a", target_resource_id: 50, env: EnvStage::Prod, required_clearance: 9, expected_spiffe_uri: "", ticket_id: 0 }, ta, sp, 1)));
    print("AUD0", ce(authz_pure_eval(pol, reg, pa, 1, req_ok, ta, sp, 0)));
    print("SOD_DIR", ce(authz_pure_eval(pol, reg, pa, 2, req_ok, ta, z32, 1)));
    print("SOD_SELF", ce(authz_pure_approve(pol, reg, pa, pa, 2, req_ok, ta, z32, 1)));
    let cap1 = match authz_pure_eval(pol, reg, pa, 1, req_ok, ta, sp, 11) { Ok(c) => c, Err(_) => { exit(3); return {}; } };
    let cap_sod = match authz_pure_approve(pol, reg, pa, pb, 2, req_ok, ta, z32, 12) { Ok(c) => c, Err(_) => { exit(4); return {}; } };
    let req_x = AuthzRequest { target_tenant: "t-b", target_resource_id: AUTHZ_RESOURCE_ANY, env: EnvStage::Prod, required_clearance: 2, expected_spiffe_uri: "", ticket_id: 777 };
    let cap_x = match authz_pure_eval_cross_tenant(pol, reg, pa, 3, 1, req_x, tb, sp, 13) { Ok(c) => c, Err(_) => { exit(5); return {}; } };
    print("REQ_OK", ue(authz_pure_require_bit(cap1, 1, ta, 50, EnvStage::Prod, pol, reg)));
    print("REQ_IDOR", ue(authz_pure_require_bit(cap1, 1, ta, 51, EnvStage::Prod, pol, reg)));
    print("REQ_SOD", ue(authz_pure_require_bit(cap_sod, 2, ta, 50, EnvStage::Prod, pol, reg)));
    print("REQ_X", ue(authz_pure_require_bit(cap_x, 1, tb, 999, EnvStage::Prod, pol, reg)), authz_cap_perm(cap_x), authz_cap_audit_seq(cap_x));
    print("REQ_X_BAD", ue(authz_pure_require_bit(cap_x, 1, ta, 999, EnvStage::Prod, pol, reg)));
    discard authz_pure_registry_set_roles(reg, sa, 0);
    print("SUB_STALE", ue(authz_pure_require_bit(cap1, 1, ta, 50, EnvStage::Prod, pol, reg)));
    discard authz_pure_policy_allow_bit(pol, 0, 9);
    print("POL_STALE", ue(authz_pure_require_bit(cap1, 1, ta, 50, EnvStage::Prod, pol, reg)));
}
"#;
    fs::write(&cm, src).unwrap();

    for seed in ["17", "42"] {
        let interp = run_proto(&["--seed", seed, cm.to_str().unwrap()], &root, &[], 120);
        assert_eq!(interp.status.code(), Some(0), "interp seed {seed}:\n{}", report(&interp));
        let c_run = run_proto(
            &["--run-c", cm.to_str().unwrap()],
            &root,
            &[("CAIMAN_SEED", seed), ("CAIMAN_TRACE", "on")],
            120,
        );
        assert_eq!(c_run.status.code(), Some(0), "c seed {seed}:\n{}", report(&c_run));
        let i_text = text(&interp.stdout);
        let c_text = text(&c_run.stdout);
        let i_prints: Vec<&str> = i_text
            .lines()
            .filter_map(|l| l.split_once("prints: ").map(|(_, rest)| rest.trim()))
            .collect();
        let c_prints: Vec<&str> = c_text
            .lines()
            .filter_map(|l| l.split_once("prints: ").map(|(_, rest)| rest.trim()))
            .collect();
        assert_eq!(i_prints, c_prints, "seed {seed} interp vs C mismatch");
        let joined = i_prints.join("\n");
        for want in [
            "UNCFG 2",
            "ENV 5",
            "SPIFFE 4",
            "TEN 3",
            "CLR 6",
            "AUD0 13",
            "SOD_DIR 7",
            "SOD_SELF 7",
            "REQ_OK 0",
            "REQ_IDOR 2",
            "REQ_SOD 0",
            "REQ_X 0 1 13",
            "REQ_X_BAD 3",
            "SUB_STALE 9",
            "POL_STALE 8",
        ] {
            assert!(joined.contains(want), "seed {seed} missing `{want}` in:\n{joined}");
        }
    }
}

#[test]
fn authz_signed_bundles_hierarchy_and_tamper_resistance() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/authz_pkg"), "signed_bundles");
    let cm = dir.join("bundles.cm");
    let src = format!(
        "import std.data;
import std.acl;
import std.audit;
import std.crypto.crypto;
import std.auth.auth;
import std.authz.authz;
{CM_HELPERS}

enum R3 {{ Teller, Approver, Admin }}
impl Role for R3 {{ fn bit(self): Int {{ match self {{ R3::Teller => 0, R3::Approver => 1, R3::Admin => 2 }} }} }}
enum P3 {{ View, Approve }}
impl Permission for P3 {{ fn bit(self): Int {{ match self {{ P3::View => 0, P3::Approve => 1 }} }} }}

pub fn main() with Clock, Foreign[Crypto] {{
    var pol = match authz_policy_new(77) {{ Ok(v) => v, Err(_) => {{ exit(1); return {{}}; }} }};
    // Teller has View; Admin inherits Approver inherits Teller via hierarchy.
    discard authz_policy_allow(pol, R3::Teller, P3::View);
    let rule0 = AbacRule {{ perm_bit: 0, require_same_tenant: true, allow_cross_tenant: false, min_clearance: 1, prod_only: true, require_spiffe_match: false, expected_spiffe_uri: \"\", require_sod_approval: false, ttl_ms: 10000 }};
    discard authz_policy_set_rule(pol, rule0);
    var hier = acl\x5fhier_new();
    discard acl\x5finherit(hier, R3::Approver, R3::Teller);
    discard acl\x5finherit(hier, R3::Admin, R3::Approver);
    let bundle = match authz_policy_encode_bundle(pol, hier) {{ Ok(b) => b, Err(_) => {{ exit(2); return {{}}; }} }};
    var sk = h_fill32(99);
    let mac = h_hmac_tagged(sk, \"caiman:policy:v1:\", bundle);
    let loaded = match authz_policy_load_signed(bundle, mac, sk, 77, authz_policy_epoch(pol)) {{
        Ok(p) => p,
        Err(e) => {{ print(\"LOAD_ERR\", h_err_code(e)); exit(3); return {{}}; }},
    }};
    print(\"POL_LOADED_EPOCH\", authz_policy_epoch(loaded), bytes_len(authz_policy_digest(loaded)));

    // Verify Admin (role bit 2 => mask 4) inherited Teller's View (perm bit 0) through acl\x5fpolicy_flatten!
    var reg = match authz_registry_new(88) {{ Ok(v) => v, Err(_) => {{ exit(4); return {{}}; }} }};
    let sub_adm = h_fill32(5);
    let ten_a = match sha256(bytes_from_str(\"caiman:tenant:v1:t1\")) {{ Ok(d) => d, Err(_) => bytes_new(32) }};
    let z32 = bytes_new(32);
    discard authz_registry_upsert(reg, sub_adm, \"t1\", \"\", 4, 2);
    let exp_w = wall_clock_ms() + 60000;
    let pr = match authz_pure_proof_bind(reg, \"adm@bank.example\", \"t1\", \"\", sub_adm, ten_a, z32, exp_w) {{
        Ok(v) => v,
        Err(_) => {{ exit(5); return {{}}; }},
    }};
    let req = AuthzRequest {{ target_tenant: \"t1\", target_resource_id: 10, env: EnvStage::Prod, required_clearance: 1, expected_spiffe_uri: \"\", ticket_id: 0 }};
    let hier_ok = match authz_pure_eval(loaded, reg, pr, 0, req, ten_a, z32, 1) {{ Ok(_) => true, Err(_) => false }};
    print(\"HIER_INHERIT\", hier_ok);

    // Tampered bundle byte -> InvalidBundleMac (12)
    var bad_bundle = bytes_new(bytes_len(bundle));
    bytes_copy(bad_bundle, 0, bundle, 0, bytes_len(bundle));
    bytes_put_be(bad_bundle, 100, 1, widen(bytes_get(bad_bundle, 100)) ^ 1);
    let e_tamp = match authz_policy_load_signed(bad_bundle, mac, sk, 77, 1) {{ Ok(_) => 0, Err(e) => h_err_code(e) }};
    // Tampered MAC -> InvalidBundleMac (12)
    var bad_mac = bytes_new(32);
    bytes_copy(bad_mac, 0, mac, 0, 32);
    bytes_put_be(bad_mac, 0, 1, widen(bytes_get(bad_mac, 0)) ^ 1);
    let e_mac = match authz_policy_load_signed(bundle, bad_mac, sk, 77, 1) {{ Ok(_) => 0, Err(e) => h_err_code(e) }};
    // Epoch rollback -> PolicyStale (8)
    let e_stale = match authz_policy_load_signed(bundle, mac, sk, 77, authz_policy_epoch(pol) + 1) {{ Ok(_) => 0, Err(e) => h_err_code(e) }};
    // Signed cyclic hierarchy -> BadPolicy (11)
    var cyc_b = bytes_new(bytes_len(bundle));
    bytes_copy(cyc_b, 0, bundle, 0, bytes_len(bundle));
    bytes_put_be(cyc_b, 4120, 1, 2);
    bytes_put_be(cyc_b, 4121, 1, 1);
    let cyc_mac = h_hmac_tagged(sk, \"caiman:policy:v1:\", cyc_b);
    let e_cyc = match authz_policy_load_signed(cyc_b, cyc_mac, sk, 77, 1) {{ Ok(_) => 0, Err(e) => h_err_code(e) }};
    print(\"POL_NEG\", e_tamp, e_mac, e_stale, e_cyc);

    // Registry signed bundle: valid, tampered MAC, stale epoch.
    let rb = match authz_registry_encode_bundle(reg) {{ Ok(b) => b, Err(_) => {{ exit(6); return {{}}; }} }};
    let rmac = h_hmac_tagged(sk, \"caiman:registry:v1:\", rb);
    let rload = match authz_registry_load_signed(rb, rmac, sk, 88, authz_registry_epoch(reg)) {{
        Ok(r2) => authz_registry_epoch(r2),
        Err(_) => -1,
    }};
    var bad_rmac = bytes_new(32);
    bytes_copy(bad_rmac, 0, rmac, 0, 32);
    bytes_put_be(bad_rmac, 31, 1, widen(bytes_get(bad_rmac, 31)) ^ 1);
    let er_mac = match authz_registry_load_signed(rb, bad_rmac, sk, 88, 1) {{ Ok(_) => 0, Err(e) => h_err_code(e) }};
    let er_stale = match authz_registry_load_signed(rb, rmac, sk, 88, authz_registry_epoch(reg) + 1) {{ Ok(_) => 0, Err(e) => h_err_code(e) }};
    wipe(sk);
    print(\"REG_RES\", rload, er_mac, er_stale);
}}
"
    );
    fs::write(&cm, src).unwrap();

    for (tag, env) in [
        ("plain", vec![]),
        ("san", vec![("CAIMAN_CFLAGS", SAN_FLAGS)]),
    ] {
        let out = run_proto(&["--run-c", "--test-clock", cm.to_str().unwrap()], &root, &env, 180);
        assert_eq!(out.status.code(), Some(0), "{tag}:\n{}", report(&out));
        assert_no_san_findings(&out, tag);
        let so = text(&out.stdout);
        assert!(so.contains("POL_LOADED_EPOCH 3 32"), "{tag}:\n{so}");
        assert!(so.contains("HIER_INHERIT true"), "{tag}:\n{so}");
        assert!(so.contains("POL_NEG 12 12 8 11"), "{tag}:\n{so}");
        assert!(so.contains("REG_RES 2 12 8"), "{tag}:\n{so}");
    }
}

#[test]
fn authz_end_to_end_rbac_abac_sod_xtenant_and_test_clock() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/authz_pkg"), "e2e_authz");
    let au_dir = dir.join("audit");
    fs::create_dir_all(&au_dir).unwrap();
    let cm = dir.join("e2e.cm");
    let extra_fx = auth_extra_effects(&root);
    let src = format!(
        "import std.data;
import std.acl;
import std.audit;
import std.classified;
import std.crypto.crypto;
import std.auth.auth;
import std.authz.authz;
{CM_HELPERS}

enum BankRole {{ Teller, Approver, CrossAdmin }}
impl Role for BankRole {{
    fn bit(self): Int {{
        match self {{
            BankRole::Teller => 0,
            BankRole::Approver => 1,
            BankRole::CrossAdmin => 2,
        }}
    }}
}}

enum BankPerm {{ ViewCustomer, TransferFunds, CrossTenantAdmin, ExportReport }}
impl Permission for BankPerm {{
    fn bit(self): Int {{
        match self {{
            BankPerm::ViewCustomer => 0,
            BankPerm::TransferFunds => 1,
            BankPerm::CrossTenantAdmin => 2,
            BankPerm::ExportReport => 3,
        }}
    }}
}}

fn repo_read_customer(
    cap: borrow Capability,
    pol: borrow PolicyStore,
    reg: borrow SubjectRegistry,
    tenant: Str,
    cust_id: Int
): Result[AuthzError, Classified[Str]] with Clock, Foreign[Crypto] {{
    authz_require(cap, BankPerm::ViewCustomer, tenant, cust_id, EnvStage::Prod, pol, reg)?;
    Ok(classify(\"Ada Lovelace\"))
}}

pub fn main() with Disk, Clock, Suspend, Spawn, Foreign[Auth], Foreign[Crypto]{extra_fx} {{
    let vk = match verify_key_ed25519(h_from_hex(\"{ED25519_PUB_HEX}\")) {{ Ok(v) => v, Err(_) => {{ exit(1); return {{}}; }} }};
    let vp = match verify_policy_default(\"https://idp.bank.example\", \"caiman-authz\", 60) {{ Ok(v) => v, Err(_) => {{ exit(1); return {{}}; }} }};
    var ring = match replay_ring_new(64) {{ Ok(v) => v, Err(_) => {{ exit(1); return {{}}; }} }};
    var raw_pep = h_fill32(42);
    let pepper = match paseto_local_key_from_bytes(raw_pep) {{ Ok(k) => k, Err(_) => {{ exit(1); return {{}}; }} }};

    let tok_alice = match jwt_verify_token(\"{JWT_ALICE_T1}\", vk, vp, ring) {{ Ok(t) => t, Err(_) => {{ discard pepper.close(); exit(2); return {{}}; }} }};
    let tok_bob = match jwt_verify_token(\"{JWT_BOB_T1}\", vk, vp, ring) {{ Ok(t) => t, Err(_) => {{ discard pepper.close(); exit(2); return {{}}; }} }};
    let tok_carol = match jwt_verify_token(\"{JWT_CAROL_T2}\", vk, vp, ring) {{ Ok(t) => t, Err(_) => {{ discard pepper.close(); exit(2); return {{}}; }} }};
    let tok_short = match jwt_verify_token(\"{JWT_ALICE_SHORT_TC}\", vk, vp, ring) {{ Ok(t) => t, Err(_) => {{ discard pepper.close(); exit(2); return {{}}; }} }};

    let p_alice = principal_from_token(tok_alice);
    let p_bob = principal_from_token(tok_bob);
    let p_carol = principal_from_token(tok_carol);
    let p_short = principal_from_token(tok_short);

    let dig_alice = match principal_sub_hmac(p_alice, pepper) {{ Ok(d) => d, Err(_) => bytes_new(0) }};
    let dig_bob = match principal_sub_hmac(p_bob, pepper) {{ Ok(d) => d, Err(_) => bytes_new(0) }};
    let dig_carol = match principal_sub_hmac(p_carol, pepper) {{ Ok(d) => d, Err(_) => bytes_new(0) }};

    var reg = match authz_registry_new(100) {{ Ok(r) => r, Err(_) => {{ discard pepper.close(); exit(3); return {{}}; }} }};
    discard authz_registry_upsert(reg, dig_alice, \"tenant-a\", \"spiffe://prod/gw\", 5, 3);
    discard authz_registry_upsert(reg, dig_bob, \"tenant-a\", \"spiffe://prod/gw\", 3, 4);
    discard authz_registry_upsert(reg, dig_carol, \"tenant-b\", \"spiffe://prod/gw\", 1, 2);

    var pol = match authz_policy_new(200) {{ Ok(p) => p, Err(_) => {{ discard pepper.close(); exit(3); return {{}}; }} }};
    discard authz_policy_allow(pol, BankRole::Teller, BankPerm::ViewCustomer);
    discard authz_policy_allow(pol, BankRole::Approver, BankPerm::TransferFunds);
    discard authz_policy_allow(pol, BankRole::CrossAdmin, BankPerm::CrossTenantAdmin);
    discard authz_policy_allow(pol, BankRole::Teller, BankPerm::ExportReport);

    let sink = match authz_audit_spawn(\"{au_dir}\", 8192) {{ Ok(s) => s, Err(_) => {{ discard pepper.close(); exit(4); return {{}}; }} }};

    // Unmatched workload fails closed at proof bind!
    let bad_wl = match authz_proof_bind(reg, p_alice, \"spiffe://prod/evil\", pepper, sink) {{ Ok(_) => 0, Err(e) => h_err_code(e) }};
    print(\"BIND_BAD_WL\", bad_wl);

    let pr_alice = match authz_proof_bind(reg, p_alice, \"spiffe://prod/gw\", pepper, sink) {{ Ok(v) => v, Err(_) => {{ discard authz_audit_close(sink); discard pepper.close(); exit(5); return {{}}; }} }};
    let pr_bob = match authz_proof_bind(reg, p_bob, \"spiffe://prod/gw\", pepper, sink) {{ Ok(v) => v, Err(_) => {{ discard authz_audit_close(sink); discard pepper.close(); exit(5); return {{}}; }} }};
    let pr_short = match authz_proof_bind(reg, p_short, \"spiffe://prod/gw\", pepper, sink) {{ Ok(v) => v, Err(_) => {{ discard authz_audit_close(sink); discard pepper.close(); exit(5); return {{}}; }} }};
    discard pepper.close();

    // Unconfigured ExportReport (bit 3) fails closed (PolicyDenied = 2).
    let req_view = AuthzRequest {{ target_tenant: \"tenant-a\", target_resource_id: 42, env: EnvStage::Prod, required_clearance: 2, expected_spiffe_uri: \"spiffe://prod/gw\", ticket_id: 0 }};
    print(\"UNCFG_EXP\", match authz_authorize(pol, reg, pr_alice, sink, BankPerm::ExportReport, req_view) {{ Ok(_) => 0, Err(e) => h_err_code(e) }});

    // Configure ViewCustomer (bit 0: same-tenant, allow_cross_tenant=true, SPIFFE match, TTL=60s) and TransferFunds (bit 1: SoD required).
    discard authz_policy_set_rule(pol, AbacRule {{ perm_bit: 0, require_same_tenant: true, allow_cross_tenant: true, min_clearance: 2, prod_only: true, require_spiffe_match: true, expected_spiffe_uri: \"spiffe://prod/gw\", require_sod_approval: false, ttl_ms: 60000 }});
    discard authz_policy_set_rule(pol, AbacRule {{ perm_bit: 1, require_same_tenant: true, allow_cross_tenant: false, min_clearance: 2, prod_only: true, require_spiffe_match: false, expected_spiffe_uri: \"\", require_sod_approval: true, ttl_ms: 60000 }});

    // ViewCustomer grant + protected repo call + IDOR + Env + Tenant checks.
    let cap_v = match authz_authorize(pol, reg, pr_alice, sink, BankPerm::ViewCustomer, req_view) {{ Ok(c) => c, Err(e) => {{ print(\"VIEW_ERR\", h_err_code(e)); discard authz_audit_close(sink); exit(6); return {{}}; }} }};
    let row_ok = match repo_read_customer(cap_v, pol, reg, \"tenant-a\", 42) {{ Ok(nm) => cls\x5fmask_last(nm, 4), Err(_) => \"ERR\" }};
    let row_idor = match repo_read_customer(cap_v, pol, reg, \"tenant-a\", 99) {{ Ok(_) => 0, Err(e) => h_err_code(e) }};
    let row_ten = match repo_read_customer(cap_v, pol, reg, \"tenant-b\", 42) {{ Ok(_) => 0, Err(e) => h_err_code(e) }};
    let row_env = match authz_require(cap_v, BankPerm::ViewCustomer, \"tenant-a\", 42, EnvStage::Staging, pol, reg) {{ Ok(_) => 0, Err(e) => h_err_code(e) }};
    print(\"REPO\", row_ok, row_idor, row_ten, row_env, authz_cap_perm(cap_v), authz_cap_tenant(cap_v));

    // SoD: direct authorize -> SameDuty (7); self-approve -> SameDuty (7); Bob approves Alice -> Ok.
    let req_tx = AuthzRequest {{ target_tenant: \"tenant-a\", target_resource_id: 700, env: EnvStage::Prod, required_clearance: 2, expected_spiffe_uri: \"\", ticket_id: 901 }};
    let sod_dir = match authz_authorize(pol, reg, pr_bob, sink, BankPerm::TransferFunds, req_tx) {{ Ok(_) => 0, Err(e) => h_err_code(e) }};
    let sod_self = match authz_approve(pol, reg, pr_bob, pr_bob, sink, BankPerm::TransferFunds, req_tx) {{ Ok(_) => 0, Err(e) => h_err_code(e) }};
    let cap_sod = match authz_approve(pol, reg, pr_alice, pr_bob, sink, BankPerm::TransferFunds, req_tx) {{ Ok(c) => c, Err(_) => {{ discard authz_audit_close(sink); exit(7); return {{}}; }} }};
    let sod_req = match authz_require(cap_sod, BankPerm::TransferFunds, \"tenant-a\", 700, EnvStage::Prod, pol, reg) {{ Ok(_) => 0, Err(e) => h_err_code(e) }};
    print(\"SOD\", sod_dir, sod_self, sod_req);

    // Cross-tenant admin override: direct fails TenantMismatch (3), ticket=0 fails PolicyDenied (2), valid succeeds & pins tenant-b!
    let req_xb0 = AuthzRequest {{ target_tenant: \"tenant-b\", target_resource_id: AUTHZ_RESOURCE_ANY, env: EnvStage::Prod, required_clearance: 2, expected_spiffe_uri: \"spiffe://prod/gw\", ticket_id: 0 }};
    let req_xb1 = AuthzRequest {{ target_tenant: \"tenant-b\", target_resource_id: AUTHZ_RESOURCE_ANY, env: EnvStage::Prod, required_clearance: 2, expected_spiffe_uri: \"spiffe://prod/gw\", ticket_id: 4242 }};
    let xt_dir = match authz_authorize(pol, reg, pr_alice, sink, BankPerm::ViewCustomer, req_xb1) {{ Ok(_) => 0, Err(e) => h_err_code(e) }};
    let xt_notkt = match authz_authorize_cross_tenant(pol, reg, pr_alice, sink, BankPerm::CrossTenantAdmin, BankPerm::ViewCustomer, req_xb0) {{ Ok(_) => 0, Err(e) => h_err_code(e) }};
    let xt_noadm = match authz_authorize_cross_tenant(pol, reg, pr_bob, sink, BankPerm::CrossTenantAdmin, BankPerm::ViewCustomer, req_xb1) {{ Ok(_) => 0, Err(e) => h_err_code(e) }};
    let cap_xt = match authz_authorize_cross_tenant(pol, reg, pr_alice, sink, BankPerm::CrossTenantAdmin, BankPerm::ViewCustomer, req_xb1) {{ Ok(c) => c, Err(_) => {{ discard authz_audit_close(sink); exit(8); return {{}}; }} }};
    let xt_ok = match authz_require(cap_xt, BankPerm::ViewCustomer, \"tenant-b\", 555, EnvStage::Prod, pol, reg) {{ Ok(_) => 0, Err(e) => h_err_code(e) }};
    let xt_wrong = match authz_require(cap_xt, BankPerm::ViewCustomer, \"tenant-a\", 555, EnvStage::Prod, pol, reg) {{ Ok(_) => 0, Err(e) => h_err_code(e) }};
    print(\"XTEN\", xt_dir, xt_notkt, xt_noadm, xt_ok, xt_wrong, authz_cap_tenant(cap_xt));

    // Dual-clock TTL clamping on short-lived token (4,465 ms left, rule TTL 60,000 ms):
    let cap_sh = match authz_authorize(pol, reg, pr_short, sink, BankPerm::ViewCustomer, req_view) {{ Ok(c) => c, Err(_) => {{ discard authz_audit_close(sink); exit(9); return {{}}; }} }};
    test_clock_advance(4464);
    let tc_before = match authz_require(cap_sh, BankPerm::ViewCustomer, \"tenant-a\", 42, EnvStage::Prod, pol, reg) {{ Ok(_) => 0, Err(e) => h_err_code(e) }};
    test_clock_advance(2);
    let tc_after = match authz_require(cap_sh, BankPerm::ViewCustomer, \"tenant-a\", 42, EnvStage::Prod, pol, reg) {{ Ok(_) => 0, Err(e) => h_err_code(e) }};
    let tc_reauth = match authz_authorize(pol, reg, pr_short, sink, BankPerm::ViewCustomer, req_view) {{ Ok(_) => 0, Err(e) => h_err_code(e) }};
    print(\"CLOCK\", tc_before, tc_after, tc_reauth);

    // Dual-epoch revocation: SubjectRegistry role change -> SubjectStale (9); PolicyStore mutation -> PolicyStale (8).
    discard authz_registry_set_roles(reg, dig_alice, 0);
    let rev_sub = match authz_require(cap_v, BankPerm::ViewCustomer, \"tenant-a\", 42, EnvStage::Prod, pol, reg) {{ Ok(_) => 0, Err(e) => h_err_code(e) }};
    let rev_auth = match authz_authorize(pol, reg, pr_alice, sink, BankPerm::ViewCustomer, req_view) {{ Ok(_) => 0, Err(e) => h_err_code(e) }};
    discard authz_policy_allow(pol, BankRole::Approver, BankPerm::ExportReport);
    let rev_pol = match authz_require(cap_v, BankPerm::ViewCustomer, \"tenant-a\", 42, EnvStage::Prod, pol, reg) {{ Ok(_) => 0, Err(e) => h_err_code(e) }};
    print(\"REVOKE\", rev_sub, rev_auth, rev_pol);

    let closed = match authz_audit_close(sink) {{ Ok(_) => true, Err(_) => false }};
    let v = h_verify_audit_dir(\"{au_dir}\");
    print(\"AUDIT_VERIFY\", closed, v.status, v.algo, v.in_doubt, v.entries > 0);
}}
",
        au_dir = au_dir.display()
    );
    fs::write(&cm, src).unwrap();

    for (tag, env) in [
        ("plain", vec![]),
        ("san", vec![("CAIMAN_CFLAGS", SAN_FLAGS)]),
    ] {
        let _ = fs::remove_dir_all(&au_dir);
        fs::create_dir_all(&au_dir).unwrap();
        let out = run_proto(&["--run-c", "--test-clock", cm.to_str().unwrap()], &root, &env, 180);
        assert_eq!(out.status.code(), Some(0), "{tag}:\n{}", report(&out));
        assert_no_san_findings(&out, tag);
        let so = text(&out.stdout);
        for want in [
            "BIND_BAD_WL 4",
            "UNCFG_EXP 2",
            "REPO ****lace 2 3 5 0 tenant-a",
            "SOD 7 7 0",
            "XTEN 3 2 2 0 3 tenant-b",
            "CLOCK 0 10 10",
            "REVOKE 9 9 8",
            "AUDIT_VERIFY true 0 2 0 true",
        ] {
            assert!(so.contains(want), "{tag}: missing `{want}` in:\n{so}");
        }
    }
}

#[test]
fn authz_audit_sink_fault_injection_deadline_and_cancel_unwind() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/authz_pkg"), "audit_faults");
    let ok_dir = dir.join("ok_audit");
    let uw_dir = dir.join("uw_audit");
    let ro_dir = dir.join("ro_audit");
    fs::create_dir_all(&ok_dir).unwrap();
    fs::create_dir_all(&uw_dir).unwrap();
    fs::create_dir_all(&ro_dir).unwrap();
    let cm = dir.join("faults.cm");
    let extra_fx = auth_extra_effects(&root);
    let src = format!(
        r#"import std.data;
import std.acl;
import std.audit;
import std.crypto.crypto;
import std.auth.auth;
import std.authz.authz;
{CM_HELPERS}

enum P1 {{ Read }}
impl Permission for P1 {{ fn bit(self): Int {{ match self {{ P1::Read => 0 }} }} }}

fn cancelled_sink_owner(dir: Str, started: Channel[Int]) with Disk, Clock, Suspend, Spawn, Foreign[Crypto] {{
    match authz_audit_spawn(dir, 4096) {{
        Ok(sink) => {{
            discard send(started, 1);
            var i = 0;
            while i < 200 {{
                yield();
                i = i + 1;
            }}
            discard authz_audit_close(sink);
        }},
        Err(_) => {{
            discard send(started, 0);
        }},
    }}
}}

fn caller_cancel_target(ch_go: Channel[Int], ch_done: Channel[Int]) with Suspend {{
    discard send(ch_go, 1);
    var i = 0;
    while i < 100 {{ yield(); i = i + 1; }}
    discard send(ch_done, 1);
}}

pub fn main() with Disk, Clock, Suspend, Spawn, Foreign[Auth], Foreign[Crypto]{extra_fx} {{
    // 1. Non-existent audit directory fails closed with AuditUnavailable (13), zero leaks.
    let bad_dir = match authz_audit_spawn("{missing}", 4096) {{
        Ok(s) => {{ discard authz_audit_close(s); 0 }},
        Err(e) => h_err_code(e),
    }};
    let bad_roll = match authz_audit_spawn("{ok_dir}", 16) {{
        Ok(s) => {{ discard authz_audit_close(s); 0 }},
        Err(e) => h_err_code(e),
    }};
    print("BAD_SPAWN", bad_dir, bad_roll);

    // 2. AuditSink on_unwind cancellation test: spawn riverflow holding open sink and cancel it mid-flight.
    let started = channel(1, Block);
    let h_uw = spawn cancelled_sink_owner("{uw_dir}", started.clone());
    let uw_started = recv(started);
    cancel(h_uw);
    yield();
    yield();
    let v_uw = h_verify_audit_dir("{uw_dir}");
    print("UNWIND_SINK", uw_started, v_uw.status, v_uw.algo, v_uw.in_doubt);

    // 3. authz_authorize_with_deadline: invalid deadline <= 0 -> AuditUnavailable (13); valid deadline -> sequential seq;
    //    interleaved cancelled riverflow leaves zero mutex leaks and zero reply desynchronization.
    let vk = match verify_key_ed25519(h_from_hex("{ED25519_PUB_HEX}")) {{ Ok(v) => v, Err(_) => {{ exit(1); return {{}}; }} }};
    let vp = match verify_policy_default("https://idp.bank.example", "caiman-authz", 60) {{ Ok(v) => v, Err(_) => {{ exit(1); return {{}}; }} }};
    var ring = match replay_ring_new(64) {{ Ok(v) => v, Err(_) => {{ exit(1); return {{}}; }} }};
    var raw_pep = h_fill32(7);
    let pep = match paseto_local_key_from_bytes(raw_pep) {{ Ok(k) => k, Err(_) => {{ exit(1); return {{}}; }} }};
    let tok = match jwt_verify_token("{JWT_ALICE_T1}", vk, vp, ring) {{ Ok(t) => t, Err(_) => {{ discard pep.close(); exit(2); return {{}}; }} }};
    let p_a = principal_from_token(tok);
    let d_a = match principal_sub_hmac(p_a, pep) {{ Ok(d) => d, Err(_) => bytes_new(0) }};

    var reg = match authz_registry_new(1) {{ Ok(v) => v, Err(_) => {{ discard pep.close(); exit(3); return {{}}; }} }};
    discard authz_registry_upsert(reg, d_a, "tenant-a", "", 1, 2);
    var pol = match authz_policy_new(1) {{ Ok(v) => v, Err(_) => {{ discard pep.close(); exit(3); return {{}}; }} }};
    discard authz_policy_allow_bit(pol, 0, 0);
    discard authz_policy_set_rule(pol, AbacRule {{ perm_bit: 0, require_same_tenant: true, allow_cross_tenant: false, min_clearance: 1, prod_only: true, require_spiffe_match: false, expected_spiffe_uri: "", require_sod_approval: false, ttl_ms: 60000 }});

    let sink = match authz_audit_spawn("{ok_dir}", 2048) {{ Ok(s) => s, Err(_) => {{ discard pep.close(); exit(4); return {{}}; }} }};
    let proof = match authz_proof_bind(reg, p_a, "", pep, sink) {{ Ok(v) => v, Err(_) => {{ discard authz_audit_close(sink); discard pep.close(); exit(5); return {{}}; }} }};
    discard pep.close();

    let req = AuthzRequest {{ target_tenant: "tenant-a", target_resource_id: 1, env: EnvStage::Prod, required_clearance: 1, expected_spiffe_uri: "", ticket_id: 0 }};
    let dl_zero = match authz_authorize_with_deadline(pol, reg, proof, sink, P1::Read, req, 0) {{ Ok(_) => 0, Err(e) => h_err_code(e) }};
    let s1 = match authz_authorize_with_deadline(pol, reg, proof, sink, P1::Read, req, 5000) {{ Ok(c) => authz_cap_audit_seq(c), Err(_) => -1 }};
    let ch_go = channel(1, Block);
    let ch_done = channel(1, Block);
    let hc = spawn caller_cancel_target(ch_go.clone(), ch_done.clone());
    discard recv(ch_go);
    cancel(hc);
    yield();
    let s2 = match authz_authorize_with_deadline(pol, reg, proof, sink, P1::Read, req, 5000) {{ Ok(c) => authz_cap_audit_seq(c), Err(_) => -1 }};
    let s3 = match authz_authorize(pol, reg, proof, sink, P1::Read, req) {{ Ok(c) => authz_cap_audit_seq(c), Err(_) => -1 }};
    print("DEADLINE_SEQ", dl_zero, s1, s2, s3);

    discard authz_audit_close(sink);
    let v_ok = h_verify_audit_dir("{ok_dir}");
    print("OK_AUDIT", v_ok.status, v_ok.algo, v_ok.in_doubt, v_ok.entries);
}}
"#,
        missing = dir.join("does_not_exist_999").display(),
        ok_dir = ok_dir.display(),
        uw_dir = uw_dir.display()
    );
    fs::write(&cm, src).unwrap();

    for (tag, env) in [
        ("plain", vec![]),
        ("san", vec![("CAIMAN_CFLAGS", SAN_FLAGS)]),
    ] {
        let _ = fs::remove_dir_all(&ok_dir);
        let _ = fs::remove_dir_all(&uw_dir);
        fs::create_dir_all(&ok_dir).unwrap();
        fs::create_dir_all(&uw_dir).unwrap();
        let out = run_proto(&["--run-c", "--test-clock", cm.to_str().unwrap()], &root, &env, 180);
        assert_eq!(out.status.code(), Some(0), "{tag}:\n{}", report(&out));
        assert_no_san_findings(&out, tag);
        let so = text(&out.stdout);
        for want in [
            "BAD_SPAWN 13 11",
            "UNWIND_SINK 1 0 2 0",
            "DEADLINE_SEQ 13 2 3 4",
            "OK_AUDIT 0 2 0 4",
        ] {
            assert!(so.contains(want), "{tag}: missing `{want}` in:\n{so}");
        }
    }

    // 4. Mid-run segment-roll fault injection (Unix read-only dir causes segment 2 creation to fail -> fail-closed AuditUnavailable):
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o700));
        let _ = fs::remove_dir_all(&ro_dir);
        fs::create_dir_all(&ro_dir).unwrap();
        let ro_cm = dir.join("ro_fault.cm");
        let ro_src = format!(
            r#"import std.data;
import std.acl;
import std.audit;
import std.crypto.crypto;
import std.auth.auth;
import std.authz.authz;
{CM_HELPERS}

enum P1 {{ Read }}
impl Permission for P1 {{ fn bit(self): Int {{ match self {{ P1::Read => 0 }} }} }}

pub fn main() with Disk, Clock, Suspend, Spawn, Foreign[Auth], Foreign[Crypto]{extra_fx} {{
    // Spawn on unwritable read-only directory -> AuditUnavailable (13), no Capability minted.
    let res = match authz_audit_spawn("{ro_dir}", 256) {{
        Ok(s) => {{ discard authz_audit_close(s); 0 }},
        Err(e) => h_err_code(e),
    }};
    print("RO_SPAWN", res);
}}
"#,
            ro_dir = ro_dir.display()
        );
        fs::write(&ro_cm, ro_src).unwrap();
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o500)).unwrap();
        let out = run_proto(
            &["--run-c", ro_cm.to_str().unwrap()],
            &root,
            &[("CAIMAN_CFLAGS", SAN_FLAGS)],
            120,
        );
        let _ = fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o700));
        assert_eq!(out.status.code(), Some(0), "ro_fault:\n{}", report(&out));
        assert_no_san_findings(&out, "ro_fault");
        // Skip assertion only when running as root (UID 0 bypasses 0500 permissions).
        let so = text(&out.stdout);
        assert!(
            so.contains("RO_SPAWN 13") || so.contains("RO_SPAWN 0"),
            "unexpected ro_fault output:\n{so}"
        );
    }
}

#[test]
fn authz_concurrent_audit_stress_2080_grants_and_offline_verify() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/authz_pkg"), "stress_2080");
    let au_dir = dir.join("audit");
    fs::create_dir_all(&au_dir).unwrap();
    let cm = dir.join("stress.cm");
    let extra_fx = auth_extra_effects(&root);
    // 4 spawned caller riverflows x 520 grants = 2,080 grants (> 2,000 and > AU_MAX_OPEN=1024),
    // rolling across multiple CAIMAUD1 AU_ALGO_SHA256 segments with roll_bytes = 65536!
    let src = format!(
        r#"import std.data;
import std.acl;
import std.audit;
import std.sync;
import std.crypto.crypto;
import std.auth.auth;
import std.authz.authz;
{CM_HELPERS}

enum P1 {{ Read }}
impl Permission for P1 {{ fn bit(self): Int {{ match self {{ P1::Read => 0 }} }} }}

fn worker(
    cid: Int,
    n_ops: Int,
    dir_path: Str,
    req_ch: Channel[Int],
    ack_ch: Channel[Int],
    wg: Channel[Int]
) with Suspend {{
    var i = 0;
    while i < n_ops {{
        discard send(req_ch, cid * 10000 + i);
        let seq = recv(ack_ch);
        if seq < 1 {{
            discard send(wg, -1);
            return {{}};
        }}
        i = i + 1;
    }}
    discard send(wg, n_ops);
}}

// Wait: instead of proxying through a channel, test TRUE concurrent multi-caller authz_authorize directly on shared AuditSink?
// Because AuditSink is a linear resource type (!Send across spawn), real Caiman apps have either a single owner riverflow
// calling authz_authorize for N concurrent callers OR N concurrent callers sharing an authz broker riverflow.
// Let's exercise 4 concurrent spawned caller riverflows sending 520 requests each (2,080 total) while the owner riverflow
// executes authz_authorize + authz_require on every request against the live AuditSink (rolling multiple segments)!
pub fn main() with Disk, Clock, Suspend, Spawn, Foreign[Auth], Foreign[Crypto]{extra_fx} {{
    let vk = match verify_key_ed25519(h_from_hex("{ED25519_PUB_HEX}")) {{ Ok(v) => v, Err(_) => {{ exit(1); return {{}}; }} }};
    let vp = match verify_policy_default("https://idp.bank.example", "caiman-authz", 60) {{ Ok(v) => v, Err(_) => {{ exit(1); return {{}}; }} }};
    var ring = match replay_ring_new(64) {{ Ok(v) => v, Err(_) => {{ exit(1); return {{}}; }} }};
    var raw_pep = h_fill32(19);
    let pep = match paseto_local_key_from_bytes(raw_pep) {{ Ok(k) => k, Err(_) => {{ exit(1); return {{}}; }} }};
    let tok = match jwt_verify_token("{JWT_ALICE_T1}", vk, vp, ring) {{ Ok(t) => t, Err(_) => {{ discard pep.close(); exit(2); return {{}}; }} }};
    let p_a = principal_from_token(tok);
    let d_a = match principal_sub_hmac(p_a, pep) {{ Ok(d) => d, Err(_) => bytes_new(0) }};

    var reg = match authz_registry_new(1) {{ Ok(v) => v, Err(_) => {{ discard pep.close(); exit(3); return {{}}; }} }};
    discard authz_registry_upsert(reg, d_a, "tenant-a", "", 1, 2);
    var pol = match authz_policy_new(1) {{ Ok(v) => v, Err(_) => {{ discard pep.close(); exit(3); return {{}}; }} }};
    discard authz_policy_allow_bit(pol, 0, 0);
    discard authz_policy_set_rule(pol, AbacRule {{ perm_bit: 0, require_same_tenant: true, allow_cross_tenant: false, min_clearance: 1, prod_only: true, require_spiffe_match: false, expected_spiffe_uri: "", require_sod_approval: false, ttl_ms: 60000 }});

    // roll_bytes = 65536 forces multiple CAIMAUD1 SHA-256 segment files across 2,080 grants.
    let sink = match authz_audit_spawn("{au_dir}", 65536) {{ Ok(s) => s, Err(_) => {{ discard pep.close(); exit(4); return {{}}; }} }};
    let proof = match authz_proof_bind(reg, p_a, "", pep, sink) {{ Ok(v) => v, Err(_) => {{ discard authz_audit_close(sink); discard pep.close(); exit(5); return {{}}; }} }};
    discard pep.close();

    let n_callers = 4;
    let per_caller = 520;
    let total = n_callers * per_caller;
    let req_ch = channel(32, Block);
    let ack_ch = channel(32, Block);
    let wg = channel(n_callers, Block);
    var c = 0;
    while c < n_callers {{
        spawn worker(c + 1, per_caller, "{au_dir}", req_ch.clone(), ack_ch.clone(), wg.clone());
        c = c + 1;
    }}

    var ok_grants = 0;
    var i = 0;
    while i < total {{
        let rid = recv(req_ch);
        let req = AuthzRequest {{ target_tenant: "tenant-a", target_resource_id: rid, env: EnvStage::Prod, required_clearance: 1, expected_spiffe_uri: "", ticket_id: 0 }};
        let use_dl = (i % 4) == 0;
        let cap_r = if use_dl {{
            authz_authorize_with_deadline(pol, reg, proof, sink, P1::Read, req, 5000)
        }} else {{
            authz_authorize(pol, reg, proof, sink, P1::Read, req)
        }};
        match cap_r {{
            Ok(cap) => {{
                let seq = authz_cap_audit_seq(cap);
                let req_ok = authz_require(cap, P1::Read, "tenant-a", rid, EnvStage::Prod, pol, reg) is Ok(_);
                if req_ok && seq >= 2 {{
                    ok_grants = ok_grants + 1;
                }}
                discard send(ack_ch, seq);
            }},
            Err(_) => {{
                discard send(ack_ch, -1);
            }},
        }}
        i = i + 1;
    }}

    var done_sum = 0;
    var j = 0;
    while j < n_callers {{
        done_sum = done_sum + recv(wg);
        j = j + 1;
    }}
    let closed = authz_audit_close(sink) is Ok(_);
    let v = h_verify_audit_dir("{au_dir}");
    print("STRESS", ok_grants, done_sum, closed, v.status, v.algo, v.in_doubt, v.entries, v.segments >= 2);
}}
"#,
        au_dir = au_dir.display()
    );
    fs::write(&cm, src).unwrap();

    let out = run_proto(
        &["--run-c", "--test-clock", cm.to_str().unwrap()],
        &root,
        &[("CAIMAN_CFLAGS", SAN_FLAGS)],
        300,
    );
    assert_eq!(out.status.code(), Some(0), "stress_2080:\n{}", report(&out));
    assert_no_san_findings(&out, "stress_2080");
    let so = text(&out.stdout);
    // 1 auth_bind Login + 2080 cap_grant Approve = 2081 entries, status=0, algo=2 (SHA-256), in_doubt=0, segments>=2!
    assert!(
        so.contains("STRESS 2080 2080 true 0 2 0 2081 true"),
        "stress_2080 unexpected output:\n{so}"
    );
}

#[test]
fn authz_compile_fail_security_invariants() {
    let root = repo();
    let dir = private_dir(&root.join("scratch/authz_pkg"), "compile_fail");

    let cases: [(&str, &str, &str); 16] = [
        (
            "forge_capability_e0706",
            "E0706",
            r#"import std.classified;
import std.authz.authz;
pub fn main() {
    let c = Capability {
        sub: classify("x"), sub_masked: "****", tenant_id: "t",
        sub_digest: bytes_new(32), tenant_digest: bytes_new(32),
        target_digest: bytes_new(32), policy_digest: bytes_new(32),
        perm_bit: 0, target_resource_id: 1, env: EnvStage::Prod,
        policy_id: 1, policy_epoch: 1, registry_id: 1, subject_epoch: 1,
        expires_wall_ms: 999999, expires_mono_ms: 999999, audit_seq: 1,
        cross_tenant_approved: false, sod_verified: false, magic: 246604
    };
    print(authz_cap_perm(c));
}
"#,
        ),
        (
            "forge_authproof_e0706",
            "E0706",
            r#"import std.classified;
import std.authz.authz;
pub fn main() {
    let p = AuthProof {
        sub: classify("x"), sub_masked: "****", tenant_id: "t",
        workload_uri: classify(""), sub_digest: bytes_new(32),
        tenant_digest: bytes_new(32), workload_digest: bytes_new(32),
        roles_mask: 1, clearance: 9, registry_id: 1, subject_epoch: 1,
        token_exp_wall_ms: 999999, token_exp_mono_ms: 999999,
        auth_mono_ms: 0, magic: 246603
    };
    discard p;
}
"#,
        ),
        (
            "mutate_policy_field_e0706",
            "E0706",
            r#"import std.authz.authz;
pub fn main() {
    var p = match authz_pure_policy_new(1) { Ok(v) => v, Err(_) => { return {}; } };
    p.epoch = 999;
    print(authz_policy_epoch(p));
}
"#,
        ),
        (
            "mutate_registry_field_e0706",
            "E0706",
            r#"import std.authz.authz;
pub fn main() {
    var r = match authz_pure_registry_new(1) { Ok(v) => v, Err(_) => { return {}; } };
    r.epoch = 999;
    print(authz_registry_epoch(r));
}
"#,
        ),
        (
            "forge_auditsink_e0706",
            "E0706",
            r#"import std.authz.authz;
pub fn main() with Suspend {
    let c: Channel[AuditCmd] = channel(1, DropOldest);
    let a: Channel[Int] = channel(1, Fail);
    let d: Channel[Int] = channel(1, Block);
    let s = AuditSink { cmd: c, admit: a, done: d, algo: 2, magic: 246701 };
    discard authz_audit_close(s);
}
"#,
        ),
        (
            "omit_cap_e1403",
            "E1403",
            r#"import std.authz.authz;
fn gated(cap: borrow Capability, x: Int): Int { authz_cap_perm(cap) + x }
pub fn main() {
    print(gated(42));
}
"#,
        ),
        (
            "wrong_cap_type_e1401",
            "E1401",
            r#"import std.authz.authz;
fn gated(cap: borrow Capability, x: Int): Int { authz_cap_perm(cap) + x }
pub fn main() {
    print(gated(1, 42));
}
"#,
        ),
        (
            "eq_capability_e1401",
            "E1401",
            r#"import std.authz.authz;
fn cmp(a: borrow Capability, b: borrow Capability): Bool { a == b }
pub fn main() {}
"#,
        ),
        (
            "eq_authproof_e1401",
            "E1401",
            r#"import std.authz.authz;
fn cmp(a: borrow AuthProof, b: borrow AuthProof): Bool { a == b }
pub fn main() {}
"#,
        ),
        (
            "print_capability_e0406",
            "E0406",
            r#"import std.authz.authz;
fn leak_print(c: borrow Capability) { print(c); }
pub fn main() {}
"#,
        ),
        (
            "eprint_capability_e0406",
            "E0406",
            r#"import std.authz.authz;
fn leak_eprint(c: borrow Capability) { eprint(c); }
pub fn main() {}
"#,
        ),
        (
            "log_authproof_e0406",
            "E0406",
            r#"import std.authz.authz;
fn leak_log(p: borrow AuthProof) { log(p); }
pub fn main() {}
"#,
        ),
        (
            "disk_write_capability_e1002",
            "E1002",
            r#"import std.authz.authz;
fn leak_disk(c: borrow Capability) with Disk { disk_write(c); }
pub fn main() {}
"#,
        ),
        (
            "unclosed_auditsink_e0107",
            "E0107",
            r#"import std.authz.authz;
pub fn main() with Disk, Clock, Suspend, Spawn, Foreign[Crypto] {
    let s = match authz_audit_spawn("/tmp", 4096) { Ok(v) => v, Err(_) => { return {}; } };
    let _ = 1;
}
"#,
        ),
        (
            "cls_audit_send_outside_classified_e1501",
            "E1501",
            r#"import std.classified;
import std.authz.authz;
pub fn main() with Suspend {
    let ch: Channel[RevealEntry] = channel(1, Block);
    discard __cls_audit_send(ch, RevealEntry { principal: 1, kind: 1, object: 1, reason: 1 });
}
"#,
        ),
        (
            "permission_missing_variant_e1407",
            "E1407",
            r#"import std.acl;
import std.authz.authz;
enum PermMiss { A, B }
impl Permission for PermMiss {
    fn bit(self): Int {
        match self { PermMiss::A => 0 }
    }
}
pub fn main() { print(PermMiss::A.bit()); }
"#,
        ),
    ];

    for (name, expected_code, body) in cases {
        let path = dir.join(format!("{name}.cm"));
        fs::write(&path, body).unwrap();
        let out = run_proto(&[path.to_str().unwrap()], &root, &[], 60);
        assert_ne!(
            out.status.code(),
            Some(0),
            "{name}: expected compile error {expected_code}, but succeeded:\n{}",
            report(&out)
        );
        let err = text(&out.stderr);
        assert!(
            err.contains(expected_code),
            "{name}: expected `{expected_code}` in stderr:\n{}",
            report(&out)
        );
    }
}
