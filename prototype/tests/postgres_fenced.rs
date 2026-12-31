//! B-2413 + B-2421 (`std/postgres/`): Loopback SCRAM-SHA-256, std/tls SSLRequest upgrade,
//! cooperative riverflow yielding + CancelRequest, PgTx on_unwind rollback, audited error reveal,
//! pg_fenced_tx fencing + idempotency replay, and ephemeral local postgres:17.11 Docker conformance.
//! Every Caiman binary is verified under BOTH `gcc -O2 -ffp-contract=off` and
//! `gcc -O0 -g -ffp-contract=off -fsanitize=address,undefined` with `ASAN_OPTIONS=detect_leaks=1`.

mod common;

use common::{free_ports, output_within, private_dir, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const REL_CFLAGS: &str = "-O2 -ffp-contract=off";
const SAN_CFLAGS: &str = "-O0 -g -ffp-contract=off -fsanitize=address,undefined -fno-sanitize-recover=all -Wall -Werror";
const MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];

static RUN_C: Mutex<()> = Mutex::new(());

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn report(out: &Output) -> String {
    format!(
        "exit {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    )
}

fn no_findings(out: &Output) {
    let err = text(&out.stderr);
    if let Some(msg) = common::sanitizer_setup_error(&err) {
        panic!("{msg}\n{}", report(out));
    }
    for m in MARKERS {
        assert!(!err.contains(m), "sanitized run reported `{m}`\n{}", report(out));
    }
}

fn scratch(label: &str) -> PathBuf {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    let root = ROOT.get_or_init(|| private_dir(&repo_root().join("scratch/postgres_fenced"), "run"));
    let dir = root.join(label);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn write_app(dir: &Path, main_cm: &str) {
    fs::write(
        dir.join("caiman.toml"),
        "package = \"pg_fenced_app\"\nlayer = 4\ndepends = [\"std\", \"crypto\", \"tls\", \"postgres\"]\n",
    )
    .expect("write caiman.toml");
    fs::write(dir.join("main.cm"), main_cm).expect("write main.cm");
}

fn run_both_builds(dir: &Path, expected_stdout: &str) {
    for (label, cflags, san) in [("release -O2", REL_CFLAGS, false), ("sanitized -O0", SAN_CFLAGS, true)] {
        let _g = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
        let mut cmd = Command::new(BIN);
        cmd.args(["--run-c", "main.cm"]).env("CAIMAN_CFLAGS", cflags).current_dir(dir);
        if san {
            cmd.env("ASAN_OPTIONS", "detect_leaks=1");
        }
        let out = output_within(&mut cmd, scaled(240), &format!("--run-c ({label})"))
            .unwrap_or_else(|e| panic!("{e}"));
        if san {
            no_findings(&out);
        }
        assert!(out.status.success(), "{label} failed:\n{}", report(&out));
        assert_eq!(text(&out.stdout), expected_stdout, "{label} stdout mismatch:\n{}", report(&out));
    }
}

fn make_tls_certs(dir: &Path) {
    let ec = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes"];
    fs::write(
        dir.join("leaf.ext"),
        "subjectAltName=DNS:localhost\nbasicConstraints=CA:FALSE\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n",
    )
    .expect("write leaf.ext");
    let mut ca = vec!["req", "-x509"];
    ca.extend(ec);
    ca.extend([
        "-keyout", "ca.key", "-out", "ca.pem", "-days", "2", "-subj", "/CN=PgTestCA",
        "-addext", "basicConstraints=critical,CA:TRUE",
        "-addext", "keyUsage=critical,keyCertSign",
        "-addext", "subjectKeyIdentifier=hash",
        "-addext", "authorityKeyIdentifier=keyid:always",
    ]);
    let o1 = Command::new("openssl").args(&ca).current_dir(dir).output().expect("openssl ca");
    assert!(o1.status.success(), "openssl ca failed");
    let mut req = vec!["req", "-new"];
    req.extend(ec);
    req.extend(["-keyout", "srv.key", "-out", "srv.csr", "-subj", "/CN=localhost"]);
    let o2 = Command::new("openssl").args(&req).current_dir(dir).output().expect("openssl req");
    assert!(o2.status.success(), "openssl req failed");
    let o3 = Command::new("openssl")
        .args(["x509", "-req", "-in", "srv.csr", "-CA", "ca.pem", "-CAkey", "ca.key", "-CAcreateserial", "-out", "srv.pem", "-days", "2", "-extfile", "leaf.ext"])
        .current_dir(dir)
        .output()
        .expect("openssl sign");
    assert!(o3.status.success(), "openssl sign failed");
}

fn caiman_wire_helpers() -> &'static str {
    r#"
fn w_frame(out: var Bytes, tag: Int, body: borrow Bytes) {
    bytes_push_be(out, 1, tag);
    bytes_push_be(out, 4, 4 + bytes_len(body));
    bytes_push_copy(out, body, 0, bytes_len(body));
}

fn w_auth_i32(out: var Bytes, kind: Int, extra: borrow Bytes) {
    var b = bytes_with_cap(4 + bytes_len(extra));
    bytes_push_be(b, 4, kind);
    bytes_push_copy(b, extra, 0, bytes_len(extra));
    w_frame(out, 82, b);
}

fn w_ready(out: var Bytes, st: Int) {
    var b = bytes_new(1); bytes_put_be(b, 0, 1, st); w_frame(out, 90, b);
}

fn w_cmd_done(out: var Bytes, tag_str: Str) {
    var b = bytes_with_cap(len(tag_str) + 1);
    io_w_text(b, tag_str); bytes_push_be(b, 1, 0);
    w_frame(out, 67, b);
}

fn w_row_desc_1(out: var Bytes, col: Str) {
    var b = bytes_with_cap(32 + len(col));
    bytes_push_be(b, 2, 1);
    io_w_text(b, col); bytes_push_be(b, 1, 0);
    bytes_push_be(b, 4, 0); bytes_push_be(b, 2, 0); bytes_push_be(b, 4, 25);
    bytes_push_be(b, 2, 65535); bytes_push_be(b, 4, 4294967295); bytes_push_be(b, 2, 0);
    w_frame(out, 84, b);
}

fn w_data_row_1(out: var Bytes, val: borrow Bytes) {
    var b = bytes_with_cap(8 + bytes_len(val));
    bytes_push_be(b, 2, 1);
    bytes_push_be(b, 4, bytes_len(val));
    bytes_push_copy(b, val, 0, bytes_len(val));
    w_frame(out, 68, b);
}

fn w_err(out: var Bytes, sqlstate: Str, msg: Str) {
    var b = bytes_with_cap(32 + len(msg));
    bytes_push_be(b, 1, 83); io_w_text(b, "ERROR"); bytes_push_be(b, 1, 0);
    bytes_push_be(b, 1, 67); io_w_text(b, sqlstate); bytes_push_be(b, 1, 0);
    bytes_push_be(b, 1, 77); io_w_text(b, msg); bytes_push_be(b, 1, 0);
    bytes_push_be(b, 1, 0);
    w_frame(out, 69, b);
}

fn w_backend_key(out: var Bytes, pid: Int, secret: Int) {
    var b = bytes_new(8); bytes_put_be(b, 0, 4, pid); bytes_put_be(b, 4, 4, secret); w_frame(out, 75, b);
}

fn read_exact_plain(c: borrow Conn, n: Int): Bytes with Net, Suspend {
    var out = bytes_new(n); var got = 0;
    while got < n {
        match tcp_read(c, out, got, n - got) {
            Ok(k) => { if k <= 0 { bytes_clear(out); return out; } got = got + k; },
            Err(_) => { bytes_clear(out); return out; },
        }
    }
    out
}

fn write_all_plain(c: borrow Conn, b: borrow Bytes) with Net, Suspend {
    let n = bytes_len(b); var sent = 0;
    while sent < n {
        match tcp_write(c, b, sent, n - sent) {
            Ok(k) => { if k <= 0 { return {}; } sent = sent + k; },
            Err(_) => { return {}; },
        }
    }
}

fn srv_scram_plain(c: borrow Conn, pw_str: Str): Bool with Foreign[Crypto], Net, Suspend {
    let hdr = read_exact_plain(c, 4);
    if bytes_len(hdr) != 4 { return false; }
    let slen = bytes_get_be(hdr, 0, 4);
    discard read_exact_plain(c, slen - 4);
    var m1 = bytes_with_cap(32);
    var mechs = bytes_with_cap(32); io_w_text(mechs, "SCRAM-SHA-256"); bytes_push_be(mechs, 1, 0); bytes_push_be(mechs, 1, 0);
    w_auth_i32(m1, 10, mechs);
    write_all_plain(c, m1);

    let fh = read_exact_plain(c, 5);
    if bytes_len(fh) != 5 { return false; }
    let flen = bytes_get_be(fh, 1, 4);
    let fb = read_exact_plain(c, flen - 4);
    var p = 0; while p < bytes_len(fb) && widen(bytes_get(fb, p)) != 0 { p = p + 1; }
    let cflen = bytes_get_be(fb, p + 1, 4);
    var cfirst = bytes_new(cflen); bytes_copy(cfirst, 0, fb, p + 5, cflen);
    var bare = bytes_new(cflen - 3); bytes_copy(bare, 0, cfirst, 3, cflen - 3);
    // Extract client nonce after ",r="
    var rpos = 0; while rpos + 2 < bytes_len(bare) && !(widen(bytes_get(bare, rpos)) == 44 && widen(bytes_get(bare, rpos + 1)) == 114 && widen(bytes_get(bare, rpos + 2)) == 61) { rpos = rpos + 1; }
    let nstart = rpos + 3;
    var cnonce = bytes_new(bytes_len(bare) - nstart); bytes_copy(cnonce, 0, bare, nstart, bytes_len(bare) - nstart);
    var comb = bytes_with_cap(bytes_len(cnonce) + 12);
    bytes_push_copy(comb, cnonce, 0, bytes_len(cnonce)); io_w_text(comb, "SRVNONCE99");
    let salt_b64 = bytes_from_str("W22ZaJ0SNY7soEsUEjb6gQ==");
    let salt = match scram_b64_decode(salt_b64) { Ok(s) => s, Err(_) => bytes_new(0) };

    var sf = bytes_with_cap(64);
    io_w_text(sf, "r="); bytes_push_copy(sf, comb, 0, bytes_len(comb));
    io_w_text(sf, ",s="); bytes_push_copy(sf, salt_b64, 0, bytes_len(salt_b64));
    io_w_text(sf, ",i=4096");
    var m2 = bytes_with_cap(128); w_auth_i32(m2, 11, sf); write_all_plain(c, m2);

    let fh2 = read_exact_plain(c, 5);
    if bytes_len(fh2) != 5 { return false; }
    let fb2 = read_exact_plain(c, bytes_get_be(fh2, 1, 4) - 4);
    let salted = match scram_hi(bytes_from_str(pw_str), salt, 4096) { Ok(x) => x, Err(_) => bytes_new(0) };
    let skey = match hmac_sha256(salted, bytes_from_str("Server Key")) { Ok(x) => x, Err(_) => bytes_new(0) };
    let ckey = match hmac_sha256(salted, bytes_from_str("Client Key")) { Ok(x) => x, Err(_) => bytes_new(0) };
    let stored = match sha256(ckey) { Ok(x) => x, Err(_) => bytes_new(0) };
    // strip ",p=..." from fb2
    var ppos = 0; while ppos + 2 < bytes_len(fb2) && !(widen(bytes_get(fb2, ppos)) == 44 && widen(bytes_get(fb2, ppos + 1)) == 112 && widen(bytes_get(fb2, ppos + 2)) == 61) { ppos = ppos + 1; }
    var cf_np = bytes_new(ppos); bytes_copy(cf_np, 0, fb2, 0, ppos);
    var auth_msg = bytes_with_cap(bytes_len(bare) + bytes_len(sf) + bytes_len(cf_np) + 2);
    bytes_push_copy(auth_msg, bare, 0, bytes_len(bare)); bytes_push_be(auth_msg, 1, 44);
    bytes_push_copy(auth_msg, sf, 0, bytes_len(sf)); bytes_push_be(auth_msg, 1, 44);
    bytes_push_copy(auth_msg, cf_np, 0, bytes_len(cf_np));
    let csig = match hmac_sha256(stored, auth_msg) { Ok(x) => x, Err(_) => bytes_new(0) };
    var expected_proof = bytes_new(32);
    var k = 0; while k < 32 { bytes_put_be(expected_proof, k, 1, widen(bytes_get(ckey, k)) ^ widen(bytes_get(csig, k))); k = k + 1; }
    var got_p = bytes_new(bytes_len(fb2) - (ppos + 3)); bytes_copy(got_p, 0, fb2, ppos + 3, bytes_len(fb2) - (ppos + 3));
    let dec_p = match scram_b64_decode(got_p) { Ok(x) => x, Err(_) => bytes_new(0) };
    if !ct_equal(dec_p, expected_proof) { return false; }

    let ssig = match hmac_sha256(skey, auth_msg) { Ok(x) => x, Err(_) => bytes_new(0) };
    let ssig_b64 = scram_b64_encode(ssig);
    var sfin = bytes_with_cap(32 + bytes_len(ssig_b64)); io_w_text(sfin, "v="); bytes_push_copy(sfin, ssig_b64, 0, bytes_len(ssig_b64));
    var m3 = bytes_with_cap(128);
    w_auth_i32(m3, 12, sfin);
    w_auth_i32(m3, 0, bytes_new(0));
    w_backend_key(m3, 4242, 7777);
    w_ready(m3, 73);
    write_all_plain(c, m3);
    true
}
"#
}

#[test]
fn loopback_scram_fenced_tx_audit_and_error_codes() {
    let port = free_ports(1)[0];
    let dir = scratch("loopback_fenced");
    let main_cm = format!(
        r#"
import std.io;
import std.data;
import std.classified;
import std.crypto.crypto;
import std.postgres.wire_v3;
import std.postgres.scram;
import std.postgres.postgres;
import std.postgres.fenced;

{helpers}

fn contains_str(hay: borrow Bytes, needle_s: Str): Bool {{
    let needle = bytes_from_str(needle_s);
    bd_find(hay, needle, 0) >= 0
}}

fn extract_bind_param0(b: borrow Bytes): Bytes {{
    var p = 0; while p < bytes_len(b) && widen(bytes_get(b, p)) != 0 {{ p = p + 1; }} p = p + 1;
    while p < bytes_len(b) && widen(bytes_get(b, p)) != 0 {{ p = p + 1; }} p = p + 1;
    let nf = bytes_get_be(b, p, 2); p = p + 2 + nf * 2;
    let np = bytes_get_be(b, p, 2); p = p + 2;
    if np < 1 {{ return bytes_new(0); }}
    let l0 = widen(bytes_get_i32(b, p)); p = p + 4;
    if l0 <= 0 {{ return bytes_new(0); }}
    var out = bytes_new(l0); bytes_copy(out, 0, b, p, l0); out
}}

fn server_loop(ln: Listener, done_ch: Channel[Int]) with Foreign[Crypto], Net, Suspend {{
    match tcp_accept(ln) {{
        Ok(c) => {{
            if srv_scram_plain(c, "pw_secret") {{
                var fence_epoch = 1;
                var has_idem = false;
                var idem_val = bytes_new(0);
                var balance = 100;
                var last_sql = bytes_new(0);
                var last_bind = bytes_new(0);
                var running = true;
                while running {{
                    let fh = read_exact_plain(c, 5);
                    if bytes_len(fh) != 5 {{ running = false; continue; }}
                    let tag = widen(bytes_get(fh, 0));
                    let flen = bytes_get_be(fh, 1, 4);
                    let body = if flen > 4 {{ read_exact_plain(c, flen - 4) }} else {{ bytes_new(0) }};
                    if tag == 88 {{ running = false; }}
                    else if tag == 80 {{
                        var z = 0; while z < bytes_len(body) && widen(bytes_get(body, z)) != 0 {{ z = z + 1; }}
                        z = z + 1;
                        var z2 = z; while z2 < bytes_len(body) && widen(bytes_get(body, z2)) != 0 {{ z2 = z2 + 1; }}
                        bytes_clear(last_sql); bytes_push_copy(last_sql, body, z, z2 - z);
                    }} else if tag == 66 {{
                        bytes_clear(last_bind); bytes_push_copy(last_bind, body, 0, bytes_len(body));
                    }} else if tag == 83 {{
                        var out = bytes_with_cap(128);
                        if contains_str(last_sql, "BEGIN") {{
                            w_cmd_done(out, "BEGIN"); w_ready(out, 84);
                        }} else if contains_str(last_sql, "COMMIT") {{
                            w_cmd_done(out, "COMMIT"); w_ready(out, 73);
                        }} else if contains_str(last_sql, "ROLLBACK") {{
                            w_cmd_done(out, "ROLLBACK"); w_ready(out, 73);
                        }} else if contains_str(last_sql, "UPDATE caiman_fence") {{
                            // Param 1 is epoch (last param)
                            if bytes_get_be(last_bind, 0, 1) == 0 && contains_str(last_bind, "0") {{
                                w_cmd_done(out, "UPDATE 0"); w_ready(out, 84);
                            }} else {{
                                fence_epoch = 2;
                                w_cmd_done(out, "UPDATE 1"); w_ready(out, 84);
                            }}
                        }} else if contains_str(last_sql, "SELECT result FROM caiman_idem") {{
                            w_row_desc_1(out, "result");
                            if has_idem {{ w_data_row_1(out, idem_val); w_cmd_done(out, "SELECT 1"); }}
                            else {{ w_cmd_done(out, "SELECT 0"); }}
                            w_ready(out, 84);
                        }} else if contains_str(last_sql, "UPDATE accounts") {{
                            balance = balance - 10;
                            var vb = bytes_new(2); bytes_put_be(vb, 0, 1, 57); bytes_put_be(vb, 1, 1, 48);
                            w_row_desc_1(out, "balance"); w_data_row_1(out, vb); w_cmd_done(out, "UPDATE 1"); w_ready(out, 84);
                        }} else if contains_str(last_sql, "INSERT INTO caiman_idem") {{
                            has_idem = true; idem_val = bytes_from_str("90");
                            w_cmd_done(out, "INSERT 0 1"); w_ready(out, 84);
                        }} else if contains_str(last_sql, "INSERT INTO dup") {{
                            w_err(out, "23505", "duplicate key alice@example.com");
                            w_ready(out, 73);
                        }}
                        write_all_plain(c, out);
                    }}
                }}
                discard send(done_ch, balance);
            }}
            discard c.close();
        }},
        Err(_) => {{ discard send(done_ch, -1); }},
    }}
    discard ln.close();
}}

pub fn main() with Foreign[Crypto], Net, Spawn, Suspend, Clock {{
    let ln = match tcp_listen_at("127.0.0.1", {port}) {{ Ok(l) => l, Err(_) => {{ print("listen_fail"); return {{}}; }} }};
    let done_ch = channel(1, Block);
    let h = spawn server_loop(ln, done_ch);

    let pg = match pg_connect("127.0.0.1", {port}, "caiman", "caiman_test", classify("pw_secret"), 5000) {{
        Ok(c) => c, Err(_) => {{ print("connect_fail"); return {{}}; }}
    }};
    // 1. Stale epoch -> Err(PgError::Fenced), 0 mutations
    let r1 = pg_fenced_tx(pg, "acct:1", 0, "idem-0", "UPDATE accounts SET balance = balance - $1", pg_params_new(), 5000);
    let ok_fenced = match r1 {{ Err(PgError::Fenced) => true, _ => false }};

    // 2. Valid epoch -> commits and stores "90"
    var p2 = pg_params_new(); discard pg_params_push_int(p2, 10);
    let r2 = pg_fenced_tx(pg, "acct:1", 2, "idem-1", "UPDATE accounts SET balance = balance - $1 RETURNING balance", p2, 5000);
    let ok_commit = match r2 {{ Ok(b) => bytes_eq_str(b, "90"), Err(_) => false }};

    // 3. Replay with same idem_key -> returns "90" without re-running UPDATE accounts
    var p3 = pg_params_new(); discard pg_params_push_int(p3, 10);
    let r3 = pg_fenced_tx(pg, "acct:1", 2, "idem-1", "UPDATE accounts SET balance = balance - $1 RETURNING balance", p3, 5000);
    let ok_replay = match r3 {{ Ok(b) => bytes_eq_str(b, "90"), Err(_) => false }};

    // 4. Constraint error (23505) + audited pg_error_text_into
    let r4 = pg_exec_params(pg, "INSERT INTO dup VALUES ($1)", p3, 5000);
    let ok_dup = match r4 {{ Err(PgError::Constraint(23505)) => true, _ => false }};

    let full_audit = channel(1, Fail);
    discard send(full_audit, RevealEntry {{ principal: 1, kind: 1, object: 1, reason: 1 }});
    var err_out = bytes_with_cap(64);
    let ok_refused = pg_error_text_into(pg, full_audit, 7, 99, 3, err_out) is Err(_);
    let ok_empty = bytes_len(err_out) == 0;

    let ok_audit = channel(1, Block);
    let rev = pg_error_text_into(pg, ok_audit, 7, 99, 3, err_out);
    let ok_revealed = (rev is Ok(_)) && bytes_eq_str(err_out, "duplicate key alice@example.com");
    let entry_ok = match try_recv(ok_audit) {{ Some(e) => e.principal == 7 && e.object == 99 && e.reason == 3, None => false }};

    discard pg_close(pg);
    let final_balance = recv(done_ch);
    h.join();
    print(ok_fenced, ok_commit, ok_replay, ok_dup, ok_refused, ok_empty, ok_revealed, entry_ok, final_balance);
}}
"#,
        helpers = caiman_wire_helpers()
    );
    write_app(&dir, &main_cm);
    run_both_builds(&dir, "true true true true true true true true 90\n");
}

#[test]
fn loopback_tls_sslrequest_upgrade_and_fenced_tx_tls() {
    let port = free_ports(1)[0];
    let dir = scratch("loopback_tls");
    make_tls_certs(&dir);
    let main_cm = format!(
        r#"
import std.io;
import std.data;
import std.classified;
import std.crypto.crypto;
import std.tls.tls;
import std.postgres.wire_v3;
import std.postgres.scram;
import std.postgres.postgres;
import std.postgres.fenced;

{helpers}

fn tls_read_exact(c: borrow Conn, tls: borrow TlsSession, n: Int): Bytes with Foreign[Tls], Net, Suspend, Clock {{
    var out = bytes_with_cap(n);
    var tmp = bytes_new(16384);
    while bytes_len(out) < n {{
        match tls_recv(c, tls, tmp, 5000) {{
            Ok(k) => {{
                if k <= 0 {{ bytes_clear(out); return out; }}
                let take = if bytes_len(out) + k > n {{ n - bytes_len(out) }} else {{ k }};
                bytes_push_copy(out, tmp, 0, take);
            }},
            Err(_) => {{ bytes_clear(out); return out; }},
        }}
    }}
    out
}}

fn tls_write_all(c: borrow Conn, tls: borrow TlsSession, b: borrow Bytes) with Foreign[Tls], Net, Suspend, Clock {{
    let n = bytes_len(b); var sent = 0;
    while sent < n {{
        match tls_send(c, tls, b, sent, n - sent, 5000) {{
            Ok(k) => {{ if k <= 0 {{ return {{}}; }} sent = sent + k; }},
            Err(_) => {{ return {{}}; }},
        }}
    }}
}}

fn srv_tls_loop(c: borrow Conn, tls: borrow TlsSession) with Foreign[Tls], Net, Suspend, Clock {{
    var buf = bytes_with_cap(512); var tmp = bytes_new(16384);
    while bytes_len(buf) < 4 {{
        match tls_recv(c, tls, tmp, 5000) {{
            Ok(k) => {{ if k <= 0 {{ return {{}}; }} bytes_push_copy(buf, tmp, 0, k); }},
            Err(_) => {{ return {{}}; }},
        }}
    }}
    let slen = bytes_get_be(buf, 0, 4);
    while bytes_len(buf) < slen {{
        match tls_recv(c, tls, tmp, 5000) {{
            Ok(k) => {{ if k <= 0 {{ return {{}}; }} bytes_push_copy(buf, tmp, 0, k); }},
            Err(_) => {{ return {{}}; }},
        }}
    }}
    let srem = bytes_len(buf) - slen;
    if srem > 0 {{ var rest = bytes_new(srem); bytes_copy(rest, 0, buf, slen, srem); bytes_clear(buf); bytes_push_copy(buf, rest, 0, srem); }}
    else {{ bytes_clear(buf); }}
    var r1 = bytes_with_cap(64);
    w_auth_i32(r1, 0, bytes_new(0)); w_backend_key(r1, 1001, 2002); w_ready(r1, 73);
    tls_write_all(c, tls, r1);
    var running = true; var last_sql = bytes_new(0);
    while running {{
        while pg_frame_peek(buf, 0, 65536) is Ok(0) {{
            match tls_recv(c, tls, tmp, 5000) {{
                Ok(k) => {{ if k <= 0 {{ running = false; break; }} bytes_push_copy(buf, tmp, 0, k); }},
                Err(_) => {{ running = false; break; }},
            }}
        }}
        if !running {{ break; }}
        running = srv_tls_drain_frames(c, tls, buf, last_sql);
    }}
}}

fn srv_tls_drain_frames(c: borrow Conn, tls: borrow TlsSession, buf: var Bytes, last_sql: var Bytes): Bool with Foreign[Tls], Net, Suspend, Clock {{
    var keep = true;
    while keep {{
        match pg_frame_head(buf, 0, 65536) {{
            Ok(Some(hd)) => {{
                if hd.tag == 88 {{ keep = false; }}
                else if hd.tag == 80 {{
                    var z = hd.body_off; while z < hd.body_off + hd.body_len && widen(bytes_get(buf, z)) != 0 {{ z = z + 1; }} z = z + 1;
                    var z2 = z; while z2 < hd.body_off + hd.body_len && widen(bytes_get(buf, z2)) != 0 {{ z2 = z2 + 1; }}
                    bytes_clear(last_sql); bytes_push_copy(last_sql, buf, z, z2 - z);
                }} else if hd.tag == 83 {{
                    var out = bytes_with_cap(128);
                    if bd_find(last_sql, bytes_from_str("BEGIN"), 0) >= 0 {{ w_cmd_done(out, "BEGIN"); w_ready(out, 84); }}
                    else if bd_find(last_sql, bytes_from_str("COMMIT"), 0) >= 0 {{ w_cmd_done(out, "COMMIT"); w_ready(out, 73); }}
                    else if bd_find(last_sql, bytes_from_str("UPDATE caiman_fence"), 0) >= 0 {{ w_cmd_done(out, "UPDATE 1"); w_ready(out, 84); }}
                    else if bd_find(last_sql, bytes_from_str("SELECT result"), 0) >= 0 {{ w_row_desc_1(out, "result"); w_cmd_done(out, "SELECT 0"); w_ready(out, 84); }}
                    else if bd_find(last_sql, bytes_from_str("INSERT INTO caiman_idem"), 0) >= 0 {{ w_cmd_done(out, "INSERT 0 1"); w_ready(out, 84); }}
                    else {{ w_row_desc_1(out, "ok"); w_data_row_1(out, bytes_from_str("tls_ok")); w_cmd_done(out, "UPDATE 1"); w_ready(out, 84); }}
                    tls_write_all(c, tls, out);
                }}
                let rem = bytes_len(buf) - hd.next_pos;
                if rem > 0 {{ var rest = bytes_new(rem); bytes_copy(rest, 0, buf, hd.next_pos, rem); bytes_clear(buf); bytes_push_copy(buf, rest, 0, rem); }}
                else {{ bytes_clear(buf); }}
            }},
            _ => {{ break; }},
        }}
    }}
    keep
}}

fn srv_tls(ln: Listener) with Foreign[Tls], Net, Suspend, Clock {{
    let sctx = match tls_ctx_server("srv.pem", "srv.key") {{ Ok(id) => id, Err(_) => {{ discard ln.close(); return {{}}; }} }};
    match tcp_accept(ln) {{
        Ok(c) => {{
            let ssl_req = read_exact_plain(c, 8);
            if bytes_len(ssl_req) == 8 && bytes_get_be(ssl_req, 4, 4) == 80877103 {{
                var s_byte = bytes_new(1); bytes_put_be(s_byte, 0, 1, 83);
                write_all_plain(c, s_byte);
                match tls_session_new(sctx, "") {{
                    Some(tls) => {{
                        if tls_accept(c, tls, 5000) is Ok(_) {{ srv_tls_loop(c, tls); }}
                        discard tls_shutdown_send(c, tls, 500);
                        discard tls.close();
                    }},
                    None => {{}},
                }}
            }}
            discard c.close();
        }},
        Err(_) => {{}},
    }}
    discard ln.close();
}}

pub fn main() with Foreign[Crypto], Foreign[Tls], Net, Spawn, Suspend, Clock {{
    let ln = match tcp_listen_at("127.0.0.1", {port}) {{ Ok(l) => l, Err(_) => {{ print("listen_fail"); return {{}}; }} }};
    let h = spawn srv_tls(ln);
    let cctx = match tls_ctx_client("ca.pem") {{ Ok(id) => id, Err(_) => {{ print("ctx_fail"); return {{}}; }} }};
    let pg = match pg_open_tcp("127.0.0.1", {port}, 5000) {{ Ok(p) => p, Err(_) => {{ print("open_fail"); return {{}}; }} }};
    let ssl_ok = match pg_ssl_request(pg, 5000) {{ Ok(v) => v, Err(_) => false }};
    var ok_tx = false;
    match tls_session_new(cctx, "localhost") {{
        Some(tls) => {{
            let tc = pg_tls_connect(pg, tls, 5000) is Ok(_);
            let ts = pg_startup_tls(pg, tls, "caiman", "caiman_test", classify("pw"), 5000) is Ok(_);
            var p_tls = pg_params_new(); discard pg_params_push_int(p_tls, 7);
            let res = pg_fenced_tx_tls(pg, tls, "k1", 5, "idem-tls-1", "UPDATE t SET v = $1 RETURNING v", p_tls, 5000);
            ok_tx = tc && ts && (match res {{ Ok(b) => bytes_eq_str(b, "tls_ok"), Err(_) => false }});
            discard pg_close_tls(pg, tls);
            discard tls.close();
        }},
        None => {{ discard pg_close(pg); }},
    }}
    h.join();
    print(ssl_ok, ok_tx, tls_sessions_live());
}}
"#,
        helpers = caiman_wire_helpers()
    );
    write_app(&dir, &main_cm);
    run_both_builds(&dir, "true true 0\n");
}

#[test]
fn loopback_slow_query_cooperative_riverflow_cancel_and_tx_unwind() {
    let port1 = free_ports(1)[0];
    let port2 = free_ports(1)[0];
    let dir = scratch("loopback_cancel_unwind");
    let main_cm = format!(
        r#"
import std.io;
import std.data;
import std.classified;
import std.crypto.crypto;
import std.postgres.wire_v3;
import std.postgres.scram;
import std.postgres.postgres;

{helpers}

fn srv_slow(ln: Listener, cancel_ch: Channel[Int], hold_ch: Channel[Int]) with Net, Suspend {{
    // Accept query conn
    match tcp_accept(ln) {{
        Ok(c) => {{
            let hdr = read_exact_plain(c, 4);
            if bytes_len(hdr) == 4 {{ discard read_exact_plain(c, bytes_get_be(hdr, 0, 4) - 4); }}
            var r = bytes_with_cap(64);
            w_auth_i32(r, 0, bytes_new(0));
            w_backend_key(r, 8811, 9922);
            w_ready(r, 73);
            write_all_plain(c, r);
            // Read query bytes and stall until cancel arrives on side-channel
            discard read_exact_plain(c, 5);
            match tcp_accept(ln) {{
                Ok(cc) => {{
                    let cb = read_exact_plain(cc, 16);
                    let got_cancel = bytes_len(cb) == 16 && bytes_get_be(cb, 4, 4) == 80877102
                        && bytes_get_be(cb, 8, 4) == 8811 && bytes_get_be(cb, 12, 4) == 9922;
                    discard send(cancel_ch, if got_cancel {{ 1 }} else {{ 0 }});
                    discard cc.close();
                }},
                Err(_) => {{ discard send(cancel_ch, 0); }},
            }}
            discard recv(hold_ch);
            discard c.close();
        }},
        Err(_) => {{ discard send(cancel_ch, 0); }},
    }}
    discard ln.close();
}}

fn ticker(stop_ch: Channel[Int], count_ch: Channel[Int]) with Suspend {{
    var n = 0;
    while try_recv(stop_ch) is None {{
        n = n + 1;
        yield();
    }}
    discard send(count_ch, n);
}}

fn srv_unwind(ln: Listener, rb_ch: Channel[Int]) with Net, Suspend {{
    match tcp_accept(ln) {{
        Ok(c) => {{
            let hdr = read_exact_plain(c, 4);
            if bytes_len(hdr) == 4 {{ discard read_exact_plain(c, bytes_get_be(hdr, 0, 4) - 4); }}
            var r = bytes_with_cap(64);
            w_auth_i32(r, 0, bytes_new(0));
            w_backend_key(r, 111, 222);
            w_ready(r, 73);
            write_all_plain(c, r);
            var buf = bytes_new(0);
            var tmp = bytes_new(4096);
            var saw_rb = false;
            while true {{
                match tcp_read(c, tmp, 0, 4096) {{
                    Ok(k) => {{
                        if k <= 0 {{ break; }}
                        bytes_push_copy(buf, tmp, 0, k);
                        if bd_find(buf, bytes_from_str("BEGIN"), 0) >= 0 {{
                            var out = bytes_with_cap(64); w_cmd_done(out, "BEGIN"); w_ready(out, 84);
                            write_all_plain(c, out);
                            bytes_clear(buf);
                        }} else if bd_find(buf, bytes_from_str("ROLLBACK"), 0) >= 0 {{
                            saw_rb = true;
                            break;
                        }}
                    }},
                    Err(_) => {{ break; }},
                }}
            }}
            discard send(rb_ch, if saw_rb {{ 1 }} else {{ 0 }});
            discard c.close();
        }},
        Err(_) => {{ discard send(rb_ch, 0); }},
    }}
    discard ln.close();
}}

fn tx_worker(port: Int, ready_ch: Channel[Int], park_ch: Channel[Int]) with Foreign[Crypto], Net, Suspend, Clock {{
    match pg_connect("127.0.0.1", port, "caiman", "db", classify("pw"), 5000) {{
        Ok(pg) => {{
            match pg_begin(pg, 5000) {{
                Ok(tx) => {{
                    discard send(ready_ch, 1);
                    discard recv(park_ch);
                    match pg_commit(tx, 5000) {{ Ok(p) => {{ discard pg_close(p); }}, Err(_) => {{}} }}
                }},
                Err(_) => {{ discard send(ready_ch, 0); }},
            }}
        }},
        Err(_) => {{ discard send(ready_ch, 0); }},
    }}
}}

pub fn main() with Foreign[Crypto], Net, Spawn, Suspend, Clock {{
    // Part A: slow query timeout + cooperative ticker + CancelRequest
    let ln1 = match tcp_listen_at("127.0.0.1", {port1}) {{ Ok(l) => l, Err(_) => {{ print("l1_fail"); return {{}}; }} }};
    let cancel_ch = channel(1, Block); let hold_ch = channel(1, Block);
    let hs = spawn srv_slow(ln1, cancel_ch, hold_ch);
    let stop_ch = channel(1, Block); let count_ch = channel(1, Block);
    let ht = spawn ticker(stop_ch, count_ch);

    let pg = match pg_connect("127.0.0.1", {port1}, "caiman", "db", classify("pw"), 5000) {{
        Ok(c) => c, Err(_) => {{ print("c1_fail"); return {{}}; }}
    }};
    let qr = pg_query_params(pg, "SELECT 1", pg_params_new(), 10, 120);
    let ok_timeout = match qr {{ Err(PgError::Timeout) => true, _ => false }};
    discard send(stop_ch, 1);
    let ticks = recv(count_ch);
    let got_cancel = recv(cancel_ch);
    discard send(hold_ch, 1);
    discard pg_close(pg);
    hs.join(); ht.join();

    // Part B: PgTx on_unwind sends ROLLBACK when worker riverflow is cancelled
    let ln2 = match tcp_listen_at("127.0.0.1", {port2}) {{ Ok(l) => l, Err(_) => {{ print("l2_fail"); return {{}}; }} }};
    let rb_ch = channel(1, Block); let ready_ch = channel(1, Block); let park_ch = channel(1, Block);
    let hs2 = spawn srv_unwind(ln2, rb_ch);
    let hw = spawn tx_worker({port2}, ready_ch, park_ch);
    let began = recv(ready_ch);
    cancel(hw);
    let saw_rb = recv(rb_ch);
    hs2.join();
    print(ok_timeout, ticks >= 5, got_cancel == 1, began == 1, saw_rb == 1);
}}
"#,
        helpers = caiman_wire_helpers()
    );
    write_app(&dir, &main_cm);
    run_both_builds(&dir, "true true true true true\n");
}

struct DockerPgGuard {
    name: String,
}

impl Drop for DockerPgGuard {
    fn drop(&mut self) {
        let _ = Command::new("docker").args(["rm", "-f", &self.name]).output();
    }
}

fn find_local_postgres_image() -> Option<String> {
    let info = Command::new("docker").arg("info").output();
    if !matches!(info, Ok(ref o) if o.status.success()) {
        return None;
    }
    for cand in [
        "postgres:17.11",
        "postgres@sha256:ff87138949ad9a46f32ff23bd6852b52ce024a13dffe9b4087be98292cdd3b4f",
    ] {
        if let Ok(o) = Command::new("docker").args(["image", "inspect", cand]).output() {
            if o.status.success() {
                return Some(cand.to_string());
            }
        }
    }
    if let Ok(o) = Command::new("docker").args(["images", "-q", "postgres"]).output() {
        if o.status.success() {
            if let Some(id) = text(&o.stdout).lines().next().map(str::trim).filter(|s| !s.is_empty()) {
                return Some(id.to_string());
            }
        }
    }
    None
}

#[test]
fn docker_postgres_17_11_conformance_if_available() {
    let Some(pg_image) = find_local_postgres_image() else {
        eprintln!("SKIP: docker or local postgres:17.11 image unavailable");
        return;
    };
    let port = free_ports(1)[0];
    let cname = format!("caiman-pg-tw31-{}-{}", std::process::id(), port);
    let _guard = DockerPgGuard { name: cname.clone() };
    let start = Command::new("docker")
        .args([
            "run", "-d", "--rm",
            "--name", &cname,
            "-p", &format!("127.0.0.1:{port}:5432"),
            "-e", "POSTGRES_USER=caiman",
            "-e", "POSTGRES_PASSWORD=caiman_secret_pw",
            "-e", "POSTGRES_DB=caiman_test",
            &pg_image,
        ])
        .output()
        .expect("spawn docker postgres:17.11");
    assert!(start.status.success(), "docker run failed: {}", report(&start));

    // Wait for TCP listener readiness inside the ephemeral container (temporary initdb postgres does not bind TCP).
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut ready = false;
    while Instant::now() < deadline {
        let r = Command::new("docker")
            .args(["exec", &cname, "pg_isready", "-h", "127.0.0.1", "-p", "5432", "-U", "caiman", "-d", "caiman_test"])
            .output()
            .expect("docker exec pg_isready");
        if r.status.success() {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(ready, "ephemeral postgres:17.11 container did not become ready within 30s");

    let migrations = fs::read_to_string(repo_root().join("std/postgres/migrations.sql")).expect("read migrations.sql");
    let setup_sql = format!(
        "{migrations}\nCREATE TABLE IF NOT EXISTS accounts (id INT PRIMARY KEY, balance INT NOT NULL, fencing_epoch BIGINT NOT NULL);\n\
         INSERT INTO caiman_fence (fence_key, epoch) VALUES ('acct:1', 1) ON CONFLICT (fence_key) DO UPDATE SET epoch = 1;\n\
         INSERT INTO accounts (id, balance, fencing_epoch) VALUES (1, 100, 1) ON CONFLICT (id) DO UPDATE SET balance = 100, fencing_epoch = 1;\n"
    );
    let psql = Command::new("docker")
        .args([
            "exec", "-i",
            "-e", "PGPASSWORD=caiman_secret_pw",
            &cname,
            "psql", "-h", "127.0.0.1", "-p", "5432", "-v", "ON_ERROR_STOP=1", "-U", "caiman", "-d", "caiman_test", "-c", &setup_sql,
        ])
        .output()
        .expect("apply migrations");
    assert!(psql.status.success(), "psql setup failed:\n{}", report(&psql));

    let dir = scratch("docker_pg17");
    let main_cm = format!(
        r#"
import std.io;
import std.data;
import std.classified;
import std.postgres.wire_v3;
import std.postgres.postgres;
import std.postgres.fenced;

fn check_pg_tx_rollback(port: Int, p_id: borrow Bytes): Bool with Foreign[Crypto], Net, Suspend, Clock {{
    let pg2 = match pg_open_tcp("127.0.0.1", port, 5000) {{ Ok(c) => c, Err(_) => {{ return false; }} }};
    if pg_startup_plain(pg2, "caiman", "caiman_test", classify("caiman_secret_pw"), 5000) is Err(_) {{
        discard pg_close(pg2); return false;
    }}
    let tx = match pg_begin(pg2, 5000) {{ Ok(t) => t, Err(_) => {{ return false; }} }};
    discard pg_tx_exec_params(tx, "UPDATE accounts SET balance = 50 WHERE id = $1", p_id, 5000);
    let pg2_back = match pg_rollback(tx, 5000) {{ Ok(c) => c, Err(_) => {{ return false; }} }};
    let ok = match pg_query_params(pg2_back, "SELECT balance FROM accounts WHERE id = $1", p_id, 10, 5000) {{
        Ok(rows) => match pg_rows_int(rows, 0, 0) {{ Ok(90) => true, _ => false }},
        Err(_) => false,
    }};
    discard pg_close(pg2_back);
    ok
}}

pub fn main() with Foreign[Crypto], Net, Suspend, Clock {{
    let pg = match pg_open_tcp("127.0.0.1", {port}, 5000) {{
        Ok(c) => c, Err(_) => {{ print("open_fail"); return {{}}; }}
    }};
    let ssl_declined = match pg_ssl_request(pg, 5000) {{ Ok(v) => !v, Err(_) => false }};
    let authed = pg_startup_plain(pg, "caiman", "caiman_test", classify("caiman_secret_pw"), 5000) is Ok(_);

    // 1. Stale epoch rejected with Fenced, balance untouched
    var p1 = pg_params_new(); discard pg_params_push_int(p1, 10); discard pg_params_push_int(p1, 1);
    let r_stale = pg_fenced_tx(pg, "acct:1", 0, "idem-stale", "UPDATE accounts SET balance = balance - $1 WHERE id = $2 RETURNING balance", p1, 5000);
    let ok_stale = match r_stale {{ Err(PgError::Fenced) => true, _ => false }};

    // 2. Valid epoch=2, idem-1 commits and returns "90"
    let r_ok = pg_fenced_tx(pg, "acct:1", 2, "idem-1", "UPDATE accounts SET balance = balance - $1 WHERE id = $2 RETURNING balance", p1, 5000);
    let ok_commit = match r_ok {{ Ok(b) => bytes_eq_str(b, "90"), Err(_) => false }};

    // 3. Replay with idem-1 returns stored "90" and leaves balance=90
    let r_rep = pg_fenced_tx(pg, "acct:1", 2, "idem-1", "UPDATE accounts SET balance = balance - $1 WHERE id = $2 RETURNING balance", p1, 5000);
    let ok_replay = match r_rep {{ Ok(b) => bytes_eq_str(b, "90"), Err(_) => false }};

    var p_id = pg_params_new(); discard pg_params_push_int(p_id, 1);
    let q_bal = pg_query_params(pg, "SELECT balance FROM accounts WHERE id = $1", p_id, 10, 5000);
    let ok_bal = match q_bal {{ Ok(rows) => pg_rows_count(rows) == 1 && (match pg_rows_int(rows, 0, 0) {{ Ok(90) => true, _ => false }}), Err(_) => false }};

    // 4. PgTx explicit rollback leaves balance=90
    let ok_rb = check_pg_tx_rollback({port}, p_id);

    // 5. Duplicate PK constraint (23505) + audited pg_error_text_into reveal
    var p_dup = pg_params_new(); discard pg_params_push_int(p_dup, 1); discard pg_params_push_int(p_dup, 0); discard pg_params_push_int(p_dup, 1);
    let r_dup = pg_exec_params(pg, "INSERT INTO accounts (id, balance, fencing_epoch) VALUES ($1, $2, $3)", p_dup, 5000);
    let ok_dup = match r_dup {{ Err(PgError::Constraint(23505)) => true, _ => false }};
    let audit = channel(1, Block);
    var err_buf = bytes_with_cap(128);
    let rev = pg_error_text_into(pg, audit, 1, 1, 1, err_buf);
    let ok_audit = (rev is Ok(_)) && bytes_len(err_buf) > 0 && (try_recv(audit) is Some(_));

    discard pg_close(pg);
    print(ssl_declined, authed, ok_stale, ok_commit, ok_replay, ok_bal, ok_rb, ok_dup, ok_audit);
}}
"#
    );
    write_app(&dir, &main_cm);
    run_both_builds(&dir, "true true true true true true true true true\n");
}

#[test]
fn loopback_auth_rejects_skipped_sasl_final_and_replay_commit_fail_rolls_back() {
    let port_auth = free_ports(1)[0];
    let port_clear = free_ports(1)[0];
    let port_rb = free_ports(1)[0];
    let dir = scratch("auth_and_replay_rb");
    let main_cm = format!(
        r#"
import std.io;
import std.data;
import std.classified;
import std.crypto.crypto;
import std.postgres.wire_v3;
import std.postgres.scram;
import std.postgres.postgres;
import std.postgres.fenced;

{helpers}

fn srv_skip_final(ln: Listener) with Net, Suspend {{
    match tcp_accept(ln) {{
        Ok(c) => {{
            let hdr = read_exact_plain(c, 4);
            if bytes_len(hdr) == 4 {{ discard read_exact_plain(c, bytes_get_be(hdr, 0, 4) - 4); }}
            var m1 = bytes_with_cap(32); var mechs = bytes_with_cap(32);
            io_w_text(mechs, "SCRAM-SHA-256"); bytes_push_be(mechs, 1, 0); bytes_push_be(mechs, 1, 0);
            w_auth_i32(m1, 10, mechs); write_all_plain(c, m1);

            let fh = read_exact_plain(c, 5);
            if bytes_len(fh) == 5 {{ discard read_exact_plain(c, bytes_get_be(fh, 1, 4) - 4); }}
            // Send R(11) then immediately R(0) without R(12)
            var sf = bytes_from_str("r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096");
            var m2 = bytes_with_cap(128); w_auth_i32(m2, 11, sf); write_all_plain(c, m2);
            let fh2 = read_exact_plain(c, 5);
            if bytes_len(fh2) == 5 {{ discard read_exact_plain(c, bytes_get_be(fh2, 1, 4) - 4); }}
            var m3 = bytes_with_cap(32); w_auth_i32(m3, 0, bytes_new(0)); w_ready(m3, 73);
            write_all_plain(c, m3);
            discard c.close();
        }},
        Err(_) => {{}},
    }}
    discard ln.close();
}}

fn srv_cleartext(ln: Listener) with Net, Suspend {{
    match tcp_accept(ln) {{
        Ok(c) => {{
            let hdr = read_exact_plain(c, 4);
            if bytes_len(hdr) == 4 {{ discard read_exact_plain(c, bytes_get_be(hdr, 0, 4) - 4); }}
            var m1 = bytes_with_cap(16); w_auth_i32(m1, 3, bytes_new(0)); write_all_plain(c, m1);
            discard c.close();
        }},
        Err(_) => {{}},
    }}
    discard ln.close();
}}

fn srv_replay_commit_fail(ln: Listener, saw_rb_ch: Channel[Int]) with Net, Suspend {{
    match tcp_accept(ln) {{
        Ok(c) => {{
            let hdr = read_exact_plain(c, 4);
            if bytes_len(hdr) == 4 {{ discard read_exact_plain(c, bytes_get_be(hdr, 0, 4) - 4); }}
            var r1 = bytes_with_cap(64);
            w_auth_i32(r1, 0, bytes_new(0)); w_backend_key(r1, 333, 444); w_ready(r1, 73);
            write_all_plain(c, r1);
            var last_sql = bytes_new(0);
            var saw_rb = 0;
            var running = true;
            while running {{
                let fh = read_exact_plain(c, 5);
                if bytes_len(fh) != 5 {{ running = false; continue; }}
                let tag = widen(bytes_get(fh, 0));
                let flen = bytes_get_be(fh, 1, 4);
                let body = if flen > 4 {{ read_exact_plain(c, flen - 4) }} else {{ bytes_new(0) }};
                if tag == 88 {{ running = false; }}
                else if tag == 80 {{
                    var z = 0; while z < bytes_len(body) && widen(bytes_get(body, z)) != 0 {{ z = z + 1; }} z = z + 1;
                    var z2 = z; while z2 < bytes_len(body) && widen(bytes_get(body, z2)) != 0 {{ z2 = z2 + 1; }}
                    bytes_clear(last_sql); bytes_push_copy(last_sql, body, z, z2 - z);
                }} else if tag == 83 {{
                    var out = bytes_with_cap(128);
                    if bd_find(last_sql, bytes_from_str("BEGIN"), 0) >= 0 {{ w_cmd_done(out, "BEGIN"); w_ready(out, 84); }}
                    else if bd_find(last_sql, bytes_from_str("UPDATE caiman_fence"), 0) >= 0 {{ w_cmd_done(out, "UPDATE 1"); w_ready(out, 84); }}
                    else if bd_find(last_sql, bytes_from_str("SELECT result"), 0) >= 0 {{
                        w_row_desc_1(out, "result"); w_data_row_1(out, bytes_from_str("prev_ok")); w_cmd_done(out, "SELECT 1"); w_ready(out, 84);
                    }} else if bd_find(last_sql, bytes_from_str("COMMIT"), 0) >= 0 {{
                        w_err(out, "40001", "serialization failure on commit"); w_ready(out, 69);
                    }} else if bd_find(last_sql, bytes_from_str("ROLLBACK"), 0) >= 0 {{
                        saw_rb = 1; w_cmd_done(out, "ROLLBACK"); w_ready(out, 73);
                    }}
                    write_all_plain(c, out);
                }}
            }}
            discard send(saw_rb_ch, saw_rb);
            discard c.close();
        }},
        Err(_) => {{ discard send(saw_rb_ch, 0); }},
    }}
    discard ln.close();
}}

pub fn main() with Foreign[Crypto], Net, Spawn, Suspend, Clock {{
    let ln1 = match tcp_listen_at("127.0.0.1", {port_auth}) {{ Ok(l) => l, Err(_) => {{ print("l1_fail"); return {{}}; }} }};
    let h1 = spawn srv_skip_final(ln1);
    let r_skip = pg_connect("127.0.0.1", {port_auth}, "user", "db", classify("pencil"), 5000);
    let ok_skip = match r_skip {{ Err(PgError::Auth) => true, Ok(c) => {{ discard pg_close(c); false }}, Err(_) => false }};
    h1.join();

    let ln2 = match tcp_listen_at("127.0.0.1", {port_clear}) {{ Ok(l) => l, Err(_) => {{ print("l2_fail"); return {{}}; }} }};
    let h2 = spawn srv_cleartext(ln2);
    let r_clr = pg_connect("127.0.0.1", {port_clear}, "user", "db", classify("pw"), 5000);
    let ok_clr = match r_clr {{ Err(PgError::Auth) => true, Ok(c) => {{ discard pg_close(c); false }}, Err(_) => false }};
    h2.join();

    let ln3 = match tcp_listen_at("127.0.0.1", {port_rb}) {{ Ok(l) => l, Err(_) => {{ print("l3_fail"); return {{}}; }} }};
    let rb_ch = channel(1, Block);
    let h3 = spawn srv_replay_commit_fail(ln3, rb_ch);
    var ok_rb_err = false;
    var ok_idle = false;
    match pg_connect("127.0.0.1", {port_rb}, "user", "db", classify("pw"), 5000) {{
        Ok(pg) => {{
            let rf = pg_fenced_tx(pg, "k", 1, "idem-1", "SELECT 1", pg_params_new(), 5000);
            ok_rb_err = match rf {{ Err(PgError::Serialization) => true, _ => false }};
            ok_idle = pg_tx_state(pg) == 73;
            discard pg_close(pg);
        }},
        Err(_) => {{}},
    }}
    let saw_rb = recv(rb_ch);
    h3.join();
    print(ok_skip, ok_clr, ok_rb_err, ok_idle, saw_rb == 1);
}}
"#,
        helpers = caiman_wire_helpers()
    );
    write_app(&dir, &main_cm);
    run_both_builds(&dir, "true true true true true\n");
}
