//! B-2462: std/crypto asymmetric, KDF, XChaCha20, keyed BLAKE2b, and AEAD extensions
//! (`std/crypto/paseto_kdf.cm`, `cm_crypto_ext.c`, `vendor/hchacha20_blake2b.{h,c}`, `caiman.lock`).

mod common;

use common::{output_within, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_FLAGS: &str = "-O1 -g -fsanitize=address,undefined -fno-sanitize-recover=undefined -fno-omit-frame-pointer";
const MARKERS: [&str; 4] = ["AddressSanitizer", "LeakSanitizer", "runtime error:", "UndefinedBehaviorSanitizer"];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("repository root").to_path_buf()
}

fn fresh_dir(name: &str) -> PathBuf {
    let dir = repo().join("scratch").join("crypto_paseto_kdf").join(name);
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
    let mut cmd = Command::new(BIN);
    cmd.args(args)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env("CAIMAN_STD_ROOT", repo().join("std"));
    for (k, v) in env {
        cmd.env(k, v);
    }
    output_within(&mut cmd, limit, &format!("caiman-proto {}", args.join(" "))).unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn b2462_vectors_pass_plain_and_sanitized() {
    let plain = run(&["test", "--engine", "c", "../std/crypto/paseto_kdf.cm"], &[], scaled(300));
    assert_eq!(plain.status.code(), Some(0), "{}", report(&plain));
    let so = text(&plain.stdout);
    assert!(so.contains("test result: ok.") && so.contains("0 failed; 0 todo; 0 errors; 0 engine diffs"), "{}", report(&plain));

    let san = run(
        &["test", "--engine", "c", "--sanitize", "../std/crypto/paseto_kdf.cm"],
        &[("ASAN_OPTIONS", "detect_leaks=1")],
        scaled(300),
    );
    assert_eq!(san.status.code(), Some(0), "{}", report(&san));
    let sso = text(&san.stdout);
    assert!(sso.contains("ASan+UBSan") && sso.contains("0 failed; 0 todo; 0 errors; 0 engine diffs"), "{}", report(&san));
    no_findings(&san);
}

#[test]
fn b2462_lock_check_and_cross_package_link() {
    let lock = run(&["--lock-check", "../std/crypto"], &[], scaled(60));
    assert_eq!(lock.status.code(), Some(0), "{}", report(&lock));
    assert!(text(&lock.stdout).contains("lock: ok 4 files"), "{}", report(&lock));

    let dir = fresh_dir("cross_link");
    std::fs::write(
        dir.join("caiman.toml"),
        "package = \"cross_link_app\"\nlayer = 4\ndepends = [\"std\", \"crypto\", \"auth\"]\n",
    )
    .expect("caiman.toml");
    std::fs::write(
        dir.join("main.cm"),
        r#"import std.crypto.crypto;
import std.crypto.paseto_kdf;
import std.auth.auth;

pub fn main() with Foreign[Crypto], Foreign[CryptoExt], Foreign[Auth], Clock {
    let ok = crypto_ext_ready();
    var k = bytes_new(32);
    var i = 0;
    while i < 32 { bytes_put_be(k, i, 1, 0x70 + i); i = i + 1; }
    let pol = match verify_policy_default("https://idp.example", "api.caiman", 60) {
        Ok(p) => p,
        Err(_) => { print("bad-pol"); return {}; },
    };
    var ring = match replay_ring_new(32) {
        Ok(r) => r,
        Err(_) => { print("bad-ring"); return {}; },
    };
    let tok = "v4.local.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQArOuOm0YRaTIY-9gYIE4Gc6Cn8cehwFx6kYAVBa8ggtefKMbEpb3Y9M8ncDcYpNGsyBpH7Gpr4rJGFIZQQueDbNP6y2UVOot4JC7G5bSciUs0XwBZB4IZbOm0fPW7lcGdwuW-DQ4U6dllmKw9V6TNRWT5HK-H8BxxUcwTkPrdhGPBuHGGS-_9nqLzP4P45sr3SdUfn89EWowpk-M4i0F94l1509CIg0xDqlrhU2cPZlXvjS1Xlo2b7xluZMHhX4YB1LvPH-v3Eu4qQuS4Oebnaka.eyJraWQiOiJrMSJ9";
    match paseto_local_key_from_bytes(k) {
        Ok(lk) => {
            match paseto_v4_local_open(tok, lk, bytes_from_str("ctx-v1"), pol, ring) {
                Ok(vt) => {
                    let pr = principal_from_token(vt);
                    print("cross", ok, principal_tenant(pr));
                },
                Err(_) => print("open-err"),
            }
            discard lk.close();
        },
        Err(_) => print("key-err"),
    }
}
"#,
    )
    .expect("main.cm");

    let main_p = dir.join("main.cm");
    let out = run(
        &["--run-c", main_p.to_str().expect("utf8")],
        &[("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", "detect_leaks=1")],
        scaled(300),
    );
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert_eq!(text(&out.stdout), "cross 1 t-acme\n", "{}", report(&out));
    no_findings(&out);
}

#[test]
fn b2462_c_driver_empty_sentinels_and_cleanse_on_errors() {
    let dir = fresh_dir("c_driver");
    let drv = dir.join("driver.c");
    std::fs::write(&drv, C_DRIVER).expect("driver.c");
    let exe = dir.join("driver");
    let shim = repo().join("std/crypto/cm_crypto_ext.c");

    let cc = Command::new("cc")
        .args([
            "-O0",
            "-g",
            "-ffp-contract=off",
            "-fsanitize=address,undefined",
            "-fno-sanitize-recover=undefined",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-o",
        ])
        .arg(&exe)
        .arg(&drv)
        .arg(&shim)
        .arg("-lcrypto")
        .output()
        .expect("cc starts");
    assert!(cc.status.success(), "cc failed:\n{}", report(&cc));

    let mut cmd = Command::new(&exe);
    cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    let out = output_within(&mut cmd, scaled(60), "cm_crypto_ext C driver").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert_eq!(text(&out.stdout), "c_driver_ok\n", "{}", report(&out));
    no_findings(&out);
}

#[test]
fn b2462_compile_fail_e1505_and_e0118() {
    // 1. Passing Bytes by value across @foreign -> E1505
    let d1 = fresh_dir("fail_byval");
    std::fs::write(
        d1.join("caiman.toml"),
        "package = \"fail_byval\"\nlayer = 3\n[foreign.BadExt]\nlink = \"crypto\"\nheader = \"openssl/evp.h\"\nc_sources = [\"stub.c\"]\n",
    )
    .expect("toml");
    std::fs::write(d1.join("stub.c"), "#include <stdint.h>\nint64_t f(void) { return 0; }\n").expect("stub");
    std::fs::write(
        d1.join("main.cm"),
        "@foreign(lib: BadExt, reason: \"bad by-value Bytes\", symbol: \"f\")\nfn bad_bytes(b: Bytes): Int with Foreign[BadExt];\npub fn main() with Foreign[BadExt] { print(bad_bytes(bytes_new(1))); }\n",
    )
    .expect("main");
    let o1 = run(&["--run-c", d1.join("main.cm").to_str().expect("utf8")], &[], scaled(60));
    assert!(!o1.status.success(), "{}", report(&o1));
    assert!(text(&o1.stderr).contains("E1505"), "{}", report(&o1));

    // 2. Passing var Str across @foreign -> E1505
    let d2 = fresh_dir("fail_varstr");
    std::fs::write(
        d2.join("caiman.toml"),
        "package = \"fail_varstr\"\nlayer = 3\n[foreign.BadExt2]\nlink = \"crypto\"\nheader = \"openssl/evp.h\"\nc_sources = [\"stub.c\"]\n",
    )
    .expect("toml");
    std::fs::write(d2.join("stub.c"), "#include <stdint.h>\nint64_t f(void) { return 0; }\n").expect("stub");
    std::fs::write(
        d2.join("main.cm"),
        "@foreign(lib: BadExt2, reason: \"bad var Str\", symbol: \"f\")\nfn bad_str(s: var Str): Int with Foreign[BadExt2];\npub fn main() with Foreign[BadExt2] { var s = \"x\"; print(bad_str(s)); }\n",
    )
    .expect("main");
    let o2 = run(&["--run-c", d2.join("main.cm").to_str().expect("utf8")], &[], scaled(60));
    assert!(!o2.status.success(), "{}", report(&o2));
    assert!(text(&o2.stderr).contains("E1505"), "{}", report(&o2));

    // 3. Aliased borrow + var Bytes buffer on @foreign -> E0118
    let d3 = fresh_dir("fail_alias");
    std::fs::write(
        d3.join("caiman.toml"),
        "package = \"fail_alias\"\nlayer = 3\n[foreign.BadExt3]\nlink = \"crypto\"\nheader = \"openssl/evp.h\"\nc_sources = [\"stub.c\"]\n",
    )
    .expect("toml");
    std::fs::write(
        d3.join("stub.c"),
        "#include <stddef.h>\n#include <stdint.h>\nint64_t cm_b(const uint8_t *k, size_t kn, const uint8_t *d, size_t dn, int64_t ol, uint8_t *o, size_t on) { (void)k;(void)kn;(void)d;(void)dn;(void)ol;(void)o;(void)on; return 0; }\n",
    )
    .expect("stub");
    std::fs::write(
        d3.join("main.cm"),
        "@foreign(lib: BadExt3, reason: \"alias probe\", symbol: \"cm_b\")\nfn raw_b(k: borrow Bytes, d: borrow Bytes, ol: Int, o: var Bytes): Int with Foreign[BadExt3];\npub fn main() with Foreign[BadExt3] { var b = bytes_new(32); print(raw_b(b, b, 32, b)); }\n",
    )
    .expect("main");
    let o3 = run(&["--run-c", d3.join("main.cm").to_str().expect("utf8")], &[], scaled(60));
    assert!(!o3.status.success(), "{}", report(&o3));
    assert!(text(&o3.stderr).contains("E0118"), "{}", report(&o3));
}

const C_DRIVER: &str = r#"#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

int64_t cm_crypto_ext_ready(void);
int64_t cm_ed25519_verify(const uint8_t *pk, size_t pkn, const uint8_t *msg, size_t msgn, const uint8_t *sig, size_t sign);
int64_t cm_ecdsa_p256_verify(const uint8_t *pk, size_t pkn, const uint8_t *msg, size_t msgn, const uint8_t *sig, size_t sign);
int64_t cm_rs256_verify(const uint8_t *n_be, size_t nn, const uint8_t *e_be, size_t en, const uint8_t *msg, size_t msgn, const uint8_t *sig, size_t sign);
int64_t cm_xchacha20_xor(const uint8_t *key, size_t kn, const uint8_t *nonce24, size_t nn, const uint8_t *msg, size_t msgn, uint8_t *out, size_t outn);
int64_t cm_blake2b_keyed_ffi(const uint8_t *key, size_t kn, const uint8_t *data, size_t dn, int64_t out_len, uint8_t *out, size_t outn);
int64_t cm_hkdf_sha256(const uint8_t *ikm, size_t ikmn, const uint8_t *salt, size_t saltn, const uint8_t *info, size_t infon, int64_t out_len, uint8_t *out, size_t outn);
int64_t cm_ext_aes256_gcm_seal(const uint8_t *key, size_t kn, const uint8_t *nonce, size_t nn, const uint8_t *aad, size_t an, const uint8_t *pt, size_t ptn, uint8_t *out, size_t outn);
int64_t cm_ext_aes256_gcm_open(const uint8_t *key, size_t kn, const uint8_t *nonce, size_t nn, const uint8_t *aad, size_t an, const uint8_t *sealed, size_t sn, uint8_t *out, size_t outn);
int64_t cm_xchacha20_poly1305_seal(const uint8_t *key, size_t kn, const uint8_t *nonce24, size_t nn, const uint8_t *aad, size_t an, const uint8_t *pt, size_t ptn, uint8_t *out, size_t outn);
int64_t cm_xchacha20_poly1305_open(const uint8_t *key, size_t kn, const uint8_t *nonce24, size_t nn, const uint8_t *aad, size_t an, const uint8_t *sealed, size_t sn, uint8_t *out, size_t outn);

static int fails = 0;
#define EXPECT(c) do { if (!(c)) { printf("FAIL line %d: %s\n", __LINE__, #c); fails++; } } while (0)

static int is_zero(const uint8_t *p, size_t n) {
    for (size_t i = 0; i < n; i++) if (p[i] != 0) return 0;
    return 1;
}

int main(void) {
    uint8_t key32[32];
    uint8_t nonce12[12];
    uint8_t nonce24[24];
    uint8_t out[96];
    uint8_t sealed[64];
    uint8_t ed_pk[32] = {
        0xd7,0x5a,0x98,0x01,0x82,0xb1,0x0a,0xb7,0xd5,0x4b,0xfe,0xd3,0xc9,0x64,0x07,0x3a,
        0x0e,0xe1,0x72,0xf3,0xda,0xa6,0x23,0x25,0xaf,0x02,0x1a,0x68,0xf7,0x07,0x51,0x1a
    };
    uint8_t ed_sig[64] = {
        0xe5,0x56,0x43,0x00,0xc3,0x60,0xac,0x72,0x90,0x86,0xe2,0xcc,0x80,0x6e,0x82,0x8a,
        0x84,0x87,0x7f,0x1e,0xb8,0xe5,0xd9,0x74,0xd8,0x73,0xe0,0x65,0x22,0x49,0x01,0x55,
        0x5f,0xb8,0x82,0x15,0x90,0xa3,0x3b,0xac,0xc6,0x1e,0x39,0x70,0x1c,0xf9,0xb4,0x6b,
        0xd2,0x5b,0xf5,0xf0,0x59,0x5b,0xbe,0x24,0x65,0x51,0x41,0x43,0x8e,0x7a,0x10,0x0b
    };

    memset(key32, 0x42, sizeof key32);
    memset(nonce12, 0x11, sizeof nonce12);
    memset(nonce24, 0x22, sizeof nonce24);

    EXPECT(cm_crypto_ext_ready() == 1);

    /* Ed25519 empty-slice (NULL, 0) msg + invalid lengths */
    EXPECT(cm_ed25519_verify(ed_pk, 32, NULL, 0, ed_sig, 64) == 1);
    EXPECT(cm_ed25519_verify(NULL, 0, NULL, 0, ed_sig, 64) == -1);
    EXPECT(cm_ed25519_verify(ed_pk, 32, NULL, 0, NULL, 0) == -1);

    /* ECDSA P-256 bad prefix / bad lengths / NULL empty msg */
    uint8_t bad_ec[65];
    memset(bad_ec, 0x02, sizeof bad_ec);
    EXPECT(cm_ecdsa_p256_verify(bad_ec, 65, NULL, 0, ed_sig, 64) == -1);
    EXPECT(cm_ecdsa_p256_verify(NULL, 0, NULL, 0, ed_sig, 64) == -1);

    /* RS256 weak modulus, bad exponent, NULL empty msg */
    uint8_t n128[128], n256[256], e_bad[3] = {0x01, 0x00, 0x03}, e_even[1] = {0x02};
    memset(n128, 0xFF, sizeof n128);
    memset(n256, 0xFF, sizeof n256);
    EXPECT(cm_rs256_verify(n128, 128, e_bad, 3, NULL, 0, n128, 128) == -1);
    EXPECT(cm_rs256_verify(n256, 256, e_bad, 3, NULL, 0, n256, 256) == -1);
    EXPECT(cm_rs256_verify(n256, 256, e_even, 1, NULL, 0, n256, 256) == -1);
    EXPECT(cm_rs256_verify(NULL, 0, NULL, 0, NULL, 0, NULL, 0) == -1);

    /* XChaCha20: empty-slice (NULL, 0) + -1 error cleanses out */
    EXPECT(cm_xchacha20_xor(key32, 32, nonce24, 24, NULL, 0, NULL, 0) == 0);
    memset(out, 0xAA, sizeof out);
    EXPECT(cm_xchacha20_xor(key32, 31, nonce24, 24, key32, 16, out, sizeof out) == -1);
    EXPECT(is_zero(out, sizeof out));

    /* BLAKE2b: (NULL, 0) key & data + out_len=32, 56 + -1 cleanses out */
    memset(out, 0xAA, sizeof out);
    EXPECT(cm_blake2b_keyed_ffi(NULL, 0, NULL, 0, 32, out, 32) == 32);
    EXPECT(cm_blake2b_keyed_ffi(key32, 32, NULL, 0, 56, out, 56) == 56);
    memset(out, 0xAA, sizeof out);
    EXPECT(cm_blake2b_keyed_ffi(key32, 65, NULL, 0, 32, out, 40) == -1);
    EXPECT(is_zero(out, 40));

    /* HKDF-SHA256: (NULL, 0) ikm/salt/info + -1 cleanses out */
    memset(out, 0xAA, sizeof out);
    EXPECT(cm_hkdf_sha256(NULL, 0, NULL, 0, NULL, 0, 32, out, 32) == 32);
    memset(out, 0xAA, sizeof out);
    EXPECT(cm_hkdf_sha256(key32, 32, NULL, 0, NULL, 0, 0, out, 40) == -1);
    EXPECT(is_zero(out, 40));

    /* AES-256-GCM: (NULL, 0) aad & pt + -1 cleanses out + -2 bad tag cleanses out */
    EXPECT(cm_ext_aes256_gcm_seal(key32, 32, nonce12, 12, NULL, 0, NULL, 0, sealed, sizeof sealed) == 16);
    EXPECT(cm_ext_aes256_gcm_open(key32, 32, nonce12, 12, NULL, 0, sealed, 16, NULL, 0) == 0);
    EXPECT(cm_ext_aes256_gcm_seal(key32, 32, nonce12, 12, NULL, 0, key32, 16, sealed, sizeof sealed) == 32);
    sealed[0] ^= 1;
    memset(out, 0xAA, 32);
    EXPECT(cm_ext_aes256_gcm_open(key32, 32, nonce12, 12, NULL, 0, sealed, 32, out, 32) == -2);
    EXPECT(is_zero(out, 32));
    memset(out, 0xAA, 32);
    EXPECT(cm_ext_aes256_gcm_seal(key32, 31, nonce12, 12, NULL, 0, key32, 16, out, 32) == -1);
    EXPECT(is_zero(out, 32));

    /* XChaCha20-Poly1305: (NULL, 0) aad & pt + -1 cleanses out + -2 bad tag cleanses out */
    EXPECT(cm_xchacha20_poly1305_seal(key32, 32, nonce24, 24, NULL, 0, NULL, 0, sealed, sizeof sealed) == 16);
    EXPECT(cm_xchacha20_poly1305_open(key32, 32, nonce24, 24, NULL, 0, sealed, 16, NULL, 0) == 0);
    EXPECT(cm_xchacha20_poly1305_seal(key32, 32, nonce24, 24, NULL, 0, key32, 16, sealed, sizeof sealed) == 32);
    sealed[31] ^= 1;
    memset(out, 0xAA, 32);
    EXPECT(cm_xchacha20_poly1305_open(key32, 32, nonce24, 24, NULL, 0, sealed, 32, out, 32) == -2);
    EXPECT(is_zero(out, 32));
    memset(out, 0xAA, 32);
    EXPECT(cm_xchacha20_poly1305_open(key32, 32, nonce24, 23, NULL, 0, sealed, 32, out, 32) == -1);
    EXPECT(is_zero(out, 32));

    if (fails == 0) printf("c_driver_ok\n");
    return fails == 0 ? 0 : 1;
}
"#;
