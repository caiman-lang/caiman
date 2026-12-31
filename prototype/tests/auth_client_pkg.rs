//! B-2465: std/auth_client decoupled 2-riverflow JWKS key-ring cache and OAuth2 M2M client-credentials
//! over local mock HTTPS servers (`std.tls` + `std.httpnet`, `free_ports`, fresh ephemeral `openssl` certs).

mod common;

use common::{free_ports, output_within, scaled};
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
    let dir = repo().join("scratch").join("auth_client_pkg").join(name);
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

fn openssl_in(dir: &Path, args: &[&str]) {
    let out = Command::new("openssl").args(args).current_dir(dir).output().expect("openssl runs");
    assert!(out.status.success(), "openssl {} failed ({:?})", args[0], out.status.code());
}

/// Generates fresh ephemeral ECDSA P-256 certs (`ca.pem`/`cert.pem`/`key.pem` and unrelated `ca2.pem`/`cert2.pem`/`key2.pem`)
/// with SAN `DNS:localhost,IP:127.0.0.1` inside `dir` (never committed).
fn make_certs(dir: &Path) {
    let ec = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes"];
    std::fs::write(
        dir.join("leaf.ext"),
        "subjectAltName=DNS:localhost,IP:127.0.0.1\nbasicConstraints=CA:FALSE\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n",
    )
    .expect("leaf.ext");
    for (ca, ca_key, leaf, leaf_key) in [("ca.pem", "ca.key", "cert.pem", "key.pem"), ("ca2.pem", "ca2.key", "cert2.pem", "key2.pem")] {
        let mut a = vec!["req", "-x509"];
        a.extend(ec);
        a.extend([
            "-keyout", ca_key, "-out", ca, "-days", "2", "-subj", "/CN=AuthClient Test CA",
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
            &["x509", "-req", "-in", "leaf.csr", "-CA", ca, "-CAkey", ca_key, "-CAcreateserial", "-out", leaf, "-days", "2", "-extfile", "leaf.ext"],
        );
    }
}

fn run_in(dir: &Path, args: &[&str], env: &[(&str, &str)], limit: Duration) -> Output {
    let _g = RUN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut cmd = Command::new(BIN);
    cmd.args(args)
        .current_dir(dir)
        .env("CAIMAN_STD_ROOT", repo().join("std"));
    for (k, v) in env {
        cmd.env(k, v);
    }
    output_within(&mut cmd, limit, &format!("caiman-proto {}", args.join(" "))).unwrap_or_else(|e| panic!("{e}"))
}

fn write_app(dir: &Path, pkg: &str, file: &str, src: &str) -> PathBuf {
    std::fs::write(
        dir.join("caiman.toml"),
        format!("package = \"{pkg}\"\nlayer = 5\ndepends = [\"std\", \"crypto\", \"tls\", \"auth\", \"auth_client\"]\n"),
    )
    .expect("caiman.toml");
    let p = dir.join(file);
    std::fs::write(&p, src).expect("write .cm");
    p
}

#[test]
fn b2465_package_unit_tests_plain_and_sanitized() {
    let proto_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let plain = run_in(&proto_dir, &["test", "--engine", "c", "../std/auth_client/auth_client.cm"], &[], scaled(300));
    assert_eq!(plain.status.code(), Some(0), "{}", report(&plain));
    assert!(text(&plain.stdout).contains("test result: ok.") && text(&plain.stdout).contains("0 failed"), "{}", report(&plain));

    let san = run_in(
        &proto_dir,
        &["test", "--engine", "c", "--sanitize", "../std/auth_client/auth_client.cm"],
        &[("ASAN_OPTIONS", "detect_leaks=1")],
        scaled(300),
    );
    assert_eq!(san.status.code(), Some(0), "{}", report(&san));
    assert!(text(&san.stdout).contains("ASan+UBSan") && text(&san.stdout).contains("0 failed"), "{}", report(&san));
    no_findings(&san);
}

#[test]
fn b2465_jwks_rotation_tarpit_nonblocking_and_cooldown() {
    let dir = fresh_dir("jwks_e2e");
    make_certs(&dir);
    let port = free_ports(1)[0];

    let src = format!("import std.data;
import std.io;
import std.http;
import std.crypto.crypto;
import std.crypto.paseto_kdf;
import std.tls.tls;
import std.auth.auth;
import std.auth_client.auth_client;

fn srv_send_all(c: borrow Conn, s: borrow TlsSession, msg: borrow Bytes) with Foreign[Tls], Net, Suspend, Clock {{
    var sent = 0;
    let n = bytes_len(msg);
    while sent < n {{
        match tls\x5fsend(c, s, msg, sent, n - sent, 5000) {{
            Ok(k) => {{ if k <= 0 {{ break; }} sent = sent + k; }},
            Err(_) => {{ break; }},
        }}
    }}
}}

fn mock_jwks_server(srv_ctx: Int, port: Int, ready: Channel[Int], served_ch: Channel[Int], tarpit_hit: Channel[Int], hits_ch: Channel[Int]) with Foreign[Tls], Net, Suspend, Clock {{
    let l = match tcp_listen_at(\"127.0.0.1\", port) {{ Ok(x) => x, Err(_) => {{ discard send(ready, -1); return {{}}; }} }};
    discard send(ready, 1);
    let jwks1 = \"{{\\\"keys\\\":[{{\\\"kty\\\":\\\"OKP\\\",\\\"crv\\\":\\\"Ed25519\\\",\\\"alg\\\":\\\"EdDSA\\\",\\\"use\\\":\\\"sig\\\",\\\"kid\\\":\\\"k1\\\",\\\"x\\\":\\\"0EqyMnQrtKs6E2i9RhXk5tAiSrcaAWuvhSCjMsl3hzc\\\"}},{{\\\"kty\\\":\\\"OKP\\\",\\\"crv\\\":\\\"Ed25519\\\",\\\"alg\\\":\\\"EdDSA\\\",\\\"use\\\":\\\"enc\\\",\\\"kid\\\":\\\"enc-skip\\\",\\\"x\\\":\\\"0EqyMnQrtKs6E2i9RhXk5tAiSrcaAWuvhSCjMsl3hzc\\\"}}]}}\";
    let jwks2 = \"{{\\\"keys\\\":[{{\\\"kty\\\":\\\"OKP\\\",\\\"crv\\\":\\\"Ed25519\\\",\\\"alg\\\":\\\"EdDSA\\\",\\\"use\\\":\\\"sig\\\",\\\"kid\\\":\\\"k2\\\",\\\"x\\\":\\\"oJql9HpnWYAv-VX43C0qFKXJnSO-l_hkEn_5ODRVpPA\\\"}}]}}\";
    let jwks3 = \"{{\\\"keys\\\":[{{\\\"kty\\\":\\\"OKP\\\",\\\"crv\\\":\\\"Ed25519\\\",\\\"alg\\\":\\\"EdDSA\\\",\\\"use\\\":\\\"sig\\\",\\\"kid\\\":\\\"k3\\\",\\\"x\\\":\\\"F8t5-ytBIPKx7GXkGY1uCLKOgT_rAeSkAIObheGAgM4\\\"}}]}}\";
    var req_no = 0;
    while req_no < 4 {{
        net_deadline(10000);
        let ar = tcp_accept(l);
        net_deadline(0);
        match ar {{
            Ok(c) => {{
                match tls\x5fsession_new(srv_ctx, \"\") {{
                    Some(s) => {{
                        match tls\x5faccept(c, s, 5000) {{
                            Ok(_) => {{
                                var rbuf = bytes_new(2048);
                                discard tls\x5frecv(c, s, rbuf, 5000);
                                req_no = req_no + 1;
                                if req_no == 4 {{
                                    // Tarpit: notify client that fetcher is stuck here, wait until client cancels or timeout
                                    discard send(tarpit_hit, 1);
                                    net_deadline(2500);
                                    discard tcp_read(c, rbuf, 0, 1);
                                    net_deadline(0);
                                }} else {{
                                    let body = if req_no == 1 {{ jwks1 }} else if req_no == 2 {{ jwks2 }} else {{ jwks3 }};
                                    let resp = \"HTTP/1.1 200 OK\\r\\nContent-Type: application/json\\r\\nConnection: close\\r\\nContent-Length: \" + int_str(len(body)) + \"\\r\\n\\r\\n\" + body;
                                    srv_send_all(c, s, bytes_from_str(resp));
                                    discard tls\x5fshutdown_send(c, s, 1000);
                                    discard send(served_ch, req_no);
                                }}
                            }},
                            Err(_) => {{}},
                        }}
                        discard s.close();
                    }},
                    None => {{}},
                }}
                discard c.close();
            }},
            Err(_) => {{ break; }},
        }}
    }}
    discard l.close();
    discard send(hits_ch, req_no);
}}

fn wait_for_kid(cli: borrow JwksClient, iss: Str, kid: Str, served_ch: Channel[Int]): Bool with Suspend, Clock {{
    // Trigger initial miss -> background fetch -> wait for mock server response -> yield until owner applies bundle
    discard jwks_lookup_key(cli, iss, kid);
    discard recv(served_ch);
    var tries = 0;
    while tries < 200 {{
        match jwks_lookup_key(cli, iss, kid) {{
            Ok(_) => {{ return true; }},
            Err(_) => {{
                yield();
                tries = tries + 1;
            }},
        }}
    }}
    false
}}

pub fn main() with Foreign[Tls], Foreign[Crypto], Foreign[CryptoExt], Net, Clock, Suspend, Spawn {{
    let srv_ctx = match tls\x5fctx_server(\"cert.pem\", \"key.pem\") {{ Ok(id) => id, Err(_) => {{ print(\"srv-ctx-err\"); return {{}}; }} }};
    let ready: Channel[Int] = channel(1, Block);
    let served_ch: Channel[Int] = channel(4, Block);
    let tarpit_hit: Channel[Int] = channel(1, Block);
    let hits_ch: Channel[Int] = channel(1, Block);
    discard spawn mock_jwks_server(srv_ctx, {port}, ready.clone(), served_ch.clone(), tarpit_hit.clone(), hits_ch.clone());
    if recv(ready) != 1 {{ print(\"srv-listen-err\"); return {{}}; }}

    let iss = \"https://idp.example\";
    let url = \"https://localhost:{port}/.well-known/jwks.json\";
    let cfg0 = match jwks_cache_config_new(iss, url, 1000, 4000, true) {{ Ok(c) => c, Err(_) => {{ print(\"cfg-err\"); return {{}}; }} }};
    let cfg = match jwks_cache_config_with_ca(cfg0, \"ca.pem\") {{ Ok(c) => c, Err(_) => {{ print(\"ca-err\"); return {{}}; }} }};
    let cli = match jwks_cache_start(cfg) {{ Ok(c) => c, Err(_) => {{ print(\"start-err\"); return {{}}; }} }};

    let pol = match verify_policy_default(iss, \"api.caiman\", 60) {{ Ok(p) => p, Err(_) => {{ print(\"pol-err\"); return {{}}; }} }};
    var ring = match replay_ring_new(64) {{ Ok(r) => r, Err(_) => {{ print(\"ring-err\"); return {{}}; }} }};
    let jwt1 = \"eyJhbGciOiJFZERTQSIsImtpZCI6ImsxIn0.eyJpc3MiOiJodHRwczovL2lkcC5leGFtcGxlIiwiYXVkIjoiYXBpLmNhaW1hbiIsInN1YiI6InVzZXItMTIzNDU2NzgiLCJpYXQiOjE3MDAwMDAwMDAsIm5iZiI6MTcwMDAwMDAwMCwiZXhwIjo0MDAwMDAwMDAwfQ.WTQlF73AxNUN-P0ekvYzrRLAMmSgoKoXj49_gYvFnjVZRKwZ3HG0x6sVbW8wzVc-vGzK-hegFUf09uX_wH8lAA\";
    let jwt2 = \"eyJhbGciOiJFZERTQSIsImtpZCI6ImsyIn0.eyJpc3MiOiJodHRwczovL2lkcC5leGFtcGxlIiwiYXVkIjoiYXBpLmNhaW1hbiIsInN1YiI6InVzZXItMTIzNDU2NzgiLCJpYXQiOjE3MDAwMDAwMDAsIm5iZiI6MTcwMDAwMDAwMCwiZXhwIjo0MDAwMDAwMDAwfQ.30CjKcZ7Cj_d-u9HdpHxytoLegj0gFNLD10PSZOG4IRFndXtMFsgXiOPGh3YhXN5jU5ednB6_IZoIJ0_XZwhDA\";
    let jwt3 = \"eyJhbGciOiJFZERTQSIsImtpZCI6ImszIn0.eyJpc3MiOiJodHRwczovL2lkcC5leGFtcGxlIiwiYXVkIjoiYXBpLmNhaW1hbiIsInN1YiI6InVzZXItMTIzNDU2NzgiLCJpYXQiOjE3MDAwMDAwMDAsIm5iZiI6MTcwMDAwMDAwMCwiZXhwIjo0MDAwMDAwMDAwfQ.3qo2jgUHkrznNRa3QVuhfiZkprCpw9UurRETX4NMhiDCYbLaC9mE-08Zzo2MTrgxib3L6eZScJVRAaE_9alnAQ\";

    // Unknown issuer rejected with BadIssuer and zero network traffic
    let bad_iss = match jwks_lookup_key(cli, \"https://evil.invalid\", \"k1\") {{ Err(AuthError::BadIssuer) => true, _ => false }};

    // Fetch #1: k1 admitted, use=enc skipped
    let got_k1 = wait_for_kid(cli, iss, \"k1\", served_ch.clone());
    let v1_ok = match jwks_verify_jwt(cli, jwt1, pol, ring) {{ Ok(_) => true, Err(_) => false }};
    let enc_skipped = match jwks_lookup_key(cli, iss, \"enc-skip\") {{ Err(AuthError::BadKey) => true, _ => false }};

    // Kid-miss storm inside 1000ms cooldown must NOT trigger extra fetches
    var storm = 0;
    while storm < 20 {{
        discard jwks_lookup_key(cli, iss, \"miss-\" + int_str(storm));
        storm = storm + 1;
    }}

    // Advance virtual clock past 1000ms cooldown, trigger Fetch #2 (rotates k1 -> previous, k2 -> current)
    test_clock_advance(1050);
    let got_k2 = wait_for_kid(cli, iss, \"k2\", served_ch.clone());
    let v2_ok = match jwks_verify_jwt(cli, jwt2, pol, ring) {{ Ok(_) => true, Err(_) => false }};
    let k1_prev_ok = match jwks_verify_jwt(cli, jwt1, pol, ring) {{ Ok(_) => true, Err(_) => false }};

    // Advance virtual clock past 1000ms cooldown, trigger Fetch #3 (rotates k2 -> previous, k3 -> current, evicts & wipes k1)
    test_clock_advance(1050);
    let got_k3 = wait_for_kid(cli, iss, \"k3\", served_ch.clone());
    let v3_ok = match jwks_verify_jwt(cli, jwt3, pol, ring) {{ Ok(_) => true, Err(_) => false }};
    let k2_prev_ok = match jwks_lookup_key(cli, iss, \"k2\") {{ Ok(_) => true, Err(_) => false }};
    let k1_evicted = match jwks_lookup_key(cli, iss, \"k1\") {{ Err(AuthError::BadKey) => true, _ => false }};

    // Advance virtual clock past 1000ms cooldown, trigger Fetch #4 (tarpit!) and prove cached k3 stays unblocked!
    test_clock_advance(1050);
    discard jwks_lookup_key(cli, iss, \"trigger-tarpit\");
    discard recv(tarpit_hit);
    let t0 = monotonic_ms();
    var fast_ok = true;
    var fi = 0;
    while fi < 10 {{
        match jwks_lookup_key(cli, iss, \"k3\") {{
            Ok(_) => {{}},
            Err(_) => {{ fast_ok = false; }},
        }}
        fi = fi + 1;
    }}
    let elapsed_ms = monotonic_ms() - t0;

    jwks_cache_stop(cli);
    let total_hits = recv(hits_ch);
    print(\"jwks_e2e\", bad_iss, got_k1, v1_ok, enc_skipped, got_k2, v2_ok, k1_prev_ok, got_k3, v3_ok, k2_prev_ok, k1_evicted, fast_ok, elapsed_ms < 50, total_hits, tls\x5fsessions_live());
}}
");
    let cm = write_app(&dir, "jwks_e2e_app", "ac_jwks_e2e.cm", &src);
    let out = run_in(
        &dir,
        &["--run-c", "--test-clock", cm.to_str().expect("utf8")],
        &[("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", "detect_leaks=1")],
        scaled(300),
    );
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert_eq!(
        text(&out.stdout),
        "jwks_e2e true true true true true true true true true true true true true 4 0\n",
        "{}",
        report(&out)
    );
    no_findings(&out);
}

#[test]
fn b2465_jwks_negative_tls_mismatch_302_redirect_oct_dup_cap() {
    let dir = fresh_dir("jwks_neg");
    make_certs(&dir);
    let ports = free_ports(3);
    let p_tls = ports[0];
    let p_302 = ports[1];
    let p_hostile = ports[2];

    let src = format!("import std.data;
import std.io;
import std.crypto.crypto;
import std.tls.tls;
import std.auth.auth;
import std.auth_client.auth_client;

fn srv_send(c: borrow Conn, s: borrow TlsSession, msg: borrow Bytes) with Foreign[Tls], Net, Suspend, Clock {{
    var sent = 0;
    let n = bytes_len(msg);
    while sent < n {{
        match tls\x5fsend(c, s, msg, sent, n - sent, 5000) {{
            Ok(k) => {{ if k <= 0 {{ break; }} sent = sent + k; }},
            Err(_) => {{ break; }},
        }}
    }}
}}

fn serve_once_mode(srv_ctx: Int, port: Int, mode: Int, ready: Channel[Int], done: Channel[Int]) with Foreign[Tls], Net, Suspend, Clock {{
    let l = match tcp_listen_at(\"127.0.0.1\", port) {{ Ok(x) => x, Err(_) => {{ discard send(ready, -1); return {{}}; }} }};
    discard send(ready, 1);
    net_deadline(8000);
    let ar = tcp_accept(l);
    net_deadline(0);
    match ar {{
        Ok(c) => {{
            match tls\x5fsession_new(srv_ctx, \"\") {{
                Some(s) => {{
                    match tls\x5faccept(c, s, 5000) {{
                        Ok(_) => {{
                            var rb = bytes_new(2048);
                            discard tls\x5frecv(c, s, rb, 5000);
                            if mode == 1 {{
                                let resp = \"HTTP/1.1 302 Found\\r\\nLocation: https://127.0.0.1:{p_tls}/jwks.json\\r\\nConnection: close\\r\\nContent-Length: 0\\r\\n\\r\\n\";
                                srv_send(c, s, bytes_from_str(resp));
                            }} else if mode == 2 {{
                                // Hostile body: > 256 KiB cap (270,000 bytes)
                                var body = bytes_new(270000);
                                var i = 0;
                                while i < 270000 {{ bytes_put_be(body, i, 1, 32); i = i + 1; }}
                                let hdr = \"HTTP/1.1 200 OK\\r\\nConnection: close\\r\\nContent-Length: 270000\\r\\n\\r\\n\";
                                srv_send(c, s, bytes_from_str(hdr));
                                srv_send(c, s, body);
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
        }},
        Err(_) => {{}},
    }}
    discard l.close();
    discard send(done, 1);
}}

pub fn main() with Foreign[Tls], Foreign[Crypto], Net, Clock, Suspend, Spawn {{
    let srv_ca1 = match tls\x5fctx_server(\"cert.pem\", \"key.pem\") {{ Ok(id) => id, Err(_) => {{ print(\"s1\"); return {{}}; }} }};
    let srv_ca2 = match tls\x5fctx_server(\"cert2.pem\", \"key2.pem\") {{ Ok(id) => id, Err(_) => {{ print(\"s2\"); return {{}}; }} }};

    let r1: Channel[Int] = channel(1, Block); let d1: Channel[Int] = channel(1, Block);
    let r2: Channel[Int] = channel(1, Block); let d2: Channel[Int] = channel(1, Block);
    let r3: Channel[Int] = channel(1, Block); let d3: Channel[Int] = channel(1, Block);
    discard spawn serve_once_mode(srv_ca2, {p_tls}, 0, r1.clone(), d1.clone());
    discard spawn serve_once_mode(srv_ca1, {p_302}, 1, r2.clone(), d2.clone());
    discard spawn serve_once_mode(srv_ca1, {p_hostile}, 2, r3.clone(), d3.clone());
    if recv(r1) != 1 || recv(r2) != 1 || recv(r3) != 1 {{ print(\"listen-err\"); return {{}}; }}

    // Client trusts ONLY ca.pem!
    let iss_csv = \"https://idp-tls,https://idp-302,https://idp-big\";
    let url_csv = \"https://localhost:{p_tls}/jwks.json,https://localhost:{p_302}/jwks.json,https://localhost:{p_hostile}/jwks.json\";
    let cfg0 = match jwks_cache_config_new(iss_csv, url_csv, 1000, 4000, true) {{ Ok(c) => c, Err(_) => {{ print(\"cfg\"); return {{}}; }} }};
    let cfg = match jwks_cache_config_with_ca(cfg0, \"ca.pem\") {{ Ok(c) => c, Err(_) => {{ print(\"ca\"); return {{}}; }} }};
    let cli = match jwks_cache_start(cfg) {{ Ok(c) => c, Err(_) => {{ print(\"start\"); return {{}}; }} }};

    // Trigger all three hostile issuers; wait for each mock server to finish serving
    discard jwks_lookup_key(cli, \"https://idp-tls\", \"k1\");
    discard recv(d1);
    discard jwks_lookup_key(cli, \"https://idp-302\", \"k1\");
    discard recv(d2);
    discard jwks_lookup_key(cli, \"https://idp-big\", \"k1\");
    discard recv(d3);
    yield(); yield(); yield(); yield();

    // Every hostile upstream must fail closed with zero key admitted
    let tls_empty = match jwks_lookup_key(cli, \"https://idp-tls\", \"k1\") {{ Err(AuthError::BadKey) => true, _ => false }};
    let r302_empty = match jwks_lookup_key(cli, \"https://idp-302\", \"k1\") {{ Err(AuthError::BadKey) => true, _ => false }};
    let big_empty = match jwks_lookup_key(cli, \"https://idp-big\", \"k1\") {{ Err(AuthError::BadKey) => true, _ => false }};

    jwks_cache_stop(cli);
    print(\"jwks_neg\", tls_empty, r302_empty, big_empty, tls\x5fsessions_live());
}}
");
    let cm = write_app(&dir, "jwks_neg_app", "ac_jwks_neg.cm", &src);
    let out = run_in(
        &dir,
        &["--run-c", cm.to_str().expect("utf8")],
        &[("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", "detect_leaks=1")],
        scaled(300),
    );
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert_eq!(text(&out.stdout), "jwks_neg true true true 0\n", "{}", report(&out));
    no_findings(&out);
}

#[test]
fn b2465_oauth2_m2m_fetch_cache_refresh_and_negative() {
    let dir = fresh_dir("oauth_e2e");
    make_certs(&dir);
    let ports = free_ports(3);
    let p_ok = ports[0];
    let p_ca2 = ports[1];
    let p_302 = ports[2];

    let src = format!("import std.data;
import std.io;
import std.http;
import std.crypto.crypto;
import std.tls.tls;
import std.auth.auth;
import std.auth_client.auth_client;

fn srv_send(c: borrow Conn, s: borrow TlsSession, msg: borrow Bytes) with Foreign[Tls], Net, Suspend, Clock {{
    var sent = 0;
    let n = bytes_len(msg);
    while sent < n {{
        match tls\x5fsend(c, s, msg, sent, n - sent, 5000) {{
            Ok(k) => {{ if k <= 0 {{ break; }} sent = sent + k; }},
            Err(_) => {{ break; }},
        }}
    }}
}}

fn mock_oauth_server(srv_ctx: Int, port: Int, mode: Int, ready: Channel[Int], res_ch: Channel[Int]) with Foreign[Tls], Net, Suspend, Clock {{
    let l = match tcp_listen_at(\"127.0.0.1\", port) {{ Ok(x) => x, Err(_) => {{ discard send(ready, -1); return {{}}; }} }};
    discard send(ready, 1);
    let want_hits = if mode == 0 {{ 2 }} else {{ 1 }};
    var hits = 0;
    var form_ok_cnt = 0;
    while hits < want_hits {{
        net_deadline(200000);
        let ar = tcp_accept(l);
        net_deadline(0);
        match ar {{
            Ok(c) => {{
                match tls\x5fsession_new(srv_ctx, \"\") {{
                    Some(s) => {{
                        match tls\x5faccept(c, s, 5000) {{
                            Ok(_) => {{
                                var rbuf = bytes_new(4096);
                                let got = match tls\x5frecv(c, s, rbuf, 5000) {{ Ok(n) => n, Err(_) => 0 }};
                                hits = hits + 1;
                                if mode == 0 {{
                                    let req_txt = match str_from_bytes(bd\x5fsub(rbuf, 0, got)) {{ Ok(t) => t, Err(_) => \"\" }};
                                    // Verify percent-encoded form body for client_id=\"svc+1\", secret=\"s3cr&t=1\", scope=\"kms.read kms.write\"
                                    var st = http\x5fnew(0, 8192, 4096, 32, 8192, 0);
                                    discard http\x5ffeed(st, rbuf, 0, got);
                                    var req_body = bytes_new(0);
                                    var done_parse = false;
                                    while !done_parse {{
                                        let ev = http\x5fnext(st);
                                        if ev == 4 {{ discard http\x5fbody_into(st, req_body); }}
                                        else if ev == 5 || ev <= 0 {{ done_parse = true; }}
                                    }}
                                    let _ = req_txt;
                                    if bytes_eq_str(req_body, \"grant_type=client_credentials&client_id=svc%2B1&client_secret=s3cr%26t%3D1&scope=kms.read%20kms.write\") {{
                                        form_ok_cnt = form_ok_cnt + 1;
                                    }}
                                    let tok = if hits == 1 {{ \"tok-gen-1\" }} else {{ \"tok-gen-2\" }};
                                    let body = \"{{\\\"access_token\\\":\\\"\" + tok + \"\\\",\\\"expires_in\\\":60,\\\"token_type\\\":\\\"Bearer\\\"}}\";
                                    let resp = \"HTTP/1.1 200 OK\\r\\nContent-Type: application/json\\r\\nConnection: close\\r\\nContent-Length: \" + int_str(len(body)) + \"\\r\\n\\r\\n\" + body;
                                    srv_send(c, s, bytes_from_str(resp));
                                }} else if mode == 2 {{
                                    let resp = \"HTTP/1.1 302 Found\\r\\nLocation: https://127.0.0.1:{p_ok}/oauth/token\\r\\nConnection: close\\r\\nContent-Length: 0\\r\\n\\r\\n\";
                                    srv_send(c, s, bytes_from_str(resp));
                                }}
                                discard tls\x5fshutdown_send(c, s, 1000);
                            }},
                            Err(_) => {{ hits = hits + 1; }},
                        }}
                        discard s.close();
                    }},
                    None => {{}},
                }}
                discard c.close();
            }},
            Err(_) => {{ break; }},
        }}
    }}
    discard l.close();
    discard send(res_ch, hits * 10 + form_ok_cnt);
}}

pub fn main() with Foreign[Tls], Foreign[Crypto], Foreign[Auth], Net, Clock, Suspend, Spawn {{
    let srv_ca1 = match tls\x5fctx_server(\"cert.pem\", \"key.pem\") {{ Ok(id) => id, Err(_) => {{ print(\"s1\"); return {{}}; }} }};
    let srv_ca2 = match tls\x5fctx_server(\"cert2.pem\", \"key2.pem\") {{ Ok(id) => id, Err(_) => {{ print(\"s2\"); return {{}}; }} }};

    let r_ok: Channel[Int] = channel(1, Block); let d_ok: Channel[Int] = channel(1, Block);
    let r_c2: Channel[Int] = channel(1, Block); let d_c2: Channel[Int] = channel(1, Block);
    let r_302: Channel[Int] = channel(1, Block); let d_302: Channel[Int] = channel(1, Block);
    discard spawn mock_oauth_server(srv_ca1, {p_ok}, 0, r_ok.clone(), d_ok.clone());
    discard spawn mock_oauth_server(srv_ca2, {p_ca2}, 1, r_c2.clone(), d_c2.clone());
    discard spawn mock_oauth_server(srv_ca1, {p_302}, 2, r_302.clone(), d_302.clone());
    if recv(r_ok) != 1 || recv(r_c2) != 1 || recv(r_302) != 1 {{ print(\"listen-err\"); return {{}}; }}

    var raw_sec = bytes_from_str(\"s3cr&t=1\");
    match client_secret_from_bytes(raw_sec) {{
        Ok(sec) => {{
        // 1. Happy path + cache hit + --test-clock refresh before exp - margin (60s - 10s = 50s)
        let cfg0 = match oauth_client_config_new(\"https://localhost:{p_ok}/oauth/token\", \"svc+1\", \"kms.read kms.write\", 10, 5000) {{
            Ok(c) => c, Err(_) => {{ discard sec.close(); print(\"cfg-err\"); return {{}}; }}
        }};
        // First confirm default allow_private_ips=false blocks loopback BEFORE socket connect!
        var cli_priv = match oauth_client_new(cfg0) {{ Ok(c) => c, Err(_) => {{ discard sec.close(); print(\"cp-err\"); return {{}}; }} }};
        var out_buf = bytes_with_cap(128);
        let priv_blocked = match oauth_fetch_token_into(cli_priv, sec, out_buf) {{
            Err(AuthError::NetworkFailed) => true,
            _ => false,
        }};
        oauth_client_wipe(cli_priv);

        // Now enable ca.pem + allow_private_ips=true for local mock IdP
        let cfg1 = match oauth_client_config_new(\"https://localhost:{p_ok}/oauth/token\", \"svc+1\", \"kms.read kms.write\", 10, 5000) {{
            Ok(c) => c, Err(_) => {{ discard sec.close(); print(\"cfg1-err\"); return {{}}; }}
        }};
        let cfg = match oauth_client_config_with_ca(cfg1, \"ca.pem\", true) {{ Ok(c) => c, Err(_) => {{ discard sec.close(); print(\"ca-err\"); return {{}}; }} }};
        var cli = match oauth_client_new(cfg) {{ Ok(c) => c, Err(_) => {{ discard sec.close(); print(\"cli-err\"); return {{}}; }} }};

        let f1 = match oauth_fetch_token_into(cli, sec, out_buf) {{ Ok(n) => n == 9 && bytes_eq_str(out_buf, \"tok-gen-1\"), Err(_) => false }};
        let f2_cached = match oauth_fetch_token_into(cli, sec, out_buf) {{ Ok(n) => n == 9 && bytes_eq_str(out_buf, \"tok-gen-1\"), Err(_) => false }};
        // Advance virtual monotonic clock past 60s - 10s = 50s margin -> forces refresh!
        test_clock_advance(51000);
        let f3_refreshed = match oauth_fetch_token_into(cli, sec, out_buf) {{ Ok(n) => n == 9 && bytes_eq_str(out_buf, \"tok-gen-2\"), Err(_) => false }};
        oauth_client_wipe(cli);

        // 2. Negative: TLS cert mismatch (ca2.pem) fails closed with TlsFailed
        let cfg_c2 = match oauth_client_config_with_ca(
            match oauth_client_config_new(\"https://localhost:{p_ca2}/oauth/token\", \"svc+1\", \"\", 10, 5000) {{ Ok(c) => c, Err(_) => {{ discard sec.close(); print(\"c2c\"); return {{}}; }} }},
            \"ca.pem\", true
        ) {{ Ok(c) => c, Err(_) => {{ discard sec.close(); print(\"c2ca\"); return {{}}; }} }};
        var cli_c2 = match oauth_client_new(cfg_c2) {{ Ok(c) => c, Err(_) => {{ discard sec.close(); print(\"c2n\"); return {{}}; }} }};
        let neg_tls = match oauth_fetch_token_into(cli_c2, sec, out_buf) {{ Err(AuthError::TlsFailed) => true, _ => false }};
        oauth_client_wipe(cli_c2);

        // 3. Negative: HTTP 302 redirect fails closed with NetworkFailed
        let cfg_302 = match oauth_client_config_with_ca(
            match oauth_client_config_new(\"https://localhost:{p_302}/oauth/token\", \"svc+1\", \"\", 10, 5000) {{ Ok(c) => c, Err(_) => {{ discard sec.close(); print(\"302c\"); return {{}}; }} }},
            \"ca.pem\", true
        ) {{ Ok(c) => c, Err(_) => {{ discard sec.close(); print(\"302ca\"); return {{}}; }} }};
        var cli_302 = match oauth_client_new(cfg_302) {{ Ok(c) => c, Err(_) => {{ discard sec.close(); print(\"302n\"); return {{}}; }} }};
        let neg_302 = match oauth_fetch_token_into(cli_302, sec, out_buf) {{ Err(AuthError::NetworkFailed) => true, _ => false }};
        oauth_client_wipe(cli_302);
        wipe(out_buf);
        discard sec.close();

        let srv_res = recv(d_ok);
        discard recv(d_c2);
        discard recv(d_302);
        print(\"oauth_e2e\", priv_blocked, f1, f2_cached, f3_refreshed, neg_tls, neg_302, srv_res, tls\x5fsessions_live());
        }},
        Err(_) => {{ print(\"sec-err\"); return {{}}; }},
    }}
    print(\"handles_after\", auth_live_handles());
}}
");
    let cm = write_app(&dir, "oauth_e2e_app", "ac_oauth_e2e.cm", &src);
    let out = run_in(
        &dir,
        &["--run-c", "--test-clock", cm.to_str().expect("utf8")],
        &[("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", "detect_leaks=1")],
        scaled(300),
    );
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    // srv_res = 2 hits * 10 + 2 exact form-encoded matches = 22
    assert_eq!(
        text(&out.stdout),
        "oauth_e2e true true true true true true 22 0\nhandles_after 0\n",
        "{}",
        report(&out)
    );
    no_findings(&out);
}

#[test]
fn b2465_compile_fail_opaque_configs() {
    let cases: &[(&str, &str)] = &[
        (
            "cf_jwks_cfg",
            "import std.auth_client.auth_client;\npub fn main() { match jwks_cache_config_new(\"https://a\", \"https://a/j\", 1000, 1000, false) { Ok(c) => print(c.urls_csv), Err(_) => {} } }\n",
        ),
        (
            "cf_oauth_cfg",
            "import std.auth_client.auth_client;\npub fn main() { match oauth_client_config_new(\"https://a/t\", \"c\", \"\", 10, 1000) { Ok(c) => print(c.token_url), Err(_) => {} } }\n",
        ),
        (
            "cf_oauth_client",
            "import std.auth_client.auth_client;\nfn bad(c: borrow OAuthTokenClient) { print(c.cached_exp_mono_ms); }\npub fn main() {}\n",
        ),
    ];
    for (name, src) in cases {
        let dir = fresh_dir(name);
        let cm = write_app(&dir, name, "main.cm", src);
        let out = run_in(&dir, &["--run-c", cm.to_str().expect("utf8")], &[], scaled(60));
        assert!(!out.status.success(), "{name} unexpectedly succeeded:\n{}", report(&out));
        assert!(text(&out.stderr).contains("E0706"), "{name}: expected E0706\n{}", report(&out));
    }
}
