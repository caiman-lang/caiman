//! B-2468, B-2469, B-2470, B-2471: `std/kms` & `std/kms_gcp` verification suite.
//!
//! Covers:
//! - B-2468: CMKMS1 AEAD + independent commit_tag (alg_id=1 156B HKDF+AES-256-GCM,
//!   alg_id=2 148B XChaCha20-Poly1305), branchless verify, 0B and 1 MiB boundaries,
//!   LocalHsmMock & pure-Caiman TestEnvelopeStore dual-engine parity, Stage-F2 OPENSSL_cleanse
//!   on normal `with` exit / `?` / `.close()` / cancel unwind, and compile-fail invariants
//!   (E0107, E0119, E0403, E1505, E0706).
//! - B-2469: Synchronized process-wide bounded LRU DEK cache (O6), cache_ttl_ms=0 disabled,
//!   --test-clock deterministic TTL expiry, LRU capacity eviction, pod-wide cross-handle shred &
//!   kms_evict_subject, KmsClient.close() wipe, and real SIGTERM drain wipe.
//! - B-2470: AWS SigV4 published official test vectors, Vault Transit & AWS KMS end-to-end HTTPS
//!   over std.tls + std.http, KmsSecret-only credential custody, 429/500/503/401/403/302/TLS-verify
//!   error mapping with OPENSSL_cleanse and zero leaks under ASan+UBSan+LSan.
//! - B-2471: `std/kms_gcp` layer=5 manifest enforcement (negative E1504 at layer=4), GCP Cloud KMS
//!   `:encrypt`/`:decrypt`/`:destroy` over HTTPS + std/auth_client OAuth2 M2M bearer tokens,
//!   AAD mismatch -> IntegrityFailed, destroyed CryptoKeyVersion -> KeyShredded.

mod common;

use common::{free_ports, output_within, private_dir, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_FLAGS: &str = "-O0 -g -fsanitize=undefined,address -fno-omit-frame-pointer";
const MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];

static RUN_C: Mutex<()> = Mutex::new(());

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn fresh_dir(label: &str) -> PathBuf {
    let base = private_dir(&repo().join("scratch"), "kms_pkg");
    let dir = base.join(label);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create test dir");
    dir
}

fn report(out: &Output) -> String {
    format!(
        "exit={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn no_findings(out: &Output) {
    let err = String::from_utf8_lossy(&out.stderr);
    for m in MARKERS {
        assert!(!err.contains(m), "sanitizer finding `{m}`:\n{}", report(out));
    }
}

fn run_c_file(dir: &Path, file: &str, extra: &[&str], san: bool) -> Output {
    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    let mut cmd = Command::new(BIN);
    cmd.arg("--run-c")
        .args(extra)
        .arg(file)
        .current_dir(dir)
        .env("CAIMAN_STD_ROOT", repo().join("std"));
    if san {
        cmd.env("CAIMAN_CFLAGS", SAN_FLAGS)
            .env("ASAN_OPTIONS", "detect_leaks=1");
    }
    output_within(&mut cmd, scaled(240), &format!("caiman-proto --run-c {file}"))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn run_interp_file(dir: &Path, file: &str, extra: &[&str]) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(extra)
        .arg(file)
        .current_dir(dir)
        .env("CAIMAN_STD_ROOT", repo().join("std"));
    output_within(&mut cmd, scaled(120), &format!("caiman-proto {file}"))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn run_emit_c(dir: &Path, file: &str, out_c: &str) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(["--emit-c", file, "-o", out_c])
        .current_dir(dir)
        .env("CAIMAN_STD_ROOT", repo().join("std"));
    output_within(&mut cmd, scaled(120), &format!("caiman-proto --emit-c {file}"))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn openssl_in(dir: &Path, args: &[&str]) {
    let out = Command::new("openssl")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("openssl command must exist");
    assert!(
        out.status.success(),
        "openssl {} failed with {:?}",
        args[0],
        out.status.code()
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
            "-keyout", ca_key, "-out", ca, "-days", "2", "-subj", "/CN=Kms Test CA",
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
            "package = \"kms_test_app\"\nlayer = 6\ndepends = [{}]\n",
            list.join(", ")
        ),
    )
    .expect("write caiman.toml");
}

#[test]
fn t1_b2468_cmkms1_aead_commit_tag_and_boundaries_sanitized() {
    let dir = fresh_dir("t1_cmkms1");
    write_app_manifest(&dir, &["std", "crypto", "tls", "kms"]);
    let src = "
import std.data;
import std.classified;
import std.crypto.crypto;
import std.crypto.paseto_kdf;
import std.kms.kms;

fn subj(tag: Int): Bytes {
    var b = bytes_new(32);
    var i = 0;
    while i < 32 { bytes_put_be(b, i, 1, (tag + i * 7) % 256); i = i + 1; }
    b
}

fn err_tag(e: KmsError): Str {
    match e {
        KmsError::KeyShredded => \"KeyShredded\",
        KmsError::IntegrityFailed => \"IntegrityFailed\",
        KmsError::AuthFailed => \"AuthFailed\",
        KmsError::BackendUnavailable => \"BackendUnavailable\",
        KmsError::InvalidInput => \"InvalidInput\",
        KmsError::RateLimited => \"RateLimited\",
        KmsError::InternalError => \"InternalError\",
        _ => \"Other\",
    }
}

fn flip_byte(b: borrow Bytes, idx: Int): Bytes {
    var out = bd\x5fsub(b, 0, bytes_len(b));
    let v = widen(bytes_get(out, idx));
    bytes_put_be(out, idx, 1, v ^ 1);
    out
}

fn check_tamper(dek: borrow Dek, wire: borrow Bytes, idx: Int, ctx: borrow Bytes): Str with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt] {
    match kms_envelope_decode(flip_byte(wire, idx)) {
        Ok(bad_env) => match kms_open_pii_bytes(dek, bad_env, kms_aad_for(bad_env, ctx)) {
            Ok(p) => { discard p.close(); \"OK\" },
            Err(e) => err_tag(e),
        },
        Err(e) => err_tag(e),
    }
}

fn test_alg(alg: KmsAlg, expected_overhead: Int, commit_off: Int, label: Str) with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Foreign[Tls], Net, Clock, Suspend {
    let cfg = match kms_config_local_mock(\"kek-\" + label, alg) { Ok(c) => c, Err(_) => { print(\"FAIL cfg\"); return {}; } };
    let cli = match kms_client_open_mock(cfg) { Ok(c) => c, Err(_) => { print(\"FAIL open\"); return {}; } };
    let sa = subj(11);
    let sb = subj(22);
    let wa = match kms_generate_dek(cli, sa) { Ok(w) => w, Err(_) => { discard cli.close(); print(\"FAIL genA\"); return {}; } };
    let wb = match kms_generate_dek(cli, sb) { Ok(w) => w, Err(_) => { discard cli.close(); print(\"FAIL genB\"); return {}; } };

    // WrappedDek encode/decode round-trip + wrong expected_subject_key_id guard
    let wa_wire = kms_wrapped_dek_encode(wa);
    let wa2 = match kms_wrapped_dek_decode(wa_wire) { Ok(w) => w, Err(_) => { discard cli.close(); print(\"FAIL wdec\"); return {}; } };
    let wrong_subj_err = match kms_unwrap_dek(cli, wa2, sb, monotonic_ms()) {
        Ok(d) => { discard d.close(); \"UNEXPECTED_OK\" },
        Err(e) => err_tag(e),
    };
    print(label, \"wrong_subj_unwrap\", wrong_subj_err);

    // Seal + open normal, empty (0B), and 1 MiB (1,048,576 B) payloads
    let ctx = bytes_from_str(\"customers\\0email\\0rec42\");
    let pii = bytes_from_str(\"alice@example.com\");
    let dek_a = match kms_unwrap_dek(cli, wa2, sa, monotonic_ms()) { Ok(d) => d, Err(_) => { discard cli.close(); print(\"FAIL unwrapA\"); return {}; } };
    let env = match kms_seal_pii(dek_a, ctx, pii) { Ok(e) => e, Err(_) => { discard dek_a.close(); discard cli.close(); print(\"FAIL seal\"); return {}; } };
    let wire = kms_envelope_encode(env);
    print(label, \"overhead\", bytes_len(wire) - bytes_len(pii) == expected_overhead, \"magic\", bytes_eq(wire, 0, bytes_from_str(\"CMKMS1\"), 0, 6));

    let env_dec = match kms_envelope_decode(wire) { Ok(e) => e, Err(_) => { discard dek_a.close(); discard cli.close(); print(\"FAIL edec\"); return {}; } };
    let aad = kms_aad_for(env_dec, ctx);

    // 1. kms_open_pii_into
    var pt_into = match secret_new(64) { Ok(b) => b, Err(_) => bytes_new(64) };
    let n_into = match kms_open_pii_into(dek_a, env_dec, aad, pt_into) { Ok(n) => n, Err(_) => -1 };
    print(label, \"open_into_ok\", n_into == bytes_len(pii) && bytes_eq(pt_into, 0, pii, 0, bytes_len(pii)));
    wipe(pt_into);

    // 2. kms_open_pii_bytes (PlaintextBytes F2 handle)
    let pt_h = match kms_open_pii_bytes(dek_a, env_dec, aad) { Ok(p) => p, Err(_) => { discard dek_a.close(); discard cli.close(); print(\"FAIL pt\"); return {}; } };
    var cp = match secret_new(64) { Ok(b) => b, Err(_) => bytes_new(64) };
    let pt_l = kms_pt_len(pt_h);
    let cp_l = match kms_pt_copy_into(pt_h, cp) { Ok(n) => n, Err(_) => -1 };
    discard pt_h.close();
    print(label, \"open_pt_ok\", pt_l == bytes_len(pii) && cp_l == pt_l && bytes_eq(cp, 0, pii, 0, pt_l));
    wipe(cp);

    // 3. kms_open_pii_str -> Classified[Str]
    let cls_ok = match kms_open_pii_str(dek_a, env_dec, aad) {
        Ok(c) => cls\x5fsame_str(c, classify(\"alice@example.com\")),
        Err(_) => false,
    };
    print(label, \"open_str_ok\", cls_ok);

    // 4. Empty plaintext (0 bytes) without calling secret_new(0)
    let env0 = match kms_seal_pii(dek_a, ctx, bytes_new(0)) { Ok(e) => e, Err(_) => { discard dek_a.close(); discard cli.close(); print(\"FAIL seal0\"); return {}; } };
    let aad0 = kms_aad_for(env0, ctx);
    let pt0 = match kms_open_pii_bytes(dek_a, env0, aad0) { Ok(p) => p, Err(_) => { discard dek_a.close(); discard cli.close(); print(\"FAIL open0\"); return {}; } };
    let len0 = kms_pt_len(pt0);
    discard pt0.close();
    let str0_ok = match kms_open_pii_str(dek_a, env0, aad0) { Ok(c) => cls\x5fsame_str(c, classify(\"\")), Err(_) => false };
    print(label, \"empty_pt_ok\", len0 == 0 && str0_ok);

    // 5. 1 MiB maximum plaintext (1,048,576 B) + reject 1,048,577 B with InvalidInput
    var big = bytes_new(1048576);
    bytes_put_be(big, 0, 1, 0x5a);
    bytes_put_be(big, 1048575, 1, 0xa5);
    let env_big = match kms_seal_pii(dek_a, ctx, big) { Ok(e) => e, Err(_) => { discard dek_a.close(); discard cli.close(); print(\"FAIL seal1m\"); return {}; } };
    let aad_big = kms_aad_for(env_big, ctx);
    let pt_big = match kms_open_pii_bytes(dek_a, env_big, aad_big) { Ok(p) => p, Err(_) => { discard dek_a.close(); discard cli.close(); print(\"FAIL open1m\"); return {}; } };
    let big_len = kms_pt_len(pt_big);
    discard pt_big.close();
    let over_err = match kms_seal_pii(dek_a, ctx, bytes_new(1048577)) { Ok(_) => \"OK\", Err(e) => err_tag(e) };
    print(label, \"max_1mib_ok\", big_len == 1048576, \"over_1mib\", over_err);

    // 6. Branchless tamper matrix: commit_tag, aead_tag, salt/nonce, ciphertext, context_aad, wrong DEK
    let e_cmt = check_tamper(dek_a, wire, commit_off, ctx);
    let e_aead = check_tamper(dek_a, wire, bytes_len(wire) - 1, ctx);
    let e_salt = check_tamper(dek_a, wire, 72, ctx);
    let e_ct = check_tamper(dek_a, wire, commit_off + 36, ctx);

    let wrong_aad = kms_aad_for(env_dec, bytes_from_str(\"customers\\0billing\\0rec42\"));
    var wipe_chk = bytes_new(64);
    bytes_put_be(wipe_chk, 0, 1, 0x77);
    let e_aad = match kms_open_pii_into(dek_a, env_dec, wrong_aad, wipe_chk) { Ok(_) => \"OK\", Err(e) => err_tag(e) };
    let wiped_on_err = bytes_len(wipe_chk) == 0;

    let dek_b = match kms_unwrap_dek(cli, wb, sb, monotonic_ms()) { Ok(d) => d, Err(_) => { discard dek_a.close(); discard cli.close(); print(\"FAIL unwrapB\"); return {}; } };
    let e_wrong_dek = match kms_open_pii_bytes(dek_b, env_dec, aad) { Ok(p) => { discard p.close(); \"OK\" }, Err(e) => err_tag(e) };
    print(label, \"tamper\", e_cmt, e_aead, e_salt, e_ct, e_aad, e_wrong_dek, \"wiped_err\", wiped_on_err);

    discard dek_a.close();
    discard dek_b.close();

    // 7. Shredding Subject A -> KeyShredded; Subject B stays operational
    discard kms_shred_subject(cli, sa);
    let shred_u = match kms_unwrap_dek(cli, wa2, sa, monotonic_ms()) { Ok(d) => { discard d.close(); \"OK\" }, Err(e) => err_tag(e) };
    let shred_g = match kms_generate_dek(cli, sa) { Ok(_) => \"OK\", Err(e) => err_tag(e) };
    let b_alive = match kms_unwrap_dek(cli, wb, sb, monotonic_ms()) { Ok(d) => { discard d.close(); true }, Err(_) => false };
    print(label, \"shred\", shred_u, shred_g, \"b_alive\", b_alive);
    discard cli.close();
}

pub fn main() with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Foreign[Tls], Net, Clock, Suspend {
    test_alg(KmsAlg::Aes256GcmHkdf, 156, 104, \"ALG1\");
    test_alg(KmsAlg::XChaCha20Poly1305, 148, 96, \"ALG2\");
    print(\"LIVE_HANDLES\", kms_debug_live_handles());
}
";
    fs::write(dir.join("t1_cmkms1.cm"), src).expect("write t1");
    let out = run_c_file(&dir, "t1_cmkms1.cm", &[], true);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_findings(&out);
    let stdout = String::from_utf8_lossy(&out.stdout);
    for alg in ["ALG1", "ALG2"] {
        assert!(stdout.contains(&format!("{alg} wrong_subj_unwrap IntegrityFailed")), "{stdout}");
        assert!(stdout.contains(&format!("{alg} overhead true magic true")), "{stdout}");
        assert!(stdout.contains(&format!("{alg} open_into_ok true")), "{stdout}");
        assert!(stdout.contains(&format!("{alg} open_pt_ok true")), "{stdout}");
        assert!(stdout.contains(&format!("{alg} open_str_ok true")), "{stdout}");
        assert!(stdout.contains(&format!("{alg} empty_pt_ok true")), "{stdout}");
        assert!(stdout.contains(&format!("{alg} max_1mib_ok true over_1mib InvalidInput")), "{stdout}");
        assert!(
            stdout.contains(&format!(
                "{alg} tamper IntegrityFailed IntegrityFailed IntegrityFailed IntegrityFailed IntegrityFailed IntegrityFailed wiped_err true"
            )),
            "{stdout}"
        );
        assert!(stdout.contains(&format!("{alg} shred KeyShredded KeyShredded b_alive true")), "{stdout}");
    }
    assert!(stdout.contains("LIVE_HANDLES 0"), "{stdout}");
}

#[test]
fn t2_b2468_test_envelope_store_dual_engine_parity() {
    let dir = fresh_dir("t2_test_store");
    write_app_manifest(&dir, &["std", "kms"]);
    let src = "
import std.data;
import std.kms.kms;

fn subj(tag: Int): Bytes {
    var b = bytes_new(32);
    var i = 0;
    while i < 32 { bytes_put_be(b, i, 1, (tag * 13 + i) % 256); i = i + 1; }
    b
}

fn et(e: KmsError): Str {
    match e {
        KmsError::KeyShredded => \"KeyShredded\",
        KmsError::IntegrityFailed => \"IntegrityFailed\",
        KmsError::InvalidInput => \"InvalidInput\",
        _ => \"Other\",
    }
}

pub fn main() {
    var st = test_kms_store_new();
    let sa = subj(1);
    let sb = subj(2);
    let aad = bytes_from_str(\"tbl\\0col\\0row1\");

    let e0 = match test_kms_seal(st, sa, aad, bytes_new(0)) { Ok(b) => b, Err(_) => bytes_new(0) };
    let o0 = match test_kms_open(st, e0, aad) { Ok(b) => bytes_len(b), Err(_) => -1 };
    print(\"EMPTY\", bytes_len(e0), o0);

    let msg_a = bytes_from_str(\"pii-subject-alpha\");
    let msg_b = bytes_from_str(\"pii-subject-beta\");
    let ea = match test_kms_seal(st, sa, aad, msg_a) { Ok(b) => b, Err(_) => bytes_new(0) };
    let eb = match test_kms_seal(st, sb, aad, msg_b) { Ok(b) => b, Err(_) => bytes_new(0) };
    let oa_ok = match test_kms_open(st, ea, aad) { Ok(b) => bytes_eq(b, 0, msg_a, 0, bytes_len(msg_a)), Err(_) => false };
    let bad_aad = match test_kms_open(st, ea, bytes_from_str(\"wrong\")) { Ok(_) => \"OK\", Err(e) => et(e) };
    var flp = bd\x5fsub(ea, 0, bytes_len(ea));
    bytes_put_be(flp, 105, 1, widen(bytes_get(flp, 105)) ^ 1);
    let bad_tag = match test_kms_open(st, flp, aad) { Ok(_) => \"OK\", Err(e) => et(e) };
    print(\"PRE_SHRED\", oa_ok, bad_aad, bad_tag);

    let big = bytes_new(1048576);
    let e_big = match test_kms_seal(st, sa, aad, big) { Ok(b) => bytes_len(b), Err(_) => -1 };
    let e_over = match test_kms_seal(st, sa, aad, bytes_new(1048577)) { Ok(_) => \"OK\", Err(e) => et(e) };
    print(\"BOUNDS\", e_big == 1048576 + 156, e_over);

    discard test_kms_shred_subject(st, sa);
    let oa_after = match test_kms_open(st, ea, aad) { Ok(_) => \"OK\", Err(e) => et(e) };
    let seal_after = match test_kms_seal(st, sa, aad, msg_a) { Ok(_) => \"OK\", Err(e) => et(e) };
    let ob_after = match test_kms_open(st, eb, aad) { Ok(b) => bytes_eq(b, 0, msg_b, 0, bytes_len(msg_b)), Err(_) => false };
    print(\"POST_SHRED\", test_kms_is_shredded(st, sa), test_kms_is_shredded(st, sb), oa_after, seal_after, ob_after);
}
";
    fs::write(dir.join("t2_store.cm"), src).expect("write t2");
    let out_i = run_interp_file(&dir, "t2_store.cm", &[]);
    let out_seed = run_interp_file(&dir, "t2_store.cm", &["--seed", "42"]);
    let out_c = run_c_file(&dir, "t2_store.cm", &[], true);
    assert_eq!(out_i.status.code(), Some(0), "interp:\n{}", report(&out_i));
    assert_eq!(out_seed.status.code(), Some(0), "seed:\n{}", report(&out_seed));
    assert_eq!(out_c.status.code(), Some(0), "c:\n{}", report(&out_c));
    no_findings(&out_c);
    assert_eq!(out_i.stdout, out_c.stdout, "interp != c parity");
    let seed_printed: String = String::from_utf8_lossy(&out_seed.stdout)
        .lines()
        .filter_map(|l| l.split_once("prints: ").map(|(_, rest)| format!("{rest}\n")))
        .collect();
    assert_eq!(seed_printed.as_bytes(), out_c.stdout.as_slice(), "seeded interp != c parity");
    let s = String::from_utf8_lossy(&out_c.stdout);
    assert!(s.contains("EMPTY 156 0"), "{s}");
    assert!(s.contains("PRE_SHRED true IntegrityFailed IntegrityFailed"), "{s}");
    assert!(s.contains("BOUNDS true InvalidInput"), "{s}");
    assert!(s.contains("POST_SHRED true false KeyShredded KeyShredded true"), "{s}");
}

#[test]
fn t3_b2468_stage_f2_cleanse_on_exit_question_close_and_cancel_unwind() {
    let dir = fresh_dir("t3_cleanse");
    write_app_manifest(&dir, &["std", "crypto", "tls", "kms"]);
    let src = r#"
import std.data;
import std.crypto.crypto;
import std.crypto.paseto_kdf;
import std.kms.kms;

fn subj(v: Int): Bytes {
    var b = bytes_new(32);
    bytes_put_be(b, 0, 1, v);
    b
}

fn normal_with_path(cli: borrow KmsClient, w: borrow WrappedDek, env: borrow EncryptedPii, s: borrow Bytes): Result[KmsError, Bool] with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Foreign[Tls], Net, Clock, Suspend {
    with dek = kms_unwrap_dek(cli, w, s, monotonic_ms())? {
        with pt = kms_open_pii_bytes(dek, env, kms_aad_for(env, bytes_from_str("ctx")))? {
            Ok(kms_pt_len(pt) == 9)
        }
    }
}

fn early_q_path(cli: borrow KmsClient, w: borrow WrappedDek, env: borrow EncryptedPii, s: borrow Bytes): Result[KmsError, Int] with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Foreign[Tls], Net, Clock, Suspend {
    with dek = kms_unwrap_dek(cli, w, s, monotonic_ms())? {
        with pt = kms_open_pii_bytes(dek, env, kms_aad_for(env, bytes_from_str("ctx")))? {
            let n = kms_pt_len(pt);
            // Force early `?` return with a deliberately wrong AAD -> BOTH `pt` and `dek` must unwind & cleanse!
            with pt2 = kms_open_pii_bytes(dek, env, kms_aad_for(env, bytes_from_str("wrong")))? {
                Ok(n + kms_pt_len(pt2))
            }
        }
    }
}

fn worker_hold_inner(ready: Channel[Int], never: Channel[Int]): Result[KmsError, Int] with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Foreign[Tls], Net, Clock, Suspend {
    var raw = bytes_from_str("worker-secret-token");
    with sec = kms_secret_from_bytes(raw)? {
        let cfg = kms_config_local_mock("kek-cancel", KmsAlg::Aes256GcmHkdf)?;
        with cli = kms_client_open_mock(cfg)? {
            let s = subj(9);
            let w = kms_generate_dek(cli, s)?;
            with dek = kms_unwrap_dek(cli, w, s, monotonic_ms())? {
                let env = kms_seal_pii(dek, bytes_from_str("c"), bytes_from_str("sensitive-payload"))?;
                with pt = kms_open_pii_bytes(dek, env, kms_aad_for(env, bytes_from_str("c")))? {
                    discard send(ready, kms_pt_len(pt));
                    // Suspend forever while holding sec, cli, dek, pt -> parent calls cancel()!
                    discard recv(never);
                    Ok(0)
                }
            }
        }
    }
}

fn worker_hold_and_suspend(ready: Channel[Int], never: Channel[Int]) with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Foreign[Tls], Net, Clock, Suspend {
    discard worker_hold_inner(ready, never);
}

pub fn main() with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Foreign[Tls], Net, Clock, Suspend, Spawn {
    // 1. KmsSecret explicit close()
    let c0 = kms_debug_cleanse_count();
    var raw_sec = bytes_from_str("super-secret-vault-token");
    let sec = match kms_secret_from_bytes(raw_sec) { Ok(s) => s, Err(_) => { print("FAIL sec"); return {}; } };
    // Verify raw_sec was wiped unconditionally by kms_secret_from_bytes!
    var raw_wiped = true;
    var i = 0;
    while i < bytes_len(raw_sec) {
        if widen(bytes_get(raw_sec, i)) != 0 { raw_wiped = false; }
        i = i + 1;
    }
    discard sec.close();
    let c1 = kms_debug_cleanse_count();
    print("SEC_CLOSE", raw_wiped, c1 > c0, kms_debug_live_handles());

    // 2. Normal `with` exit
    let cfg = match kms_config_local_mock("kek-cleanse", KmsAlg::Aes256GcmHkdf) { Ok(c) => c, Err(_) => { return {}; } };
    let cli = match kms_client_open_mock(cfg) { Ok(c) => c, Err(_) => { return {}; } };
    let s = subj(5);
    let w = match kms_generate_dek(cli, s) { Ok(x) => x, Err(_) => { discard cli.close(); return {}; } };
    let env = match kms_unwrap_dek(cli, w, s, monotonic_ms()) {
        Ok(d) => {
            let e = match kms_seal_pii(d, bytes_from_str("ctx"), bytes_from_str("hello-pii")) { Ok(v) => v, Err(_) => { discard d.close(); discard cli.close(); return {}; } };
            discard d.close();
            e
        },
        Err(_) => { discard cli.close(); return {}; },
    };

    let c2 = kms_debug_cleanse_count();
    let norm_ok = match normal_with_path(cli, w, env, s) { Ok(b) => b, Err(_) => false };
    let c3 = kms_debug_cleanse_count();
    print("WITH_EXIT", norm_ok, c3 >= c2 + 2, kms_debug_live_handles());

    // 3. Early `?` return unwinds both PlaintextBytes and Dek
    let q_err = match early_q_path(cli, w, env, s) {
        Ok(_) => false,
        Err(KmsError::IntegrityFailed) => true,
        Err(_) => false,
    };
    let c4 = kms_debug_cleanse_count();
    print("EARLY_Q", q_err, c4 >= c3 + 2, kms_debug_live_handles());
    discard cli.close();

    // 4. Riverflow cancel() unwind cleanses KmsSecret + KmsClient + Dek + PlaintextBytes
    let ready: Channel[Int] = channel(1, Block);
    let never: Channel[Int] = channel(1, Block);
    let c5 = kms_debug_cleanse_count();
    let h = spawn worker_hold_and_suspend(ready.clone(), never.clone());
    let pt_len = recv(ready);
    let live_during = kms_debug_live_handles();
    cancel(h);
    yield();
    yield();
    let c6 = kms_debug_cleanse_count();
    let live_after = kms_debug_live_handles();
    print("CANCEL_UNWIND", pt_len == 17, live_during >= 4, live_after == 0, c6 >= c5 + 3);
}
"#;
    fs::write(dir.join("t3_cleanse.cm"), src).expect("write t3");
    let out = run_c_file(&dir, "t3_cleanse.cm", &[], true);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_findings(&out);
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("SEC_CLOSE true true 0"), "{s}");
    assert!(s.contains("WITH_EXIT true true 1"), "{s}");
    assert!(s.contains("EARLY_Q true true 1"), "{s}");
    assert!(s.contains("CANCEL_UNWIND true true true true"), "{s}");
}

#[test]
fn t4_b2468_compile_fail_security_invariants() {
    let dir = fresh_dir("t4_compile_fail");
    write_app_manifest(&dir, &["std", "crypto", "tls", "kms"]);

    let cases: [(&str, &str, &str); 9] = [
        (
            "e0107_unclosed_dek.cm",
            "E0107",
            r#"import std.kms.kms;
pub fn f(c: borrow KmsClient, w: borrow WrappedDek, s: borrow Bytes) with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Foreign[Tls], Net, Clock, Suspend {
    match kms_unwrap_dek(c, w, s, monotonic_ms()) {
        Ok(dek) => { print("leaked"); },
        Err(_) => {},
    }
}
pub fn main() {}
"#,
        ),
        (
            "e0107_unclosed_pt.cm",
            "E0107",
            r#"import std.kms.kms;
pub fn f(d: borrow Dek, e: borrow EncryptedPii, a: borrow Bytes) with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt] {
    match kms_open_pii_bytes(d, e, a) {
        Ok(pt) => { print(kms_pt_len(pt)); },
        Err(_) => {},
    }
}
pub fn main() {}
"#,
        ),
        (
            "e0107_unclosed_secret.cm",
            "E0107",
            r#"import std.kms.kms;
pub fn main() with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt] {
    var b = bytes_from_str("tok");
    match kms_secret_from_bytes(b) {
        Ok(s) => { print("leaked"); },
        Err(_) => {},
    }
}
"#,
        ),
        (
            "e0119_dek_temp_across_suspend.cm",
            "E0119",
            r#"import std.kms.kms;
fn sink(r: Result[KmsError, Dek], x: Int) {
    match r { Ok(d) => { discard d.close(); }, Err(_) => {} }
    discard x;
}
pub fn f(ch: Channel[Int]) with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Suspend {
    var raw = bytes_new(32);
    let s = bytes_new(32);
    sink(kms_dek_from_bytes(raw, s, s, KmsAlg::Aes256GcmHkdf), recv(ch));
}
pub fn main() {}
"#,
        ),
        (
            "e0403_dek_not_send.cm",
            "E0403",
            r#"import std.kms.kms;
pub fn f(ch: Channel[Dek], d: Dek) with Suspend {
    discard send(ch, d);
}
pub fn main() {}
"#,
        ),
        (
            "e1505_dek_in_struct.cm",
            "E1505",
            r#"import std.kms.kms;
unique type BadHolder { d: Dek }
pub fn main() {}
"#,
        ),
        (
            "e1505_dek_eq.cm",
            "E1505",
            r#"import std.kms.kms;
pub fn f(a: borrow Dek, b: borrow Dek): Bool { a == b }
pub fn main() {}
"#,
        ),
        (
            "e0706_forge_kms_config.cm",
            "E0706",
            r#"import std.kms.kms;
pub fn main() {
    let c = KmsConfig {
        backend: KmsBackend::LocalHsmMock, alg: KmsAlg::Aes256GcmHkdf,
        endpoint_https: "http://evil", kek_id: "k", region: "", access_key_id: "",
        ca_cert_path: "", cache_ttl_ms: 0, cache_max_entries: 0, _guard: bytes_new(0),
    };
    discard c;
}
"#,
        ),
        (
            "e0706_read_encrypted_pii_field.cm",
            "E0706",
            r#"import std.kms.kms;
pub fn f(e: borrow EncryptedPii): Int { bytes_len(e.wire) }
pub fn main() {}
"#,
        ),
    ];

    for (fname, expected_code, code) in cases {
        fs::write(dir.join(fname), code).expect("write fail case");
        let out = run_emit_c(&dir, fname, &format!("{fname}.c"));
        assert!(!out.status.success(), "{fname} unexpectedly compiled!\n{}", report(&out));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(expected_code),
            "{fname}: expected `{expected_code}` in stderr, got:\n{}",
            report(&out)
        );
    }
}

#[test]
fn t5_b2469_lru_cache_ttl_eviction_cross_handle_shred_and_sigterm_drain() {
    let dir = fresh_dir("t5_lru_cache");
    write_app_manifest(&dir, &["std", "crypto", "tls", "kms"]);
    let src = r#"
import std.data;
import std.crypto.crypto;
import std.crypto.paseto_kdf;
import std.kms.kms;

fn subj(tag: Int): Bytes {
    var b = bytes_new(32);
    var i = 0;
    while i < 32 { bytes_put_be(b, i, 1, (tag * 31 + i) % 256); i = i + 1; }
    b
}

pub fn main() with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Foreign[Tls], Net, Clock, Suspend {
    let s1 = subj(1);
    let s2 = subj(2);
    let s3 = subj(3);

    // 1. Default cache_ttl_ms = 0 disables caching completely
    let cfg0 = match kms_config_local_mock("kek-lru-off", KmsAlg::Aes256GcmHkdf) { Ok(c) => c, Err(_) => { return {}; } };
    let cli0 = match kms_client_open_mock(cfg0) { Ok(c) => c, Err(_) => { return {}; } };
    let w0 = match kms_generate_dek(cli0, s1) { Ok(w) => w, Err(_) => { discard cli0.close(); return {}; } };
    let d0 = match kms_unwrap_dek(cli0, w0, s1, monotonic_ms()) { Ok(d) => d, Err(_) => { discard cli0.close(); return {}; } };
    print("CACHE_OFF", kms_debug_cache_live());
    discard d0.close();
    discard cli0.close();

    // 2. Bounded LRU (ttl=5000ms, max_entries=2) + deterministic --test-clock TTL expiry
    let base_cfg = match kms_config_local_mock("kek-lru-on", KmsAlg::Aes256GcmHkdf) { Ok(c) => c, Err(_) => { return {}; } };
    let cfg_lru = match kms_config_with_cache(base_cfg, 5000, 2) { Ok(c) => c, Err(_) => { return {}; } };
    let cli1 = match kms_client_open_mock(cfg_lru) { Ok(c) => c, Err(_) => { return {}; } };
    let cli2 = match kms_client_open_mock(cfg_lru) { Ok(c) => c, Err(_) => { discard cli1.close(); return {}; } };
    let w1 = match kms_generate_dek(cli1, s1) { Ok(w) => w, Err(_) => { discard cli1.close(); discard cli2.close(); return {}; } };
    let w2 = match kms_generate_dek(cli1, s2) { Ok(w) => w, Err(_) => { discard cli1.close(); discard cli2.close(); return {}; } };
    let w3 = match kms_generate_dek(cli1, s3) { Ok(w) => w, Err(_) => { discard cli1.close(); discard cli2.close(); return {}; } };

    // Populate s1 and s2 -> cache_live = 2
    match kms_unwrap_dek(cli1, w1, s1, monotonic_ms()) { Ok(d) => { discard d.close(); }, Err(_) => {} }
    match kms_unwrap_dek(cli1, w2, s2, monotonic_ms()) { Ok(d) => { discard d.close(); }, Err(_) => {} }
    let live_2 = kms_debug_cache_live();
    // Touch s1 so s2 is LRU, then insert s3 -> capacity eviction cleanses s2!
    match kms_unwrap_dek(cli1, w1, s1, monotonic_ms()) { Ok(d) => { discard d.close(); }, Err(_) => {} }
    let cc_pre_evict = kms_debug_cleanse_count();
    match kms_unwrap_dek(cli1, w3, s3, monotonic_ms()) { Ok(d) => { discard d.close(); }, Err(_) => {} }
    let cc_post_evict = kms_debug_cleanse_count();
    print("LRU_CAP", live_2 == 2, kms_debug_cache_live() == 2, cc_post_evict > cc_pre_evict);

    // 3. kms_evict_subject cleanses s3 across pod
    let cc_pre_sub = kms_debug_cleanse_count();
    let evicted = kms_evict_subject(s3);
    let cc_post_sub = kms_debug_cleanse_count();
    print("EVICT_SUBJ", evicted == 1, kms_debug_cache_live() == 1, cc_post_sub > cc_pre_sub);

    // 4. Cross-handle shred on cli2 immediately invalidates cli1's cached s1!
    let cc_pre_shred = kms_debug_cleanse_count();
    discard kms_shred_subject(cli2, s1);
    let cc_post_shred = kms_debug_cleanse_count();
    let s1_after_shred = match kms_unwrap_dek(cli1, w1, s1, monotonic_ms()) {
        Ok(d) => { discard d.close(); "OK" },
        Err(KmsError::KeyShredded) => "KeyShredded",
        Err(_) => "Other",
    };
    print("CROSS_HANDLE_SHRED", kms_debug_cache_live() == 0, cc_post_shred > cc_pre_shred, s1_after_shred);

    // 5. Negative TTL expiry test under --test-clock: advance past 5000ms -> expired entry NEVER served!
    match kms_unwrap_dek(cli1, w2, s2, monotonic_ms()) { Ok(d) => { discard d.close(); }, Err(_) => {} }
    let live_before_exp = kms_debug_cache_live();
    test_clock_advance(5500);
    let cc_pre_exp = kms_debug_cleanse_count();
    // Unwrap s2 at expired monotonic_ms() -> cleanses expired slot and performs fresh unwrap + re-insert
    match kms_unwrap_dek(cli1, w2, s2, monotonic_ms()) { Ok(d) => { discard d.close(); }, Err(_) => {} }
    let cc_post_exp = kms_debug_cleanse_count();
    // Now shred s2 AFTER advancing time past expiry to verify expired entry cannot serve stale DEK
    test_clock_advance(5500);
    discard kms_shred_subject(cli1, s2);
    let s2_exp_shred = match kms_unwrap_dek(cli1, w2, s2, monotonic_ms()) {
        Ok(d) => { discard d.close(); "OK" },
        Err(KmsError::KeyShredded) => "KeyShredded",
        Err(_) => "Other",
    };
    print("TTL_EXPIRY", live_before_exp == 1, cc_post_exp >= cc_pre_exp + 2, s2_exp_shred);

    // 6. Real SIGTERM drain: populate s3, install handler, raise(SIGTERM), drain -> cleansed!
    match kms_unwrap_dek(cli1, w3, s3, monotonic_ms()) { Ok(d) => { discard d.close(); }, Err(_) => {} }
    let live_pre_term = kms_debug_cache_live();
    discard kms_term_signal_install();
    discard kms_term_signal_raise();
    let saw_term = kms_term_signal();
    let cc_pre_term = kms_debug_cleanse_count();
    var drained = 0;
    if saw_term { drained = kms_drain_on_term_signal(); }
    let cc_post_term = kms_debug_cleanse_count();
    discard kms_term_signal_uninstall();
    print("TERM_DRAIN", live_pre_term == 1, saw_term, drained == 1, kms_debug_cache_live() == 0, cc_post_term > cc_pre_term);

    // 7. KmsClient.close() cleanses cached slots
    match kms_unwrap_dek(cli1, w3, s3, monotonic_ms()) { Ok(d) => { discard d.close(); }, Err(_) => {} }
    let live_pre_close = kms_debug_cache_live();
    let cc_pre_close = kms_debug_cleanse_count();
    discard cli1.close();
    discard cli2.close();
    let cc_post_close = kms_debug_cleanse_count();
    print("CLIENT_CLOSE", live_pre_close == 1, kms_debug_cache_live() == 0, cc_post_close > cc_pre_close, kms_debug_live_handles());
}
"#;
    fs::write(dir.join("t5_lru.cm"), src).expect("write t5");
    let out = run_c_file(&dir, "t5_lru.cm", &["--test-clock"], true);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_findings(&out);
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("CACHE_OFF 0"), "{s}");
    assert!(s.contains("LRU_CAP true true true"), "{s}");
    assert!(s.contains("EVICT_SUBJ true true true"), "{s}");
    assert!(s.contains("CROSS_HANDLE_SHRED true true KeyShredded"), "{s}");
    assert!(s.contains("TTL_EXPIRY true true KeyShredded"), "{s}");
    assert!(s.contains("TERM_DRAIN true true true true true"), "{s}");
    assert!(s.contains("CLIENT_CLOSE true true true 0"), "{s}");
}

#[test]
fn t6_b2470_aws_sigv4_published_test_vectors() {
    let dir = fresh_dir("t6_sigv4");
    write_app_manifest(&dir, &["std", "crypto", "kms"]);
    let src = r#"
import std.kms.kms;

pub fn main() with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt] {
    var kraw = bytes_from_str("wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY");
    let sec = match kms_secret_from_bytes(kraw) { Ok(s) => s, Err(_) => { print("FAIL sec"); return {}; } };

    let c0 = kms_debug_cleanse_count();
    // Published AWS SigV4 Docs vector (iam.amazonaws.com)
    let r1 = AwsSigV4Req {
        access_key_id: "AKIDEXAMPLE",
        region: "us-east-1",
        service: "iam",
        amz_date: "20150830T123600Z",
        method: "GET",
        canonical_uri: "/",
        canonical_query: "Action=ListUsers&Version=2010-05-08",
        canonical_headers: "content-type:application/x-www-form-urlencoded; charset=utf-8\nhost:iam.amazonaws.com\nx-amz-date:20150830T123600Z\n",
        signed_headers: "content-type;host;x-amz-date",
    };
    let a1 = match kms_aws_sigv4_sign(sec, r1, bytes_new(0)) { Ok(s) => s, Err(_) => "ERR" };
    let c1 = kms_debug_cleanse_count();
    let want1 = "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/iam/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=5d672d79c15b13162d9279b0855cfba6789a8edb4c82c400e06b5924a6f2b5d7";
    print("V1", a1 == want1, c1 >= c0 + 5);

    // Published AWS SigV4 Test Suite `get-vanilla` vector
    let r2 = AwsSigV4Req {
        access_key_id: "AKIDEXAMPLE",
        region: "us-east-1",
        service: "service",
        amz_date: "20150830T123600Z",
        method: "GET",
        canonical_uri: "/",
        canonical_query: "",
        canonical_headers: "host:example.amazonaws.com\nx-amz-date:20150830T123600Z\n",
        signed_headers: "host;x-amz-date",
    };
    let a2 = match kms_aws_sigv4_sign(sec, r2, bytes_new(0)) { Ok(s) => s, Err(_) => "ERR" };
    let want2 = "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, SignedHeaders=host;x-amz-date, Signature=5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31";
    print("V2", a2 == want2);

    // AWS KMS POST TrentService.GenerateDataKey vector
    let r3 = AwsSigV4Req {
        access_key_id: "AKIDEXAMPLE",
        region: "us-east-1",
        service: "kms",
        amz_date: "20261229T180000Z",
        method: "POST",
        canonical_uri: "/",
        canonical_query: "",
        canonical_headers: "content-type:application/x-amz-json-1.1\nhost:kms.us-east-1.amazonaws.com\nx-amz-date:20261229T180000Z\nx-amz-target:TrentService.GenerateDataKey\n",
        signed_headers: "content-type;host;x-amz-date;x-amz-target",
    };
    let a3 = match kms_aws_sigv4_sign(sec, r3, bytes_from_str("{\"KeyId\":\"alias/caiman-pii\",\"KeySpec\":\"AES_256\"}")) { Ok(s) => s, Err(_) => "ERR" };
    let want3 = "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20261229/us-east-1/kms/aws4_request, SignedHeaders=content-type;host;x-amz-date;x-amz-target, Signature=8b77af5cf7cfa29adde12dfefdef45df5f3b871546badad7ed910b50e091f142";
    print("V3", a3 == want3);
    discard sec.close();
    print("LIVE", kms_debug_live_handles());
}
"#;
    fs::write(dir.join("t6_sigv4.cm"), src).expect("write t6");
    let out = run_c_file(&dir, "t6_sigv4.cm", &[], true);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_findings(&out);
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("V1 true true"), "{s}");
    assert!(s.contains("V2 true"), "{s}");
    assert!(s.contains("V3 true"), "{s}");
    assert!(s.contains("LIVE 0"), "{s}");
}

#[test]
fn t7_b2470_vault_transit_and_aws_kms_https_e2e_and_error_mapping() {
    let dir = fresh_dir("t7_remote_kms");
    make_certs(&dir);
    write_app_manifest(&dir, &["std", "crypto", "tls", "kms"]);
    let port = free_ports(1)[0];

    let src = format!(
        "
import std.data;
import std.io;
import std.http;
import std.json;
import std.crypto.crypto;
import std.crypto.paseto_kdf;
import std.tls.tls;
import std.kms.kms;

fn err_tag(e: KmsError): Str {{
    match e {{
        KmsError::KeyShredded => \"KeyShredded\",
        KmsError::IntegrityFailed => \"IntegrityFailed\",
        KmsError::AuthFailed => \"AuthFailed\",
        KmsError::BackendUnavailable => \"BackendUnavailable\",
        KmsError::InvalidInput => \"InvalidInput\",
        KmsError::RateLimited => \"RateLimited\",
        KmsError::InternalError => \"InternalError\",
        _ => \"Other\",
    }}
}}

fn subj(tag: Int): Bytes {{
    var b = bytes_new(32);
    var i = 0;
    while i < 32 {{ bytes_put_be(b, i, 1, (tag * 17 + i) % 256); i = i + 1; }}
    b
}}

fn srv_send_all(c: borrow Conn, s: borrow TlsSession, resp: borrow Bytes) with Foreign[Tls], Net, Suspend, Clock {{
    var off = 0;
    let n = bytes_len(resp);
    while off < n {{
        match tls\x5fsend(c, s, resp, off, n - off, 5000) {{
            Ok(k) => {{ if k <= 0 {{ return {{}}; }} off = off + k; }},
            Err(_) => {{ return {{}}; }},
        }}
    }}
}}

fn srv_reply(c: borrow Conn, s: borrow TlsSession, code: Int, body: Str) with Foreign[Tls], Net, Suspend, Clock {{
    let bb = bytes_from_str(body);
    var w = bytes_with_cap(128 + bytes_len(bb));
    discard http\x5fw_status(w, 11, code);
    io\x5fw_text(w, \"Content-Type: application/json\\r\\nConnection: close\\r\\n\");
    discard http\x5fw_content_length(w, bytes_len(bb));
    http\x5fw_head_end(w);
    io\x5fw_bytes(w, bb);
    srv_send_all(c, s, w);
}}

fn json_str_field(b: borrow Bytes, key: Str): Str {{
    let pos = js\x5fobj_get(b, js\x5fskip_ws(b, 0), bytes_from_str(key));
    if pos < 0 {{ return \"\"; }}
    var out = bytes_with_cap(256);
    if !js\x5fstr_into(b, pos, out) {{ return \"\"; }}
    match str_from_bytes(out) {{ Ok(s) => s, Err(_) => \"\" }}
}}

fn mock_https_server(ready: Channel[Int], srv_done: Channel[Int], port: Int, n_reqs: Int) with Foreign[Tls], Foreign[Crypto], Net, Suspend, Clock {{
    let sctx = match tls\x5fctx_server(\"cert.pem\", \"key.pem\") {{ Ok(id) => id, Err(_) => {{ discard send(ready, -1); return {{}}; }} }};
    let lis = match tcp_listen_at(\"127.0.0.1\", port) {{ Ok(l) => l, Err(_) => {{ discard send(ready, -1); return {{}}; }} }};
    discard send(ready, 1);
    var vault_shredded = false;
    var aws_shredded = false;
    var aws_dek_b64 = \"\";
    var handled = 0;
    while handled < n_reqs {{
        let c = match tcp_accept(lis) {{ Ok(conn) => conn, Err(_) => {{ break; }} }};
        match tls\x5fsession_new(sctx, \"\") {{
            Some(s) => {{
                match tls\x5faccept(c, s, 5000) {{
                    Ok(_) => {{
                        var st = http\x5fnew(0, 32768, 8192, 64, 65536, 0);
                        var rb = bytes_new(8192);
                        var body = bytes_with_cap(4096);
                        var done = false;
                        while !done {{
                            let ev = http\x5fnext(st);
                            if ev == 0 {{
                                match tls\x5frecv(c, s, rb, 5000) {{
                                    Ok(n) => {{ if n > 0 {{ discard http\x5ffeed(st, rb, 0, n); }} else {{ http\x5fend(st); done = true; }} }},
                                    Err(_) => {{ done = true; }},
                                }}
                            }} else if ev == 4 {{
                                discard http\x5fbody_into(st, body);
                            }} else if ev == 5 || ev < 0 {{
                                done = true;
                            }}
                        }}
                        var target_b = bytes_with_cap(128);
                        http\x5ftarget_into(st, target_b);
                        let target = match str_from_bytes(target_b) {{ Ok(t) => t, Err(_) => \"\" }};
                        var vtok_b = bytes_with_cap(128);
                        let has_vtok = http\x5fheader_get(st, bytes_from_str(\"x-vault-token\"), vtok_b);
                        let vtok = if has_vtok {{ match str_from_bytes(vtok_b) {{ Ok(t) => t, Err(_) => \"\" }} }} else {{ \"\" }};
                        var amz_t_b = bytes_with_cap(128);
                        let has_amz = http\x5fheader_get(st, bytes_from_str(\"x-amz-target\"), amz_t_b);
                        let amz_t = if has_amz {{ match str_from_bytes(amz_t_b) {{ Ok(t) => t, Err(_) => \"\" }} }} else {{ \"\" }};
                        var auth_b = bytes_with_cap(512);
                        let has_auth = http\x5fheader_get(st, bytes_from_str(\"authorization\"), auth_b);
                        let sigv4_ok = has_auth && bytes_len(auth_b) > 40 && bytes_eq(auth_b, 0, bytes_from_str(\"AWS4-HMAC-SHA256 \"), 0, 17);

                        if target == \"/v1/transit/encrypt/rate429\" {{
                            srv_reply(c, s, 429, \"{{\\\"errors\\\":[\\\"rate limit exceeded\\\"]}}\");
                        }} else if target == \"/v1/transit/encrypt/err503\" {{
                            srv_reply(c, s, 503, \"{{\\\"errors\\\":[\\\"vault sealed\\\"]}}\");
                        }} else if target == \"/v1/transit/encrypt/redir302\" {{
                            srv_reply(c, s, 302, \"{{}}\");
                        }} else if target == \"/v1/transit/encrypt/pii-kek\" {{
                            if vtok != \"hvs.caiman-vault-secret\" {{
                                srv_reply(c, s, 403, \"{{\\\"errors\\\":[\\\"permission denied\\\"]}}\");
                            }} else {{
                                let pt = json_str_field(body, \"plaintext\");
                                srv_reply(c, s, 200, \"{{\\\"data\\\":{{\\\"ciphertext\\\":\\\"vault:v1:\" + pt + \"\\\"}}}}\");
                            }}
                        }} else if target == \"/v1/transit/decrypt/pii-kek\" {{
                            if vtok != \"hvs.caiman-vault-secret\" {{
                                srv_reply(c, s, 401, \"{{\\\"errors\\\":[\\\"unauthorized\\\"]}}\");
                            }} else if vault_shredded {{
                                srv_reply(c, s, 400, \"{{\\\"errors\\\":[\\\"subject key shredded\\\"]}}\");
                            }} else {{
                                let ct = json_str_field(body, \"ciphertext\");
                                let cb = bytes_from_str(ct);
                                let pt = match str_from_bytes(bd\x5fsub(cb, 9, bytes_len(cb) - 9)) {{ Ok(p) => p, Err(_) => \"\" }};
                                srv_reply(c, s, 200, \"{{\\\"data\\\":{{\\\"plaintext\\\":\\\"\" + pt + \"\\\"}}}}\");
                            }}
                        }} else if target == \"/v1/transit/keys/pii-kek/shred\" {{
                            vault_shredded = true;
                            srv_reply(c, s, 200, \"{{\\\"shredded\\\":true}}\");
                        }} else if has_amz {{
                            if !sigv4_ok {{
                                srv_reply(c, s, 403, \"{{\\\"__type\\\":\\\"UnrecognizedClientException\\\"}}\");
                            }} else if amz_t == \"TrentService.GenerateDataKey\" {{
                                var dk = bytes_new(32);
                                var k = 0;
                                while k < 32 {{ bytes_put_be(dk, k, 1, (k * 9 + 5) % 256); k = k + 1; }}
                                let b64 = match str_from_bytes(kms_b64_encode(dk)) {{ Ok(x) => x, Err(_) => \"\" }};
                                aws_dek_b64 = b64;
                                srv_reply(c, s, 200, \"{{\\\"Plaintext\\\":\\\"\" + b64 + \"\\\",\\\"CiphertextBlob\\\":\\\"\" + b64 + \"\\\"}}\");
                            }} else if amz_t == \"TrentService.Encrypt\" {{
                                let pt = json_str_field(body, \"Plaintext\");
                                srv_reply(c, s, 200, \"{{\\\"CiphertextBlob\\\":\\\"\" + pt + \"\\\"}}\");
                            }} else if amz_t == \"TrentService.Decrypt\" {{
                                if aws_shredded {{
                                    srv_reply(c, s, 400, \"{{\\\"__type\\\":\\\"DisabledException\\\",\\\"message\\\":\\\"key destroyed\\\"}}\");
                                }} else {{
                                    let blob = json_str_field(body, \"CiphertextBlob\");
                                    srv_reply(c, s, 200, \"{{\\\"Plaintext\\\":\\\"\" + blob + \"\\\"}}\");
                                }}
                            }} else if amz_t == \"TrentService.ScheduleKeyDeletion\" {{
                                aws_shredded = true;
                                srv_reply(c, s, 200, \"{{\\\"KeyState\\\":\\\"PendingDeletion\\\"}}\");
                            }} else {{
                                srv_reply(c, s, 500, \"{{\\\"message\\\":\\\"unknown target\\\"}}\");
                            }}
                        }} else {{
                            srv_reply(c, s, 500, \"{{\\\"errors\\\":[\\\"internal\\\"]}}\");
                        }}
                        discard tls\x5fshutdown_send(c, s, 1000);
                    }},
                    Err(_) => {{}},
                }}
                discard s.close();
            }},
            None => {{}},
        }}
        discard c.close();
        handled = handled + 1;
    }}
    discard lis.close();
    discard send(srv_done, 1);
}}

pub fn main() with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Foreign[Tls], Net, Clock, Suspend, Spawn {{
    let port = {port};
    let ep = \"https://127.0.0.1:\" + int_str(port);
    let ready: Channel[Int] = channel(1, Block);
    let srv_done: Channel[Int] = channel(1, Block);
    // 14 client requests hit the server (4 Vault + 5 Error/TLS + 5 AWS)
    let srv = spawn mock_https_server(ready.clone(), srv_done.clone(), port, 14);
    discard srv;
    if recv(ready) != 1 {{ print(\"FAIL srv\"); return {{}}; }}

    let sa = subj(1);
    let ctx = bytes_from_str(\"users\\0ssn\\0u1\");
    let pii = bytes_from_str(\"999-00-1234\");

    // 1. Vault Transit full lifecycle (AES-256-GCM + HKDF)
    let vcfg0 = match kms_config_vault(ep, \"pii-kek\", KmsAlg::Aes256GcmHkdf) {{ Ok(c) => c, Err(_) => {{ return {{}}; }} }};
    let vcfg = match kms_config_with_tls_ca(vcfg0, \"ca.pem\") {{ Ok(c) => c, Err(_) => {{ return {{}}; }} }};
    var vtok = bytes_from_str(\"hvs.caiman-vault-secret\");
    let vsec = match kms_secret_from_bytes(vtok) {{ Ok(s) => s, Err(_) => {{ return {{}}; }} }};
    let vcli = match kms_client_open_authed(vcfg, vsec) {{ Ok(c) => c, Err(_) => {{ discard vsec.close(); return {{}}; }} }};
    let vw = match kms_generate_dek(vcli, sa) {{ Ok(w) => w, Err(e) => {{ print(\"FAIL vgen\", err_tag(e)); discard vcli.close(); discard vsec.close(); return {{}}; }} }};
    let vdek = match kms_unwrap_dek(vcli, vw, sa, monotonic_ms()) {{ Ok(d) => d, Err(e) => {{ print(\"FAIL vunw\", err_tag(e)); discard vcli.close(); discard vsec.close(); return {{}}; }} }};
    let venv = match kms_seal_pii(vdek, ctx, pii) {{ Ok(e) => e, Err(_) => {{ discard vdek.close(); discard vcli.close(); discard vsec.close(); return {{}}; }} }};
    let vpt = match kms_open_pii_bytes(vdek, venv, kms_aad_for(venv, ctx)) {{ Ok(p) => p, Err(_) => {{ discard vdek.close(); discard vcli.close(); discard vsec.close(); return {{}}; }} }};
    var out = bytes_new(32);
    let vn = match kms_pt_copy_into(vpt, out) {{ Ok(n) => n, Err(_) => -1 }};
    discard vpt.close();
    discard vdek.close();
    discard kms_shred_subject(vcli, sa);
    let v_after = match kms_unwrap_dek(vcli, vw, sa, monotonic_ms()) {{ Ok(d) => {{ discard d.close(); \"OK\" }}, Err(e) => err_tag(e) }};
    print(\"VAULT_E2E\", vn == bytes_len(pii) && bytes_eq(out, 0, pii, 0, vn), v_after);
    discard vcli.close();

    // 2. Vault error mapping: 403 AuthFailed, 429 RateLimited, 503 BackendUnavailable, 302 redirect refused, TLS ca2.pem verify refused
    var bad_tok = bytes_from_str(\"hvs.wrong-token\");
    let bad_sec = match kms_secret_from_bytes(bad_tok) {{ Ok(s) => s, Err(_) => {{ discard vsec.close(); return {{}}; }} }};
    let vbad = match kms_client_open_authed(vcfg, bad_sec) {{ Ok(c) => c, Err(_) => {{ discard bad_sec.close(); discard vsec.close(); return {{}}; }} }};
    let e403 = match kms_generate_dek(vbad, sa) {{ Ok(_) => \"OK\", Err(e) => err_tag(e) }};
    discard vbad.close();
    discard bad_sec.close();

    let c429_0 = match kms_config_vault(ep, \"rate429\", KmsAlg::Aes256GcmHkdf) {{ Ok(c) => c, Err(_) => {{ discard vsec.close(); return {{}}; }} }};
    let c429 = match kms_config_with_tls_ca(c429_0, \"ca.pem\") {{ Ok(c) => c, Err(_) => {{ discard vsec.close(); return {{}}; }} }};
    let cli429 = match kms_client_open_authed(c429, vsec) {{ Ok(c) => c, Err(_) => {{ discard vsec.close(); return {{}}; }} }};
    let e429 = match kms_generate_dek(cli429, sa) {{ Ok(_) => \"OK\", Err(e) => err_tag(e) }};
    discard cli429.close();

    let c503_0 = match kms_config_vault(ep, \"err503\", KmsAlg::Aes256GcmHkdf) {{ Ok(c) => c, Err(_) => {{ discard vsec.close(); return {{}}; }} }};
    let c503 = match kms_config_with_tls_ca(c503_0, \"ca.pem\") {{ Ok(c) => c, Err(_) => {{ discard vsec.close(); return {{}}; }} }};
    let cli503 = match kms_client_open_authed(c503, vsec) {{ Ok(c) => c, Err(_) => {{ discard vsec.close(); return {{}}; }} }};
    let e503 = match kms_generate_dek(cli503, sa) {{ Ok(_) => \"OK\", Err(e) => err_tag(e) }};
    discard cli503.close();

    let c302_0 = match kms_config_vault(ep, \"redir302\", KmsAlg::Aes256GcmHkdf) {{ Ok(c) => c, Err(_) => {{ discard vsec.close(); return {{}}; }} }};
    let c302 = match kms_config_with_tls_ca(c302_0, \"ca.pem\") {{ Ok(c) => c, Err(_) => {{ discard vsec.close(); return {{}}; }} }};
    let cli302 = match kms_client_open_authed(c302, vsec) {{ Ok(c) => c, Err(_) => {{ discard vsec.close(); return {{}}; }} }};
    let e302 = match kms_generate_dek(cli302, sa) {{ Ok(_) => \"OK\", Err(e) => err_tag(e) }};
    discard cli302.close();

    let ctls_0 = match kms_config_vault(ep, \"pii-kek\", KmsAlg::Aes256GcmHkdf) {{ Ok(c) => c, Err(_) => {{ discard vsec.close(); return {{}}; }} }};
    let ctls = match kms_config_with_tls_ca(ctls_0, \"ca2.pem\") {{ Ok(c) => c, Err(_) => {{ discard vsec.close(); return {{}}; }} }};
    let clitls = match kms_client_open_authed(ctls, vsec) {{ Ok(c) => c, Err(_) => {{ discard vsec.close(); return {{}}; }} }};
    let etls = match kms_generate_dek(clitls, sa) {{ Ok(_) => \"OK\", Err(e) => err_tag(e) }};
    discard clitls.close();
    discard vsec.close();
    print(\"ERRORS\", e403, e429, e503, e302, etls);

    // 3. AWS KMS full lifecycle (SigV4 + XChaCha20-Poly1305)
    let acfg0 = match kms_config_aws_endpoint(ep, \"us-east-1\", \"arn:aws:kms:us-east-1:123456789012:key/test\", \"AKIAEXAMPLE\", KmsAlg::XChaCha20Poly1305) {{ Ok(c) => c, Err(_) => {{ return {{}}; }} }};
    let acfg = match kms_config_with_tls_ca(acfg0, \"ca.pem\") {{ Ok(c) => c, Err(_) => {{ return {{}}; }} }};
    var araw = bytes_from_str(\"wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY\");
    let asec = match kms_secret_from_bytes(araw) {{ Ok(s) => s, Err(_) => {{ return {{}}; }} }};
    let acli = match kms_client_open_authed(acfg, asec) {{ Ok(c) => c, Err(_) => {{ discard asec.close(); return {{}}; }} }};
    let aw = match kms_generate_dek(acli, sa) {{ Ok(w) => w, Err(e) => {{ print(\"FAIL agen\", err_tag(e)); discard acli.close(); discard asec.close(); return {{}}; }} }};
    let adek = match kms_unwrap_dek(acli, aw, sa, monotonic_ms()) {{ Ok(d) => d, Err(e) => {{ print(\"FAIL aunw\", err_tag(e)); discard acli.close(); discard asec.close(); return {{}}; }} }};
    let aw2 = match kms_wrap_dek(acli, adek, sa) {{ Ok(w) => w, Err(e) => {{ print(\"FAIL awrap\", err_tag(e)); discard adek.close(); discard acli.close(); discard asec.close(); return {{}}; }} }};
    let aenv = match kms_seal_pii(adek, ctx, pii) {{ Ok(e) => e, Err(_) => {{ discard adek.close(); discard acli.close(); discard asec.close(); return {{}}; }} }};
    let apt = match kms_open_pii_bytes(adek, aenv, kms_aad_for(aenv, ctx)) {{ Ok(p) => p, Err(_) => {{ discard adek.close(); discard acli.close(); discard asec.close(); return {{}}; }} }};
    var aout = bytes_new(32);
    let an = match kms_pt_copy_into(apt, aout) {{ Ok(n) => n, Err(_) => -1 }};
    discard apt.close();
    discard adek.close();
    discard kms_shred_subject(acli, sa);
    let a_after = match kms_unwrap_dek(acli, aw2, sa, monotonic_ms()) {{ Ok(d) => {{ discard d.close(); \"OK\" }}, Err(e) => err_tag(e) }};
    print(\"AWS_E2E\", an == bytes_len(pii) && bytes_eq(aout, 0, pii, 0, an), a_after);
    discard acli.close();
    discard asec.close();

    discard recv(srv_done);
    print(\"CLEAN\", kms_debug_live_handles(), tls\x5fsessions_live());
}}
"
    );
    fs::write(dir.join("t7_remote.cm"), src).expect("write t7");
    let out = run_c_file(&dir, "t7_remote.cm", &[], true);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_findings(&out);
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("VAULT_E2E true KeyShredded"), "{s}");
    assert!(
        s.contains("ERRORS AuthFailed RateLimited BackendUnavailable BackendUnavailable BackendUnavailable"),
        "{s}"
    );
    assert!(s.contains("AWS_E2E true KeyShredded"), "{s}");
    assert!(s.contains("CLEAN 0 0"), "{s}");
}

#[test]
fn t8_b2471_kms_gcp_layer5_oauth2_m2m_https_and_e1504() {
    // Part A: Negative test verifying E1504 if a package at layer = 4 depends on kms + auth_client (layer 4)
    {
        let bad_dir = fresh_dir("t8_bad_layer");
        fs::write(
            bad_dir.join("caiman.toml"),
            "package = \"bad_gcp\"\nlayer = 4\ndepends = [\"std\", \"kms\", \"auth_client\"]\nshared = [\"std\", \"kms\", \"auth_client\"]\nexposes = [\"main\"]\n",
        )
        .expect("write bad toml");
        fs::write(
            bad_dir.join("bad.cm"),
            "import std.kms.kms;\nimport std.auth_client.auth_client;\npub fn main() {}\n",
        )
        .expect("write bad.cm");
        let out = run_emit_c(&bad_dir, "bad.cm", "bad.c");
        assert!(!out.status.success(), "layer=4 depending on layer=4 must fail!");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("E1504"), "expected E1504, got:\n{}", report(&out));
    }

    // Part B: End-to-end GCP Cloud KMS over HTTPS + std/auth_client OAuth2 M2M under ASan+UBSan+LSan
    let dir = fresh_dir("t8_gcp_e2e");
    make_certs(&dir);
    write_app_manifest(
        &dir,
        &["std", "crypto", "tls", "auth", "kms", "auth_client", "kms_gcp"],
    );
    let port = free_ports(1)[0];
    let src = format!(
        "
import std.data;
import std.io;
import std.http;
import std.json;
import std.crypto.crypto;
import std.crypto.paseto_kdf;
import std.tls.tls;
import std.auth.auth;
import std.auth_client.auth_client;
import std.kms.kms;
import std.kms_gcp.kms_gcp;

fn err_tag(e: KmsError): Str {{
    match e {{
        KmsError::KeyShredded => \"KeyShredded\",
        KmsError::IntegrityFailed => \"IntegrityFailed\",
        KmsError::AuthFailed => \"AuthFailed\",
        KmsError::BackendUnavailable => \"BackendUnavailable\",
        KmsError::InvalidInput => \"InvalidInput\",
        KmsError::RateLimited => \"RateLimited\",
        KmsError::InternalError => \"InternalError\",
        _ => \"Other\",
    }}
}}

fn subj(tag: Int): Bytes {{
    var b = bytes_new(32);
    var i = 0;
    while i < 32 {{ bytes_put_be(b, i, 1, (tag * 23 + i) % 256); i = i + 1; }}
    b
}}

fn srv_send_all(c: borrow Conn, s: borrow TlsSession, resp: borrow Bytes) with Foreign[Tls], Net, Suspend, Clock {{
    var off = 0;
    let n = bytes_len(resp);
    while off < n {{
        match tls\x5fsend(c, s, resp, off, n - off, 5000) {{
            Ok(k) => {{ if k <= 0 {{ return {{}}; }} off = off + k; }},
            Err(_) => {{ return {{}}; }},
        }}
    }}
}}

fn srv_reply(c: borrow Conn, s: borrow TlsSession, code: Int, body: Str) with Foreign[Tls], Net, Suspend, Clock {{
    let bb = bytes_from_str(body);
    var w = bytes_with_cap(128 + bytes_len(bb));
    discard http\x5fw_status(w, 11, code);
    io\x5fw_text(w, \"Content-Type: application/json\\r\\nConnection: close\\r\\n\");
    discard http\x5fw_content_length(w, bytes_len(bb));
    http\x5fw_head_end(w);
    io\x5fw_bytes(w, bb);
    srv_send_all(c, s, w);
}}

fn jstr(b: borrow Bytes, key: Str): Str {{
    let pos = js\x5fobj_get(b, js\x5fskip_ws(b, 0), bytes_from_str(key));
    if pos < 0 {{ return \"\"; }}
    var out = bytes_with_cap(256);
    if !js\x5fstr_into(b, pos, out) {{ return \"\"; }}
    match str_from_bytes(out) {{ Ok(s) => s, Err(_) => \"\" }}
}}

fn mock_gcp_and_oauth_server(ready: Channel[Int], srv_done: Channel[Int], port: Int) with Foreign[Tls], Net, Suspend, Clock {{
    let sctx = match tls\x5fctx_server(\"cert.pem\", \"key.pem\") {{ Ok(id) => id, Err(_) => {{ discard send(ready, -1); return {{}}; }} }};
    let lis = match tcp_listen_at(\"127.0.0.1\", port) {{ Ok(l) => l, Err(_) => {{ discard send(ready, -1); return {{}}; }} }};
    discard send(ready, 1);
    var saved_aad = \"\";
    var destroyed = false;
    var running = true;
    while running {{
        let c = match tcp_accept(lis) {{ Ok(conn) => conn, Err(_) => {{ break; }} }};
        match tls\x5fsession_new(sctx, \"\") {{
            Some(s) => {{
                match tls\x5faccept(c, s, 5000) {{
                    Ok(_) => {{
                        var st = http\x5fnew(0, 32768, 8192, 64, 65536, 0);
                        var rb = bytes_new(8192);
                        var body = bytes_with_cap(4096);
                        var done = false;
                        while !done {{
                            let ev = http\x5fnext(st);
                            if ev == 0 {{
                                match tls\x5frecv(c, s, rb, 5000) {{
                                    Ok(n) => {{ if n > 0 {{ discard http\x5ffeed(st, rb, 0, n); }} else {{ http\x5fend(st); done = true; }} }},
                                    Err(_) => {{ done = true; }},
                                }}
                            }} else if ev == 4 {{
                                discard http\x5fbody_into(st, body);
                            }} else if ev == 5 || ev < 0 {{
                                done = true;
                            }}
                        }}
                        var tb = bytes_with_cap(256);
                        http\x5ftarget_into(st, tb);
                        let target = match str_from_bytes(tb) {{ Ok(t) => t, Err(_) => \"\" }};
                        var ab = bytes_with_cap(256);
                        let has_auth = http\x5fheader_get(st, bytes_from_str(\"authorization\"), ab);
                        let want_bearer = bytes_from_str(\"Bearer ya29.caiman-m2m-token\");
                        let bearer_ok = has_auth && bytes_len(ab) == bytes_len(want_bearer) && bytes_eq(ab, 0, want_bearer, 0, bytes_len(want_bearer));

                        if target == \"/__stop\" {{
                            running = false;
                            srv_reply(c, s, 200, \"{{\\\"stopped\\\":true}}\");
                        }} else if target == \"/oauth/token\" {{
                            let ok_form = bytes_len(body) > 20;
                            if ok_form {{
                                srv_reply(c, s, 200, \"{{\\\"access_token\\\":\\\"ya29.caiman-m2m-token\\\",\\\"token_type\\\":\\\"Bearer\\\",\\\"expires_in\\\":3600}}\");
                            }} else {{
                                srv_reply(c, s, 401, \"{{\\\"error\\\":\\\"invalid_client\\\"}}\");
                            }}
                        }} else if !bearer_ok {{
                            srv_reply(c, s, 401, \"{{\\\"error\\\":{{\\\"status\\\":\\\"UNAUTHENTICATED\\\"}}}}\");
                        }} else if target == \"/v1/projects/p/locations/global/keyRings/r/cryptoKeys/k:encrypt\" {{
                            let pt = jstr(body, \"plaintext\");
                            saved_aad = jstr(body, \"additionalAuthenticatedData\");
                            srv_reply(c, s, 200, \"{{\\\"ciphertext\\\":\\\"\" + pt + \"\\\"}}\");
                        }} else if target == \"/v1/projects/p/locations/global/keyRings/r/cryptoKeys/k:decrypt\" {{
                            let aad = jstr(body, \"additionalAuthenticatedData\");
                            if destroyed {{
                                srv_reply(c, s, 400, \"{{\\\"error\\\":{{\\\"status\\\":\\\"FAILED_PRECONDITION\\\",\\\"message\\\":\\\"CryptoKeyVersion is DESTROYED\\\"}}}}\");
                            }} else if aad != saved_aad {{
                                srv_reply(c, s, 400, \"{{\\\"error\\\":{{\\\"status\\\":\\\"INVALID_ARGUMENT\\\",\\\"message\\\":\\\"additionalAuthenticatedData mismatch\\\"}}}}\");
                            }} else {{
                                let ct = jstr(body, \"ciphertext\");
                                srv_reply(c, s, 200, \"{{\\\"plaintext\\\":\\\"\" + ct + \"\\\"}}\");
                            }}
                        }} else if target == \"/v1/projects/p/locations/global/keyRings/r/cryptoKeys/k:destroy\" {{
                            destroyed = true;
                            srv_reply(c, s, 200, \"{{\\\"state\\\":\\\"DESTROYED\\\"}}\");
                        }} else {{
                            srv_reply(c, s, 404, \"{{\\\"error\\\":{{\\\"status\\\":\\\"NOT_FOUND\\\"}}}}\");
                        }}
                        discard tls\x5fshutdown_send(c, s, 1000);
                    }},
                    Err(_) => {{}},
                }}
                discard s.close();
            }},
            None => {{}},
        }}
        discard c.close();
    }}
    discard lis.close();
    discard send(srv_done, 1);
}}

pub fn main() with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Foreign[Tls], Foreign[Auth], Net, Clock, Suspend, Spawn {{
    let port = {port};
    let ep = \"https://127.0.0.1:\" + int_str(port);
    let ready: Channel[Int] = channel(1, Block);
    let srv_done: Channel[Int] = channel(1, Block);
    let srv = spawn mock_gcp_and_oauth_server(ready.clone(), srv_done.clone(), port);
    discard srv;
    if recv(ready) != 1 {{ print(\"FAIL srv\"); return {{}}; }}

    let ocfg0 = match oauth_client_config_new(ep + \"/oauth/token\", \"caiman-kms-sa\", \"https://www.googleapis.com/auth/cloudkms\", 60, 5000) {{
        Ok(c) => c, Err(_) => {{ print(\"FAIL ocfg\"); return {{}}; }},
    }};
    let ocfg = match oauth_client_config_with_ca(ocfg0, \"ca.pem\", true) {{
        Ok(c) => c, Err(_) => {{ print(\"FAIL oca\"); return {{}}; }},
    }};
    var sraw = bytes_from_str(\"gcp-m2m-client-secret-xyz\");
    let csec = match client_secret_from_bytes(sraw) {{
        Ok(s) => s, Err(_) => {{ print(\"FAIL csec\"); return {{}}; }},
    }};

    let gcp = match kms_gcp_client_open_with_ca(ep, \"projects/p/locations/global/keyRings/r/cryptoKeys/k\", KmsAlg::Aes256GcmHkdf, ocfg, \"ca.pem\") {{
        Ok(c) => c, Err(e) => {{ print(\"FAIL gopen\", err_tag(e)); discard csec.close(); return {{}}; }},
    }};

    let sa = subj(4);
    let sb = subj(5);
    let ctx = bytes_from_str(\"gcp\\0pii\\0row1\");
    let pii = bytes_from_str(\"gcp-protected-pii\");

    let w1 = match kms_gcp_generate_dek(gcp, csec, sa) {{ Ok(w) => w, Err(e) => {{ print(\"FAIL ggen\", err_tag(e)); kms_gcp_client_close(gcp); discard csec.close(); return {{}}; }} }};
    let dek = match kms_gcp_unwrap_dek(gcp, csec, w1, sa) {{ Ok(d) => d, Err(e) => {{ print(\"FAIL gunw\", err_tag(e)); kms_gcp_client_close(gcp); discard csec.close(); return {{}}; }} }};
    let w2 = match kms_gcp_wrap_dek(gcp, csec, dek, sa) {{ Ok(w) => w, Err(e) => {{ print(\"FAIL gwrap\", err_tag(e)); discard dek.close(); kms_gcp_client_close(gcp); discard csec.close(); return {{}}; }} }};
    let env = match kms_seal_pii(dek, ctx, pii) {{ Ok(e) => e, Err(_) => {{ discard dek.close(); kms_gcp_client_close(gcp); discard csec.close(); return {{}}; }} }};
    let pt = match kms_open_pii_bytes(dek, env, kms_aad_for(env, ctx)) {{ Ok(p) => p, Err(_) => {{ discard dek.close(); kms_gcp_client_close(gcp); discard csec.close(); return {{}}; }} }};
    var out = bytes_new(32);
    let n = match kms_pt_copy_into(pt, out) {{ Ok(k) => k, Err(_) => -1 }};
    discard pt.close();
    discard dek.close();
    print(\"GCP_E2E\", n == bytes_len(pii) && bytes_eq(out, 0, pii, 0, n));

    // AAD mismatch on server: wrap with sb (but pass w1 ciphertext encrypted under sa's AAD) -> IntegrityFailed!
    let aad_err = match kms_wrapped_dek_new(sb, kms_wrapped_dek_kek_hash(w1), KmsAlg::Aes256GcmHkdf, kms_wrapped_dek_ciphertext(w1)) {{
        Ok(w_bad_aad) => match kms_gcp_unwrap_dek(gcp, csec, w_bad_aad, sb) {{ Ok(d) => {{ discard d.close(); \"OK\" }}, Err(e) => err_tag(e) }},
        Err(e) => err_tag(e),
    }};
    let bad_kh_err = match kms_wrapped_dek_new(sa, sb, KmsAlg::Aes256GcmHkdf, kms_wrapped_dek_ciphertext(w1)) {{
        Ok(w_bad_kh) => match kms_gcp_unwrap_dek(gcp, csec, w_bad_kh, sa) {{ Ok(d) => {{ discard d.close(); \"OK\" }}, Err(e) => err_tag(e) }},
        Err(e) => err_tag(e),
    }};
    let bad_alg_err = match kms_wrapped_dek_new(sa, kms_wrapped_dek_kek_hash(w1), KmsAlg::XChaCha20Poly1305, kms_wrapped_dek_ciphertext(w1)) {{
        Ok(w_bad_alg) => match kms_gcp_unwrap_dek(gcp, csec, w_bad_alg, sa) {{ Ok(d) => {{ discard d.close(); \"OK\" }}, Err(e) => err_tag(e) }},
        Err(e) => err_tag(e),
    }};
    print(\"GCP_AAD_MISMATCH\", aad_err, bad_kh_err, bad_alg_err);

    // Destroyed CryptoKeyVersion -> KeyShredded!
    discard kms_gcp_shred_subject(gcp, csec, sa);
    let shred_err = match kms_gcp_unwrap_dek(gcp, csec, w2, sa) {{ Ok(d) => {{ discard d.close(); \"OK\" }}, Err(e) => err_tag(e) }};
    print(\"GCP_SHREDDED\", shred_err);

    kms_gcp_client_close(gcp);
    discard csec.close();
    var stop_resp = bytes_with_cap(64);
    discard kms_https_post_json(ep + \"/__stop\", \"ca.pem\", bytes_from_str(\"Content-Type: application/json\\r\\n\"), bytes_from_str(\"{{}}\"), 5000, stop_resp);
    discard recv(srv_done);
    print(\"CLEAN\", kms_debug_live_handles(), tls\x5fsessions_live());
}}
"
    );
    fs::write(dir.join("t8_gcp.cm"), src).expect("write t8");
    let out = run_c_file(&dir, "t8_gcp.cm", &[], true);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_findings(&out);
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("GCP_E2E true"), "{s}");
    assert!(s.contains("GCP_AAD_MISMATCH IntegrityFailed IntegrityFailed IntegrityFailed"), "{s}");
    assert!(s.contains("GCP_SHREDDED KeyShredded"), "{s}");
    assert!(s.contains("CLEAN 0 0"), "{s}");
}

#[test]
fn t9_b2468_b2469_c_shim_bounds_cleanse_and_cache_hardening() {
    // Part A: Standalone sanitized C shim driver verifying (NULL, >0) rejection,
    // (NULL, 0) empty slices, and 0xA5 canary cleanse on -1/-2 error paths.
    {
        let cdir = fresh_dir("t9_c_driver");
        let drv = cdir.join("kms_c_driver.c");
        let exe = cdir.join("kms_c_driver");
        let c_src = r#"
#include <stdint.h>
#include <stddef.h>
#include <stdio.h>
#include <string.h>

void *cm_kms_secret_new(const uint8_t *raw, size_t n);
void cm_kms_secret_free(void *p);
void *cm_kms_dek_new(const uint8_t *raw_dek, size_t rn, const uint8_t *subj, size_t sn, const uint8_t *kekh, size_t kn, int64_t alg_id);
void cm_kms_dek_free(void *p);
int64_t cm_kms_dek_subject_id(void *p, uint8_t *out, size_t outn);
int64_t cm_kms_dek_kek_hash(void *p, uint8_t *out, size_t outn);
int64_t cm_kms_dek_export_b64(void *p, uint8_t *out, size_t outn);
int64_t cm_kms_pt_copy_into(void *p, uint8_t *out, size_t outn);
void cm_kms_pt_free(void *p);
void *cm_kms_client_new_mock(int64_t alg_id, int64_t cache_ttl_ms, int64_t cache_max_entries, const uint8_t *meta, size_t mn);
void cm_kms_client_free(void *p);
int64_t cm_kms_client_kek_hash(void *p, uint8_t *out, size_t outn);
int64_t cm_kms_client_get_str(void *p, int64_t field, uint8_t *out, size_t outn);
int64_t cm_kms_client_vault_hdr(void *p, uint8_t *out, size_t outn);
int64_t cm_kms_mock_generate_dek(void *client_p, const uint8_t *subj, size_t sn, uint8_t *out_wrapped, size_t outn);
int64_t cm_kms_seal_raw(void *dek_p, const uint8_t *ctx_aad, size_t cn, const uint8_t *pt, size_t ptn, uint8_t *out, size_t outn);
int64_t cm_kms_open_into(void *dek_p, const uint8_t *wire, size_t wn, const uint8_t *aad_full, size_t aad_len, uint8_t *out, size_t outn);
void *cm_kms_open_pt(void *dek_p, const uint8_t *wire, size_t wn, const uint8_t *aad_full, size_t aad_len);
int64_t cm_kms_aws_sigv4_sign(void *sec_p, const uint8_t *creds_pack, size_t cn, const uint8_t *req_pack, size_t rn, const uint8_t *payload, size_t pn, uint8_t *out, size_t outn);
int64_t cm_kms_client_aws_auth(void *client_p, const char *amz_date, size_t dn, const char *host, size_t hn, const char *target, size_t tn, const uint8_t *payload, size_t pn, uint8_t *out, size_t outn);
int64_t cm_kms_debug_live_handles(void);

static int fails = 0;
#define EXPECT(cond) do { if (!(cond)) { printf("FAIL line %d: %s\n", __LINE__, #cond); fails++; } } while (0)

static int all_zero(const uint8_t *p, size_t n) {
    for (size_t i = 0; i < n; i++) {
        if (p[i] != 0) return 0;
    }
    return 1;
}

int main(void) {
    uint8_t k32[32], s32[32], h32[32], pt16[16], wire[256], wire0[200], canary[128];
    memset(k32, 0x33, sizeof(k32));
    memset(s32, 0x44, sizeof(s32));
    memset(h32, 0x55, sizeof(h32));
    memset(pt16, 0x66, sizeof(pt16));

    for (int alg = 1; alg <= 2; alg++) {
        void *dek = cm_kms_dek_new(k32, 32, s32, 32, h32, 32, alg);
        EXPECT(dek != NULL);
        size_t hdr_len = (alg == 1) ? 104u : 96u;
        size_t ovh = (alg == 1) ? 156u : 148u;

        /* Valid 16B seal, then NULL out with ct_len > 0 MUST return -1 without overflowing stack &dummy! */
        int64_t wn = cm_kms_seal_raw(dek, NULL, 0, pt16, sizeof(pt16), wire, sizeof(wire));
        EXPECT(wn == (int64_t)(ovh + sizeof(pt16)));
        EXPECT(cm_kms_open_into(dek, wire, (size_t)wn, wire, hdr_len, NULL, 1024) == -1);
        EXPECT(cm_kms_open_into(dek, wire, (size_t)wn, NULL, hdr_len, canary, sizeof(canary)) == -1);

        /* Valid 0B seal + (NULL, 0) empty output slice succeeds cleanly */
        int64_t wn0 = cm_kms_seal_raw(dek, NULL, 0, NULL, 0, wire0, sizeof(wire0));
        EXPECT(wn0 == (int64_t)ovh);
        EXPECT(cm_kms_open_into(dek, wire0, (size_t)wn0, wire0, hdr_len, NULL, 0) == 0);

        /* Canary cleanse on -1 error paths */
        memset(canary, 0xA5, sizeof(canary));
        EXPECT(cm_kms_seal_raw(dek, NULL, 8, pt16, 16, canary, sizeof(canary)) == -1);
        EXPECT(all_zero(canary, sizeof(canary)));

        memset(canary, 0xA5, sizeof(canary));
        EXPECT(cm_kms_seal_raw(dek, NULL, 0, NULL, 16, canary, sizeof(canary)) == -1);
        EXPECT(all_zero(canary, sizeof(canary)));

        memset(canary, 0xA5, 30);
        EXPECT(cm_kms_seal_raw(dek, NULL, 0, pt16, 16, canary, 30) == -1);
        EXPECT(all_zero(canary, 30));

        memset(canary, 0xA5, 20);
        EXPECT(cm_kms_dek_subject_id(dek, canary, 20) == -1);
        EXPECT(all_zero(canary, 20));

        memset(canary, 0xA5, 20);
        EXPECT(cm_kms_dek_kek_hash(dek, canary, 20) == -1);
        EXPECT(all_zero(canary, 20));

        memset(canary, 0xA5, 30);
        EXPECT(cm_kms_dek_export_b64(dek, canary, 30) == -1);
        EXPECT(all_zero(canary, 30));

        void *pth = cm_kms_open_pt(dek, wire, (size_t)wn, wire, hdr_len);
        EXPECT(pth != NULL);
        memset(canary, 0xA5, 8);
        EXPECT(cm_kms_pt_copy_into(pth, canary, 8) == -1);
        EXPECT(all_zero(canary, 8));
        cm_kms_pt_free(pth);

        cm_kms_dek_free(dek);
    }

    /* Client & SigV4 -1 error paths cleanse caller out */
    uint8_t meta[24];
    memset(meta, 0, sizeof(meta));
    meta[3] = 1; meta[4] = 'e';
    meta[8] = 1; meta[9] = 'k';
    void *cli = cm_kms_client_new_mock(1, 0, 0, meta, 22);
    EXPECT(cli != NULL);

    memset(canary, 0xA5, 16);
    EXPECT(cm_kms_client_kek_hash(cli, canary, 16) == -1);
    EXPECT(all_zero(canary, 16));

    memset(canary, 0xA5, 16);
    EXPECT(cm_kms_client_get_str(cli, 99, canary, 16) == -1);
    EXPECT(all_zero(canary, 16));

    memset(canary, 0xA5, 16);
    EXPECT(cm_kms_client_vault_hdr(cli, canary, 16) == -1);
    EXPECT(all_zero(canary, 16));

    memset(canary, 0xA5, 40);
    EXPECT(cm_kms_mock_generate_dek(cli, s32, 32, canary, 40) == -1);
    EXPECT(all_zero(canary, 40));

    memset(canary, 0xA5, 32);
    EXPECT(cm_kms_client_aws_auth(cli, "20261229T000000Z", 16, "kms", 3, "T", 1, NULL, 0, canary, 32) == -1);
    EXPECT(all_zero(canary, 32));
    cm_kms_client_free(cli);

    void *sec = cm_kms_secret_new((const uint8_t *)"secret", 6);
    EXPECT(sec != NULL);
    uint8_t bad_pack[4] = { 0, 0, 0, 99 };
    memset(canary, 0xA5, 32);
    EXPECT(cm_kms_aws_sigv4_sign(sec, bad_pack, 4, bad_pack, 4, NULL, 0, canary, 32) == -1);
    EXPECT(all_zero(canary, 32));
    cm_kms_secret_free(sec);

    EXPECT(cm_kms_debug_live_handles() == 0);
    if (fails == 0) printf("kms_c_driver_ok\n");
    return fails == 0 ? 0 : 1;
}
"#;
        fs::write(&drv, c_src).expect("write kms_c_driver.c");
        let cc = Command::new("cc")
            .args([
                "-std=c11",
                "-O0",
                "-g",
                "-ffp-contract=off",
                "-fsanitize=address,undefined",
                "-fno-sanitize-recover=undefined",
                "-Wall",
                "-Wextra",
                "-Werror",
                "-pthread",
                "-o",
            ])
            .arg(&exe)
            .arg(&drv)
            .arg(repo().join("std/kms/cm_kms.c"))
            .arg(repo().join("std/crypto/cm_crypto_ext.c"))
            .arg("-lcrypto")
            .output()
            .expect("cc starts");
        assert!(cc.status.success(), "cc failed:\n{}", report(&cc));

        let mut cmd = Command::new(&exe);
        cmd.env("ASAN_OPTIONS", "detect_leaks=1");
        let out = output_within(&mut cmd, scaled(60), "kms_c_driver").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(out.status.code(), Some(0), "{}", report(&out));
        no_findings(&out);
        assert!(String::from_utf8_lossy(&out.stdout).contains("kms_c_driver_ok"), "{}", report(&out));
    }

    // Part B: Sanitized Caiman tests for INT64_MAX/negative now_mono_ms overflow guard,
    // warm-LRU tamper rejection, warm-LRU DEK rotation freshness, and kek_id_hash / alg checks.
    let dir = fresh_dir("t9_cache_hardening");
    write_app_manifest(&dir, &["std", "crypto", "tls", "kms"]);
    let src = "
import std.data;
import std.crypto.crypto;
import std.crypto.paseto_kdf;
import std.kms.kms;

fn subj(tag: Int): Bytes {
    var b = bytes_new(32);
    var i = 0;
    while i < 32 { bytes_put_be(b, i, 1, (tag * 19 + i) % 256); i = i + 1; }
    b
}

fn et(e: KmsError): Str {
    match e {
        KmsError::IntegrityFailed => \"IntegrityFailed\",
        KmsError::InvalidInput => \"InvalidInput\",
        KmsError::KeyShredded => \"KeyShredded\",
        _ => \"Other\",
    }
}

pub fn main() with Foreign[Kms], Foreign[Crypto], Foreign[CryptoExt], Foreign[Tls], Net, Clock, Suspend {
    let cfg0 = match kms_config_local_mock(\"kek-hardening\", KmsAlg::Aes256GcmHkdf) { Ok(c) => c, Err(_) => { return {}; } };
    let cfg = match kms_config_with_cache(cfg0, 60000, 16) { Ok(c) => c, Err(_) => { return {}; } };
    let cli = match kms_client_open_mock(cfg) { Ok(c) => c, Err(_) => { return {}; } };
    let sa = subj(7);
    let w1 = match kms_generate_dek(cli, sa) { Ok(w) => w, Err(_) => { discard cli.close(); return {}; } };

    // 1. Negative now_mono_ms -> InvalidInput; INT64_MAX now_mono_ms -> Ok without UBSan overflow!
    let neg_now = match kms_unwrap_dek(cli, w1, sa, -1) { Ok(d) => { discard d.close(); \"OK\" }, Err(e) => et(e) };
    let big_now = match kms_unwrap_dek(cli, w1, sa, 9223372036854775807) {
        Ok(d) => { discard d.close(); \"OK\" },
        Err(e) => et(e),
    };
    discard kms_evict_all_cached();
    print(\"NOW_BOUNDS\", neg_now, big_now);

    // 2. Populate warm cache with w1, then flip 1 bit in w1.ciphertext -> MUST return IntegrityFailed!
    match kms_unwrap_dek(cli, w1, sa, 1000) { Ok(d) => { discard d.close(); }, Err(_) => {} }
    var bad_ct = kms_wrapped_dek_ciphertext(w1);
    bytes_put_be(bad_ct, 20, 1, widen(bytes_get(bad_ct, 20)) ^ 1);
    let w1_tampered = match kms_wrapped_dek_new(sa, kms_wrapped_dek_kek_hash(w1), KmsAlg::Aes256GcmHkdf, bad_ct) {
        Ok(w) => w, Err(_) => { discard cli.close(); return {}; },
    };
    let warm_tamper = match kms_unwrap_dek(cli, w1_tampered, sa, 1001) {
        Ok(d) => { discard d.close(); \"OK\" },
        Err(e) => et(e),
    };
    print(\"WARM_TAMPER\", warm_tamper);

    // 3. Tampered kek_id_hash and mismatched alg rejected on both warm and cold cache
    let bad_kh = subj(99);
    let w_bad_kh = match kms_wrapped_dek_new(sa, bad_kh, KmsAlg::Aes256GcmHkdf, kms_wrapped_dek_ciphertext(w1)) {
        Ok(w) => w, Err(_) => { discard cli.close(); return {}; },
    };
    let w_bad_alg = match kms_wrapped_dek_new(sa, kms_wrapped_dek_kek_hash(w1), KmsAlg::XChaCha20Poly1305, kms_wrapped_dek_ciphertext(w1)) {
        Ok(w) => w, Err(_) => { discard cli.close(); return {}; },
    };
    let kh_warm = match kms_unwrap_dek(cli, w_bad_kh, sa, 1002) { Ok(d) => { discard d.close(); \"OK\" }, Err(e) => et(e) };
    let alg_warm = match kms_unwrap_dek(cli, w_bad_alg, sa, 1002) { Ok(d) => { discard d.close(); \"OK\" }, Err(e) => et(e) };
    discard kms_evict_all_cached();
    let kh_cold = match kms_unwrap_dek(cli, w_bad_kh, sa, 1003) { Ok(d) => { discard d.close(); \"OK\" }, Err(e) => et(e) };
    let alg_cold = match kms_unwrap_dek(cli, w_bad_alg, sa, 1003) { Ok(d) => { discard d.close(); \"OK\" }, Err(e) => et(e) };
    print(\"META_BIND\", kh_warm, alg_warm, kh_cold, alg_cold);

    // 4. Warm LRU cache DEK rotation: cache w1, generate w2 for same subject, unwrap w2 while w1 is warm,
    // seal under w2's DEK, evict all cached DEKs, unwrap w2 from cold cache, and decrypt -> must match!
    match kms_unwrap_dek(cli, w1, sa, 2000) { Ok(d) => { discard d.close(); }, Err(_) => {} }
    let w2 = match kms_generate_dek(cli, sa) { Ok(w) => w, Err(_) => { discard cli.close(); return {}; } };
    let d2_warm = match kms_unwrap_dek(cli, w2, sa, 2001) { Ok(d) => d, Err(_) => { discard cli.close(); return {}; } };
    let ctx = bytes_from_str(\"rot\\0ctx\");
    let msg = bytes_from_str(\"rotated-v2-payload\");
    let env2 = match kms_seal_pii(d2_warm, ctx, msg) { Ok(e) => e, Err(_) => { discard d2_warm.close(); discard cli.close(); return {}; } };
    discard d2_warm.close();
    discard kms_evict_all_cached();
    let d2_cold = match kms_unwrap_dek(cli, w2, sa, 2002) { Ok(d) => d, Err(_) => { discard cli.close(); return {}; } };
    let rot_ok = match kms_open_pii_bytes(d2_cold, env2, kms_aad_for(env2, ctx)) {
        Ok(pt) => { let ok = kms_pt_len(pt) == bytes_len(msg); discard pt.close(); ok },
        Err(_) => false,
    };
    discard d2_cold.close();
    discard cli.close();
    print(\"ROTATION_OK\", rot_ok, kms_debug_live_handles());
}
";
    fs::write(dir.join("t9_hardening.cm"), src).expect("write t9");
    let out = run_c_file(&dir, "t9_hardening.cm", &[], true);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    no_findings(&out);
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("NOW_BOUNDS InvalidInput OK"), "{s}");
    assert!(s.contains("WARM_TAMPER IntegrityFailed"), "{s}");
    assert!(
        s.contains("META_BIND IntegrityFailed IntegrityFailed IntegrityFailed IntegrityFailed"),
        "{s}"
    );
    assert!(s.contains("ROTATION_OK true 0"), "{s}");
}
