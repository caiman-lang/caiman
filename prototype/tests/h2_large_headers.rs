//! Wire tests for large response and request header lists in `std/httpsclient/`:
//! - `std/httpsclient/h1.cm`: `_hc_h1_collect_headers` must size its `vb_` list from the parsed head, so every HTTP/1.1
//!   response field past the old fixed 256-byte buffer reaches the caller intact (a silent drop is a lost header).
//! - `std/httpsclient/h2_wire.cm`: request lists of 512 B, 4 KiB and 16 KiB travel over HEADERS + CONTINUATION and are
//!   echoed back byte-equal; response header values up to 16 KiB and response lists up to the 65536 B ceiling arrive
//!   whole, and a response list or header block over 65536 B is refused with `Err(HttpsError::ProtocolError)` (never
//!   truncated) while the next request on a fresh client still succeeds.
//! Both programs run on the C engine at `-O2` and under ASan + UBSan with `ASAN_OPTIONS=detect_leaks=1`
//! (`tls_sessions_live() == 0` after close).

mod common;

use common::{free_ports, output_within, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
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
        .expect("repository root")
        .to_path_buf()
}

fn scratch() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| common::private_dir(&repo().join("scratch/h2_large_headers"), "run"))
        .clone()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn report(out: &Output) -> String {
    format!(
        "exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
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

fn skip_77(why: &str) -> ! {
    eprintln!("SKIP {why}");
    std::process::exit(77);
}

fn openssl_in(dir: &Path, args: &[&str]) {
    let out = Command::new("openssl")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|_| skip_77("openssl binary absent"));
    assert!(out.status.success(), "openssl {} failed: {:?}", args[0], out.status.code());
}

/// Fresh ECDSA P-256 loopback certificates in `dir`: `ca.pem` + `cert.pem`/`key.pem` (`SAN=DNS:localhost,IP:127.0.0.1`).
fn ensure_certs() -> PathBuf {
    static CERTS: OnceLock<PathBuf> = OnceLock::new();
    CERTS
        .get_or_init(|| {
            let dir = scratch().join("certs");
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("mkdir certs");
            let ec = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes"];

            fs::write(
                dir.join("leaf_ok.ext"),
                "subjectAltName=DNS:localhost,IP:127.0.0.1\nbasicConstraints=CA:FALSE\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n",
            )
            .unwrap();

            let mut a = vec!["req", "-x509"];
            a.extend(ec);
            a.extend([
                "-keyout", "ca.key", "-out", "ca.pem", "-days", "2", "-subj", "/CN=Test CA",
                "-addext", "basicConstraints=critical,CA:TRUE",
                "-addext", "keyUsage=critical,keyCertSign",
                "-addext", "subjectKeyIdentifier=hash",
                "-addext", "authorityKeyIdentifier=keyid:always",
            ]);
            openssl_in(&dir, &a);

            let mut r = vec!["req", "-new"];
            r.extend(ec);
            r.extend(["-keyout", "key.pem", "-out", "leaf.csr", "-subj", "/CN=localhost"]);
            openssl_in(&dir, &r);
            openssl_in(
                &dir,
                &[
                    "x509", "-req", "-in", "leaf.csr", "-CA", "ca.pem", "-CAkey", "ca.key",
                    "-CAcreateserial", "-out", "cert.pem", "-days", "2", "-extfile", "leaf_ok.ext",
                ],
            );
            dir
        })
        .clone()
}

fn run_c_prog_unlocked(
    name: &str,
    src: &str,
    sanitize: bool,
    args: &[&str],
    envs: &[(&str, &str)],
    timeout_secs: u64,
) -> Output {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let uid = format!("{}_{}", name, NEXT.fetch_add(1, Ordering::SeqCst));
    let cm = scratch().join(format!("{uid}.cm"));
    fs::write(&cm, src).expect("write .cm");

    let mut cmd = Command::new(BIN);
    cmd.arg("--run-c")
        .arg(&cm)
        .args(args)
        .current_dir(repo())
        .env("CAIMAN_LINT", "deny")
        .env("CAIMAN_CFLAGS", if sanitize { SAN_FLAGS } else { O2_FLAGS })
        .env_remove("SSL_CERT_FILE")
        .env_remove("SSL_CERT_DIR");
    if sanitize {
        cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = output_within(&mut cmd, scaled(timeout_secs), &format!("run-c {uid}"))
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.status.code(), Some(0), "{uid} failed:\n{}", report(&out));
    if sanitize {
        assert_clean_san(&out, &uid);
    }
    out
}

/// Builds a standalone Caiman server binary (with std/tls + std/h2) for the loopback header tests.
/// Modes: `h1_pad` (HTTP/1.1 response with 27 field lines, ~1.8 KiB of head) and `h2_echo` (ALPN h2, echoes the
/// request headers back over HEADERS + CONTINUATION and can emit an over-limit response list on demand).
fn build_server_bin() -> PathBuf {
    static SRV_BIN: OnceLock<PathBuf> = OnceLock::new();
    SRV_BIN
        .get_or_init(|| {
            let dir = scratch();
            let cm = dir.join("large_headers_srv.cm");
            let c = dir.join("large_headers_srv.c");
            let bin = dir.join("large_headers_srv");

            let srv_src = r#"
import std.data;
import std.io;
import std.http;
import std.tls.tls;
import std.h2.frame;
import std.h2.fsm;
import std.h2.hpack;

fn tls_write_all(c: borrow Conn, s: borrow TlsSession, b: borrow Bytes, dl: Int): Bool with Foreign[Tls], Net, Suspend, Clock {
    let n = bytes_len(b);
    var off = 0;
    while off < n {
        match tls_send(c, s, b, off, n - off, dl) {
            Ok(w) => { if w <= 0 { return false; } off = off + w; },
            Err(_) => { return false; },
        }
    }
    true
}

// HTTP/1.1: 27 response field lines (content-type, content-length, 24 x-pad-NN with a 56 B value, x-tail last).
fn serve_h1_pad(c: Conn, s: TlsSession) with Foreign[Tls], Net, Suspend, Clock {
    var st = http_new(0, 65536, 16384, 64, 1048576, 0);
    var rbuf = bytes_new(16384);
    var body = bytes_with_cap(256);
    var done = false;
    while !done {
        let ev = http_next(st);
        if ev == 0 {
            match tls_recv(c, s, rbuf, 5000) {
                Ok(n) => { discard http_feed(st, rbuf, 0, n); },
                Err(_) => { done = true; },
            }
        } else if ev == 4 {
            discard http_body_into(st, body);
        } else if ev == 5 {
            done = true;
        } else if ev < 0 {
            done = true;
        }
    }
    var resp = bytes_with_cap(8192);
    io_w_text(resp, "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\n");
    let pad = "0123456789" + "0123456789" + "0123456789" + "0123456789" + "0123456789" + "012345";
    var i = 0;
    while i < 24 {
        var nm = "x-pad-";
        if i < 10 { nm = nm + "0"; }
        nm = nm + int_str(i);
        io_w_text(resp, nm);
        io_w_text(resp, ": ");
        io_w_text(resp, pad);
        io_w_text(resp, "\r\n");
        i = i + 1;
    }
    io_w_text(resp, "x-tail: tail-marker\r\n\r\nok");
    discard tls_write_all(c, s, resp, 3000);
    discard tls_shutdown_send(c, s, 200);
    discard s.close();
    discard c.close();
}

// HTTP/1.1: one request, one answer. `/resp16k`, `/resp65000` and `/resp65537` send a single `x-big` response value of
// that many bytes, `/echo` sends the request's own `x-big` value back, anything else answers a plain 200. The request
// parser of this loopback server has the largest head budget `http_new` allows, so a 64 KiB request value is read whole.
fn serve_h1_val(c: Conn, s: TlsSession) with Foreign[Tls], Net, Suspend, Clock {
    var st = http_new(0, 131072, 65536, 64, 1048576, 0);
    var rbuf = bytes_new(16384);
    var body = bytes_with_cap(256);
    var done = false;
    while !done {
        let ev = http_next(st);
        if ev == 0 {
            match tls_recv(c, s, rbuf, 5000) {
                Ok(n) => { discard http_feed(st, rbuf, 0, n); },
                Err(_) => { done = true; },
            }
        } else if ev == 4 {
            discard http_body_into(st, body);
        } else if ev == 5 {
            done = true;
        } else if ev < 0 {
            done = true;
        }
    }
    var path = bytes_with_cap(64);
    http_target_into(st, path);
    var val = bytes_with_cap(1024);
    let got = http_header_get(st, bytes_from_str("x-big"), val);
    var resp = bytes_with_cap(1024 + bytes_len(val));
    io_w_text(resp, "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n");
    if bytes_eq_str(path, "/echo") {
        if got {
            io_w_text(resp, "x-big: ");
            io_w_bytes(resp, val);
            io_w_text(resp, "\r\n");
        }
    } else if bytes_eq_str(path, "/resp16k") || bytes_eq_str(path, "/resp65000") || bytes_eq_str(path, "/resp65537") {
        let want = if bytes_eq_str(path, "/resp16k") { 16384 } else if bytes_eq_str(path, "/resp65000") { 65000 } else { 65537 };
        var bigv = bytes_with_cap(want + 16);
        var mv = 0;
        while mv < want {
            bytes_push_copy(bigv, bytes_from_str("0123456789abcdef"), 0, 16);
            mv = mv + 16;
        }
        var bigv2 = bytes_with_cap(want + 16);
        bytes_push_copy(bigv2, bigv, 0, want);
        io_w_text(resp, "x-big: ");
        io_w_bytes(resp, bigv2);
        io_w_text(resp, "\r\n");
    }
    io_w_text(resp, "\r\nok");
    discard tls_write_all(c, s, resp, 8000);
    discard tls_shutdown_send(c, s, 200);
    discard s.close();
    discard c.close();
}

fn h2_consume(rx: var Bytes, n: Int) {
    let rem = bytes_len(rx) - n;
    if rem <= 0 { bytes_clear(rx); }
    else {
        var t = bytes_with_cap(rem);
        bytes_push_copy(t, rx, n, rem);
        bytes_clear(rx);
        bytes_push_copy(rx, t, 0, rem);
    }
}

fn h2_read_exact(c: borrow Conn, s: borrow TlsSession, rx: var Bytes, want: Int): Bool with Foreign[Tls], Net, Suspend, Clock {
    var tmp = bytes_new(16384);
    while bytes_len(rx) < want {
        match tls_recv(c, s, tmp, 5000) {
            Ok(n) => { bytes_push_copy(rx, tmp, 0, n); },
            Err(_) => { return false; },
        }
    }
    true
}

// Splits one HPACK block over HEADERS + CONTINUATION frames of at most `chunk_max` bytes.
fn h2_push_blk(wire: var Bytes, sid: Int, hblk: borrow Bytes, chunk_max: Int): Bool {
    let hlen = bytes_len(hblk);
    var off = 0;
    var first = true;
    while first || off < hlen {
        var chunk = hlen - off;
        if chunk > chunk_max { chunk = chunk_max; }
        let last = off + chunk >= hlen;
        let ftype = if first { H2_HEADERS } else { H2_CONTINUATION };
        let flags = if last { H2_FLAG_END_HEADERS } else { 0 };
        if !h2_frame_encode_header(wire, chunk, ftype, flags, sid) { return false; }
        if chunk > 0 { bytes_push_copy(wire, hblk, off, chunk); }
        off = off + chunk;
        first = false;
    }
    true
}

// Answers one request: always `:status` plus a digest of the received header list; `/echo` echoes every regular
// request header back, `/bigval` and `/bigval-under` answer one large value, `/overlimit` answers 12 x 1 KiB,
// `/list64k` answers a list just under the 65536 B HPACK list cap, `/overlist` one just over it, and `/overblock`
// a header block over 65536 B.
fn h2_respond(
    c: borrow Conn,
    s: borrow TlsSession,
    enc: var Bytes,
    dec: var Bytes,
    hblk: borrow Bytes,
    body: borrow Bytes,
    sid: Int
): Bool with Foreign[Tls], Net, Suspend, Clock {
    var pairs = vb_new(65536);
    if !(hpack_decode_block(dec, hblk, pairs) is Ok(_)) { return false; }
    var path = bytes_with_cap(64);
    var digest = 0;
    var total = 0;
    var npairs = 0;
    let np = vb_len(pairs);
    var i = 0;
    while i + 1 < np {
        let hk = vb_get(pairs, i);
        let hv = vb_get(pairs, i + 1);
        if bytes_eq_str(hk, ":path") {
            bytes_push_copy(path, hv, 0, bytes_len(hv));
        } else if widen(bytes_get(hk, 0)) != 58 {
            npairs = npairs + 1;
            total = total + bytes_len(hk) + bytes_len(hv);
            var a = 0;
            while a < bytes_len(hk) { digest = (digest * 31 + widen(bytes_get(hk, a))) & 1048575; a = a + 1; }
            var b = 0;
            while b < bytes_len(hv) { digest = (digest * 31 + widen(bytes_get(hv, b))) & 1048575; b = b + 1; }
        }
        i = i + 2;
    }
    var hn = vb_new(4096);
    var hv2 = vb_new(262144);
    discard vb_push(hn, bytes_from_str(":status"));
    discard vb_push(hv2, bytes_from_str("200"));
    discard vb_push(hn, bytes_from_str("x-recv-pairs"));
    discard vb_push(hv2, bytes_from_str(int_str(npairs)));
    discard vb_push(hn, bytes_from_str("x-recv-bytes"));
    discard vb_push(hv2, bytes_from_str(int_str(total)));
    discard vb_push(hn, bytes_from_str("x-recv-sum"));
    discard vb_push(hv2, bytes_from_str(int_str(digest)));
    if bytes_eq_str(path, "/echo") {
        var k = 0;
        while k + 1 < np {
            let hk = vb_get(pairs, k);
            let hvv = vb_get(pairs, k + 1);
            if widen(bytes_get(hk, 0)) != 58 {
                discard vb_push(hn, hk);
                discard vb_push(hv2, hvv);
            }
            k = k + 2;
        }
    } else if bytes_eq_str(path, "/bigval") || bytes_eq_str(path, "/bigval-under") {
        let want = if bytes_eq_str(path, "/bigval") { 16384 } else { 7600 };
        var big = bytes_with_cap(want + 16);
        var m = 0;
        while m < want {
            bytes_push_copy(big, bytes_from_str("0123456789abcdef"), 0, 16);
            m = m + 16;
        }
        var big2 = bytes_with_cap(want + 16);
        bytes_push_copy(big2, big, 0, want);
        discard vb_push(hn, bytes_from_str("x-big"));
        discard vb_push(hv2, big2);
    } else if bytes_eq_str(path, "/overlimit") {
        var k2 = 0;
        while k2 < 12 {
            var v = bytes_with_cap(1024);
            var m2 = 0;
            while m2 < 64 { bytes_push_copy(v, bytes_from_str("0123456789abcdef"), 0, 16); m2 = m2 + 1; }
            discard vb_push(hn, bytes_from_str("x-over-" + int_str(k2)));
            discard vb_push(hv2, v);
            k2 = k2 + 1;
        }
    } else if bytes_eq_str(path, "/list64k") || bytes_eq_str(path, "/overlist") {
        // 8 fields named x-fill-N: the HPACK list accounting is 8 * (8 + value + 32). 8100 B values stay just under
        // the 65536 B list cap, 8300 B values go just over it while the encoded block stays under the block cap.
        let vlen = if bytes_eq_str(path, "/list64k") { 8100 } else { 8300 };
        var f = 0;
        while f < 8 {
            var fv = bytes_with_cap(vlen + 16);
            var m3 = 0;
            while m3 + 16 <= vlen { bytes_push_copy(fv, bytes_from_str("0123456789abcdef"), 0, 16); m3 = m3 + 16; }
            if m3 < vlen { bytes_push_copy(fv, bytes_from_str("0123456789abcdef"), 0, vlen - m3); }
            discard vb_push(hn, bytes_from_str("x-fill-" + int_str(f)));
            discard vb_push(hv2, fv);
            f = f + 1;
        }
    } else if bytes_eq_str(path, "/overblock") {
        // 6 x 24000 B of pseudo-random printable bytes: the encoded block alone is over 65536 B, so the client must
        // refuse it while it assembles HEADERS + CONTINUATION.
        var f2 = 0;
        var seed = 12345;
        while f2 < 6 {
            var rv = bytes_with_cap(24016);
            var m4 = 0;
            while m4 < 24000 {
                seed = (seed * 1103515245 + 12345) & 2147483647;
                bytes_push_be(rv, 1, 33 + ((seed >> 8) % 94));
                m4 = m4 + 1;
            }
            discard vb_push(hn, bytes_from_str("x-rand-" + int_str(f2)));
            discard vb_push(hv2, rv);
            f2 = f2 + 1;
        }
    } else if bytes_eq_str(path, "/val65000") || bytes_eq_str(path, "/val65537") {
        // one single `x-big` value of 65000 B (inside every 64 KiB budget) or of 65537 B (past the 65536 B ceiling)
        let wantv = if bytes_eq_str(path, "/val65000") { 65000 } else { 65537 };
        var bigv = bytes_with_cap(wantv + 16);
        var mv = 0;
        while mv < wantv {
            bytes_push_copy(bigv, bytes_from_str("0123456789abcdef"), 0, 16);
            mv = mv + 16;
        }
        var bigv2 = bytes_with_cap(wantv + 16);
        bytes_push_copy(bigv2, bigv, 0, wantv);
        discard vb_push(hn, bytes_from_str("x-big"));
        discard vb_push(hv2, bigv2);
    } else if bytes_eq_str(path, "/echo-big") {
        // every regular request header echoed back, over 16 KiB frames
        var k3 = 0;
        while k3 + 1 < np {
            let hk = vb_get(pairs, k3);
            let hvv = vb_get(pairs, k3 + 1);
            if widen(bytes_get(hk, 0)) != 58 {
                discard vb_push(hn, hk);
                discard vb_push(hv2, hvv);
            }
            k3 = k3 + 2;
        }
    }
    var blk = bytes_with_cap(2048 + bytes_len(hv2));
    if !hpack_encode_headers(enc, hn, hv2, blk) { return false; }
    var out = bytes_with_cap(128 + bytes_len(blk) + bytes_len(body));
    var chunk = 256;
    if bytes_eq_str(path, "/list64k") || bytes_eq_str(path, "/overlist") || bytes_eq_str(path, "/overblock") { chunk = 16384; }
    if bytes_eq_str(path, "/val65000") || bytes_eq_str(path, "/val65537") || bytes_eq_str(path, "/echo-big") { chunk = 16384; }
    if !h2_push_blk(out, sid, blk, chunk) { return false; }
    discard h2_encode_frame(out, H2_DATA, H2_FLAG_END_STREAM, sid, body);
    tls_write_all(c, s, out, 5000)
}

fn serve_h2_echo(c: Conn, s: TlsSession) with Foreign[Tls], Net, Suspend, Clock {
    var rx = bytes_with_cap(4096);
    var alpn_buf = bytes_new(16);
    let alpn_n = tls_alpn_into(s, alpn_buf);
    if alpn_n != 2 || !bytes_eq_str(bd_sub(alpn_buf, 0, 2), "h2") {
        discard s.close(); discard c.close(); return {};
    }
    if !h2_read_exact(c, s, rx, 24) || !h2_preface_check(rx, 0) {
        discard s.close(); discard c.close(); return {};
    }
    h2_consume(rx, 24);
    var init = bytes_with_cap(64);
    discard h2_encode_frame(init, H2_SETTINGS, 0, 0, bytes_new(0));
    discard h2_encode_ping(init, false, bytes_from_str("CAIMANP2"));
    discard tls_write_all(c, s, init, 3000);

    var dec = hpack_table_new(4096, 65536);
    var enc = hpack_table_new(4096, 65536);
    var hblk = bytes_with_cap(4096);
    var body = bytes_with_cap(256);
    var cur_sid = 0;
    var in_cont = false;
    var end_seen = false;
    var responded = false;
    var running = true;
    while running {
        if !h2_read_exact(c, s, rx, 9) { break; }
        let hdr = match h2_frame_decode_header(rx, 0, H2_DEFAULT_MAX_FRAME_SIZE) {
            Ok(h) => h, Err(_) => { break; },
        };
        if !h2_read_exact(c, s, rx, 9 + hdr.length) { break; }
        var pay = bytes_with_cap(hdr.length + 1);
        if hdr.length > 0 { bytes_push_copy(pay, rx, 9, hdr.length); }
        h2_consume(rx, 9 + hdr.length);
        if hdr.frame_type == H2_SETTINGS && (hdr.flags & H2_FLAG_ACK) == 0 {
            var ack = bytes_with_cap(16);
            discard h2_encode_settings_ack(ack);
            discard tls_write_all(c, s, ack, 2000);
        } else if hdr.frame_type == H2_PING && (hdr.flags & H2_FLAG_ACK) == 0 {
            var pa = bytes_with_cap(24);
            discard h2_encode_ping(pa, true, pay);
            discard tls_write_all(c, s, pa, 2000);
        } else if hdr.frame_type == H2_GOAWAY {
            running = false;
        } else if hdr.frame_type == H2_HEADERS || hdr.frame_type == H2_CONTINUATION {
            if hdr.frame_type == H2_HEADERS {
                if in_cont { break; }
                cur_sid = hdr.stream_id;
                bytes_clear(hblk);
                bytes_clear(body);
                responded = false;
                end_seen = (hdr.flags & H2_FLAG_END_STREAM) != 0;
                in_cont = (hdr.flags & H2_FLAG_END_HEADERS) == 0;
            } else {
                if !in_cont { break; }
                if (hdr.flags & H2_FLAG_END_HEADERS) != 0 { in_cont = false; }
            }
            if hdr.length > 0 { bytes_push_copy(hblk, pay, 0, hdr.length); }
        } else if hdr.frame_type == H2_DATA && hdr.stream_id == cur_sid {
            if hdr.length > 0 { bytes_push_copy(body, pay, 0, hdr.length); }
            if (hdr.flags & H2_FLAG_END_STREAM) != 0 { end_seen = true; }
        }
        if running && !in_cont && end_seen && !responded {
            responded = true;
            if !h2_respond(c, s, enc, dec, hblk, body, cur_sid) { running = false; }
        }
    }
    discard tls_shutdown_send(c, s, 200);
    discard s.close();
    discard c.close();
}

fn handle_client(mode: Str, ctx: Int, c: Conn) with Foreign[Tls], Net, Suspend, Clock {
    match tls_session_new(ctx, "") {
        None => { discard c.close(); },
        Some(s) => match tls_accept(c, s, 4000) {
            Err(_) => { discard s.close(); discard c.close(); },
            Ok(_) => {
                if mode == "h2_echo" { serve_h2_echo(c, s); }
                else if mode == "h1_val" { serve_h1_val(c, s); }
                else { serve_h1_pad(c, s); }
            },
        },
    }
}

pub fn main() with Foreign[Tls], Net, Suspend, Clock, Spawn {
    let mode = arg(0);
    let port = match parse_int(arg(1)) { Ok(p) => p, Err(_) => { exit(1); 0 } };
    let cert = arg(2);
    let key = arg(3);
    let max_conns = match parse_int(arg(4)) { Ok(n) => n, Err(_) => { exit(1); 1 } };
    let ctx = match tls_ctx_server(cert, key) {
        Ok(id) => {
            if mode == "h2_echo" { discard tls_ctx_set_alpn_h2(id, true); }
            id
        },
        Err(_) => { exit(2); -1 },
    };
    let l = match tcp_listen(port) { Ok(lh) => lh, Err(_) => { exit(3); return {}; } };
    raw_line(bytes_from_str("READY"));
    var accepted = 0;
    while accepted < max_conns {
        net_deadline(120000);
        let ar = tcp_accept(l);
        net_deadline(0);
        match ar {
            Ok(c) => {
                accepted = accepted + 1;
                discard spawn handle_client(mode, ctx, c);
            },
            Err(_) => { break; },
        }
    }
    let t0 = monotonic_ms();
    while monotonic_ms() - t0 < 250 { yield(); }
    discard l.close();
}
"#;
            fs::write(&cm, srv_src).expect("write server .cm");
            let mut emit = Command::new(BIN);
            emit.arg("--emit-c")
                .arg(&cm)
                .arg("-o")
                .arg(&c)
                .current_dir(repo());
            let eo = output_within(&mut emit, scaled(60), "emit large_headers_srv").unwrap();
            assert!(eo.status.success(), "emit server failed:\n{}", report(&eo));

            let mut cc = Command::new("cc");
            cc.args(["-O2", "-ffp-contract=off", "-o"])
                .arg(&bin)
                .arg(&c)
                .arg(repo().join("std/tls/cm_tls.c"))
                .args(["-lssl", "-lcrypto", "-lm"]);
            let co = output_within(&mut cc, scaled(60), "cc large_headers_srv").unwrap();
            assert!(co.status.success(), "cc server failed:\n{}", report(&co));
            bin
        })
        .clone()
}

fn spawn_srv(mode: &str, port: u16, cert: &Path, key: &Path, max_conns: usize) -> Child {
    let bin = build_server_bin();
    let mut cmd = Command::new(bin);
    cmd.args([
        mode,
        &port.to_string(),
        &cert.to_string_lossy(),
        &key.to_string_lossy(),
        &max_conns.to_string(),
    ])
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = common::spawn_locked(&mut cmd).expect("spawn loopback server");
    use std::io::{BufRead, BufReader};
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let _ = reader.read_line(&mut line);
    if line.trim() != "READY" {
        let _ = child.kill();
        let out = child.wait_with_output().unwrap();
        panic!("server did not print READY (got `{line}`)\n{}", report(&out));
    }
    std::thread::spawn(move || {
        let mut sink = String::new();
        while reader.read_line(&mut sink).unwrap_or(0) > 0 {
            sink.clear();
        }
    });
    child
}

fn stop_srv(mut child: Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn t1_h1_response_headers_over_256_bytes_reach_the_caller_intact() {
    let certs = ensure_certs();
    let ca = certs.join("ca.pem");
    let cert = certs.join("cert.pem");
    let key = certs.join("key.pem");

    let ports = free_ports(1);
    let p_h1 = ports[0];

    let prog = r#"
import std.data;
import std.tls.tls;
import std.httpsclient.hc_types;
import std.httpsclient.client;

pub fn main() with Foreign[Dns], Foreign[Tls], Net, Suspend, Clock, Spawn {
    let ca = arg(0);
    let port = arg(1);
    let cl = match https_client_new(https_config_default(ca)) { Ok(c) => c, Err(_) => { exit(1); return {}; } };
    let r = match https_get(cl, "https://127.0.0.1:" + port + "/pad", 8000) {
        Ok(x) => x, Err(_) => { exit(2); return {}; },
    };
    print("h1_status", r.status, "h1_hdr_items", vb_len(r.headers));
    if r.status != 200 { exit(3); }
    let tail = match https_resp_header(r, "x-tail") { Some(s) => s, None => "" };
    print("h1_tail", tail);
    if tail != "tail-marker" { exit(4); }
    if vb_len(r.headers) != 54 { exit(5); }
    let pad = match https_resp_header(r, "x-pad-23") { Some(s) => s, None => "" };
    if len(pad) != 56 { exit(6); }
    let ctype = match https_resp_header(r, "content-type") { Some(s) => s, None => "" };
    if ctype != "text/plain" { exit(7); }
    https_client_close(cl);
    if tls_sessions_live() != 0 { exit(8); }
    print("h1_pad_ok", vb_len(r.headers), tls_sessions_live());
}
"#;

    let ca_s = ca.to_string_lossy().into_owned();
    let p_s = p_h1.to_string();

    for sanitize in [false, true] {
        let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
        let s_h1 = spawn_srv("h1_pad", p_h1, &cert, &key, 4);
        let out = run_c_prog_unlocked("t1_h1_pad", prog, sanitize, &[&ca_s, &p_s], &[], 90);
        stop_srv(s_h1);
        drop(_lock);

        let so = text(&out.stdout);
        assert!(so.contains("h1_pad_ok 54 0"), "{}", report(&out));
    }
}

#[test]
fn t2_h2_request_and_response_headers_round_trip_and_fail_closed() {
    let certs = ensure_certs();
    let ca = certs.join("ca.pem");
    let cert = certs.join("cert.pem");
    let key = certs.join("key.pem");

    let ports = free_ports(1);
    let p_h2 = ports[0];

    let prog = r#"
import std.data;
import std.tls.tls;
import std.httpsclient.hc_types;
import std.httpsclient.client;

fn mk_list(target: Int): Bytes {
    var out = vb_new(target + 4096);
    var acc = 0;
    var i = 0;
    while acc < target {
        let nm = "x-req-" + int_str(i);
        var val = "";
        var k = 0;
        while k < 16 { val = val + "0123456789abcdef"; k = k + 1; }
        discard vb_push(out, bytes_from_str(nm));
        discard vb_push(out, bytes_from_str(val));
        acc = acc + len(nm) + len(val);
        i = i + 1;
    }
    out
}

fn dup(b: borrow Bytes): Bytes {
    var out = bytes_with_cap(bytes_len(b));
    bytes_push_copy(out, b, 0, bytes_len(b));
    out
}

fn count_list(l: borrow Bytes): Int {
    vb_len(l) / 2
}

fn bytes_list(l: borrow Bytes): Int {
    let n = vb_len(l);
    var i = 0;
    var total = 0;
    while i + 1 < n {
        total = total + bytes_len(vb_get(l, i)) + bytes_len(vb_get(l, i + 1));
        i = i + 2;
    }
    total
}

fn digest_list(l: borrow Bytes): Int {
    let n = vb_len(l);
    var i = 0;
    var d = 0;
    while i + 1 < n {
        let k = vb_get(l, i);
        let v = vb_get(l, i + 1);
        var a = 0;
        while a < bytes_len(k) { d = (d * 31 + widen(bytes_get(k, a))) & 1048575; a = a + 1; }
        var b = 0;
        while b < bytes_len(v) { d = (d * 31 + widen(bytes_get(v, b))) & 1048575; b = b + 1; }
        i = i + 2;
    }
    d
}

fn expect_echo(r: borrow HttpsResponse, sent: borrow Bytes): Bool {
    let n = vb_len(sent);
    var i = 0;
    while i + 1 < n {
        let nm = match str_from_bytes(vb_get(sent, i)) { Ok(s) => s, Err(_) => { return false; } };
        let want = match str_from_bytes(vb_get(sent, i + 1)) { Ok(s) => s, Err(_) => { return false; } };
        match https_resp_header(r, nm) {
            Some(got) => { if got != want { return false; } },
            None => { return false; },
        }
        i = i + 2;
    }
    true
}

pub fn main() with Foreign[Dns], Foreign[Tls], Net, Suspend, Clock, Spawn {
    let ca = arg(0);
    let port = arg(1);
    let base = "https://127.0.0.1:" + port;
    let cl = match https_client_new(HttpsConfig {
        ca_path: ca,
        max_per_host: 4,
        idle_ttl_ms: 60000,
        max_body_bytes: 1048576,
        follow_redirects: false,
        proto: HttpsProto::H2,
    }) { Ok(c) => c, Err(_) => { exit(1); return {}; } };
    let dl = https_split_deadline(8000);

    // 1) 512 B request list: echoed back byte-equal
    let l512 = mk_list(512);
    let r1 = match https_send(cl, https_req_with_body("POST", base + "/echo", dup(l512), bytes_from_str("p512")), dl) {
        Ok(r) => r, Err(_) => { exit(2); return {}; },
    };
    print("h2_req_512", r1.status, vb_len(r1.headers));
    if r1.status != 200 || !expect_echo(r1, l512) { exit(3); }
    print("h2_req_512 ok");

    // 2) 4 KiB request list: echoed back byte-equal over HEADERS + CONTINUATION
    let l4k = mk_list(4096);
    let r2 = match https_send(cl, https_req_with_body("POST", base + "/echo", dup(l4k), bytes_from_str("p4k")), dl) {
        Ok(r) => r, Err(_) => { exit(4); return {}; },
    };
    print("h2_req_4k", r2.status, vb_len(r2.headers));
    if r2.status != 200 || !expect_echo(r2, l4k) { exit(5); }
    print("h2_req_4k ok");

    // 3) 16 KiB request list: the peer must receive it byte-equal (pair count, byte total and digest)
    let l16k = mk_list(16384);
    let r3 = match https_send(cl, https_req_with_body("POST", base + "/digest", dup(l16k), bytes_from_str("p16k")), dl) {
        Ok(r) => r, Err(_) => { exit(6); return {}; },
    };
    let got_pairs = match https_resp_header(r3, "x-recv-pairs") { Some(s) => s, None => "" };
    let got_bytes = match https_resp_header(r3, "x-recv-bytes") { Some(s) => s, None => "" };
    let got_sum = match https_resp_header(r3, "x-recv-sum") { Some(s) => s, None => "" };
    print("h2_req_16k_peer", got_pairs, got_bytes, got_sum);
    if got_pairs != int_str(count_list(l16k)) { exit(7); }
    if got_bytes != int_str(bytes_list(l16k)) { exit(8); }
    if got_sum != int_str(digest_list(l16k)) { exit(9); }
    print("h2_req_16k_peer_digest ok");

    // 4) the same 16 KiB list echoed back is under the 65536 B response list ceiling: it arrives whole
    let r4 = match https_send(cl, https_req_with_body("POST", base + "/echo", dup(l16k), bytes_from_str("p16e")), dl) {
        Ok(r) => r, Err(_) => { exit(10); return {}; },
    };
    if r4.status != 200 || !expect_echo(r4, l16k) { exit(11); }
    print("h2_resp_16k_echo_delivered", vb_len(r4.headers));

    // 5) 12 x 1 KiB response fields without any echo arrive whole too
    let r5 = match https_send(cl, https_req_with_body("POST", base + "/overlimit", vb_new(16), bytes_from_str("p")), dl) {
        Ok(r) => r, Err(_) => { exit(12); return {}; },
    };
    if r5.status != 200 || vb_len(r5.headers) != 30 { exit(13); }
    let ov = match https_resp_header(r5, "x-over-11") { Some(s) => s, None => "" };
    if len(ov) != 1024 { exit(20); }
    print("h2_resp_12x1k_delivered", vb_len(r5.headers));

    // 6) one 16 KiB response value arrives byte-equal, and the 7600 B control still arrives
    let r6 = match https_send(cl, https_req_with_body("POST", base + "/bigval", vb_new(16), bytes_from_str("p")), dl) {
        Ok(r) => r, Err(_) => { exit(21); return {}; },
    };
    let big16 = match https_resp_header(r6, "x-big") { Some(s) => s, None => "" };
    if len(big16) != 16384 { exit(22); }
    print("h2_resp_bigval_16k_delivered", len(big16));
    let r7 = match https_send(cl, https_req_with_body("POST", base + "/bigval-under", vb_new(16), bytes_from_str("p")), dl) {
        Ok(r) => r, Err(_) => { exit(14); return {}; },
    };
    let big = match https_resp_header(r7, "x-big") { Some(s) => s, None => "" };
    if len(big) != 7600 { exit(15); }
    print("h2_resp_bigval_under ok", len(big));

    // 7) a fresh client still succeeds after the refusals
    let cl2 = match https_client_new(HttpsConfig {
        ca_path: ca,
        max_per_host: 4,
        idle_ttl_ms: 60000,
        max_body_bytes: 1048576,
        follow_redirects: false,
        proto: HttpsProto::H2,
    }) { Ok(c) => c, Err(_) => { exit(16); return {}; } };
    let r8 = match https_send(cl2, https_req_with_body("POST", base + "/echo", dup(l512), bytes_from_str("fresh")), dl) {
        Ok(r) => r, Err(_) => { exit(17); return {}; },
    };
    if r8.status != 200 || !expect_echo(r8, l512) { exit(18); }
    print("h2_fresh_client_ok");

    https_client_close(cl);
    https_client_close(cl2);
    if tls_sessions_live() != 0 { exit(19); }
    print("h2_live_zero", tls_sessions_live());
}
"#;

    let ca_s = ca.to_string_lossy().into_owned();
    let p_s = p_h2.to_string();

    for sanitize in [false, true] {
        let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
        let s_h2 = spawn_srv("h2_echo", p_h2, &cert, &key, 16);
        let out = run_c_prog_unlocked("t2_h2_headers", prog, sanitize, &[&ca_s, &p_s], &[], 180);
        stop_srv(s_h2);
        drop(_lock);

        let so = text(&out.stdout);
        assert!(so.contains("h2_req_512 ok"), "{}", report(&out));
        assert!(so.contains("h2_req_4k ok"), "{}", report(&out));
        assert!(so.contains("h2_req_16k_peer_digest ok"), "{}", report(&out));
        assert!(so.contains("h2_resp_16k_echo_delivered"), "{}", report(&out));
        assert!(so.contains("h2_resp_12x1k_delivered"), "{}", report(&out));
        assert!(so.contains("h2_resp_bigval_16k_delivered 16384"), "{}", report(&out));
        assert!(so.contains("h2_resp_bigval_under ok 7600"), "{}", report(&out));
        assert!(so.contains("h2_fresh_client_ok"), "{}", report(&out));
        assert!(so.contains("h2_live_zero 0"), "{}", report(&out));
    }
}

/// The response-side ceiling: a 16 KiB value and a list just under 65536 B arrive whole over HTTP/2, anything over
/// 65536 B (list or header block) is refused with `Err(HttpsError::ProtocolError)` and never handed back truncated.
#[test]
fn t3_h2_response_headers_16k_delivered_and_64k_refused() {
    let certs = ensure_certs();
    let ca = certs.join("ca.pem");
    let cert = certs.join("cert.pem");
    let key = certs.join("key.pem");

    let ports = free_ports(1);
    let p_h2 = ports[0];

    let prog = r#"
import std.data;
import std.tls.tls;
import std.httpsclient.hc_types;
import std.httpsclient.client;
import std.httpsclient.h2_wire;
import std.h2.hpack;

fn val_of(r: borrow HttpsResponse, name: Str): Bytes {
    match https_resp_header(r, name) {
        Some(s) => { return bytes_from_str(s); },
        None => {},
    }
    bytes_new(0)
}

// True when `b` is `want_len` bytes of the repeating 16-byte pattern the loopback server sends.
fn is_pat(b: borrow Bytes, want_len: Int): Bool {
    if bytes_len(b) != want_len { return false; }
    let p = bytes_from_str("0123456789abcdef");
    var i = 0;
    while i < want_len {
        if widen(bytes_get(b, i)) != widen(bytes_get(p, i % 16)) { return false; }
        i = i + 1;
    }
    true
}

pub fn main() with Foreign[Dns], Foreign[Tls], Net, Suspend, Clock, Spawn {
    let ca = arg(0);
    let port = arg(1);
    let base = "https://127.0.0.1:" + port;
    let cl = match https_client_new(HttpsConfig {
        ca_path: ca,
        max_per_host: 4,
        idle_ttl_ms: 60000,
        max_body_bytes: 1048576,
        follow_redirects: false,
        proto: HttpsProto::H2,
    }) { Ok(c) => c, Err(_) => { exit(1); return {}; } };
    let dl = https_split_deadline(20000);

    // (i) one 16384-byte response header value: delivered byte-equal, with the small fields around it
    let r1 = match https_send(cl, https_req_with_body("POST", base + "/bigval", vb_new(16), bytes_from_str("p")), dl) {
        Ok(r) => r,
        Err(HttpsError::ProtocolError) => { print("t3_16k_value_refused ProtocolError"); exit(2); return {}; },
        Err(_) => { print("t3_16k_value_other_error"); exit(2); return {}; },
    };
    if r1.status != 200 { exit(3); }
    let big = val_of(r1, "x-big");
    if !is_pat(big, 16384) { exit(4); }
    if vb_len(r1.headers) != 8 { exit(5); }
    let p1 = match https_resp_header(r1, "x-recv-pairs") { Some(s) => s, None => "" };
    let b1 = match https_resp_header(r1, "x-recv-bytes") { Some(s) => s, None => "" };
    let s1 = match https_resp_header(r1, "x-recv-sum") { Some(s) => s, None => "" };
    if p1 != "0" || b1 != "0" || s1 != "0" { exit(6); }
    print("t3_16k_value_delivered", bytes_len(big), vb_len(r1.headers));

    // (ii) a response list just under 65536 B (8 x 8100 B values): delivered whole
    let r2 = match https_send(cl, https_req_with_body("POST", base + "/list64k", vb_new(16), bytes_from_str("p")), dl) {
        Ok(r) => r,
        Err(HttpsError::ProtocolError) => { print("t3_list_under_64k_refused ProtocolError"); exit(10); return {}; },
        Err(_) => { print("t3_list_under_64k_other_error"); exit(10); return {}; },
    };
    if r2.status != 200 { exit(11); }
    if vb_len(r2.headers) != 22 { exit(12); }
    var f = 0;
    while f < 8 {
        if !is_pat(val_of(r2, "x-fill-" + int_str(f)), 8100) { exit(13); }
        f = f + 1;
    }
    print("t3_list_under_64k_delivered", vb_len(r2.headers));

    // (iii-a) a response list over 65536 B (8 x 8300 B values, encoded block still under the block cap): refused
    match https_send(cl, https_req_with_body("POST", base + "/overlist", vb_new(16), bytes_from_str("p")), dl) {
        Err(HttpsError::ProtocolError) => { print("t3_over_list_refused ProtocolError"); },
        Ok(_) => { exit(20); },
        Err(_) => { exit(21); },
    }

    // (iii-b) a response header block over 65536 B: refused while HEADERS + CONTINUATION are assembled
    match https_send(cl, https_req_with_body("POST", base + "/overblock", vb_new(16), bytes_from_str("p")), dl) {
        Err(HttpsError::ProtocolError) => { print("t3_over_block_refused ProtocolError"); },
        Ok(_) => { exit(22); },
        Err(_) => { exit(23); },
    }

    // (iii-c) the decoder itself: an over-limit list is refused and the caller's list stays empty, never truncated
    var dec = hpack_table_new(4096, 65536);
    var enc = hpack_table_new(4096, 65536);
    var hn = vb_new(4096);
    var hv = vb_new(262144);
    discard vb_push(hn, bytes_from_str(":status"));
    discard vb_push(hv, bytes_from_str("200"));
    var k = 0;
    while k < 8 {
        var v = bytes_with_cap(8316);
        var m = 0;
        while m + 16 <= 8300 { bytes_push_copy(v, bytes_from_str("0123456789abcdef"), 0, 16); m = m + 16; }
        if m < 8300 { bytes_push_copy(v, bytes_from_str("0123456789abcdef"), 0, 8300 - m); }
        discard vb_push(hn, bytes_from_str("x-fill-" + int_str(k)));
        discard vb_push(hv, v);
        k = k + 1;
    }
    var blk = bytes_with_cap(2048 + bytes_len(hv));
    if !hpack_encode_headers(enc, hn, hv, blk) { exit(30); }
    var out = vb_new(4096);
    match hc_h2_decode_resp_headers(dec, blk, out) {
        Ok(_) => { exit(31); },
        Err(HttpsError::ProtocolError) => { print("t3_decode_over_limit_refused ProtocolError"); },
        Err(_) => { exit(32); },
    }
    if vb_len(out) != 0 { exit(33); }
    print("t3_decode_over_limit_out_empty", vb_len(out));

    // (iii-d) the next request on a fresh client still succeeds
    let cl2 = match https_client_new(HttpsConfig {
        ca_path: ca,
        max_per_host: 4,
        idle_ttl_ms: 60000,
        max_body_bytes: 1048576,
        follow_redirects: false,
        proto: HttpsProto::H2,
    }) { Ok(c) => c, Err(_) => { exit(40); return {}; } };
    let r5 = match https_send(cl2, https_req_with_body("POST", base + "/bigval-under", vb_new(16), bytes_from_str("p")), dl) {
        Ok(r) => r, Err(_) => { exit(41); return {}; },
    };
    let ub = val_of(r5, "x-big");
    if r5.status != 200 || !is_pat(ub, 7600) { exit(42); }
    print("t3_fresh_client_ok", bytes_len(ub));

    // (iv) no live TLS session is left behind
    https_client_close(cl);
    https_client_close(cl2);
    if tls_sessions_live() != 0 { exit(50); }
    print("t3_live_zero", tls_sessions_live());
}
"#;

    let ca_s = ca.to_string_lossy().into_owned();
    let p_s = p_h2.to_string();

    for sanitize in [false, true] {
        let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
        let s_h2 = spawn_srv("h2_echo", p_h2, &cert, &key, 16);
        let out = run_c_prog_unlocked("t3_h2_ceiling", prog, sanitize, &[&ca_s, &p_s], &[], 240);
        stop_srv(s_h2);
        drop(_lock);

        let so = text(&out.stdout);
        assert!(so.contains("t3_16k_value_delivered 16384 8"), "{}", report(&out));
        assert!(so.contains("t3_list_under_64k_delivered 22"), "{}", report(&out));
        assert!(so.contains("t3_over_list_refused ProtocolError"), "{}", report(&out));
        assert!(so.contains("t3_over_block_refused ProtocolError"), "{}", report(&out));
        assert!(so.contains("t3_decode_over_limit_refused ProtocolError"), "{}", report(&out));
        assert!(so.contains("t3_decode_over_limit_out_empty 0"), "{}", report(&out));
        assert!(so.contains("t3_fresh_client_ok 7600"), "{}", report(&out));
        assert!(so.contains("t3_live_zero 0"), "{}", report(&out));
    }
}

/// One single header value on all four paths: a 16384-byte value arrives byte-equal as an HTTP/1.1 response value, as an
/// HTTP/1.1 request value (echoed back by the loopback server), as an HTTP/2 request value (echoed) and as an HTTP/2
/// response value; the largest value every 64 KiB budget allows (65000 B) travels the same four paths; and a value above
/// the 65536-byte ceiling is refused with `Err(HttpsError::ProtocolError)` in both directions, with the output list left
/// empty, while the next request on a fresh client still succeeds and no TLS session is left behind.
#[test]
fn t4_single_header_value_16k_on_every_path_and_64k_ceiling() {
    let certs = ensure_certs();
    let ca = certs.join("ca.pem");
    let cert = certs.join("cert.pem");
    let key = certs.join("key.pem");

    let ports = free_ports(2);
    let p_h1 = ports[0];
    let p_h2 = ports[1];

    let prog_h1 = r#"
import std.data;
import std.tls.tls;
import std.httpsclient.hc_types;
import std.httpsclient.client;

fn mk_val(n: Int): Bytes {
    var v = bytes_with_cap(n + 16);
    var m = 0;
    while m < n {
        bytes_push_copy(v, bytes_from_str("0123456789abcdef"), 0, 16);
        m = m + 16;
    }
    var out = bytes_with_cap(n + 16);
    bytes_push_copy(out, v, 0, n);
    out
}

fn one_hdr(name: Str, val: borrow Bytes): Bytes {
    var out = vb_new(16 + bytes_len(val));
    discard vb_push(out, bytes_from_str(name));
    discard vb_push(out, val);
    out
}

fn val_of(r: borrow HttpsResponse, name: Str): Bytes {
    match https_resp_header(r, name) {
        Some(s) => { return bytes_from_str(s); },
        None => {},
    }
    bytes_new(0)
}

fn is_pat(b: borrow Bytes, want_len: Int): Bool {
    if bytes_len(b) != want_len { return false; }
    let p = bytes_from_str("0123456789abcdef");
    var i = 0;
    while i < want_len {
        if widen(bytes_get(b, i)) != widen(bytes_get(p, i % 16)) { return false; }
        i = i + 1;
    }
    true
}

pub fn main() with Foreign[Dns], Foreign[Tls], Net, Suspend, Clock, Spawn {
    let ca = arg(0);
    let port = arg(1);
    let base = "https://127.0.0.1:" + port;
    let cl = match https_client_new(HttpsConfig {
        ca_path: ca,
        max_per_host: 4,
        idle_ttl_ms: 60000,
        max_body_bytes: 1048576,
        follow_redirects: false,
        proto: HttpsProto::Http11,
    }) { Ok(c) => c, Err(_) => { exit(1); return {}; } };
    let dl = https_split_deadline(20000);

    // (1) response: one 16384-byte value arrives whole
    let r1 = match https_send(cl, https_req_with_body("POST", base + "/resp16k", vb_new(16), bytes_from_str("p")), dl) {
        Ok(r) => r,
        Err(HttpsError::ProtocolError) => { print("t4_h1_resp_16k_refused ProtocolError"); exit(2); return {}; },
        Err(_) => { print("t4_h1_resp_16k_other_error"); exit(2); return {}; },
    };
    let v1 = val_of(r1, "x-big");
    if r1.status != 200 || !is_pat(v1, 16384) { exit(3); }
    print("t4_h1_resp_16k_delivered", bytes_len(v1));

    // (2) request: one 16384-byte value sent by the client, echoed back byte-equal
    let s16 = mk_val(16384);
    let h16 = one_hdr("x-big", s16);
    let r2 = match https_send(cl, https_req_with_body("POST", base + "/echo", h16, bytes_from_str("p")), dl) {
        Ok(r) => r,
        Err(HttpsError::ProtocolError) => { print("t4_h1_req_16k_refused ProtocolError"); exit(4); return {}; },
        Err(_) => { print("t4_h1_req_16k_other_error"); exit(4); return {}; },
    };
    let v2 = val_of(r2, "x-big");
    if r2.status != 200 || !is_pat(v2, 16384) { exit(5); }
    print("t4_h1_req_16k_echoed", bytes_len(v2));

    // (3) response: the largest value the 64 KiB head budget of the client allows (65000 B)
    let r3 = match https_send(cl, https_req_with_body("POST", base + "/resp65000", vb_new(16), bytes_from_str("p")), dl) {
        Ok(r) => r,
        Err(HttpsError::ProtocolError) => { print("t4_h1_resp_65000_refused ProtocolError"); exit(6); return {}; },
        Err(_) => { print("t4_h1_resp_65000_other_error"); exit(6); return {}; },
    };
    let v3 = val_of(r3, "x-big");
    if r3.status != 200 || !is_pat(v3, 65000) { exit(7); }
    print("t4_h1_resp_65000_delivered", bytes_len(v3));

    // (4) request: 65000 B sent by the client and echoed back byte-equal
    let s65 = mk_val(65000);
    let h65 = one_hdr("x-big", s65);
    let r4 = match https_send(cl, https_req_with_body("POST", base + "/echo", h65, bytes_from_str("p")), dl) {
        Ok(r) => r,
        Err(HttpsError::ProtocolError) => { print("t4_h1_req_65000_refused ProtocolError"); exit(8); return {}; },
        Err(_) => { print("t4_h1_req_65000_other_error"); exit(8); return {}; },
    };
    let v4 = val_of(r4, "x-big");
    if r4.status != 200 || !is_pat(v4, 65000) { exit(9); }
    print("t4_h1_req_65000_echoed", bytes_len(v4));

    // (5) a response value above the 65536-byte ceiling: refused, never handed back truncated
    match https_send(cl, https_req_with_body("POST", base + "/resp65537", vb_new(16), bytes_from_str("p")), dl) {
        Err(HttpsError::ProtocolError) => { print("t4_h1_resp_over_ceiling_refused ProtocolError"); },
        Ok(_) => { exit(10); },
        Err(_) => { exit(11); },
    }

    // (6) a request value above the ceiling: refused before a byte is written
    let s66 = mk_val(65537);
    let h66 = one_hdr("x-big", s66);
    match https_send(cl, https_req_with_body("POST", base + "/echo", h66, bytes_from_str("p")), dl) {
        Err(HttpsError::ProtocolError) => { print("t4_h1_req_over_ceiling_refused ProtocolError"); },
        Ok(_) => { exit(12); },
        Err(_) => { exit(13); },
    }

    // (7) the next request on a fresh client still succeeds
    let cl2 = match https_client_new(HttpsConfig {
        ca_path: ca,
        max_per_host: 4,
        idle_ttl_ms: 60000,
        max_body_bytes: 1048576,
        follow_redirects: false,
        proto: HttpsProto::Http11,
    }) { Ok(c) => c, Err(_) => { exit(14); return {}; } };
    let s512 = mk_val(512);
    let h512 = one_hdr("x-big", s512);
    let r5 = match https_send(cl2, https_req_with_body("POST", base + "/echo", h512, bytes_from_str("p")), dl) {
        Ok(r) => r, Err(_) => { exit(15); return {}; },
    };
    let v5 = val_of(r5, "x-big");
    if r5.status != 200 || !is_pat(v5, 512) { exit(16); }
    print("t4_h1_fresh_client_ok", bytes_len(v5));

    // (8) no live TLS session is left behind
    https_client_close(cl);
    https_client_close(cl2);
    if tls_sessions_live() != 0 { exit(17); }
    print("t4_h1_live_zero", tls_sessions_live());
}
"#;

    let prog_h2 = r#"
import std.data;
import std.tls.tls;
import std.httpsclient.hc_types;
import std.httpsclient.client;
import std.httpsclient.h2_wire;
import std.h2.hpack;

fn mk_val(n: Int): Bytes {
    var v = bytes_with_cap(n + 16);
    var m = 0;
    while m < n {
        bytes_push_copy(v, bytes_from_str("0123456789abcdef"), 0, 16);
        m = m + 16;
    }
    var out = bytes_with_cap(n + 16);
    bytes_push_copy(out, v, 0, n);
    out
}

fn one_hdr(name: Str, val: borrow Bytes): Bytes {
    var out = vb_new(16 + bytes_len(val));
    discard vb_push(out, bytes_from_str(name));
    discard vb_push(out, val);
    out
}

fn val_of(r: borrow HttpsResponse, name: Str): Bytes {
    match https_resp_header(r, name) {
        Some(s) => { return bytes_from_str(s); },
        None => {},
    }
    bytes_new(0)
}

fn is_pat(b: borrow Bytes, want_len: Int): Bool {
    if bytes_len(b) != want_len { return false; }
    let p = bytes_from_str("0123456789abcdef");
    var i = 0;
    while i < want_len {
        if widen(bytes_get(b, i)) != widen(bytes_get(p, i % 16)) { return false; }
        i = i + 1;
    }
    true
}

pub fn main() with Foreign[Dns], Foreign[Tls], Net, Suspend, Clock, Spawn {
    let ca = arg(0);
    let port = arg(1);
    let base = "https://127.0.0.1:" + port;
    let cl = match https_client_new(HttpsConfig {
        ca_path: ca,
        max_per_host: 4,
        idle_ttl_ms: 60000,
        max_body_bytes: 1048576,
        follow_redirects: false,
        proto: HttpsProto::H2,
    }) { Ok(c) => c, Err(_) => { exit(1); return {}; } };
    let dl = https_split_deadline(20000);

    // (1) response: one 16384-byte value arrives whole
    let r1 = match https_send(cl, https_req_with_body("POST", base + "/bigval", vb_new(16), bytes_from_str("p")), dl) {
        Ok(r) => r,
        Err(HttpsError::ProtocolError) => { print("t4_h2_resp_16k_refused ProtocolError"); exit(2); return {}; },
        Err(_) => { print("t4_h2_resp_16k_other_error"); exit(2); return {}; },
    };
    let v1 = val_of(r1, "x-big");
    if r1.status != 200 || !is_pat(v1, 16384) { exit(3); }
    print("t4_h2_resp_16k_delivered", bytes_len(v1));

    // (2) request: one 16384-byte value sent by the client, echoed back byte-equal
    let s16 = mk_val(16384);
    let h16 = one_hdr("x-big", s16);
    let r2 = match https_send(cl, https_req_with_body("POST", base + "/echo", h16, bytes_from_str("p")), dl) {
        Ok(r) => r,
        Err(HttpsError::ProtocolError) => { print("t4_h2_req_16k_refused ProtocolError"); exit(4); return {}; },
        Err(_) => { print("t4_h2_req_16k_other_error"); exit(4); return {}; },
    };
    let v2 = val_of(r2, "x-big");
    if r2.status != 200 || !is_pat(v2, 16384) { exit(5); }
    print("t4_h2_req_16k_echoed", bytes_len(v2));

    // (3) response: the largest value the 64 KiB HPACK list budget allows (65000 B)
    let r3 = match https_send(cl, https_req_with_body("POST", base + "/val65000", vb_new(16), bytes_from_str("p")), dl) {
        Ok(r) => r,
        Err(HttpsError::ProtocolError) => { print("t4_h2_resp_65000_refused ProtocolError"); exit(6); return {}; },
        Err(_) => { print("t4_h2_resp_65000_other_error"); exit(6); return {}; },
    };
    let v3 = val_of(r3, "x-big");
    if r3.status != 200 || !is_pat(v3, 65000) { exit(7); }
    print("t4_h2_resp_65000_delivered", bytes_len(v3));

    // (4) request: 65000 B sent by the client and echoed back byte-equal
    let s65 = mk_val(65000);
    let h65 = one_hdr("x-big", s65);
    let r4 = match https_send(cl, https_req_with_body("POST", base + "/echo-big", h65, bytes_from_str("p")), dl) {
        Ok(r) => r,
        Err(HttpsError::ProtocolError) => { print("t4_h2_req_65000_refused ProtocolError"); exit(8); return {}; },
        Err(_) => { print("t4_h2_req_65000_other_error"); exit(8); return {}; },
    };
    let v4 = val_of(r4, "x-big");
    if r4.status != 200 || !is_pat(v4, 65000) { exit(9); }
    print("t4_h2_req_65000_echoed", bytes_len(v4));

    // (5) a response value above the 65536-byte ceiling: refused, never handed back truncated
    match https_send(cl, https_req_with_body("POST", base + "/val65537", vb_new(16), bytes_from_str("p")), dl) {
        Err(HttpsError::ProtocolError) => { print("t4_h2_resp_over_ceiling_refused ProtocolError"); },
        Ok(_) => { exit(10); },
        Err(_) => { exit(11); },
    }

    // (6) a request value above the ceiling: refused before a byte is written
    let s66 = mk_val(65537);
    let h66 = one_hdr("x-big", s66);
    match https_send(cl, https_req_with_body("POST", base + "/echo", h66, bytes_from_str("p")), dl) {
        Err(HttpsError::ProtocolError) => { print("t4_h2_req_over_ceiling_refused ProtocolError"); },
        Ok(_) => { exit(12); },
        Err(_) => { exit(13); },
    }

    // (7) the decoder itself: an over-ceiling value is refused and the caller's list stays empty
    var dec = hpack_table_new(4096, 65536);
    var enc = hpack_table_new(4096, 65536);
    var hn = vb_new(4096);
    var hv = vb_new(262144);
    discard vb_push(hn, bytes_from_str(":status"));
    discard vb_push(hv, bytes_from_str("200"));
    let sdec = mk_val(65537);
    discard vb_push(hn, bytes_from_str("x-big"));
    discard vb_push(hv, sdec);
    var blk = bytes_with_cap(2048 + bytes_len(hv));
    if !hpack_encode_headers(enc, hn, hv, blk) { exit(20); }
    var out = vb_new(4096);
    match hc_h2_decode_resp_headers(dec, blk, out) {
        Ok(_) => { exit(21); },
        Err(HttpsError::ProtocolError) => { print("t4_h2_decode_over_ceiling_refused ProtocolError"); },
        Err(_) => { exit(22); },
    }
    if vb_len(out) != 0 { exit(23); }
    print("t4_h2_decode_over_ceiling_out_empty", vb_len(out));

    // (8) the next request on a fresh client still succeeds
    let cl2 = match https_client_new(HttpsConfig {
        ca_path: ca,
        max_per_host: 4,
        idle_ttl_ms: 60000,
        max_body_bytes: 1048576,
        follow_redirects: false,
        proto: HttpsProto::H2,
    }) { Ok(c) => c, Err(_) => { exit(24); return {}; } };
    let s512 = mk_val(512);
    let h512 = one_hdr("x-big", s512);
    let r5 = match https_send(cl2, https_req_with_body("POST", base + "/echo", h512, bytes_from_str("p")), dl) {
        Ok(r) => r, Err(_) => { exit(25); return {}; },
    };
    let v5 = val_of(r5, "x-big");
    if r5.status != 200 || !is_pat(v5, 512) { exit(26); }
    print("t4_h2_fresh_client_ok", bytes_len(v5));

    // (9) no live TLS session is left behind
    https_client_close(cl);
    https_client_close(cl2);
    if tls_sessions_live() != 0 { exit(27); }
    print("t4_h2_live_zero", tls_sessions_live());
}
"#;

    let ca_s = ca.to_string_lossy().into_owned();
    let p1_s = p_h1.to_string();
    let p2_s = p_h2.to_string();

    for sanitize in [false, true] {
        let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
        let s_h1 = spawn_srv("h1_val", p_h1, &cert, &key, 12);
        let out1 = run_c_prog_unlocked("t4_h1_value", prog_h1, sanitize, &[&ca_s, &p1_s], &[], 240);
        stop_srv(s_h1);
        let s_h2 = spawn_srv("h2_echo", p_h2, &cert, &key, 16);
        let out2 = run_c_prog_unlocked("t4_h2_value", prog_h2, sanitize, &[&ca_s, &p2_s], &[], 240);
        stop_srv(s_h2);
        drop(_lock);

        let so1 = text(&out1.stdout);
        assert!(so1.contains("t4_h1_resp_16k_delivered 16384"), "{}", report(&out1));
        assert!(so1.contains("t4_h1_req_16k_echoed 16384"), "{}", report(&out1));
        assert!(so1.contains("t4_h1_resp_65000_delivered 65000"), "{}", report(&out1));
        assert!(so1.contains("t4_h1_req_65000_echoed 65000"), "{}", report(&out1));
        assert!(so1.contains("t4_h1_resp_over_ceiling_refused ProtocolError"), "{}", report(&out1));
        assert!(so1.contains("t4_h1_req_over_ceiling_refused ProtocolError"), "{}", report(&out1));
        assert!(so1.contains("t4_h1_fresh_client_ok 512"), "{}", report(&out1));
        assert!(so1.contains("t4_h1_live_zero 0"), "{}", report(&out1));

        let so2 = text(&out2.stdout);
        assert!(so2.contains("t4_h2_resp_16k_delivered 16384"), "{}", report(&out2));
        assert!(so2.contains("t4_h2_req_16k_echoed 16384"), "{}", report(&out2));
        assert!(so2.contains("t4_h2_resp_65000_delivered 65000"), "{}", report(&out2));
        assert!(so2.contains("t4_h2_req_65000_echoed 65000"), "{}", report(&out2));
        assert!(so2.contains("t4_h2_resp_over_ceiling_refused ProtocolError"), "{}", report(&out2));
        assert!(so2.contains("t4_h2_req_over_ceiling_refused ProtocolError"), "{}", report(&out2));
        assert!(so2.contains("t4_h2_decode_over_ceiling_refused ProtocolError"), "{}", report(&out2));
        assert!(so2.contains("t4_h2_decode_over_ceiling_out_empty 0"), "{}", report(&out2));
        assert!(so2.contains("t4_h2_fresh_client_ok 512"), "{}", report(&out2));
        assert!(so2.contains("t4_h2_live_zero 0"), "{}", report(&out2));
    }
}

#[test]
fn t5_unit_tests_in_h1_and_h2_wire_run_on_both_engines() {
    let root = repo();
    for rel in ["std/httpsclient/h1.cm", "std/httpsclient/h2_wire.cm"] {
        let mut cmd = Command::new(BIN);
        cmd.current_dir(&root)
            .env("CAIMAN_LINT", "deny")
            .args(["test", "--engine", "both", rel]);
        let out = output_within(&mut cmd, scaled(180), rel).unwrap_or_else(|e| panic!("{e}"));
        assert!(
            out.status.success(),
            "unit tests failed in {rel}:\n{}",
            report(&out)
        );
    }
}
