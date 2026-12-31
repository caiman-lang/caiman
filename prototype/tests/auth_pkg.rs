//! B-2463 & B-2464: std/auth hardened PASETO v4, JWT/OIDC, bounded dual-engine claims parser,
//! Classified[Str] principal identity, Stage-F2 secret handles, and O(1) ReplayRing.

mod common;

use common::{output_within, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_FLAGS: &str = "-O1 -g -fsanitize=address,undefined -fno-sanitize-recover=undefined -fno-omit-frame-pointer";
const MARKERS: [&str; 4] = ["AddressSanitizer", "LeakSanitizer", "runtime error:", "UndefinedBehaviorSanitizer"];

static RUN_LOCK: Mutex<()> = Mutex::new(());

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("repository root").to_path_buf()
}

fn fresh_dir(name: &str) -> PathBuf {
    let dir = repo().join("scratch").join("auth_pkg").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir {}: {e}", dir.display()));
    dir
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn report(out: &Output) -> String {
    format!("exit {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}", out.status.code(), text(&out.stdout), text(&out.stderr))
}

fn no_findings(out: &Output) {
    let err = text(&out.stderr);
    for m in MARKERS {
        assert!(!err.contains(m), "sanitizer reported `{m}`\n{}", report(out));
    }
}

fn run(args: &[&str], env: &[(&str, &str)], limit: Duration) -> Output {
    let _g = RUN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut cmd = Command::new(BIN);
    cmd.args(args)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env("CAIMAN_STD_ROOT", repo().join("std"));
    for (k, v) in env {
        cmd.env(k, v);
    }
    output_within(&mut cmd, limit, &format!("caiman-proto {}", args.join(" "))).unwrap_or_else(|e| panic!("{e}"))
}

fn write_app(dir: &Path, pkg_name: &str, file_name: &str, src: &str) -> PathBuf {
    std::fs::write(
        dir.join("caiman.toml"),
        format!("package = \"{pkg_name}\"\nlayer = 4\ndepends = [\"std\", \"crypto\", \"auth\"]\n"),
    )
    .expect("caiman.toml");
    let p = dir.join(file_name);
    std::fs::write(&p, src).expect("write .cm");
    p
}

#[test]
fn b2463_package_tests_plain_and_sanitized() {
    let plain = run(&["test", "--engine", "c", "../std/auth/auth.cm"], &[], scaled(300));
    assert_eq!(plain.status.code(), Some(0), "{}", report(&plain));
    assert!(text(&plain.stdout).contains("test result: ok.") && text(&plain.stdout).contains("0 failed; 0 todo; 0 errors; 0 engine diffs"), "{}", report(&plain));

    let san = run(
        &["test", "--engine", "c", "--sanitize", "../std/auth/auth.cm"],
        &[("ASAN_OPTIONS", "detect_leaks=1")],
        scaled(300),
    );
    assert_eq!(san.status.code(), Some(0), "{}", report(&san));
    assert!(text(&san.stdout).contains("ASan+UBSan") && text(&san.stdout).contains("0 failed; 0 todo; 0 errors; 0 engine diffs"), "{}", report(&san));
    no_findings(&san);
}

#[test]
fn b2463_hardened_jwt_attacks_and_es256_rs256() {
    let dir = fresh_dir("jwt_attacks");
    let cm = write_app(&dir, "jwt_attacks_app", "auth_jwt_attacks.cm", r#"import std.crypto.crypto;
import std.crypto.paseto_kdf;
import std.auth.auth;

fn hex_nib(c: Int): Int {
    if c >= 48 && c <= 57 { c - 48 } else if c >= 97 && c <= 102 { c - 87 } else { 0 }
}

fn from_hex(s: Str): Bytes {
    let raw = bytes_from_str(s);
    let n = bytes_len(raw) / 2;
    var out = bytes_new(n);
    var i = 0;
    while i < n {
        bytes_put_be(out, i, 1, hex_nib(widen(bytes_get(raw, i * 2))) * 16 + hex_nib(widen(bytes_get(raw, i * 2 + 1))));
        i = i + 1;
    }
    out
}

fn is_err(r: Result[AuthError, VerifiedToken], want: Int): Bool {
    match r {
        Ok(_) => false,
        Err(e) => match e {
            AuthError::AlgMismatch => want == 1,
            AuthError::BadHeader => want == 2,
            AuthError::BadSignature => want == 3,
            AuthError::LimitExceeded => want == 4,
            AuthError::BadFormat => want == 5,
            _ => false,
        },
    }
}

pub fn main() with Foreign[Crypto], Foreign[CryptoExt], Clock {
    let pol = match verify_policy_default("https://idp.example", "api.caiman", 60) {
        Ok(p) => p,
        Err(_) => { print("pol-err"); return {}; },
    };
    let pol_typ = match verify_policy_new("https://idp.example", "api.caiman", "at+jwt", "", false, false, 60, 300000) {
        Ok(p) => p,
        Err(_) => { print("pol2-err"); return {}; },
    };
    var ring = match replay_ring_new(64) {
        Ok(r) => r,
        Err(_) => { print("ring-err"); return {}; },
    };

    let es_pk = from_hex("04b242308ebf0a0517463c57201e4fb4628e73397ba6add817f82b4f91ca5e403ec63886b18a13872d46357f68d7ff340f8cd8dfc2291f45ebe837e38e93d595d0");
    let es_key = match verify_key_es256(es_pk) { Ok(k) => k, Err(_) => { print("es-key"); return {}; } };
    let es_low = "eyJhbGciOiJFUzI1NiIsImtpZCI6ImVzLTEifQ.eyJpc3MiOiJodHRwczovL2lkcC5leGFtcGxlIiwiYXVkIjoiYXBpLmNhaW1hbiIsInN1YiI6InVzZXItMTIzNDU2NzgiLCJpYXQiOjE3MDAwMDAwMDAsIm5iZiI6MTcwMDAwMDAwMCwiZXhwIjo0MDAwMDAwMDAwfQ.B8OSeKb9_91MiIdxBCnmZx8nbGwKx2bbkRZlVVjzRls0qVZsq03Rigg6E0BrIwbxwguLLXr-Xd4WS0WEW7TP-Q";
    let es_high = "eyJhbGciOiJFUzI1NiIsImtpZCI6ImVzLTEifQ.eyJpc3MiOiJodHRwczovL2lkcC5leGFtcGxlIiwiYXVkIjoiYXBpLmNhaW1hbiIsInN1YiI6InVzZXItMTIzNDU2NzgiLCJpYXQiOjE3MDAwMDAwMDAsIm5iZiI6MTcwMDAwMDAwMCwiZXhwIjo0MDAwMDAwMDAwfQ.B8OSeKb9_91MiIdxBCnmZx8nbGwKx2bbkRZlVVjzRlvLVqmSVLIudvfF7L-U3PkN-ttvgCwZQKbdboU-oK5VWA";
    let es_ok = match jwt_verify_with_kid(es_low, "es-1", es_key, pol, ring) { Ok(_) => true, Err(_) => false };
    let es_high_rej = is_err(jwt_verify_token(es_high, es_key, pol, ring), 3);

    let rs_n = from_hex("c92e5110c9db9862a30fad888fc9c7a4abb6377d3d6f4d16507bae23f65dd5933cdc002cd23efc0a68aae53990647ecad441a2a3bf7d0cdd4307d3691f0b001dea52e0b993a020ba1a533d173bcc67a052ca23e6e279c0a7b5a35e2d71a70c55087042768cb11440ad9d4de87225427aed436b783bb018c0104c8cbaf49aabb249e7e2c35c406555d818d432be6594e7650781a824f95c2f919b529219784ef67c52cd9f05ff744a51f7b3975582821e20504a8f0da11173eda2bc7df1714910d178897e0b7fb8e6fcba6faf691ecdd5cfa60ef90ad4e1c4ee01121ea18a2c1e9e00025d87bc4b671ed32bdb31656cb6861caced4fd77c5597bc3653c8c57961");
    let rs_key = match verify_key_rs256_n_e(rs_n, from_hex("010001")) { Ok(k) => k, Err(_) => { print("rs-key"); return {}; } };
    let rs_tok = "eyJhbGciOiJSUzI1NiIsImtpZCI6InJzLTEiLCJqa3UiOiJodHRwczovL2V2aWwuaW52YWxpZC9qd2tzLmpzb24iLCJ4NXUiOiJodHRwczovL2V2aWwuaW52YWxpZC9jZXJ0LnBlbSJ9.eyJpc3MiOiJodHRwczovL2lkcC5leGFtcGxlIiwiYXVkIjoiYXBpLmNhaW1hbiIsInN1YiI6InVzZXItMTIzNDU2NzgiLCJpYXQiOjE3MDAwMDAwMDAsIm5iZiI6MTcwMDAwMDAwMCwiZXhwIjo0MDAwMDAwMDAwfQ.dpnhVKMz11L-SEjhR-07YDK1rfifGHp2CLqAnVv0bOH7wijwJSs14xh3udcOW1rdtQ2EVJbs7zipC9t80Iru5V5r6yBGaBg4Ksn1jA7xsssWQrng8R9GT6p3CbfEJAweGpFOKLoB9ku2MSyE-MNRHxR8JRzQ_jacXnfeLhsytfOEhAb_P8dsAQEl6ZNMOx599FKssXx35ebO6mwsTa_q1fUg0Puul8AL48YKLf4Kiryk1-Gx_AKJhio9onCr74L_yoSaEbjuwAp1pgNhXfjS3UJTIvqXDgQ02D5dpNTa_gg0yOp6CQIeHKnYWBQOiUoB2nRGzK3FKAsQvpKgJF2oHA";
    let rs_ok = match jwt_verify_with_kid(rs_tok, "rs-1", rs_key, pol, ring) { Ok(_) => true, Err(_) => false };

    // Attack 1: alg: none & HS256 key confusion & PasetoV4Public key passed to JWT
    let alg_none = "eyJhbGciOiJub25lIn0.eyJzdWIiOiJhZG1pbiJ9.AAAA";
    let alg_hs256 = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJhZG1pbiJ9.AAAA";
    let r_none = is_err(jwt_verify_token(alg_none, es_key, pol, ring), 1);
    let r_hs = is_err(jwt_verify_token(alg_hs256, rs_key, pol, ring), 1);
    let p4_key = match verify_key_paseto_v4_public(bytes_new(32)) { Ok(k) => k, Err(_) => { print("p4-key"); return {}; } };
    let r_p4_jwt = is_err(jwt_verify_token(es_low, p4_key, pol, ring), 1);

    // Attack 2: crit: [], crit: ["exp"], crit: null, b64: false
    // {"alg":"ES256","crit":[]} -> eyJhbGciOiJFUzI1NiIsImNyaXQiOltdfQ
    let r_crit_empty = is_err(jwt_verify_token("eyJhbGciOiJFUzI1NiIsImNyaXQiOltdfQ.e30.AAAA", es_key, pol, ring), 2);
    // {"alg":"ES256","crit":["exp"]} -> eyJhbGciOiJFUzI1NiIsImNyaXQiOlsiZXhwIl19
    let r_crit_nonempty = is_err(jwt_verify_token("eyJhbGciOiJFUzI1NiIsImNyaXQiOlsiZXhwIl19.e30.AAAA", es_key, pol, ring), 2);
    // {"alg":"ES256","crit":null} -> eyJhbGciOiJFUzI1NiIsImNyaXQiOm51bGx9
    let r_crit_null = is_err(jwt_verify_token("eyJhbGciOiJFUzI1NiIsImNyaXQiOm51bGx9.e30.AAAA", es_key, pol, ring), 2);
    // {"alg":"ES256","b64":false} -> eyJhbGciOiJFUzI1NiIsImI2NCI6ZmFsc2V9
    let r_b64_false = is_err(jwt_verify_token("eyJhbGciOiJFUzI1NiIsImI2NCI6ZmFsc2V9.e30.AAAA", es_key, pol, ring), 2);

    // Attack 3: typ mismatch, missing kid, invalid kid chars
    let r_typ = is_err(jwt_verify_token(es_low, es_key, pol_typ, ring), 2);
    // {"alg":"ES256"} -> eyJhbGciOiJFUzI1NiJ9 (no kid)
    let r_nokid = is_err(jwt_verify_with_kid("eyJhbGciOiJFUzI1NiJ9.e30.AAAA", "k1", es_key, pol, ring), 2);
    // {"alg":"ES256","kid":"../bad"} -> eyJhbGciOiJFUzI1NiIsImtpZCI6Ii4uL2JhZCJ9
    let r_badkid = match jwt_peek_unverified_kid("eyJhbGciOiJFUzI1NiIsImtpZCI6Ii4uL2JhZCJ9.e30.AAAA") {
        Ok(_) => false,
        Err(AuthError::BadHeader) => true,
        Err(_) => false,
    };

    // Attack 4: oversized header (>4 KiB) & oversized token (>16 KiB)
    var big_h = "";
    var bi = 0;
    while bi < 5500 { big_h = big_h + "A"; bi = bi + 1; }
    let r_bighdr = is_err(jwt_verify_token(big_h + ".e30.AAAA", es_key, pol, ring), 4);
    var big_t = "";
    bi = 0;
    while bi < 16500 { big_t = big_t + "A"; bi = bi + 1; }
    let r_bigtok = is_err(jwt_verify_token(big_t + ".e30.AAAA", es_key, pol, ring), 4);

    // Attack 5: base64url padding '=' and non-canonical trailing bits ("AB" has low 4 bits 0x01 != 0)
    let r_pad = is_err(jwt_verify_token("eyJhbGciOiJFUzI1NiJ9==.e30.AAAA", es_key, pol, ring), 5);
    let r_trail = is_err(jwt_verify_token("eyJhbGciOiJFUzI1NiJ9.e30.AB", es_key, pol, ring), 5);

    print("jwt_hardened", es_ok, es_high_rej, rs_ok, r_none, r_hs, r_p4_jwt, r_crit_empty, r_crit_nonempty, r_crit_null, r_b64_false, r_typ, r_nokid, r_badkid, r_bighdr, r_bigtok, r_pad, r_trail);
}
"#);
    let out = run(
        &["--run-c", cm.to_str().expect("utf8")],
        &[("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", "detect_leaks=1")],
        scaled(300),
    );
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert_eq!(
        text(&out.stdout),
        "jwt_hardened true true true true true true true true true true true true true true true true true\n",
        "{}",
        report(&out)
    );
    no_findings(&out);
}

#[test]
fn b2463_f2_handles_wipe_and_cleanse_on_exit_question_close_cancel() {
    let dir = fresh_dir("f2_cleanse");
    // Note: intentionally uses ONLY Foreign[Auth] + Foreign[Crypto] (NO Foreign[CryptoExt])
    // to prove weak fallback linkage works for authz / oauth callers!
    let cm = write_app(&dir, "f2_cleanse_app", "auth_f2_cleanse.cm", r#"import std.crypto.crypto;
import std.auth.auth;

fn all_zero(b: borrow Bytes): Bool {
    var i = 0;
    while i < bytes_len(b) {
        if widen(bytes_get(b, i)) != 0 { return false; }
        i = i + 1;
    }
    true
}

fn fill_byte(n: Int, v: Int): Bytes {
    var b = bytes_new(n);
    var i = 0;
    while i < n { bytes_put_be(b, i, 1, v); i = i + 1; }
    b
}

fn fail_early_with(): Result[AuthError, Int] with Foreign[Auth], Foreign[Crypto] {
    var raw = fill_byte(32, 0xAB);
    with k = paseto_local_key_from_bytes(raw)? {
        let _ = auth_live_handles();
        var bad = fill_byte(0, 0);
        with s = client_secret_from_bytes(bad)? {
            let _ = auth_live_handles();
            Ok(1)
        }
    }
}

fn held_cancel_worker(ready: Channel[Int], gate: Channel[Int]) with Foreign[Auth], Foreign[Crypto], Suspend {
    var rk = fill_byte(32, 0xCC);
    var rs = fill_byte(16, 0xDD);
    match paseto_local_key_from_bytes(rk) {
        Ok(k) => {
            match client_secret_from_bytes(rs) {
                Ok(s) => {
                    discard send(ready, 1);
                    discard recv(gate);
                    discard s.close();
                },
                Err(_) => {},
            }
            discard k.close();
        },
        Err(_) => {},
    }
}

pub fn main() with Foreign[Auth], Foreign[Crypto], Spawn, Suspend {
    let c0 = auth_cleanse_count();

    // 1. Unconditional wipe on Err paths
    var bad_k = fill_byte(16, 0xAA);
    let err_k = match paseto_local_key_from_bytes(bad_k) { Ok(h) => { discard h.close(); false }, Err(_) => true };
    let wiped_bad_k = all_zero(bad_k);
    var bad_s = fill_byte(5000, 0xBB);
    let err_s = match client_secret_from_bytes(bad_s) { Ok(h) => { discard h.close(); false }, Err(_) => true };
    let wiped_bad_s = all_zero(bad_s);

    // 2. Normal `with` exit + copy_into
    var ok_s = bytes_from_str("super-secret-token");
    var copied = bytes_new(0);
    let copy_ok = match client_secret_from_bytes(ok_s) {
        Ok(s) => {
            let cr = match client_secret_copy_into(s, copied) {
                Ok(n) => n == 18 && bytes_eq_str(copied, "super-secret-token"),
                Err(_) => false,
            };
            discard s.close();
            cr
        },
        Err(_) => false,
    };
    wipe(copied);
    let wiped_ok_s = all_zero(ok_s);

    // 3. `?` early return unwind cleanses k
    let q_err = match fail_early_with() { Ok(_) => false, Err(AuthError::BadKey) => true, Err(_) => false };

    // 4. Riverflow cancel unwind cleanses BOTH PasetoLocalKey and ClientSecret
    let ready: Channel[Int] = channel(1, Block);
    let gate: Channel[Int] = channel(1, Block);
    let h = spawn held_cancel_worker(ready.clone(), gate.clone());
    discard recv(ready);
    let live_during = auth_live_handles();
    cancel(h);
    yield();
    yield();
    let live_after = auth_live_handles();
    let cleansed = auth_cleanse_count() - c0;
    print("f2_cleanse", err_k, wiped_bad_k, err_s, wiped_bad_s, copy_ok, wiped_ok_s, q_err, live_during, live_after, cleansed);
}
"#);
    let out = run(
        &["--run-c", cm.to_str().expect("utf8")],
        &[("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", "detect_leaks=1")],
        scaled(300),
    );
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    // Cleansed count: 1 (ok_s close) + 1 (fail_early_with k) + 2 (cancel worker k + s) = 4
    assert_eq!(
        text(&out.stdout),
        "f2_cleanse true true true true true true true 2 0 4\n",
        "{}",
        report(&out)
    );
    no_findings(&out);
}

#[test]
fn b2464_dual_engine_claims_parser_and_overflow_guards() {
    let dir = fresh_dir("claims_dual");
    let cm = write_app(&dir, "claims_dual_app", "auth_claims_dual.cm", r#"import std.auth.auth;

fn err_eq(r: Result[AuthError, Int], code: Int): Bool {
    match r {
        Ok(_) => false,
        Err(e) => match e {
            AuthError::BadFormat => code == 1,
            AuthError::Expired => code == 2,
            AuthError::NotYetValid => code == 3,
            AuthError::BadIssuer => code == 4,
            AuthError::BadAudience => code == 5,
            AuthError::MissingSubject => code == 6,
            AuthError::TlsFailed => code == 7,
            _ => false,
        },
    }
}

test "claims parser validates iss/aud/sub/exp/nbf/cnf.x5t#S256 identically in interp and C" {
    let pol = verify_policy_new(
        "https://idp.example",
        "api.caiman",
        "",
        "b5bbe0b8f871f91651b85e275d5c658b480b61f319efd9969e978a881b281c60",
        true,
        true,
        60,
        300000
    )?;
    let good = bytes_from_str("{\"iss\":\"https://idp.example\",\"aud\":\"api.caiman\",\"sub\":\"u1\",\"jti\":\"j1\",\"nbf\":1700000000,\"exp\":1700000600,\"cnf\":{\"x5t#S256\":\"tbvguPhx-RZRuF4nXVxli0gLYfMZ79mWnpeKiBsoHGA\"}}");
    check match auth_validate_claims_pure(good, pol, 1700000100000) { Ok(ms) => ms == 1700000600000, Err(_) => false };
    // Skew tolerance within 60s
    check match auth_validate_claims_pure(good, pol, 1699999950000) { Ok(_) => true, Err(_) => false };
    check err_eq(auth_validate_claims_pure(good, pol, 1699999900000), 3);
    check err_eq(auth_validate_claims_pure(good, pol, 1700000660000), 2);
    // Wrong cnf thumbprint fails with TlsFailed
    let bad_cnf = bytes_from_str("{\"iss\":\"https://idp.example\",\"aud\":\"api.caiman\",\"sub\":\"u1\",\"jti\":\"j1\",\"nbf\":1700000000,\"exp\":1700000600,\"cnf\":{\"x5t#S256\":\"0000000000000000000000000000000000000000000000000000000000000000\"}}");
    check err_eq(auth_validate_claims_pure(bad_cnf, pol, 1700000100000), 7);
    // Bad iss / aud / empty sub
    check err_eq(auth_validate_claims_pure(bytes_from_str("{\"iss\":\"https://other\",\"aud\":\"api.caiman\",\"sub\":\"u1\",\"jti\":\"j1\",\"nbf\":1700000000,\"exp\":1700000600}"), pol, 1700000100000), 4);
    check err_eq(auth_validate_claims_pure(bytes_from_str("{\"iss\":\"https://idp.example\",\"aud\":\"other\",\"sub\":\"u1\",\"jti\":\"j1\",\"nbf\":1700000000,\"exp\":1700000600}"), pol, 1700000100000), 5);
    check err_eq(auth_validate_claims_pure(bytes_from_str("{\"iss\":\"https://idp.example\",\"aud\":\"api.caiman\",\"sub\":\"\",\"jti\":\"j1\",\"nbf\":1700000000,\"exp\":1700000600}"), pol, 1700000100000), 6);
}

test "claims parser clamps skew and rejects INT64_MAX/out-of-range timestamps without overflow" {
    let clamped = verify_policy_default("https://idp.example", "api.caiman", 9999)?;
    // max_skew_sec clamped to 300s -> now=1700000900s (300s past exp=1700000600s) is Expired, 299s past is Ok
    let tok = bytes_from_str("{\"iss\":\"https://idp.example\",\"aud\":\"api.caiman\",\"sub\":\"u1\",\"exp\":1700000600}");
    check match auth_validate_claims_pure(tok, clamped, 1700000899000) { Ok(_) => true, Err(_) => false };
    check err_eq(auth_validate_claims_pure(tok, clamped, 1700000900000), 2);
    // Strict constructor rejects out-of-range skew
    check match verify_policy_new("https://idp.example", "api.caiman", "", "", false, false, 301, 60000) {
        Ok(_) => false,
        Err(AuthError::SkewOutOfRange) => true,
        Err(_) => false,
    };
    check match verify_policy_new("https://idp.example", "api.caiman", "", "", false, false, -1, 60000) {
        Ok(_) => false,
        Err(AuthError::SkewOutOfRange) => true,
        Err(_) => false,
    };
    // INT64_MAX, > 4102444800, and negative timestamps fail BadFormat with zero overflow abort!
    check err_eq(auth_validate_claims_pure(bytes_from_str("{\"iss\":\"https://idp.example\",\"aud\":\"api.caiman\",\"sub\":\"u1\",\"exp\":9223372036854775807}"), clamped, 1700000100000), 1);
    check err_eq(auth_validate_claims_pure(bytes_from_str("{\"iss\":\"https://idp.example\",\"aud\":\"api.caiman\",\"sub\":\"u1\",\"exp\":4102444801}"), clamped, 1700000100000), 1);
    check err_eq(auth_validate_claims_pure(bytes_from_str("{\"iss\":\"https://idp.example\",\"aud\":\"api.caiman\",\"sub\":\"u1\",\"exp\":-5}"), clamped, 1700000100000), 1);
    check err_eq(auth_validate_claims_pure(bytes_from_str("{\"iss\":\"https://idp.example\",\"aud\":\"api.caiman\",\"sub\":\"u1\",\"exp\":1700000600,\"nbf\":9223372036854775807}"), clamped, 1700000100000), 1);
}
"#);
    let out = run(&["test", "--engine", "both", cm.to_str().expect("utf8")], &[], scaled(300));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    let so = text(&out.stdout);
    assert!(so.contains("test result: ok.") && so.contains("2 passed; 0 failed; 0 todo; 0 errors; 0 engine diffs") && so.contains("engines interp+c"), "{}", report(&out));
}

#[test]
fn b2464_replay_ring_ttl_eviction_and_flat_memory_100k() {
    let dir = fresh_dir("replay_100k");
    let src_tpl = |iters: usize| -> String {
        format!(r#"import std.classified;
import std.crypto.crypto;
import std.crypto.paseto_kdf;
import std.auth.auth;

pub fn main() with Foreign[Crypto], Foreign[CryptoExt], Clock, Suspend {{
    var ring = match replay_ring_new(64) {{ Ok(r) => r, Err(_) => {{ print("ring-err"); return {{}}; }} }};
    // 1. Duplicate (iss, jti) rejected; different iss allowed; TTL expiry evicts cleanly
    let ok1 = match replay_ring_check_and_insert(ring, "iss-a", "jti-1", 5000) {{ Ok(_) => true, Err(_) => false }};
    let dup1 = match replay_ring_check_and_insert(ring, "iss-a", "jti-1", 5000) {{ Err(AuthError::ReplayDetected) => true, _ => false }};
    let ok_other = match replay_ring_check_and_insert(ring, "iss-b", "jti-1", 5000) {{ Ok(_) => true, Err(_) => false }};
    test_clock_advance(5001);
    let ok_after_exp = match replay_ring_check_and_insert(ring, "iss-a", "jti-1", 5000) {{ Ok(_) => true, Err(_) => false }};

    // 2. Saturation fails closed with LimitExceeded
    var small = match replay_ring_new(16) {{ Ok(r) => r, Err(_) => {{ print("small-err"); return {{}}; }} }};
    var si = 0;
    while si < 16 {{
        discard replay_ring_check_and_insert(small, "iss-s", "k-" + int_str(si), 60000);
        si = si + 1;
    }}
    let sat_fail = match replay_ring_check_and_insert(small, "iss-s", "k-overflow", 60000) {{
        Err(AuthError::LimitExceeded) => true,
        _ => false,
    }};

    // 3. Steady-state rolling checks ({iters} inserts + expirations)
    var bench_ring = match replay_ring_new(256) {{ Ok(r) => r, Err(_) => {{ print("b-err"); return {{}}; }} }};
    var bi = 0;
    var ok_cnt = 0;
    while bi < {iters} {{
        if bi % 128 == 0 {{
            test_clock_advance(1000);
        }}
        match replay_ring_check_and_insert(bench_ring, "iss-load", "id-" + int_str(bi), 500) {{
            Ok(_) => {{ ok_cnt = ok_cnt + 1; }},
            Err(_) => {{}},
        }}
        bi = bi + 1;
    }}

    // 4. Audited principal_sub_reveal (accepts on open channel, refuses on full DropNewest)
    let audit_ok: Channel[RevealEntry] = channel(1, Block);
    let audit_full: Channel[RevealEntry] = channel(1, DropNewest);
    discard send(audit_full, RevealEntry {{ principal: 1, kind: 1, object: 1, reason: 1 }});
    let pol = match verify_policy_default("https://idp.example", "api.caiman", 60) {{ Ok(p) => p, Err(_) => {{ print("pe"); return {{}}; }} }};
    let pk = match verify_key_paseto_v4_public(bytes_from_str("12345678901234567890123456789012")) {{ Ok(k) => k, Err(_) => {{ print("ke"); return {{}}; }} }};
    let _ = pk;
    let tok = "eyJhbGciOiJFZERTQSIsImtpZCI6ImsxIn0.eyJpc3MiOiJodHRwczovL2lkcC5leGFtcGxlIiwiYXVkIjoiYXBpLmNhaW1hbiIsInN1YiI6InVzZXItMTIzNDU2NzgiLCJpYXQiOjE3MDAwMDAwMDAsIm5iZiI6MTcwMDAwMDAwMCwiZXhwIjo0MDAwMDAwMDAwfQ.WTQlF73AxNUN-P0ekvYzrRLAMmSgoKoXj49_gYvFnjVZRKwZ3HG0x6sVbW8wzVc-vGzK-hegFUf09uX_wH8lAA";
    var k1_raw = bytes_new(32);
    // 0EqyMnQrtKs6E2i9RhXk5tAiSrcaAWuvhSCjMsl3hzc in hex = d04ab232742bb4ab3a1368bd4615e4e6d0224ab71a016baf8520a332c9778737
    let k1_hex = bytes_from_str("d04ab232742bb4ab3a1368bd4615e4e6d0224ab71a016baf8520a332c9778737");
    var hi = 0;
    while hi < 32 {{
        let a = widen(bytes_get(k1_hex, hi * 2));
        let b = widen(bytes_get(k1_hex, hi * 2 + 1));
        let va = if a >= 97 {{ a - 87 }} else {{ a - 48 }};
        let vb = if b >= 97 {{ b - 87 }} else {{ b - 48 }};
        bytes_put_be(k1_raw, hi, 1, va * 16 + vb);
        hi = hi + 1;
    }}
    let k1 = match verify_key_ed25519(k1_raw) {{ Ok(k) => k, Err(_) => {{ print("k1e"); return {{}}; }} }};
    let vt = match jwt_verify_token(tok, k1, pol, ring) {{ Ok(t) => t, Err(_) => {{ print("vte"); return {{}}; }} }};
    let pr = principal_from_token(vt);
    let rev_ok = match principal_sub_reveal(pr, audit_ok.clone(), 7, 99, 3) {{ Ok(s) => s == "user-12345678", Err(_) => false }};
    let rev_refused = match principal_sub_reveal(pr, audit_full.clone(), 7, 99, 3) {{ Err(AuditFail::Refused) => true, _ => false }};
    print("replay_ok", ok1, dup1, ok_other, ok_after_exp, sat_fail, ok_cnt, rev_ok, rev_refused);
}}
"#)
    };

    // Compare peak_live_bytes between 10,000 and 100,000 checks via CAIMAN_STATS=1!
    let cm_10k = write_app(&dir, "replay_stats_app", "auth_replay_10k.cm", &src_tpl(10_000));
    let out_10k = run(&["--run-c", "--test-clock", cm_10k.to_str().expect("utf8")], &[("CAIMAN_STATS", "1")], scaled(300));
    assert_eq!(out_10k.status.code(), Some(0), "{}", report(&out_10k));
    assert_eq!(text(&out_10k.stdout), "replay_ok true true true true true 10000 true true\n", "{}", report(&out_10k));

    let cm_100k = write_app(&dir, "replay_stats_app", "auth_replay_100k.cm", &src_tpl(100_000));
    let out_100k = run(&["--run-c", "--test-clock", cm_100k.to_str().expect("utf8")], &[("CAIMAN_STATS", "1")], scaled(300));
    assert_eq!(out_100k.status.code(), Some(0), "{}", report(&out_100k));
    assert_eq!(text(&out_100k.stdout), "replay_ok true true true true true 100000 true true\n", "{}", report(&out_100k));

    let parse_peak = |out: &Output| -> u64 {
        let se = text(&out.stderr);
        let line = se.lines().find(|l| l.starts_with("stats:")).unwrap_or_else(|| panic!("no stats line\n{}", report(out)));
        let tok = line.split_whitespace().find(|t| t.starts_with("peak_live_bytes=")).unwrap_or_else(|| panic!("no peak_live_bytes in {line}"));
        tok.trim_start_matches("peak_live_bytes=").parse::<u64>().unwrap()
    };
    let peak_10k = parse_peak(&out_10k);
    let peak_100k = parse_peak(&out_100k);
    // Steady-state flat memory across 10x scale (10,000 -> 100,000 checks)
    assert!(peak_100k <= peak_10k + 4096, "peak_live_bytes grew from {peak_10k} (10k) to {peak_100k} (100k)");
}

#[test]
fn b2463_b2464_compile_fail_security_barriers() {
    let cases: &[(&str, &str, &str)] = &[
        // E0706: forging opaque VerifyKey / reading opaque VerifyPolicy field outside std/auth
        (
            "cf_e0706_forge_vk",
            "E0706",
            "import std.auth.auth;\npub fn main() { let k = VerifyKey { alg: VerifyAlg::Ed25519, key_bytes: [] }; let _ = k; }\n",
        ),
        (
            "cf_e0706_field_pol",
            "E0706",
            "import std.auth.auth;\npub fn main() { match verify_policy_default(\"i\", \"a\", 10) { Ok(p) => print(p.expected_iss), Err(_) => {} } }\n",
        ),
        // E1505: == and struct field on Stage-F2 PasetoLocalKey / ClientSecret
        (
            "cf_e1505_f2_eq",
            "E1505",
            "import std.auth.auth;\nfn cmp(a: borrow PasetoLocalKey, b: borrow PasetoLocalKey): Bool { a == b }\npub fn main() {}\n",
        ),
        (
            "cf_e1505_f2_struct",
            "E1505",
            "import std.auth.auth;\nstruct Hold { s: ClientSecret }\npub fn main() {}\n",
        ),
        // E0403: !Send on Stage-F2 PasetoLocalKey / ClientSecret across Channel
        (
            "cf_e0403_f2_send",
            "E0403",
            "import std.auth.auth;\nfn bad(s: ClientSecret) with Suspend { let ch: Channel[ClientSecret] = channel(1, Block); discard send(ch, s); }\npub fn main() {}\n",
        ),
        // E0107: unclosed Stage-F2 PasetoLocalKey
        (
            "cf_e0107_f2_unclosed",
            "E0107",
            "import std.auth.auth;\npub fn main() with Foreign[Auth], Foreign[Crypto] { var b = bytes_new(32); match paseto_local_key_from_bytes(b) { Ok(k) => {}, Err(_) => {} } }\n",
        ),
        // E0406: print / eprint / log on AuthPrincipal (holds Classified[Str])
        (
            "cf_e0406_print_principal",
            "E0406",
            "import std.auth.auth;\nfn leak(p: borrow AuthPrincipal) { print(p); }\npub fn main() {}\n",
        ),
        (
            "cf_e0406_eprint_principal",
            "E0406",
            "import std.auth.auth;\nfn leak(p: borrow AuthPrincipal) { eprint(p); }\npub fn main() {}\n",
        ),
        (
            "cf_e0406_log_principal",
            "E0406",
            "import std.auth.auth;\nfn leak(p: borrow AuthPrincipal) { log(p); }\npub fn main() {}\n",
        ),
        // E1002: disk_write on AuthPrincipal
        (
            "cf_e1002_disk_principal",
            "E1002",
            "import std.auth.auth;\nfn leak(p: borrow AuthPrincipal) with Disk { disk_write(p); }\npub fn main() {}\n",
        ),
        // E1401: == on AuthPrincipal and Classified[Bytes]
        (
            "cf_e1401_eq_principal",
            "E1401",
            "import std.auth.auth;\nfn eqp(a: borrow AuthPrincipal, b: borrow AuthPrincipal): Bool { a == b }\npub fn main() {}\n",
        ),
        (
            "cf_e1401_cls_bytes",
            "E1401",
            "import std.classified;\nimport std.auth.auth;\nfn bad(b: Classified[Bytes]) { let _ = b; }\npub fn main() {}\n",
        ),
    ];

    for (name, want_code, src) in cases {
        let dir = fresh_dir(name);
        let cm = write_app(&dir, name, "main.cm", src);
        let out = run(&["--run-c", cm.to_str().expect("utf8")], &[], scaled(60));
        assert!(!out.status.success(), "{name} unexpectedly succeeded:\n{}", report(&out));
        let se = text(&out.stderr);
        assert!(se.contains(want_code), "{name}: expected `{want_code}` in stderr\n{}", report(&out));
    }
}
