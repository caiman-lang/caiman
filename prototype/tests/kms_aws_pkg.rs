//! B-2536: Layer-5 `std/kms_aws` verification suite.
//!
//! Covers:
//! - Pure-Caiman helpers (SigV4 canonical request, header sorting with STS `x-amz-security-token`,
//!   credential scope, date formatting, loopback-only ECS URL validation, `KmsError` mapping)
//!   across `--engine both` (interpreter + C) under `CAIMAN_LINT=deny`.
//! - Official AWS SigV4 vectors (including STS `x-amz-security-token`) + `kms_aws_creds_new` /
//!   `kms_aws_creds_resolve` unconditional `wipe()` (`OPENSSL_cleanse`) under ASan+UBSan+LSan.
//! - Zero-SDK credential chain: env -> EKS IRSA Web Identity STS -> loopback-only ECS metadata ->
//!   shared INI profile, rejecting non-loopback / `http://` ECS URLs fail-closed.
//! - Hermetic loopback TLS 1.3 mock KMS & STS server (H1 keep-alive + H2 ALPN) verifying
//!   `kms_aws_last_reused` (`resp.reused == true`), `GenerateDataKey`/`Decrypt`/`Encrypt`/
//!   `seal_envelope`/`open_envelope`, 200-seed fault injection, `E0706`/`E1504`/`E0107` compile-fail
//!   invariants, and riverflow `cancel()` unwind (`live_handles == 0`, `tls_sessions_live() == 0`).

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
        .expect("repo root")
        .to_path_buf()
}

fn scratch() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| private_dir(&repo().join("scratch/kms_aws_pkg"), "run"))
        .clone()
}

fn fresh_dir(label: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let uid = format!("{}_{}", label, SEQ.fetch_add(1, Ordering::SeqCst));
    let dir = scratch().join(uid);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir test dir");
    dir
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn report(out: &Output) -> String {
    format!(
        "exit={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    )
}

fn assert_clean_san(out: &Output, ctx: &str) {
    let err = text(&out.stderr);
    if let Some(setup_err) = common::sanitizer_setup_error(&err) {
        panic!("{ctx}: {setup_err}\n{}", report(out));
    }
    for m in MARKERS {
        assert!(!err.contains(m), "{ctx}: sanitizer finding `{m}`:\n{}", report(out));
    }
}

fn openssl_in(dir: &Path, args: &[&str]) {
    let out = Command::new("openssl")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("openssl binary must exist");
    assert!(
        out.status.success(),
        "openssl {} failed:\n{}",
        args[0],
        report(&out)
    );
}

fn make_certs(dir: &Path) {
    let ec = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes"];
    fs::write(
        dir.join("leaf.ext"),
        "subjectAltName=DNS:localhost,IP:127.0.0.1\nbasicConstraints=CA:FALSE\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n",
    )
    .expect("write leaf.ext");
    for (ca, ca_key, leaf, leaf_key) in [
        ("ca.pem", "ca.key", "cert.pem", "key.pem"),
        ("ca2.pem", "ca2.key", "cert2.pem", "key2.pem"),
    ] {
        let mut a = vec!["req", "-x509"];
        a.extend(ec);
        a.extend([
            "-keyout", ca_key, "-out", ca, "-days", "2", "-subj", "/CN=KmsAws Test CA",
            "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign",
            "-addext", "subjectKeyIdentifier=hash",
            "-addext", "authorityKeyIdentifier=keyid:always",
        ]);
        openssl_in(dir, &a);
        let mut r = vec!["req", "-new"];
        r.extend(ec);
        r.extend(["-keyout", leaf_key, "-out", "leaf.csr", "-subj", "/CN=localhost"]);
        openssl_in(dir, &r);
        openssl_in(
            dir,
            &[
                "x509", "-req", "-in", "leaf.csr", "-CA", ca, "-CAkey", ca_key,
                "-CAcreateserial", "-out", leaf, "-days", "2", "-extfile", "leaf.ext",
            ],
        );
    }
}

fn write_app_manifest(dir: &Path, deps: &[&str]) {
    let list: Vec<String> = deps.iter().map(|d| format!("\"{d}\"")).collect();
    fs::write(
        dir.join("caiman.toml"),
        format!(
            "package = \"kms_aws_test_app\"\nlayer = 6\ndepends = [{}]\n",
            list.join(", ")
        ),
    )
    .expect("write caiman.toml");
}

fn run_c_file(dir: &Path, file: &str, extra: &[&str], san: bool) -> Output {
    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    let mut cmd = Command::new(BIN);
    cmd.arg("--run-c")
        .args(extra)
        .arg(file)
        .current_dir(dir)
        .env("CAIMAN_STD_ROOT", repo().join("std"))
        .env("CAIMAN_LINT", "deny")
        .env("CAIMAN_CFLAGS", if san { SAN_FLAGS } else { O2_FLAGS })
        .env_remove("SSL_CERT_FILE")
        .env_remove("SSL_CERT_DIR");
    if san {
        cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    }
    let out = output_within(&mut cmd, scaled(240), &format!("caiman-proto --run-c {file}"))
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.status.code(), Some(0), "run-c {file} failed:\n{}", report(&out));
    if san {
        assert_clean_san(&out, file);
    }
    out
}

fn run_both_test_file(dir: &Path, file: &str, extra: &[&str]) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(["test", "--engine", "both"])
        .args(extra)
        .arg(file)
        .current_dir(dir)
        .env("CAIMAN_STD_ROOT", repo().join("std"))
        .env("CAIMAN_LINT", "deny");
    let out = output_within(&mut cmd, scaled(120), &format!("caiman-proto test --engine both {file}"))
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.status.code(), Some(0), "test both {file} failed:\n{}", report(&out));
    assert!(
        text(&out.stdout).contains("0 failed; 0 todo; 0 errors; 0 engine diffs"),
        "{}",
        report(&out)
    );
    out
}

fn run_emit_c(dir: &Path, file: &str, out_c: &str) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(["--emit-c", file, "-o", out_c])
        .current_dir(dir)
        .env("CAIMAN_STD_ROOT", repo().join("std"));
    output_within(&mut cmd, scaled(60), &format!("caiman-proto --emit-c {file}"))
        .unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn t1_b2536_manifest_zero_foreign_zero_allow_and_pure_helpers_dual_engine() {
    // 1. Structural checks: 0 @foreign, 0 allow:, 0 // core: in std/kms_aws/*
    let pkg_dir = repo().join("std/kms_aws");
    for fname in ["sigv4.cm", "credentials.cm", "kms_aws.cm"] {
        let content = fs::read_to_string(pkg_dir.join(fname)).expect("read std/kms_aws file");
        assert!(!content.contains("@foreign"), "{fname} must have 0 @foreign declarations");
        assert!(!content.contains("allow:"), "{fname} must have 0 allow: overrides");
        assert!(!content.contains("// core:"), "{fname} must have 0 // core: comments");
    }

    // 2. Pure-Caiman helpers tested across --engine both under CAIMAN_LINT=deny
    let dir = fresh_dir("t1_pure_both");
    write_app_manifest(&dir, &["std", "crypto", "httpsclient", "kms", "kms_aws"]);
    let src = r#"
import std.data;
import std.httpsclient.hc_types;
import std.kms.kms;
import std.kms_aws.sigv4;
import std.kms_aws.credentials;
import std.kms_aws.kms_aws;

fn err_is_rate(e: KmsError): Bool { match e { KmsError::RateLimited => true, _ => false } }
fn err_is_shred(e: KmsError): Bool { match e { KmsError::KeyShredded => true, _ => false } }
fn err_is_integ(e: KmsError): Bool { match e { KmsError::IntegrityFailed => true, _ => false } }
fn err_is_auth(e: KmsError): Bool { match e { KmsError::AuthFailed => true, _ => false } }
fn err_is_unavail(e: KmsError): Bool { match e { KmsError::BackendUnavailable => true, _ => false } }
fn err_is_inv(e: KmsError): Bool { match e { KmsError::InvalidInput => true, _ => false } }

test "sigv4 date formatting, canonical headers sorting with STS token, and string-to-sign" {
    check kms_aws_amz_date_str(1735495200000) == "20241229T180000Z";
    check kms_aws_date_stamp("20261229T180000Z") == "20261229";
    check kms_aws_date_stamp("bad-date") == "";
    check kms_aws_hex_lower(bytes_from_str("Ab")) == "4162";

    var hp = vb_new(256);
    discard vb_push(hp, bytes_from_str("X-Amz-Target"));
    discard vb_push(hp, bytes_from_str("  TrentService.Decrypt "));
    discard vb_push(hp, bytes_from_str("X-Amz-Security-Token"));
    discard vb_push(hp, bytes_from_str("tok-sts-1"));
    discard vb_push(hp, bytes_from_str("Host"));
    discard vb_push(hp, bytes_from_str("kms.us-east-1.amazonaws.com"));
    discard vb_push(hp, bytes_from_str("Content-Type"));
    discard vb_push(hp, bytes_from_str("application/x-amz-json-1.1"));
    discard vb_push(hp, bytes_from_str("X-Amz-Date"));
    discard vb_push(hp, bytes_from_str("20261229T180000Z"));

    let ch = kms_aws_canonical_headers(hp);
    let sh = kms_aws_signed_headers(hp);
    check sh == "content-type;host;x-amz-date;x-amz-security-token;x-amz-target";
    check ch == "content-type:application/x-amz-json-1.1\nhost:kms.us-east-1.amazonaws.com\nx-amz-date:20261229T180000Z\nx-amz-security-token:tok-sts-1\nx-amz-target:TrentService.Decrypt\n";

    let scope = kms_aws_credential_scope("20261229T180000Z", "us-east-1", "kms");
    check scope == "20261229/us-east-1/kms/aws4_request";
    let creq = kms_aws_canonical_request("POST", "", "", ch, sh, "deadbeef");
    check creq == "POST\n/\n\n" + ch + "\n" + sh + "\ndeadbeef";
    check kms_aws_string_to_sign("20261229T180000Z", scope, "cafe") == "AWS4-HMAC-SHA256\n20261229T180000Z\n20261229/us-east-1/kms/aws4_request\ncafe";
}

test "kms_aws_is_loopback_ecs_url fail-closed checks" {
    check kms_aws_is_loopback_ecs_url("https://127.0.0.1/v2/credentials/abc");
    check kms_aws_is_loopback_ecs_url("https://127.0.0.1:8443/v2/credentials/abc");
    check kms_aws_is_loopback_ecs_url("https://localhost:9000/v2/credentials/abc");
    check kms_aws_is_loopback_ecs_url("https://LOCALHOST/v2/credentials/abc");
    check !kms_aws_is_loopback_ecs_url("http://127.0.0.1:8443/v2/credentials/abc");
    check !kms_aws_is_loopback_ecs_url("http://localhost:8443/v2/credentials/abc");
    check !kms_aws_is_loopback_ecs_url("https://user@127.0.0.1:8443/v2/credentials/abc");
    check !kms_aws_is_loopback_ecs_url("https://metadata.aws.invalid/latest/meta-data");
    let link_local = "https://" + "169" + "." + "254" + ".169.254/v2/credentials";
    check !kms_aws_is_loopback_ecs_url(link_local);
    check !kms_aws_is_loopback_ecs_url("https://127.0.0.1:8443/v2#frag");
    check !kms_aws_is_loopback_ecs_url("");
}

test "kms_aws_map_http_error and kms_aws_map_https_error deterministic mapping" {
    check err_is_rate(kms_aws_map_http_error(429, bytes_from_str("{}")));
    check err_is_rate(kms_aws_map_http_error(400, bytes_from_str("{\"__type\":\"ThrottlingException\"}")));
    check err_is_rate(kms_aws_map_http_error(400, bytes_from_str("{\"__type\":\"ProvisionedThroughputExceededException\"}")));
    check err_is_auth(kms_aws_map_http_error(401, bytes_from_str("{}")));
    check err_is_auth(kms_aws_map_http_error(403, bytes_from_str("{}")));
    check err_is_auth(kms_aws_map_http_error(400, bytes_from_str("{\"__type\":\"ExpiredTokenException\"}")));
    check err_is_auth(kms_aws_map_http_error(400, bytes_from_str("{\"__type\":\"AccessDeniedException\"}")));
    check err_is_auth(kms_aws_map_http_error(400, bytes_from_str("{\"__type\":\"UnrecognizedClientException\"}")));
    check err_is_auth(kms_aws_map_http_error(400, bytes_from_str("{\"__type\":\"InvalidSignatureException\"}")));
    check err_is_shred(kms_aws_map_http_error(400, bytes_from_str("{\"__type\":\"KMSInvalidStateException\"}")));
    check err_is_shred(kms_aws_map_http_error(400, bytes_from_str("{\"__type\":\"DisabledException\"}")));
    check err_is_shred(kms_aws_map_http_error(400, bytes_from_str("{\"__type\":\"NotFoundException\"}")));
    check err_is_shred(kms_aws_map_http_error(400, bytes_from_str("{\"KeyState\":\"PendingDeletion\"}")));
    check err_is_integ(kms_aws_map_http_error(400, bytes_from_str("{\"__type\":\"InvalidCiphertextException\"}")));
    check err_is_unavail(kms_aws_map_http_error(500, bytes_from_str("{}")));
    check err_is_unavail(kms_aws_map_http_error(503, bytes_from_str("{}")));
    check err_is_unavail(kms_aws_map_http_error(302, bytes_from_str("{}")));
    check err_is_inv(kms_aws_map_http_error(400, bytes_from_str("{\"__type\":\"ValidationException\"}")));
    check err_is_inv(kms_aws_map_https_error(HttpsError::InvalidUrl));
    check err_is_unavail(kms_aws_map_https_error(HttpsError::ResponseTimeout));
    check err_is_unavail(kms_aws_map_https_error(HttpsError::VerifyFailed));
}
"#;
    fs::write(dir.join("t1_pure.cm"), src).expect("write t1_pure.cm");
    run_both_test_file(&dir, "t1_pure.cm", &[]);
}

#[test]
fn t2_b2536_sigv4_vectors_sts_and_creds_wipe_sanitized() {
    let dir = fresh_dir("t2_sigv4_wipe");
    write_app_manifest(&dir, &["std", "crypto", "tls", "kms", "kms_aws"]);
    let src = r#"
import std.data;
import std.crypto.crypto;
import std.kms.kms;
import std.kms_aws.sigv4;
import std.kms_aws.credentials;

fn all_zero(b: borrow Bytes): Bool {
    let n = bytes_len(b);
    var i = 0;
    while i < n {
        if widen(bytes_get(b, i)) != 0 { return false; }
        i = i + 1;
    }
    true
}

fn as_str(b: borrow Bytes): Str {
    match str_from_bytes(b) { Ok(s) => s, Err(_) => "" }
}

fn run_vectors(sk_raw: borrow Bytes, out: var Bytes) with Foreign[Crypto] {
    let r1 = AwsSigV4Req {
        access_key_id: "AKIDEXAMPLE", region: "us-east-1", service: "iam", amz_date: "20150830T123600Z",
        method: "GET", canonical_uri: "/", canonical_query: "Action=ListUsers&Version=2010-05-08",
        canonical_headers: "content-type:application/x-www-form-urlencoded; charset=utf-8\nhost:iam.amazonaws.com\nx-amz-date:20150830T123600Z\n",
        signed_headers: "content-type;host;x-amz-date",
    };
    if kms_aws_sigv4_sign_into(sk_raw, r1, bytes_new(0), out) is Err(_) { exit(2); }
    let want1 = "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/iam/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=5d672d79c15b13162d9279b0855cfba6789a8edb4c82c400e06b5924a6f2b5d7";
    let v1_ok = as_str(out) == want1;

    let r2 = AwsSigV4Req {
        access_key_id: "AKIDEXAMPLE", region: "us-east-1", service: "service", amz_date: "20150830T123600Z",
        method: "GET", canonical_uri: "/", canonical_query: "",
        canonical_headers: "host:example.amazonaws.com\nx-amz-date:20150830T123600Z\n",
        signed_headers: "host;x-amz-date",
    };
    if kms_aws_sigv4_sign_into(sk_raw, r2, bytes_new(0), out) is Err(_) { exit(3); }
    let want2 = "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, SignedHeaders=host;x-amz-date, Signature=5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31";
    let v2_ok = as_str(out) == want2;

    let r3 = AwsSigV4Req {
        access_key_id: "AKIDEXAMPLE", region: "us-east-1", service: "kms", amz_date: "20261229T180000Z",
        method: "POST", canonical_uri: "/", canonical_query: "",
        canonical_headers: "content-type:application/x-amz-json-1.1\nhost:kms.us-east-1.amazonaws.com\nx-amz-date:20261229T180000Z\nx-amz-target:TrentService.GenerateDataKey\n",
        signed_headers: "content-type;host;x-amz-date;x-amz-target",
    };
    let kms_pay = bytes_from_str("{\"KeyId\":\"alias/caiman-pii\",\"KeySpec\":\"AES_256\"}");
    if kms_aws_sigv4_sign_into(sk_raw, r3, kms_pay, out) is Err(_) { exit(4); }
    let want3 = "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20261229/us-east-1/kms/aws4_request, SignedHeaders=content-type;host;x-amz-date;x-amz-target, Signature=8b77af5cf7cfa29adde12dfefdef45df5f3b871546badad7ed910b50e091f142";
    let v3_ok = as_str(out) == want3;

    let sts_tok = bytes_from_str("IQoJb3JpZ2luX2VjEJ//////////wEaCXVzLWVhc3QtMSJHMEUCIQCai_test_sts_token_01");
    let meta4 = AwsKmsSignMeta {
        access_key_id: "AKIDEXAMPLE", region: "us-east-1", service: "kms", amz_date: "20261229T180000Z",
        method: "POST", canonical_uri: "/", canonical_query: "", host: "kms.us-east-1.amazonaws.com",
        content_type: "application/x-amz-json-1.1", amz_target: "TrentService.GenerateDataKey",
    };
    if kms_aws_sigv4_sign_kms_into(sk_raw, sts_tok, meta4, kms_pay, out) is Err(_) { exit(5); }
    let want4 = "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20261229/us-east-1/kms/aws4_request, SignedHeaders=content-type;host;x-amz-date;x-amz-security-token;x-amz-target, Signature=f547b498faee62822697df168615871a2bb54a93b9166eadc112f4adc4313022";
    let v4_ok = as_str(out) == want4;
    wipe(out);
    print("VECTORS", v1_ok, v2_ok, v3_ok, v4_ok, all_zero(out));
}

fn run_creds_wipe() with Foreign[Kms], Foreign[Crypto] {
    var sk_ok = bytes_from_str("wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY");
    var st_ok = bytes_from_str("sts-session-token-value-01");
    let creds = match kms_aws_creds_new_expiring("TEST_KEY_ID_01", sk_ok, st_ok, 10000, AwsCredSource::Static) {
        Ok(c) => c, Err(_) => { exit(6); return {}; },
    };
    let ok_wiped = all_zero(sk_ok) && all_zero(st_ok);
    let exp_checks = !kms_aws_creds_expired(creds, 9000, 500)
        && kms_aws_creds_expired(creds, 9500, 500)
        && kms_aws_creds_expired(creds, 10000, 0)
        && kms_aws_creds_expired(creds, 9223372036854775807, 10);
    kms_aws_creds_close(creds);

    var sk_static = bytes_from_str("static-never-expiring-key-01");
    var st_static = bytes_new(0);
    let screds = match kms_aws_creds_new("TEST_STATIC_01", sk_static, st_static) {
        Ok(c) => c, Err(_) => { exit(7); return {}; },
    };
    let static_never_exp = !kms_aws_creds_expired(screds, 9223372036854775807, 10);
    kms_aws_creds_close(screds);

    var sk_err = bytes_from_str("sensitive-secret-on-err-path");
    var st_err = bytes_from_str("sensitive-session-on-err-path");
    let err_rejected = match kms_aws_creds_new("", sk_err, st_err) {
        Ok(c) => { kms_aws_creds_close(c); false },
        Err(KmsError::InvalidInput) => true,
        Err(_) => false,
    };
    print("WIPE_CREDS", ok_wiped, exp_checks && static_never_exp, err_rejected, all_zero(sk_err) && all_zero(st_err), kms_debug_live_handles());
}

pub fn main() with Foreign[Kms], Foreign[Crypto] {
    let sk_raw = bytes_from_str("wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY");
    var out = match secret_new(512) { Ok(b) => b, Err(_) => { exit(1); return {}; } };
    run_vectors(sk_raw, out);
    run_creds_wipe();
}
"#;
    fs::write(dir.join("t2_sigv4_wipe.cm"), src).expect("write t2");
    for san in [false, true] {
        let out = run_c_file(&dir, "t2_sigv4_wipe.cm", &[], san);
        let s = text(&out.stdout);
        assert!(s.contains("VECTORS true true true true true"), "{s}");
        assert!(s.contains("WIPE_CREDS true true true true 0"), "{s}");
    }
}

#[test]
fn t3_b2536_zero_sdk_credential_chain_irsa_ecs_profile_sanitized() {
    let dir = fresh_dir("t3_cred_chain");
    make_certs(&dir);
    write_app_manifest(
        &dir,
        &["std", "crypto", "tls", "httpsclient", "kms", "kms_aws"],
    );
    let port = free_ports(1)[0];

    fs::write(dir.join("irsa_jwt.txt"), "aaaa.bbbb.cccc\n")
        .expect("write jwt");
    let ini_content = "[default]\naws_access_key_id = TEST_DEF_KEY\naws_secret_access_key = aaaabbbbccccdddd1111\n\n[prod]\naws_access_key_id = TEST_PROD_KEY\naws_secret_access_key = eeeeffffgggghhhh2222\naws_session_token = iiiijjjjkkkkllll2222\n";
    fs::write(dir.join("aws_creds.ini"), ini_content).expect("write ini");

    let src = format!(
        r#"
import std.data;
import std.io;
import std.http;
import std.crypto.crypto;
import std.tls.tls;
import std.kms.kms;
import std.kms_aws.credentials;

fn all_zero(b: borrow Bytes): Bool {{
    let n = bytes_len(b);
    var i = 0;
    while i < n {{
        if widen(bytes_get(b, i)) != 0 {{ return false; }}
        i = i + 1;
    }}
    true
}}

fn srv_send_all(c: borrow Conn, s: borrow TlsSession, buf: borrow Bytes) with Foreign[Tls], Net, Suspend, Clock {{
    var off = 0;
    let n = bytes_len(buf);
    while off < n {{
        match tls_send(c, s, buf, off, n - off, 4000) {{
            Ok(k) => {{ if k <= 0 {{ return {{}}; }} off = off + k; }},
            Err(_) => {{ return {{}}; }},
        }}
    }}
}}

fn srv_reply(c: borrow Conn, s: borrow TlsSession, code: Int, ctype: Str, body: Str) with Foreign[Tls], Net, Suspend, Clock {{
    let bb = bytes_from_str(body);
    var w = bytes_with_cap(128 + bytes_len(bb));
    discard http_w_status(w, 11, code);
    io_w_text(w, "Content-Type: " + ctype + "\r\nConnection: close\r\n");
    discard http_w_content_length(w, bytes_len(bb));
    http_w_head_end(w);
    io_w_bytes(w, bb);
    srv_send_all(c, s, w);
}}

fn srv_handle_one(c: borrow Conn, s: borrow TlsSession): Bool with Foreign[Tls], Net, Suspend, Clock {{
    var st = http_new(0, 32768, 8192, 64, 65536, 0);
    var rb = bytes_new(8192);
    var body = bytes_with_cap(4096);
    var done = false;
    while !done {{
        let ev = http_next(st);
        if ev == 0 {{
            match tls_recv(c, s, rb, 4000) {{
                Ok(n) => {{ if n > 0 {{ discard http_feed(st, rb, 0, n); }} else {{ http_end(st); done = true; }} }},
                Err(_) => {{ done = true; }},
            }}
        }} else if ev == 4 {{ discard http_body_into(st, body); }}
        else if ev == 5 || ev < 0 {{ done = true; }}
    }}
    var tb = bytes_with_cap(256);
    http_target_into(st, tb);
    let target = match str_from_bytes(tb) {{ Ok(t) => t, Err(_) => "" }};
    var ab = bytes_with_cap(256);
    let has_auth = http_header_get(st, bytes_from_str("authorization"), ab);
    var keep = true;
    if target == "/__stop" {{
        keep = false;
        srv_reply(c, s, 200, "application/json", "{{\"stopped\":true}}");
    }} else if target == "/sts" {{
        let ok_form = bd_find(body, bytes_from_str("AssumeRoleWithWebIdentity"), 0) >= 0
            && bd_find(body, bytes_from_str("WebIdentityToken=aaaa.bbbb.cccc"), 0) >= 0;
        if ok_form {{
            srv_reply(c, s, 200, "text/xml",
                "<AssumeRoleWithWebIdentityResponse><AssumeRoleWithWebIdentityResult><Credentials>"
                + "<AccessKeyId>TEST_STS_KEY_01</AccessKeyId><SecretAccessKey>sts-secret-val-01</SecretAccessKey>"
                + "<SessionToken>sts-sess-tok-01</SessionToken><Expiration>2030-01-01T00:00:00Z</Expiration>"
                + "</Credentials></AssumeRoleWithWebIdentityResult></AssumeRoleWithWebIdentityResponse>");
        }} else {{ srv_reply(c, s, 403, "text/xml", "<Error><Code>AccessDenied</Code></Error>"); }}
    }} else if target == "/ecs/ok" && has_auth && bytes_eq_str(ab, "ecs-bearer-token-01") {{
        srv_reply(c, s, 200, "application/json",
            "{{\"AccessKeyId\":\"TEST_ECS_KEY_01\",\"SecretAccessKey\":\"ecs-secret-val-01\",\"Token\":\"ecs-sess-tok-01\",\"Expiration\":\"2030-01-02T00:00:00Z\"}}");
    }} else {{
        srv_reply(c, s, 403, "application/json", "{{\"message\":\"forbidden\"}}");
    }}
    discard tls_shutdown_send(c, s, 500);
    keep
}}

fn mock_sts_ecs_server(ready: Channel[Int], srv_done: Channel[Int], port: Int) with Foreign[Tls], Net, Suspend, Clock {{
    let sctx = match tls_ctx_server("cert.pem", "key.pem") {{ Ok(id) => id, Err(_) => {{ discard send(ready, -1); return {{}}; }} }};
    let lis = match tcp_listen_at("127.0.0.1", port) {{ Ok(l) => l, Err(_) => {{ discard send(ready, -1); return {{}}; }} }};
    discard send(ready, 1);
    var running = true;
    while running {{
        let c = match tcp_accept(lis) {{ Ok(conn) => conn, Err(_) => {{ break; }} }};
        match tls_session_new(sctx, "") {{
            Some(s) => {{
                if tls_accept(c, s, 4000) is Ok(_) {{ running = srv_handle_one(c, s); }}
                discard s.close();
            }},
            None => {{}},
        }}
        discard c.close();
    }}
    discard lis.close();
    discard send(srv_done, 1);
}}

fn base_cfg(ca: Str): AwsCredChainConfig {{
    AwsCredChainConfig {{
        env_access_key_id: "",
        env_region: "us-east-1",
        web_identity_token_file: "",
        role_arn: "",
        role_session_name: "tw45-session",
        sts_endpoint_https: "",
        ecs_base_url_https: "",
        ecs_relative_uri: "",
        ecs_full_uri: "",
        shared_credentials_file: "",
        profile_name: "",
        ca_cert_path: ca,
        deadline_ms: 4000,
        refresh_skew_ms: 300000,
    }}
}}

fn is_src(c: borrow AwsIamCredentials, want: Int): Bool {{
    match kms_aws_creds_source(c) {{
        AwsCredSource::Static => want == 0,
        AwsCredSource::Env => want == 1,
        AwsCredSource::WebIdentitySts => want == 2,
        AwsCredSource::EcsMetadata => want == 3,
        AwsCredSource::SharedProfile => want == 4,
    }}
}}

fn test_env_and_sts(ep: Str): Bool with Foreign[Kms], Foreign[Crypto], Foreign[Dns], Foreign[Tls], Disk, Net, Suspend, Clock, Spawn {{
    let c1_cfg = AwsCredChainConfig {{
        env_access_key_id: "TEST_ENV_KEY_01", env_region: "us-east-1", web_identity_token_file: "", role_arn: "",
        role_session_name: "", sts_endpoint_https: "", ecs_base_url_https: "", ecs_relative_uri: "", ecs_full_uri: "",
        shared_credentials_file: "", profile_name: "", ca_cert_path: "ca.pem", deadline_ms: 4000, refresh_skew_ms: 300000,
    }};
    var es1 = bytes_from_str("env-secret-value-01");
    var et1 = bytes_from_str("env-session-token-01");
    var ea1 = bytes_from_str("ecs-unused-auth-01");
    let env_c = match kms_aws_creds_resolve(c1_cfg, es1, et1, ea1) {{ Ok(c) => c, Err(_) => {{ exit(2); return false; }} }};
    let env_ok = is_src(env_c, 1) && kms_aws_creds_access_key_id(env_c) == "TEST_ENV_KEY_01"
        && all_zero(es1) && all_zero(et1) && all_zero(ea1);
    kms_aws_creds_close(env_c);

    let c2_cfg = AwsCredChainConfig {{
        env_access_key_id: "", env_region: "us-east-1", web_identity_token_file: "irsa_jwt.txt",
        role_arn: "arn:aws:iam::123456789012:role/caiman-kms-role", role_session_name: "caiman-test",
        sts_endpoint_https: ep + "/sts", ecs_base_url_https: "", ecs_relative_uri: "", ecs_full_uri: "",
        shared_credentials_file: "", profile_name: "", ca_cert_path: "ca.pem", deadline_ms: 4000, refresh_skew_ms: 300000,
    }};
    var es2 = bytes_new(0); var et2 = bytes_new(0); var ea2 = bytes_new(0);
    let sts_c = match kms_aws_creds_resolve(c2_cfg, es2, et2, ea2) {{ Ok(c) => c, Err(_) => {{ exit(3); return false; }} }};
    let sts_ok = is_src(sts_c, 2) && kms_aws_creds_access_key_id(sts_c) == "TEST_STS_KEY_01" && kms_aws_creds_expires_at_ms(sts_c) > 0;
    kms_aws_creds_close(sts_c);
    env_ok && sts_ok
}}

fn test_ecs_and_ini(ep: Str, port: Int): Bool with Foreign[Kms], Foreign[Crypto], Foreign[Dns], Foreign[Tls], Disk, Net, Suspend, Clock, Spawn {{
    let c3_cfg = AwsCredChainConfig {{
        env_access_key_id: "", env_region: "us-east-1", web_identity_token_file: "", role_arn: "", role_session_name: "",
        sts_endpoint_https: "", ecs_base_url_https: ep, ecs_relative_uri: "/ecs/ok", ecs_full_uri: "",
        shared_credentials_file: "", profile_name: "", ca_cert_path: "ca.pem", deadline_ms: 4000, refresh_skew_ms: 300000,
    }};
    var es3 = bytes_new(0); var et3 = bytes_new(0); var ea3 = bytes_from_str("ecs-bearer-token-01");
    let ecs_c = match kms_aws_creds_resolve(c3_cfg, es3, et3, ea3) {{ Ok(c) => c, Err(_) => {{ exit(4); return false; }} }};
    let ecs_ok = is_src(ecs_c, 3) && kms_aws_creds_access_key_id(ecs_c) == "TEST_ECS_KEY_01"
        && kms_aws_creds_expires_at_ms(ecs_c) > 0 && all_zero(ea3);
    kms_aws_creds_close(ecs_c);

    let bad_http = AwsCredChainConfig {{
        env_access_key_id: "", env_region: "us-east-1", web_identity_token_file: "", role_arn: "", role_session_name: "",
        sts_endpoint_https: "", ecs_base_url_https: "http://127.0.0.1:" + int_str(port), ecs_relative_uri: "/ecs/ok", ecs_full_uri: "",
        shared_credentials_file: "", profile_name: "", ca_cert_path: "ca.pem", deadline_ms: 2000, refresh_skew_ms: 300000,
    }};
    var es_b = bytes_new(0); var et_b = bytes_new(0); var ea_b = bytes_from_str("must-be-wiped");
    let rej1 = match kms_aws_creds_resolve(bad_http, es_b, et_b, ea_b) {{
        Ok(c) => {{ kms_aws_creds_close(c); false }}, Err(KmsError::AuthFailed) => true, Err(_) => false,
    }};
    let bad_host = AwsCredChainConfig {{
        env_access_key_id: "", env_region: "us-east-1", web_identity_token_file: "", role_arn: "", role_session_name: "",
        sts_endpoint_https: "", ecs_base_url_https: "", ecs_relative_uri: "", ecs_full_uri: "https://metadata.aws.invalid/ecs",
        shared_credentials_file: "", profile_name: "", ca_cert_path: "ca.pem", deadline_ms: 2000, refresh_skew_ms: 300000,
    }};
    var es_b2 = bytes_new(0); var et_b2 = bytes_new(0); var ea_b2 = bytes_from_str("must-be-wiped-2");
    let rej2 = match kms_aws_creds_resolve(bad_host, es_b2, et_b2, ea_b2) {{
        Ok(c) => {{ kms_aws_creds_close(c); false }}, Err(KmsError::AuthFailed) => true, Err(_) => false,
    }};
    let c4_cfg = AwsCredChainConfig {{
        env_access_key_id: "", env_region: "us-east-1", web_identity_token_file: "", role_arn: "", role_session_name: "",
        sts_endpoint_https: "", ecs_base_url_https: "", ecs_relative_uri: "", ecs_full_uri: "",
        shared_credentials_file: "aws_creds.ini", profile_name: "prod", ca_cert_path: "ca.pem", deadline_ms: 2000, refresh_skew_ms: 300000,
    }};
    var es4 = bytes_new(0); var et4 = bytes_new(0); var ea4 = bytes_new(0);
    let ini_c = match kms_aws_creds_resolve(c4_cfg, es4, et4, ea4) {{ Ok(c) => c, Err(_) => {{ exit(5); return false; }} }};
    let ini_ok = is_src(ini_c, 4) && kms_aws_creds_access_key_id(ini_c) == "TEST_PROD_KEY";
    kms_aws_creds_close(ini_c);
    ecs_ok && rej1 && rej2 && all_zero(ea_b) && all_zero(ea_b2) && ini_ok
}}

pub fn main() with Foreign[Kms], Foreign[Crypto], Foreign[Dns], Foreign[Tls], Disk, Net, Suspend, Clock, Spawn {{
    let port = {port};
    let ep = "https://127.0.0.1:" + int_str(port);
    let ready: Channel[Int] = channel(1, Block);
    let srv_done: Channel[Int] = channel(1, Block);
    discard spawn mock_sts_ecs_server(ready.clone(), srv_done.clone(), port);
    if recv(ready) != 1 {{ exit(1); }}
    let p1 = test_env_and_sts(ep);
    let p2 = test_ecs_and_ini(ep, port);
    var stop_resp = bytes_with_cap(64);
    discard kms_https_post_json(ep + "/__stop", "ca.pem", bytes_from_str("Content-Type: application/json\r\n"), bytes_from_str("{{}}"), 3000, stop_resp);
    discard recv(srv_done);
    print("CHAIN", p1, p2);
    print("CLEAN", kms_debug_live_handles(), tls_sessions_live());
}}
"#
    );
    fs::write(dir.join("t3_chain.cm"), src).expect("write t3");
    for san in [false, true] {
        let out = run_c_file(&dir, "t3_chain.cm", &[], san);
        let s = text(&out.stdout);
        assert!(s.contains("CHAIN true true"), "{s}");
        assert!(s.contains("CLEAN 0 0"), "{s}");
    }
}

#[test]
fn t4_b2536_pooled_https_h1_h2_reuse_envelope_and_cancel_unwind() {
    let dir = fresh_dir("t4_pooled_e2e");
    make_certs(&dir);
    write_app_manifest(
        &dir,
        &["std", "crypto", "tls", "h2", "kms", "kms_aws"],
    );
    let ports = free_ports(2);
    let p_h1 = ports[0];
    let p_h2 = ports[1];

    let src = format!(
        r#"
import std.data;
import std.io;
import std.http;
import std.json;
import std.crypto.crypto;
import std.crypto.paseto_kdf;
import std.tls.tls;
import std.h2.frame;
import std.h2.fsm;
import std.h2.hpack;
import std.kms.kms;
import std.kms_aws.credentials;
import std.kms_aws.kms_aws;

fn subj(tag: Int): Bytes {{
    var b = bytes_new(32);
    var i = 0;
    while i < 32 {{ bytes_put_be(b, i, 1, (tag * 17 + i) % 256); i = i + 1; }}
    b
}}

fn srv_send_all(c: borrow Conn, s: borrow TlsSession, buf: borrow Bytes) with Foreign[Tls], Net, Suspend, Clock {{
    var off = 0;
    let n = bytes_len(buf);
    while off < n {{
        match tls_send(c, s, buf, off, n - off, 5000) {{
            Ok(k) => {{ if k <= 0 {{ return {{}}; }} off = off + k; }},
            Err(_) => {{ return {{}}; }},
        }}
    }}
}}

fn jstr(b: borrow Bytes, key: Str): Str {{
    let pos = js_obj_get(b, js_skip_ws(b, 0), bytes_from_str(key));
    if pos < 0 {{ return ""; }}
    var out = bytes_with_cap(512);
    if !js_str_into(b, pos, out) {{ return ""; }}
    match str_from_bytes(out) {{ Ok(s) => s, Err(_) => "" }}
}}

fn jctx_subj(b: borrow Bytes): Str {{
    let root = js_skip_ws(b, 0);
    let ep = js_obj_get(b, root, bytes_from_str("EncryptionContext"));
    if ep < 0 {{ return ""; }}
    let vp = js_obj_get(b, ep, bytes_from_str("subject_key_id"));
    if vp < 0 {{ return ""; }}
    var out = bytes_with_cap(128);
    if !js_str_into(b, vp, out) {{ return ""; }}
    match str_from_bytes(out) {{ Ok(s) => s, Err(_) => "" }}
}}

fn handle_kms_op(amz_t: Str, auth_ok: Bool, has_sts: Bool, body: borrow Bytes): Str {{
    if !auth_ok {{ return "403:{{\"__type\":\"UnrecognizedClientException\"}}"; }}
    if amz_t == "TrentService.GenerateDataKey" {{
        var dk = bytes_new(32);
        var k = 0;
        while k < 32 {{ bytes_put_be(dk, k, 1, (k * 11 + 3) % 256); k = k + 1; }}
        let b64 = match str_from_bytes(kms_b64_encode(dk)) {{ Ok(x) => x, Err(_) => "" }};
        let sctx = jctx_subj(body);
        let blob_b64 = match str_from_bytes(kms_b64_encode(bytes_from_str("wrap:" + sctx + ":" + b64))) {{ Ok(x) => x, Err(_) => "" }};
        return "200:{{\"Plaintext\":\"" + b64 + "\",\"CiphertextBlob\":\"" + blob_b64 + "\"}}";
    }}
    if amz_t == "TrentService.Encrypt" {{
        if !has_sts {{ return "403:{{\"__type\":\"AccessDeniedException\"}}"; }}
        let pt = jstr(body, "Plaintext");
        let sctx = jctx_subj(body);
        let blob_b64 = match str_from_bytes(kms_b64_encode(bytes_from_str("wrap:" + sctx + ":" + pt))) {{ Ok(x) => x, Err(_) => "" }};
        return "200:{{\"CiphertextBlob\":\"" + blob_b64 + "\"}}";
    }}
    if amz_t == "TrentService.Decrypt" {{
        let blob_b64 = jstr(body, "CiphertextBlob");
        let sctx = jctx_subj(body);
        let pfx = bytes_from_str("wrap:" + sctx + ":");
        let bb = match kms_b64_decode(bytes_from_str(blob_b64)) {{ Some(v) => v, None => bytes_new(0) }};
        if bytes_len(bb) <= bytes_len(pfx) || !bytes_eq(bb, 0, pfx, 0, bytes_len(pfx)) {{
            return "400:{{\"__type\":\"InvalidCiphertextException\"}}";
        }}
        let pt = match str_from_bytes(bd_sub(bb, bytes_len(pfx), bytes_len(bb) - bytes_len(pfx))) {{ Ok(x) => x, Err(_) => "" }};
        return "200:{{\"Plaintext\":\"" + pt + "\"}}";
    }}
    "500:{{\"message\":\"unknown\"}}"
}}

fn reply_h1(c: borrow Conn, s: borrow TlsSession, code: Int, body: Str, close_conn: Bool) with Foreign[Tls], Net, Suspend, Clock {{
    let bb = bytes_from_str(body);
    var w = bytes_with_cap(128 + bytes_len(bb));
    discard http_w_status(w, 11, code);
    io_w_text(w, "Content-Type: application/json\r\n");
    if close_conn {{ io_w_text(w, "Connection: close\r\n"); }}
    discard http_w_content_length(w, bytes_len(bb));
    http_w_head_end(w);
    io_w_bytes(w, bb);
    srv_send_all(c, s, w);
}}

fn h1_read_req(c: borrow Conn, s: borrow TlsSession, st: var Bytes, body: var Bytes): Bool with Foreign[Tls], Net, Suspend, Clock {{
    var rb = bytes_new(16384);
    while true {{
        let ev = http_next(st);
        if ev == 0 {{
            match tls_recv(c, s, rb, 5000) {{
                Ok(n) => {{ if n > 0 {{ discard http_feed(st, rb, 0, n); }} else {{ return false; }} }},
                Err(_) => {{ return false; }},
            }}
        }} else if ev == 4 {{ discard http_body_into(st, body); }}
        else if ev == 5 {{ return true; }}
        else if ev < 0 {{ return false; }}
    }}
    false
}}

fn serve_h1_conn(sctx: Int, c: Conn): Bool with Foreign[Tls], Net, Suspend, Clock {{
    let s = match tls_session_new(sctx, "") {{ Some(v) => v, None => {{ discard c.close(); return true; }} }};
    if !(tls_accept(c, s, 4000) is Ok(_)) {{ discard s.close(); discard c.close(); return true; }}
    var st = http_new(0, 65536, 16384, 64, 1048576, 0);
    var body = bytes_with_cap(4096);
    var keep_srv = true;
    while true {{
        http_reset(st);
        bytes_clear(body);
        if !h1_read_req(c, s, st, body) {{ break; }}
        var tb = bytes_with_cap(128);
        http_target_into(st, tb);
        if bytes_eq_str(tb, "/__stop") {{
            keep_srv = false;
            reply_h1(c, s, 200, "{{\"stopped\":true}}", true);
            break;
        }}
        var atb = bytes_with_cap(128);
        discard http_header_get(st, bytes_from_str("x-amz-target"), atb);
        let amz_t = match str_from_bytes(atb) {{ Ok(x) => x, Err(_) => "" }};
        var ab = bytes_with_cap(1024);
        let has_auth = http_header_get(st, bytes_from_str("authorization"), ab);
        let auth_ok = has_auth && bytes_len(ab) > 40 && bytes_eq(ab, 0, bytes_from_str("AWS4-HMAC-SHA256 "), 0, 17);
        var stb = bytes_with_cap(256);
        let has_sts = http_header_get(st, bytes_from_str("x-amz-security-token"), stb);
        let res = handle_kms_op(amz_t, auth_ok, has_sts, body);
        let rb_bytes = bytes_from_str(res);
        let code = match tx_parse_int(rb_bytes, 0, 3) {{ Some(v) => v, None => 500 }};
        let rjson = match str_from_bytes(bd_sub(rb_bytes, 4, bytes_len(rb_bytes) - 4)) {{ Ok(x) => x, Err(_) => "" }};
        reply_h1(c, s, code, rjson, false);
    }}
    discard tls_shutdown_send(c, s, 200);
    discard s.close();
    discard c.close();
    keep_srv
}}

fn h1_server(ready: Channel[Int], srv_done: Channel[Int], port: Int) with Foreign[Tls], Net, Suspend, Clock {{
    let sctx = match tls_ctx_server("cert.pem", "key.pem") {{ Ok(id) => id, Err(_) => {{ discard send(ready, -1); return {{}}; }} }};
    let lis = match tcp_listen_at("127.0.0.1", port) {{ Ok(l) => l, Err(_) => {{ discard send(ready, -1); return {{}}; }} }};
    discard send(ready, 1);
    var running = true;
    while running {{
        let c = match tcp_accept(lis) {{ Ok(conn) => conn, Err(_) => {{ break; }} }};
        running = serve_h1_conn(sctx, c);
    }}
    discard lis.close();
    discard send(srv_done, 1);
}}

fn h2_consume(rx: var Bytes, n: Int) {{
    let rem = bytes_len(rx) - n;
    if rem <= 0 {{ bytes_clear(rx); }}
    else {{
        var t = bytes_with_cap(rem);
        bytes_push_copy(t, rx, n, rem);
        bytes_clear(rx);
        bytes_push_copy(rx, t, 0, rem);
    }}
}}

fn h2_read_exact(c: borrow Conn, s: borrow TlsSession, rx: var Bytes, want: Int): Bool with Foreign[Tls], Net, Suspend, Clock {{
    var tmp = bytes_new(16384);
    while bytes_len(rx) < want {{
        match tls_recv(c, s, tmp, 5000) {{
            Ok(n) => {{ if n == 0 {{ return false; }} bytes_push_copy(rx, tmp, 0, n); }},
            Err(_) => {{ return false; }},
        }}
    }}
    true
}}

fn h2_decode_target(dec: var Bytes, pay: borrow Bytes): Str {{
    var pairs = vb_new(4096);
    if !(hpack_decode_block(dec, pay, pairs) is Ok(_)) {{ return ""; }}
    var target = "";
    var auth_ok = false;
    var has_sts = false;
    var i = 0;
    while i + 1 < vb_len(pairs) {{
        let k = vb_get(pairs, i);
        let v = vb_get(pairs, i + 1);
        if bytes_eq_str(k, "x-amz-target") {{
            target = match str_from_bytes(v) {{ Ok(x) => x, Err(_) => "" }};
        }} else if bytes_eq_str(k, "authorization") {{
            auth_ok = bytes_len(v) > 40 && bytes_eq(v, 0, bytes_from_str("AWS4-HMAC-SHA256 "), 0, 17);
        }} else if bytes_eq_str(k, "x-amz-security-token") {{
            has_sts = bytes_len(v) > 0;
        }}
        i = i + 2;
    }}
    if auth_ok && has_sts {{ target }} else {{ "" }}
}}

fn h2_reply_op(c: borrow Conn, s: borrow TlsSession, enc: var Bytes, sid: Int, target: Str, body: borrow Bytes): Bool with Foreign[Tls], Net, Suspend, Clock {{
    let res = handle_kms_op(target, true, true, body);
    let rb = bytes_from_str(res);
    let rjson = bd_sub(rb, 4, bytes_len(rb) - 4);
    var out = bytes_with_cap(128 + bytes_len(rjson));
    var hn = vb_new(32); var hv = vb_new(32);
    discard vb_push(hn, bytes_from_str(":status")); discard vb_push(hv, bd_sub(rb, 0, 3));
    var hblk = bytes_with_cap(64);
    discard hpack_encode_headers(enc, hn, hv, hblk);
    discard h2_encode_frame(out, H2_HEADERS, H2_FLAG_END_HEADERS, sid, hblk);
    discard h2_encode_frame(out, H2_DATA, H2_FLAG_END_STREAM, sid, rjson);
    tls_write_all_h2(c, s, out)
}}

fn serve_h2_conn(c: Conn, s: TlsSession) with Foreign[Tls], Net, Suspend, Clock {{
    var rx = bytes_with_cap(4096);
    if !h2_read_exact(c, s, rx, 24) || !h2_preface_check(rx, 0) {{ discard s.close(); discard c.close(); return {{}}; }}
    h2_consume(rx, 24);
    var srv_init = bytes_with_cap(32);
    discard h2_encode_frame(srv_init, H2_SETTINGS, 0, 0, bytes_new(0));
    discard tls_write_all_h2(c, s, srv_init);
    var dec = hpack_table_new(4096, 8192);
    var enc = hpack_table_new(4096, 8192);
    var cur_sid = 0;
    var cur_target = "";
    var cur_body = bytes_with_cap(1024);
    var running = true;
    while running && h2_read_exact(c, s, rx, 9) {{
        let hdr = match h2_frame_decode_header(rx, 0, H2_DEFAULT_MAX_FRAME_SIZE) {{ Ok(h) => h, Err(_) => {{ break; }} }};
        if !h2_read_exact(c, s, rx, 9 + hdr.length) {{ break; }}
        var pay = bytes_with_cap(hdr.length + 1);
        if hdr.length > 0 {{ bytes_push_copy(pay, rx, 9, hdr.length); }}
        h2_consume(rx, 9 + hdr.length);
        if hdr.frame_type == H2_SETTINGS && (hdr.flags & H2_FLAG_ACK) == 0 {{
            var ack = bytes_with_cap(16); discard h2_encode_settings_ack(ack); discard tls_write_all_h2(c, s, ack);
        }} else if hdr.frame_type == H2_GOAWAY {{ running = false; }}
        else if hdr.frame_type == H2_HEADERS {{ cur_sid = hdr.stream_id; cur_target = h2_decode_target(dec, pay); bytes_clear(cur_body); }}
        else if hdr.frame_type == H2_DATA && hdr.stream_id == cur_sid {{
            if hdr.length > 0 {{ bytes_push_copy(cur_body, pay, 0, hdr.length); }}
            if (hdr.flags & H2_FLAG_END_STREAM) != 0 && !h2_reply_op(c, s, enc, cur_sid, cur_target, cur_body) {{ running = false; }}
        }}
    }}
    discard tls_shutdown_send(c, s, 200);
    discard s.close();
    discard c.close();
}}

fn tls_write_all_h2(c: borrow Conn, s: borrow TlsSession, b: borrow Bytes): Bool with Foreign[Tls], Net, Suspend, Clock {{
    srv_send_all(c, s, b);
    true
}}

fn h2_server(ready: Channel[Int], srv_done: Channel[Int], port: Int) with Foreign[Tls], Net, Suspend, Clock {{
    let sctx = match tls_ctx_server("cert.pem", "key.pem") {{
        Ok(id) => {{ discard tls_ctx_set_alpn_h2(id, true); id }},
        Err(_) => {{ discard send(ready, -1); return {{}}; }},
    }};
    let lis = match tcp_listen_at("127.0.0.1", port) {{ Ok(l) => l, Err(_) => {{ discard send(ready, -1); return {{}}; }} }};
    discard send(ready, 1);
    let c = match tcp_accept(lis) {{ Ok(conn) => conn, Err(_) => {{ discard lis.close(); discard send(srv_done, 1); return {{}}; }} }};
    match tls_session_new(sctx, "") {{
        Some(s) => match tls_accept(c, s, 4000) {{
            Ok(_) => {{ serve_h2_conn(c, s); }},
            Err(_) => {{ discard s.close(); discard c.close(); }},
        }},
        None => {{ discard c.close(); }},
    }}
    discard lis.close();
    discard send(srv_done, 1);
}}

fn cancel_worker_inner(ep_stall: Str, ready: Channel[Int], never: Channel[Int]): Result[KmsError, Int] with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Foreign[Dns], Foreign[Tls], Net, Suspend, Clock, Spawn {{
    let kek = "arn:aws:kms:us-east-1:123456789012:key/cancel-test";
    let cli = kms_aws_client_open_endpoint(ep_stall, "us-east-1", kek, KmsAlg::Aes256GcmHkdf, "ca.pem", 5000)?;
    var sk = bytes_from_str("wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY");
    var st = bytes_new(0);
    let creds = match kms_aws_creds_new("AKIDEXAMPLE", sk, st) {{
        Ok(cr) => cr, Err(e) => {{ kms_aws_client_close(cli); return Err(e); }},
    }};
    var rdek = bytes_new(32);
    var kh = bytes_new(32);
    let s = subj(8);
    with dek = match kms_dek_from_bytes(rdek, s, kh, KmsAlg::Aes256GcmHkdf) {{
        Ok(d) => d,
        Err(e) => {{ kms_aws_creds_close(creds); kms_aws_client_close(cli); return Err(e); }},
    }} {{
        discard send(ready, 1);
        discard recv(never);
    }}
    kms_aws_creds_close(creds);
    kms_aws_client_close(cli);
    Ok(0)
}}

fn cancel_worker(ep_stall: Str, ready: Channel[Int], never: Channel[Int]) with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Foreign[Dns], Foreign[Tls], Net, Suspend, Clock, Spawn {{
    discard cancel_worker_inner(ep_stall, ready, never);
}}

fn run_h1_suite_res(ep1: Str, kek: Str, creds: borrow AwsIamCredentials): Result[KmsError, Bool] with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Foreign[Dns], Foreign[Tls], Net, Suspend, Clock, Spawn {{
    let cli = kms_aws_client_open_endpoint(ep1, "us-east-1", kek, KmsAlg::Aes256GcmHkdf, "ca.pem", 5000)?;
    let sa = subj(1);
    let sb = subj(2);
    var wire = bytes_with_cap(256);
    var r1 = false; var r2 = false; var r3 = false; var wrong_subj = false; var env_ok = false; var bad_aad = false;
    with dek1 = kms_aws_generate_data_key(cli, creds, sa, wire)? {{
        r1 = kms_aws_last_reused(cli);
        let w1 = kms_wrapped_dek_decode(wire)?;
        with dek2 = kms_aws_decrypt(cli, creds, w1, sa)? {{
            r2 = kms_aws_last_reused(cli);
            let w2 = kms_aws_encrypt(cli, creds, dek1, sa)?;
            r3 = kms_aws_last_reused(cli);
            wrong_subj = match kms_aws_decrypt(cli, creds, w2, sb) {{
                Ok(d) => {{ discard d.close(); false }}, Err(KmsError::IntegrityFailed) => true, Err(_) => false,
            }};
        }}
    }}
    let ctx = bytes_from_str("users\0doc\0r1");
    let pii = bytes_from_str("confidential-record-payload");
    let KmsAwsSealedEnvelope {{ wrapped, encrypted }} = kms_aws_seal_envelope(cli, creds, sa, ctx, pii)?;
    with pt_h = kms_aws_open_envelope(cli, creds, wrapped, encrypted, sa, ctx)? {{
        var pt_out = bytes_new(64);
        let ptn = kms_pt_copy_into(pt_h, pt_out)?;
        env_ok = ptn == bytes_len(pii) && bytes_eq(pt_out, 0, pii, 0, ptn);
    }}
    bad_aad = match kms_aws_open_envelope(cli, creds, wrapped, encrypted, sa, bytes_from_str("wrong")) {{
        Ok(p) => {{ discard p.close(); false }}, Err(KmsError::IntegrityFailed) => true, Err(_) => false,
    }};
    kms_aws_client_close(cli);
    print("H1_REUSE", !r1, r2, r3, wrong_subj, env_ok, bad_aad);
    Ok(true)
}}

fn err_name(e: KmsError): Str {{
    match e {{
        KmsError::KeyShredded => "KeyShredded",
        KmsError::IntegrityFailed => "IntegrityFailed",
        KmsError::AuthFailed => "AuthFailed",
        KmsError::BackendUnavailable => "BackendUnavailable",
        KmsError::InvalidInput => "InvalidInput",
        KmsError::RateLimited => "RateLimited",
        KmsError::InternalError => "InternalError",
        _ => "Other",
    }}
}}

fn run_h1_suite(ep1: Str, kek: Str, creds: borrow AwsIamCredentials) with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Foreign[Dns], Foreign[Tls], Net, Suspend, Clock, Spawn {{
    match run_h1_suite_res(ep1, kek, creds) {{
        Ok(true) => {{}},
        Ok(false) => {{ print("H1_FALSE"); exit(5); }},
        Err(e) => {{ print("H1_ERR", err_name(e)); exit(5); }},
    }}
}}

fn run_h2_suite_res(ep2: Str, kek: Str, creds: borrow AwsIamCredentials): Result[KmsError, Bool] with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Foreign[Dns], Foreign[Tls], Net, Suspend, Clock, Spawn {{
    let cli_h2 = kms_aws_client_open_h2(ep2, "us-east-1", kek, KmsAlg::XChaCha20Poly1305, "ca.pem", 5000)?;
    let init_reused = kms_aws_last_reused(cli_h2);
    let sb = subj(2);
    var h2_wire = bytes_with_cap(256);
    var h2_r1 = false;
    var h2_r2 = false;
    var h2_env_ok = false;
    with h2_dek = match kms_aws_generate_data_key(cli_h2, creds, sb, h2_wire) {{
        Ok(d) => d,
        Err(e) => {{ kms_aws_client_close(cli_h2); return Err(e); }},
    }} {{
        h2_r1 = kms_aws_last_reused(cli_h2);
    }}
    let h2_w = match kms_wrapped_dek_decode(h2_wire) {{
        Ok(w) => w,
        Err(e) => {{ kms_aws_client_close(cli_h2); return Err(e); }},
    }};
    with h2_dek2 = match kms_aws_decrypt(cli_h2, creds, h2_w, sb) {{
        Ok(d) => d,
        Err(e) => {{ kms_aws_client_close(cli_h2); return Err(e); }},
    }} {{
        h2_r2 = kms_aws_last_reused(cli_h2);
    }}
    let h2_ctx = bytes_from_str("users\0h2\0r2");
    let h2_pii = bytes_from_str("h2-sigv4-sts-envelope-payload");
    let KmsAwsSealedEnvelope {{ wrapped, encrypted }} = match kms_aws_seal_envelope(cli_h2, creds, sb, h2_ctx, h2_pii) {{
        Ok(v) => v,
        Err(e) => {{ kms_aws_client_close(cli_h2); return Err(e); }},
    }};
    with pt_h2 = match kms_aws_open_envelope(cli_h2, creds, wrapped, encrypted, sb, h2_ctx) {{
        Ok(p) => p,
        Err(e) => {{ kms_aws_client_close(cli_h2); return Err(e); }},
    }} {{
        var pt_out = bytes_new(64);
        let ptn = match kms_pt_copy_into(pt_h2, pt_out) {{
            Ok(n) => n,
            Err(e) => {{ kms_aws_client_close(cli_h2); return Err(e); }},
        }};
        h2_env_ok = ptn == bytes_len(h2_pii) && bytes_eq(pt_out, 0, h2_pii, 0, ptn);
    }}
    kms_aws_client_close(cli_h2);
    print("H2_REUSE", !init_reused && !h2_r1, h2_r2, h2_env_ok);
    Ok(true)
}}

fn run_long_sigv4_res(ep1: Str, kek: Str): Result[KmsError, Bool] with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Foreign[Dns], Foreign[Tls], Net, Suspend, Clock, Spawn {{
    var ak200 = "AK";
    while len(ak200) < 200 {{ ak200 = ak200 + "AAAA"; }}
    var reg128 = "us-east-";
    while len(reg128) < 128 {{ reg128 = reg128 + "aaaa"; }}
    var lsk = bytes_from_str("aaaabbbbccccdddd111122223333444455556666");
    var lst = bytes_from_str("sts-long-sigv4-session-token-01");
    let cli_long = kms_aws_client_open_endpoint(ep1, reg128, kek, KmsAlg::Aes256GcmHkdf, "ca.pem", 5000)?;
    let creds_long = match kms_aws_creds_new(ak200, lsk, lst) {{
        Ok(cr) => cr,
        Err(e) => {{ kms_aws_client_close(cli_long); return Err(e); }},
    }};
    var lwire = bytes_with_cap(256);
    with ldek = match kms_aws_generate_data_key(cli_long, creds_long, subj(3), lwire) {{
        Ok(d) => d,
        Err(e) => {{ kms_aws_creds_close(creds_long); kms_aws_client_close(cli_long); return Err(e); }},
    }} {{}}
    kms_aws_creds_close(creds_long);
    kms_aws_client_close(cli_long);
    print("LONG_SIGV4 true");
    Ok(true)
}}

fn run_h2_suite(ep2: Str, kek: Str, creds: borrow AwsIamCredentials) with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Foreign[Dns], Foreign[Tls], Net, Suspend, Clock, Spawn {{
    match run_h2_suite_res(ep2, kek, creds) {{
        Ok(true) => {{}},
        Ok(false) => {{ print("H2_FALSE"); exit(11); }},
        Err(e) => {{ print("H2_ERR", err_name(e)); exit(11); }},
    }}
}}

pub fn main() with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Foreign[Dns], Foreign[Tls], Net, Suspend, Clock, Spawn {{
    let p1 = {p_h1};
    let p2 = {p_h2};
    let ep1 = "https://127.0.0.1:" + int_str(p1);
    let ep2 = "https://127.0.0.1:" + int_str(p2);
    let r1: Channel[Int] = channel(1, Block); let d1: Channel[Int] = channel(1, Block);
    discard spawn h1_server(r1.clone(), d1.clone(), p1);
    if recv(r1) != 1 {{ exit(1); }}
    let r2: Channel[Int] = channel(1, Block); let d2: Channel[Int] = channel(1, Block);
    discard spawn h2_server(r2.clone(), d2.clone(), p2);
    if recv(r2) != 1 {{ exit(2); }}
    let kek = "arn:aws:kms:us-east-1:123456789012:key/test-key-01";
    var sk = bytes_from_str("wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY");
    var st = bytes_from_str("sts-session-token-e2e-01");
    let creds = match kms_aws_creds_new("AKIDEXAMPLE", sk, st) {{ Ok(cr) => cr, Err(_) => {{ exit(4); return {{}}; }} }};
    run_h1_suite(ep1, kek, creds);
    if !(run_long_sigv4_res(ep1, kek) is Ok(true)) {{ print("LONG_SIGV4 false"); exit(12); }}
    run_h2_suite(ep2, kek, creds);
    kms_aws_creds_close(creds);
    let cready: Channel[Int] = channel(1, Block); let cnever: Channel[Int] = channel(1, Block);
    let ch = spawn cancel_worker(ep1, cready.clone(), cnever.clone());
    discard recv(cready); cancel(ch); yield(); yield();
    var stop_resp = bytes_with_cap(64);
    discard kms_https_post_json(ep1 + "/__stop", "ca.pem", bytes_from_str("Content-Type: application/json\r\n"), bytes_from_str("{{}}"), 3000, stop_resp);
    discard recv(d1); discard recv(d2);
    print("CLEAN", kms_debug_live_handles(), tls_sessions_live());
}}
"#
    );
    fs::write(dir.join("t4_pooled.cm"), src).expect("write t4");
    for san in [false, true] {
        let out = run_c_file(&dir, "t4_pooled.cm", &[], san);
        let s = text(&out.stdout);
        assert!(s.contains("H1_REUSE true true true true true true"), "{s}");
        assert!(s.contains("LONG_SIGV4 true"), "{s}");
        assert!(s.contains("H2_REUSE true true true"), "{s}");
        assert!(!s.contains("H2_CAP_BLOCKED"), "{s}");
        assert!(s.contains("CLEAN 0 0"), "{s}");
    }
}

#[test]
fn t5_b2536_200_seed_fault_injection_dual_and_sanitized() {
    let dir = fresh_dir("t5_fault_200");
    make_certs(&dir);
    write_app_manifest(&dir, &["std", "crypto", "tls", "kms", "kms_aws"]);

    // Part A: 200 --seed fault-injection & mapping runs on --engine both
    let sim_src = r#"
import std.data;
import std.kms.kms;
import std.kms_aws.kms_aws;

fn lcg(x: Int): Int { (x * 1103515245 + 12345) & 2147483647 }

fn err_code(e: KmsError): Int {
    match e {
        KmsError::RateLimited => 1,
        KmsError::KeyShredded => 2,
        KmsError::IntegrityFailed => 3,
        KmsError::AuthFailed => 4,
        KmsError::BackendUnavailable => 5,
        KmsError::InvalidInput => 6,
        _ => 7,
    }
}

test "200-seed deterministic fault injection over KmsError mapping and TestEnvelopeStore" {
    var seed = 1;
    var ok_count = 0;
    while seed <= 200 {
        let mode = lcg(seed) % 7;
        if mode == 0 {
            if err_code(kms_aws_map_http_error(429, bytes_from_str("{}"))) == 1 { ok_count = ok_count + 1; }
        } else if mode == 1 {
            if err_code(kms_aws_map_http_error(400, bytes_from_str("{\"__type\":\"KMSInvalidStateException\"}"))) == 2 { ok_count = ok_count + 1; }
        } else if mode == 2 {
            if err_code(kms_aws_map_http_error(400, bytes_from_str("{\"__type\":\"InvalidCiphertextException\"}"))) == 3 { ok_count = ok_count + 1; }
        } else if mode == 3 {
            if err_code(kms_aws_map_http_error(403, bytes_from_str("{\"__type\":\"ExpiredTokenException\"}"))) == 4 { ok_count = ok_count + 1; }
        } else if mode == 4 {
            if err_code(kms_aws_map_http_error(503, bytes_from_str("{}"))) == 5 { ok_count = ok_count + 1; }
        } else if mode == 5 {
            if err_code(kms_aws_map_http_error(400, bytes_from_str("{\"__type\":\"ThrottlingException\"}"))) == 1 { ok_count = ok_count + 1; }
        } else {
            var st = test_kms_store_new();
            var subj = bytes_new(32);
            bytes_put_be(subj, 0, 8, seed);
            let env_bytes = match test_kms_seal(st, subj, bytes_from_str("aad"), bytes_from_str("pii")) {
                Ok(b) => b, Err(_) => bytes_new(0),
            };
            discard test_kms_shred_subject(st, subj);
            let r = test_kms_open(st, env_bytes, bytes_from_str("aad"));
            if match r { Err(e) => err_code(e) == 2, Ok(_) => false } { ok_count = ok_count + 1; }
        }
        seed = seed + 1;
    }
    check ok_count == 200;
}
"#;
    fs::write(dir.join("t5_sim.cm"), sim_src).expect("write t5_sim");
    run_both_test_file(&dir, "t5_sim.cm", &["--seed", "2026"]);

    // Part B: 200-seed live loopback TLS fault-injection + retry-then-succeed under ASan+UBSan+LSan
    let port = free_ports(1)[0];
    let live_src = format!(
        r#"
import std.data;
import std.io;
import std.http;
import std.crypto.crypto;
import std.crypto.paseto_kdf;
import std.tls.tls;
import std.kms.kms;
import std.kms_aws.credentials;
import std.kms_aws.kms_aws;

fn subj(cls: Int, seed: Int): Bytes {{
    var b = bytes_new(32);
    var i = 1;
    while i < 24 {{ bytes_put_be(b, i, 1, 0x11); i = i + 1; }}
    bytes_put_be(b, 0, 1, 0xa0 + cls);
    bytes_put_be(b, 24, 8, seed);
    b
}}

fn err_tag(e: KmsError): Str {{
    match e {{
        KmsError::RateLimited => "RateLimited",
        KmsError::KeyShredded => "KeyShredded",
        KmsError::IntegrityFailed => "IntegrityFailed",
        KmsError::AuthFailed => "AuthFailed",
        KmsError::BackendUnavailable => "BackendUnavailable",
        KmsError::InvalidInput => "InvalidInput",
        _ => "Other",
    }}
}}

fn srv_send_all(c: borrow Conn, s: borrow TlsSession, buf: borrow Bytes) with Foreign[Tls], Net, Suspend, Clock {{
    var off = 0;
    let n = bytes_len(buf);
    while off < n {{
        match tls_send(c, s, buf, off, n - off, 4000) {{
            Ok(k) => {{ if k <= 0 {{ return {{}}; }} off = off + k; }},
            Err(_) => {{ return {{}}; }},
        }}
    }}
}}

fn srv_reply(c: borrow Conn, s: borrow TlsSession, code: Int, body: Str) with Foreign[Tls], Net, Suspend, Clock {{
    let bb = bytes_from_str(body);
    var w = bytes_with_cap(128 + bytes_len(bb));
    discard http_w_status(w, 11, code);
    io_w_text(w, "Content-Type: application/json\r\n");
    discard http_w_content_length(w, bytes_len(bb));
    http_w_head_end(w);
    io_w_bytes(w, bb);
    srv_send_all(c, s, w);
}}

fn fault_read_req(c: borrow Conn, s: borrow TlsSession, st: var Bytes, body: var Bytes): Bool with Foreign[Tls], Net, Suspend, Clock {{
    var rb = bytes_new(16384);
    while true {{
        let ev = http_next(st);
        if ev == 0 {{
            match tls_recv(c, s, rb, 5000) {{
                Ok(n) => {{ if n > 0 {{ discard http_feed(st, rb, 0, n); }} else {{ return false; }} }},
                Err(_) => {{ return false; }},
            }}
        }} else if ev == 4 {{ discard http_body_into(st, body); }}
        else if ev == 5 {{ return true; }}
        else if ev < 0 {{ return false; }}
    }}
    false
}}

fn fault_handle_conn(c: borrow Conn, s: borrow TlsSession) with Foreign[Tls], Net, Suspend, Clock {{
    var st = http_new(0, 65536, 16384, 64, 1048576, 0);
    var body = bytes_with_cap(4096);
    var retry_seen = 0;
    while true {{
        http_reset(st);
        bytes_clear(body);
        if !fault_read_req(c, s, st, body) {{ break; }}
        var tb = bytes_with_cap(128);
        http_target_into(st, tb);
        if bytes_eq_str(tb, "/__stop") {{ srv_reply(c, s, 200, "{{}}"); break; }}
        if bd_find(body, bytes_from_str("\"subject_key_id\":\"a0"), 0) >= 0 {{ srv_reply(c, s, 429, "{{\"__type\":\"ThrottlingException\"}}"); }}
        else if bd_find(body, bytes_from_str("\"subject_key_id\":\"a1"), 0) >= 0 {{ srv_reply(c, s, 400, "{{\"__type\":\"KMSInvalidStateException\"}}"); }}
        else if bd_find(body, bytes_from_str("\"subject_key_id\":\"a2"), 0) >= 0 {{ srv_reply(c, s, 400, "{{\"__type\":\"InvalidCiphertextException\"}}"); }}
        else if bd_find(body, bytes_from_str("\"subject_key_id\":\"a3"), 0) >= 0 {{ srv_reply(c, s, 403, "{{\"__type\":\"ExpiredTokenException\"}}"); }}
        else if bd_find(body, bytes_from_str("\"subject_key_id\":\"a4"), 0) >= 0 {{ srv_reply(c, s, 503, "{{\"message\":\"unavailable\"}}"); }}
        else if bd_find(body, bytes_from_str("\"subject_key_id\":\"a5"), 0) >= 0 {{
            retry_seen = retry_seen + 1;
            if retry_seen == 1 {{ srv_reply(c, s, 429, "{{\"__type\":\"ThrottlingException\"}}"); }}
            else {{
                let b64 = match str_from_bytes(kms_b64_encode(bytes_new(32))) {{ Ok(x) => x, Err(_) => "" }};
                srv_reply(c, s, 200, "{{\"Plaintext\":\"" + b64 + "\",\"CiphertextBlob\":\"" + b64 + "\"}}");
            }}
        }} else {{ srv_reply(c, s, 500, "{{}}"); }}
    }}
}}

fn fault_server(ready: Channel[Int], srv_done: Channel[Int], port: Int) with Foreign[Tls], Net, Suspend, Clock {{
    let sctx = match tls_ctx_server("cert.pem", "key.pem") {{ Ok(id) => id, Err(_) => {{ discard send(ready, -1); return {{}}; }} }};
    let lis = match tcp_listen_at("127.0.0.1", port) {{ Ok(l) => l, Err(_) => {{ discard send(ready, -1); return {{}}; }} }};
    discard send(ready, 1);
    let c = match tcp_accept(lis) {{ Ok(conn) => conn, Err(_) => {{ discard lis.close(); discard send(srv_done, 1); return {{}}; }} }};
    match tls_session_new(sctx, "") {{
        Some(s) => {{
            if tls_accept(c, s, 4000) is Ok(_) {{ fault_handle_conn(c, s); discard tls_shutdown_send(c, s, 200); }}
            discard s.close();
        }},
        None => {{}},
    }}
    discard c.close();
    discard lis.close();
    discard send(srv_done, 1);
}}

pub fn main() with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Foreign[Dns], Foreign[Tls], Net, Suspend, Clock, Spawn {{
    let port = {port};
    let ep = "https://127.0.0.1:" + int_str(port);
    let ready: Channel[Int] = channel(1, Block);
    let srv_done: Channel[Int] = channel(1, Block);
    discard spawn fault_server(ready.clone(), srv_done.clone(), port);
    if recv(ready) != 1 {{ exit(1); }}

    let kek = "arn:aws:kms:us-east-1:123456789012:key/fault-test";
    let cli = match kms_aws_client_open_endpoint(ep, "us-east-1", kek, KmsAlg::Aes256GcmHkdf, "ca.pem", 5000) {{
        Ok(c) => c, Err(_) => {{ exit(2); return {{}}; }},
    }};
    var sk = bytes_from_str("wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY");
    var st = bytes_new(0);
    let creds = match kms_aws_creds_new("AKIDEXAMPLE", sk, st) {{
        Ok(c) => c, Err(_) => {{ exit(3); return {{}}; }},
    }};

    // 1. Transient 429 on attempt 0 -> cooperative retry -> Ok on attempt 1!
    var wire_ok = bytes_with_cap(256);
    let s_trans = subj(5, 999);
    let dek_tr = match kms_aws_generate_data_key(cli, creds, s_trans, wire_ok) {{
        Ok(d) => {{ discard d.close(); true }},
        Err(_) => false,
    }};

    // 2. 200 fault-injection runs across all 5 fault classes on pooled keep-alive TLS!
    var passed = 0;
    var seed = 0;
    while seed < 200 {{
        let cls = seed % 5;
        let sb = subj(cls, seed);
        var w = bytes_with_cap(256);
        let got = if cls == 2 {{
            match kms_wrapped_dek_new(sb, match sha256(bytes_from_str(kek)) {{ Ok(h) => h, Err(_) => bytes_new(32) }}, KmsAlg::Aes256GcmHkdf, bytes_from_str("bad")) {{
                Ok(wd) => match kms_aws_decrypt(cli, creds, wd, sb) {{ Ok(d) => {{ discard d.close(); "OK" }}, Err(e) => err_tag(e) }},
                Err(e) => err_tag(e),
            }}
        }} else {{
            match kms_aws_generate_data_key(cli, creds, sb, w) {{
                Ok(d) => {{ discard d.close(); "OK" }},
                Err(e) => err_tag(e),
            }}
        }};
        let want = if cls == 0 {{ "RateLimited" }}
            else if cls == 1 {{ "KeyShredded" }}
            else if cls == 2 {{ "IntegrityFailed" }}
            else if cls == 3 {{ "AuthFailed" }}
            else {{ "BackendUnavailable" }};
        if got == want {{ passed = passed + 1; }}
        seed = seed + 1;
    }}

    var stop_resp = bytes_with_cap(64);
    discard kms_https_post_json(ep + "/__stop", "ca.pem", bytes_from_str("Content-Type: application/json\r\n"), bytes_from_str("{{}}"), 3000, stop_resp);
    kms_aws_client_close(cli);
    kms_aws_creds_close(creds);
    discard recv(srv_done);

    print("FAULTS_200", dek_tr, passed == 200, kms_debug_live_handles(), tls_sessions_live());
}}
"#
    );
    fs::write(dir.join("t5_live.cm"), live_src).expect("write t5_live");
    let out = run_c_file(&dir, "t5_live.cm", &[], true);
    let s = text(&out.stdout);
    assert!(s.contains("FAULTS_200 true true 0 0"), "{s}");
}

#[test]
fn t6_b2536_compile_fail_opaque_e0706_layer_e1504_and_unclosed_e0107() {
    // 1. E0706: KmsAwsClient & AwsIamCredentials opaque outside std/kms_aws
    let dir = fresh_dir("t6_compile_fail");
    write_app_manifest(&dir, &["std", "crypto", "tls", "kms", "kms_aws"]);
    let e0706_cases = [
        (
            "e0706_creds_read.cm",
            "E0706",
            "import std.kms_aws.credentials;\npub fn f(c: borrow AwsIamCredentials): Str { c.access_key_id }\npub fn main() {}\n",
        ),
        (
            "e0706_client_read.cm",
            "E0706",
            "import std.kms_aws.kms_aws;\npub fn f(c: borrow KmsAwsClient): Str { c.region }\npub fn main() {}\n",
        ),
        (
            "e0107_unclosed_dek.cm",
            "E0107",
            "import std.kms.kms;\nimport std.kms_aws.credentials;\nimport std.kms_aws.kms_aws;\npub fn f(c: borrow KmsAwsClient, cr: borrow AwsIamCredentials, s: borrow Bytes) with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Foreign[Dns], Foreign[Tls], Net, Suspend, Clock, Spawn {\n    var w = bytes_with_cap(64);\n    match kms_aws_generate_data_key(c, cr, s, w) {\n        Ok(dek) => { print(\"leaked\"); },\n        Err(_) => {},\n    }\n}\npub fn main() {}\n",
        ),
        (
            "e0107_unclosed_pt.cm",
            "E0107",
            "import std.kms.kms;\nimport std.kms_aws.credentials;\nimport std.kms_aws.kms_aws;\npub fn f(c: borrow KmsAwsClient, cr: borrow AwsIamCredentials, w: borrow WrappedDek, e: borrow EncryptedPii, s: borrow Bytes) with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Foreign[Dns], Foreign[Tls], Net, Suspend, Clock, Spawn {\n    match kms_aws_open_envelope(c, cr, w, e, s, bytes_new(0)) {\n        Ok(pt) => { print(kms_pt_len(pt)); },\n        Err(_) => {},\n    }\n}\npub fn main() {}\n",
        ),
    ];
    for (fname, expected, code) in e0706_cases {
        fs::write(dir.join(fname), code).expect("write fail case");
        let out = run_emit_c(&dir, fname, &format!("{fname}.c"));
        assert!(!out.status.success(), "{fname} unexpectedly compiled!\n{}", report(&out));
        let err = text(&out.stderr);
        assert!(err.contains(expected), "{fname}: expected {expected}, got:\n{}", report(&out));
    }

    // 2. E1504: layer = 4 package depending on layer = 5 std/kms_aws MUST fail with E1504
    let bad_layer = fresh_dir("t6_bad_layer");
    fs::write(
        bad_layer.join("caiman.toml"),
        "package = \"bad_aws_layer\"\nlayer = 4\ndepends = [\"std\", \"kms\", \"kms_aws\"]\nshared = [\"std\", \"kms\", \"kms_aws\"]\nexposes = [\"main\"]\n",
    )
    .expect("write bad layer toml");
    fs::write(
        bad_layer.join("bad.cm"),
        "import std.kms_aws.kms_aws;\npub fn main() {}\n",
    )
    .expect("write bad.cm");
    let out = run_emit_c(&bad_layer, "bad.cm", "bad.c");
    assert!(!out.status.success(), "layer=4 depending on kms_aws must fail!");
    assert!(text(&out.stderr).contains("E1504"), "{}", report(&out));
}
