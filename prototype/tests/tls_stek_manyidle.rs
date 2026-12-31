//! B-2417 (`TlsProfile::ManyIdle`, drained BIO shrink, OpenSSL heap accounting),
//! B-2424 (`opaque TlsStekRing`, stateless 1-RTT `psk_dhe_ke` resumption, no 0-RTT),
//! and B-2444 (`AUD-G01`, `AUD-CE07`, `AUD-G13`) integration and security tests.

mod common;

use common::{output_within, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_FLAGS: &str = "-O0 -g -fsanitize=undefined,address -fno-omit-frame-pointer";
const OPT_FLAGS: &str = "-O2";
const MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];

static RUN_C: Mutex<()> = Mutex::new(());

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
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

fn no_findings(out: &Output) {
    let err = text(&out.stderr);
    for marker in MARKERS {
        assert!(!err.contains(marker), "sanitized run reports `{marker}`\n{}", report(out));
    }
}

fn skip_77(why: &str) -> ! {
    eprintln!("SKIP {why}");
    std::process::exit(77);
}

fn command_exists() -> bool {
    Command::new("openssl")
        .arg("version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn fresh_dir(label: &str) -> PathBuf {
    let dir = repo().join("scratch").join("tls_stek_manyidle").join(label);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("cannot create {}: {e}", dir.display()));
    dir
}

fn openssl_in(dir: &Path, args: &[&str]) {
    let out = Command::new("openssl")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|_| skip_77("the openssl command is absent"));
    assert!(out.status.success(), "openssl {} failed with {:?}", args[0], out.status.code());
}

fn make_localhost_certs(dir: &Path) {
    let ec = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes"];
    std::fs::write(
        dir.join("leaf.ext"),
        "subjectAltName=DNS:localhost\nbasicConstraints=CA:FALSE\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n",
    )
    .expect("write leaf.ext");
    let mut ca = vec!["req", "-x509"];
    ca.extend(ec);
    ca.extend([
        "-keyout", "ca.key", "-out", "ca.pem", "-days", "2", "-subj", "/CN=Test CA",
        "-addext", "basicConstraints=critical,CA:TRUE",
        "-addext", "keyUsage=critical,keyCertSign",
        "-addext", "subjectKeyIdentifier=hash",
        "-addext", "authorityKeyIdentifier=keyid:always",
    ]);
    openssl_in(dir, &ca);
    let mut req = vec!["req", "-new"];
    req.extend(ec);
    req.extend(["-keyout", "key.pem", "-out", "leaf.csr", "-subj", "/CN=localhost"]);
    openssl_in(dir, &req);
    openssl_in(
        dir,
        &[
            "x509", "-req", "-in", "leaf.csr", "-CA", "ca.pem", "-CAkey", "ca.key",
            "-CAcreateserial", "-out", "cert.pem", "-days", "2", "-extfile", "leaf.ext",
        ],
    );
}

fn run_c_with_flags(dir: &Path, extra: &[&str], cflags: &str, san: bool, limit: Duration) -> Output {
    let _lock = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
    let mut cmd = Command::new(BIN);
    cmd.arg("--run-c").arg("main.cm").args(extra).current_dir(dir);
    cmd.env("CAIMAN_CFLAGS", cflags);
    if san {
        cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    }
    output_within(&mut cmd, limit, "caiman-proto --run-c main.cm").unwrap_or_else(|e| panic!("{e}"))
}

fn lines(out: &Output) -> Vec<String> {
    text(&out.stdout).lines().map(|l| l.to_string()).collect()
}

fn line_starting<'a>(ls: &'a [String], prefix: &str, out: &Output) -> &'a str {
    ls.iter()
        .find(|l| l.starts_with(prefix))
        .unwrap_or_else(|| panic!("missing line starting `{prefix}`\n{}", report(out)))
}

fn must_have(ls: &[String], want: &str, out: &Output) {
    assert!(ls.iter().any(|l| l == want), "missing line `{want}`\n{}", report(out));
}

fn all_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).expect("read dir").flatten() {
        let p = e.path();
        if p.is_dir() {
            all_files(&p, out);
        } else {
            out.push(p);
        }
    }
}

/// B-2417 + AUD-G13:
/// 1. 10,000 idle sessions (5,000 client+server pairs in `-O2`) measuring `tls_heap_bytes_live()` per idle session
///    for both `HighThroughput` and `ManyIdle` after bidirectional >4 KiB bursts.
/// 2. BIO shrink proof: after draining a 16 KiB burst on `ManyIdle`, `tls_heap_bytes_live()` drops back to the
///    pre-burst idle level (no pinned >4 KiB BIO buffers or 16-34 KiB record buffers).
/// 3. Streaming 16 KiB records on `HighThroughput`: steady-state `tls_heap_blocks_live()` has 0 extra buffer
///    allocations/reallocs across 200 records.
/// 4. `30,000 x 64 B` comparative throughput benchmark (`HighThroughput` vs `ManyIdle`).
/// 5. Sanitized ASan+UBSan+LSan pass confirming zero leaks and `tls_sessions_live() == 0`.
#[test]
fn b2417_manyidle_vs_highthroughput_idle_memory_and_bio_shrink() {
    if !command_exists() {
        skip_77("the openssl command is absent");
    }
    let dir = fresh_dir("b2417_manyidle");
    make_localhost_certs(&dir);
    std::fs::write(
        dir.join("caiman.toml"),
        "package = \"tls_manyidle\"\nlayer = 3\ndepends = [\"tls\"]\n",
    )
    .expect("write caiman.toml");

    let src = r#"import std.tls.tls;

fn ctx_id(r: Result[TlsError, Int]): Int {
    match r { Ok(id) => id, Err(_) => -1 }
}

fn move_all(from: borrow TlsSession, to: borrow TlsSession, buf: var Bytes): Int with Foreign[Tls] {
    var total = 0;
    var n = tls_mem_out(from, buf, 16384);
    while n > 0 {
        discard tls_mem_feed(to, buf, 0, n);
        total = total + n;
        n = tls_mem_out(from, buf, 16384);
    }
    total
}

fn do_handshake(c: borrow TlsSession, s: borrow TlsSession, buf: var Bytes): Bool with Foreign[Tls] {
    var cd = false;
    var sd = false;
    var round = 0;
    while round < 100 {
        if !cd {
            match tls_mem_handshake(c, false) {
                Ok(done) => { cd = done; },
                Err(_) => { return false; },
            }
        }
        if !sd {
            match tls_mem_handshake(s, false) {
                Ok(done) => { sd = done; },
                Err(_) => { return false; },
            }
        }
        let m1 = move_all(c, s, buf);
        let m2 = move_all(s, c, buf);
        if cd && sd && m1 == 0 && m2 == 0 {
            return true;
        }
        round = round + 1;
    }
    false
}

fn drain_recv(b: borrow TlsSession, out: var Bytes): Int with Foreign[Tls] {
    var got = 0;
    var more = true;
    while more {
        match tls_mem_recv(b, out, false) {
            Ok(r) => {
                if r > 0 { got = got + r; } else { more = false; }
            },
            Err(_) => { return -1; },
        }
    }
    got
}

fn send_recv_exact(a: borrow TlsSession, b: borrow TlsSession, msg: borrow Bytes, n: Int, wire: var Bytes, out: var Bytes): Bool with Foreign[Tls] {
    var sent = 0;
    var got = 0;
    while sent < n {
        let want = if n - sent > 16384 { 16384 } else { n - sent };
        match tls_mem_send(a, msg, sent, want) {
            Ok(k) => {
                if k <= 0 { return false; }
                sent = sent + k;
            },
            Err(_) => { return false; },
        }
        discard move_all(a, b, wire);
        let r = drain_recv(b, out);
        if r < 0 { return false; }
        got = got + r;
    }
    got == n
}

fn idle_pair_worker(cli_ctx: Int, srv_ctx: Int, ready: Channel[Int], release: Channel[Int]): Int with Foreign[Tls], Suspend {
    var wire = bytes_new(16384);
    var out = bytes_new(16384);
    var payload = bytes_new(8192);
    match tls_session_new(cli_ctx, "localhost") {
        Some(c) => {
            match tls_session_new(srv_ctx, "") {
                Some(s) => {
                    var ok = do_handshake(c, s, wire);
                    if ok { ok = send_recv_exact(c, s, payload, 8192, wire, out); }
                    if ok { ok = send_recv_exact(s, c, payload, 8192, wire, out); }
                    discard send(ready, if ok { 1 } else { 0 });
                    discard recv(release);
                    discard s.close();
                },
                None => { discard send(ready, 0); },
            }
            discard c.close();
        },
        None => { discard send(ready, 0); },
    }
    0
}

fn warmup_pair(cli_ctx: Int, srv_ctx: Int) with Foreign[Tls] {
    var wire = bytes_new(16384);
    var out = bytes_new(16384);
    var payload = bytes_new(8192);
    match tls_session_new(cli_ctx, "localhost") {
        Some(c) => {
            match tls_session_new(srv_ctx, "") {
                Some(s) => {
                    discard do_handshake(c, s, wire);
                    discard send_recv_exact(c, s, payload, 8192, wire, out);
                    discard send_recv_exact(s, c, payload, 8192, wire, out);
                    discard s.close();
                },
                None => {},
            }
            discard c.close();
        },
        None => {},
    }
}

fn measure_idle_pool(label: Str, cli_ctx: Int, srv_ctx: Int, pairs: Int) with Foreign[Tls], Spawn, Suspend {
    warmup_pair(cli_ctx, srv_ctx);
    let b0 = tls_heap_bytes_live();
    let blk0 = tls_heap_blocks_live();
    let ready: Channel[Int] = channel(pairs, Block);
    let release: Channel[Int] = channel(pairs, Block);
    var i = 0;
    while i < pairs {
        discard spawn idle_pair_worker(cli_ctx, srv_ctx, ready, release);
        i = i + 1;
    }
    var ok_pairs = 0;
    i = 0;
    while i < pairs {
        ok_pairs = ok_pairs + recv(ready);
        i = i + 1;
    }
    let b1 = tls_heap_bytes_live();
    let blk1 = tls_heap_blocks_live();
    let live_now = tls_sessions_live();
    let delta_bytes = b1 - b0;
    let total_sessions = pairs * 2;
    let per_session = delta_bytes / total_sessions;

    i = 0;
    while i < pairs {
        discard send(release, 1);
        i = i + 1;
    }
    while tls_sessions_live() > 0 {
        yield();
    }
    let b2 = tls_heap_bytes_live();
    print("pool", label, "sessions", total_sessions, "ok_pairs", ok_pairs, "live_peak", live_now, "delta_bytes", delta_bytes, "bytes_per_session", per_session, "blocks_delta", blk1 - blk0, "reclaimed_diff", b2 - b0);
}

fn make_16k(): Bytes {
    var big = bytes_new(16384);
    var i = 0;
    while i < 16384 {
        bytes_put_be(big, i, 1, (i * 17 + 3) % 256);
        i = i + 1;
    }
    big
}

fn check_bio_shrink_mi(cli_mi: Int, srv_mi: Int, big: borrow Bytes) with Foreign[Tls] {
    var wire = bytes_new(16384);
    var out = bytes_new(16384);
    match tls_session_new(cli_mi, "localhost") {
        Some(c) => {
            match tls_session_new(srv_mi, "") {
                Some(s) => {
                    discard do_handshake(c, s, wire);
                    discard send_recv_exact(c, s, big, 16384, wire, out);
                    discard send_recv_exact(s, c, big, 16384, wire, out);
                    let after_first_drain = tls_heap_bytes_live();
                    discard tls_mem_send(c, big, 0, 16384);
                    let peak_w = tls_heap_bytes_live();
                    discard move_all(c, s, wire);
                    let peak_f = tls_heap_bytes_live();
                    let got = drain_recv(s, out);
                    let after_second_drain = tls_heap_bytes_live();
                    print("bio_shrink_mi", "base", after_first_drain, "peak_w", peak_w, "peak_f", peak_f, "after_drain", after_second_drain, "got", got);
                    discard s.close();
                },
                None => {},
            }
            discard c.close();
        },
        None => {},
    }
}

fn check_ht_stream_16k(cli_ht: Int, srv_ht: Int, big: borrow Bytes) with Foreign[Tls] {
    var wire = bytes_new(16384);
    var out = bytes_new(16384);
    match tls_session_new(cli_ht, "localhost") {
        Some(c) => {
            match tls_session_new(srv_ht, "") {
                Some(s) => {
                    discard do_handshake(c, s, wire);
                    var w = 0;
                    while w < 5 {
                        discard send_recv_exact(c, s, big, 16384, wire, out);
                        discard send_recv_exact(s, c, big, 16384, wire, out);
                        w = w + 1;
                    }
                    let b0 = tls_heap_bytes_live();
                    let k0 = tls_heap_blocks_live();
                    var recs = 0;
                    var ok = true;
                    while recs < 200 {
                        if !send_recv_exact(c, s, big, 16384, wire, out) { ok = false; }
                        recs = recs + 1;
                    }
                    let b1 = tls_heap_bytes_live();
                    let k1 = tls_heap_blocks_live();
                    print("ht_stream_16k", "ok", ok, "bytes_delta", b1 - b0, "blocks_delta", k1 - k0);
                    discard s.close();
                },
                None => {},
            }
            discard c.close();
        },
        None => {},
    }
}

fn bench_64b(label: Str, cli_ctx: Int, srv_ctx: Int, iters: Int) with Foreign[Tls], Clock {
    var wire = bytes_new(16384);
    var out = bytes_new(1024);
    var msg = bytes_new(64);
    match tls_session_new(cli_ctx, "localhost") {
        Some(c) => {
            match tls_session_new(srv_ctx, "") {
                Some(s) => {
                    discard do_handshake(c, s, wire);
                    let t0 = monotonic_ms();
                    var i = 0;
                    var ok = true;
                    while i < iters {
                        if !send_recv_exact(c, s, msg, 64, wire, out) { ok = false; break; }
                        i = i + 1;
                    }
                    let dt = monotonic_ms() - t0;
                    print("bench_64b", label, "iters", iters, "ok", ok, "ms", dt);
                    discard s.close();
                },
                None => {},
            }
            discard c.close();
        },
        None => {},
    }
}

pub fn main() with Foreign[Tls], Spawn, Suspend, Clock {
    let mode = arg(0);
    let pairs = if mode == "san" { 100 } else { 5000 };
    let iters = if mode == "san" { 1000 } else { 30000 };

    let srv_ht = ctx_id(tls_ctx_server_opts("cert.pem", "key.pem", TlsProfile::HighThroughput, false));
    let cli_ht = ctx_id(tls_ctx_client_opts("ca.pem", TlsProfile::HighThroughput));
    let srv_mi = ctx_id(tls_ctx_server_opts("cert.pem", "key.pem", TlsProfile::ManyIdle, false));
    let cli_mi = ctx_id(tls_ctx_client_opts("ca.pem", TlsProfile::ManyIdle));
    print("ctxs", srv_ht >= 0 && cli_ht >= 0 && srv_mi >= 0 && cli_mi >= 0, "heap_live_pos", tls_heap_bytes_live() > 0 && tls_heap_blocks_live() > 0);

    measure_idle_pool("HighThroughput", cli_ht, srv_ht, pairs);
    measure_idle_pool("ManyIdle", cli_mi, srv_mi, pairs);
    let big = make_16k();
    check_bio_shrink_mi(cli_mi, srv_mi, big);
    check_ht_stream_16k(cli_ht, srv_ht, big);
    bench_64b("HighThroughput", cli_ht, srv_ht, iters);
    bench_64b("ManyIdle", cli_mi, srv_mi, iters);
    print("sessions live", tls_sessions_live());
}
"#;
    std::fs::write(dir.join("main.cm"), src).expect("write main.cm");

    // 1. -O2 run with 10,000 idle sessions (5,000 pairs) + 30,000 x 64 B benchmark
    let opt = run_c_with_flags(&dir, &["opt"], OPT_FLAGS, false, scaled(600));
    assert_eq!(opt.status.code(), Some(0), "{}", report(&opt));
    let ls = lines(&opt);
    must_have(&ls, "ctxs true heap_live_pos true", &opt);
    must_have(&ls, "sessions live 0", &opt);

    let parse_field = |line: &str, key: &str| -> i64 {
        let toks: Vec<&str> = line.split_whitespace().collect();
        let pos = toks
            .iter()
            .position(|&t| t == key)
            .unwrap_or_else(|| panic!("missing key `{key}` in `{line}`"));
        toks[pos + 1]
            .parse::<i64>()
            .unwrap_or_else(|_| panic!("bad int for `{key}` in `{line}`"))
    };

    let ht_line = line_starting(&ls, "pool HighThroughput ", &opt);
    let mi_line = line_starting(&ls, "pool ManyIdle ", &opt);
    assert_eq!(parse_field(ht_line, "sessions"), 10000, "{ht_line}");
    assert_eq!(parse_field(ht_line, "ok_pairs"), 5000, "{ht_line}");
    assert_eq!(parse_field(ht_line, "live_peak"), 10000, "{ht_line}");
    assert_eq!(parse_field(mi_line, "sessions"), 10000, "{mi_line}");
    assert_eq!(parse_field(mi_line, "ok_pairs"), 5000, "{mi_line}");
    assert_eq!(parse_field(mi_line, "live_peak"), 10000, "{mi_line}");

    let ht_per = parse_field(ht_line, "bytes_per_session");
    let mi_per = parse_field(mi_line, "bytes_per_session");
    assert!(
        mi_per < ht_per / 2 && (ht_per - mi_per) >= 40_000,
        "ManyIdle did not release record+BIO buffers vs HighThroughput: HT={ht_per} B/sess, ManyIdle={mi_per} B/sess"
    );
    // Verify BIO shrink returned to pre-burst baseline after draining 16 KiB burst
    let shrink_line = line_starting(&ls, "bio_shrink_mi ", &opt);
    let base = parse_field(shrink_line, "base");
    let peak_w = parse_field(shrink_line, "peak_w");
    let after_drain = parse_field(shrink_line, "after_drain");
    assert_eq!(parse_field(shrink_line, "got"), 16384, "{shrink_line}");
    assert!(peak_w >= base + 16_000, "expected write+BIO peak >= base+16KB: {shrink_line}");
    assert!(
        (after_drain - base).abs() <= 512,
        "ManyIdle BIO shrink did not reclaim drained >4 KiB buffer: {shrink_line}"
    );

    // Verify HighThroughput steady-state 16 KiB streaming has 0 extra allocations/reallocs
    let stream_line = line_starting(&ls, "ht_stream_16k ", &opt);
    must_have(&ls, "ht_stream_16k ok true bytes_delta 0 blocks_delta 0", &opt);

    let b_ht = line_starting(&ls, "bench_64b HighThroughput ", &opt);
    let b_mi = line_starting(&ls, "bench_64b ManyIdle ", &opt);
    assert!(b_ht.contains("iters 30000 ok true"), "{b_ht}");
    assert!(b_mi.contains("iters 30000 ok true"), "{b_mi}");
    println!("B-2417 (-O2, 10000 idle sessions):\n  {ht_line}\n  {mi_line}\n  {shrink_line}\n  {stream_line}\n  {b_ht}\n  {b_mi}");

    // 2. Sanitized ASan+UBSan+LSan pass (200 sessions)
    let san = run_c_with_flags(&dir, &["san"], SAN_FLAGS, true, scaled(300));
    assert_eq!(san.status.code(), Some(0), "{}", report(&san));
    no_findings(&san);
    let sls = lines(&san);
    must_have(&sls, "sessions live 0", &san);
    must_have(&sls, "ht_stream_16k ok true bytes_delta 0 blocks_delta 0", &san);
}

/// B-2424: `TlsStekRing` is `opaque` in `std/tls/caiman.toml`; external packages get `error[E0706]`
/// when trying to construct a literal `TlsStekRing { slot: 0 }` or access `.slot`.
#[test]
fn b2424_opaque_tls_stek_ring_e0706_compile_fail() {
    let dir = fresh_dir("b2424_e0706");
    std::fs::write(
        dir.join("caiman.toml"),
        "package = \"ext_app\"\nlayer = 3\ndepends = [\"tls\"]\n",
    )
    .expect("write caiman.toml");

    let cases = [
        (
            "construct_literal",
            r#"import std.tls.tls;
pub fn main() with Foreign[Tls] {
    let r = TlsStekRing { slot: 0 };
    tls_stek_wipe(r);
}
"#,
        ),
        (
            "field_access",
            r#"import std.tls.tls;
pub fn main() with Foreign[Tls] {
    var k = bytes_new(80);
    bytes_put_be(k, 0, 1, 1);
    match tls_stek_ring_new_at(k, 1, 1, 1000) {
        Ok(r) => { print(r.slot); },
        Err(_) => {},
    }
}
"#,
        ),
    ];

    for (name, src) in cases {
        std::fs::write(dir.join("main.cm"), src).expect("write main.cm");
        let mut cmd = Command::new(BIN);
        cmd.arg("main.cm").current_dir(&dir);
        let out = output_within(&mut cmd, scaled(120), "caiman-proto main.cm (E0706)")
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(out.status.code(), Some(1), "{name}: expected compile-fail\n{}", report(&out));
        let combined = format!("{}\n{}", text(&out.stdout), text(&out.stderr));
        assert!(
            combined.contains("error[E0706]"),
            "{name}: expected error[E0706]\n{}",
            report(&out)
        );
        println!(
            "B-2424 E0706 ({name}): {}",
            combined.lines().find(|l| l.contains("error[E0706]")).unwrap_or("")
        );
    }
}

/// B-2424: static grep guard over `std/tls/**` verifying 0-RTT is strictly forbidden (`max_early_data`
/// is only set to `0`, no early-data read/write calls), `SSL_SESS_CACHE_OFF` stays enforced, and
/// `SSL_OP_ALLOW_NO_DHE_KEX` is only cleared (never enabled).
#[test]
fn b2424_no_0rtt_and_psk_dhe_ke_grep_guard() {
    let mut files = Vec::new();
    all_files(&repo().join("std/tls"), &mut files);
    assert!(files.len() >= 3, "expected std/tls files: {files:?}");

    let mut saw_early_zero = 0usize;
    let mut saw_cache_off = 0usize;
    let mut saw_clear_no_dhe = 0usize;

    for f in &files {
        let body = std::fs::read_to_string(f).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
        for forbidden in [
            "SSL_read_early_data",
            "SSL_write_early_data",
            "SSL_SESS_CACHE_SERVER",
            "SSL_SESS_CACHE_CLIENT",
            "SSL_SESS_CACHE_BOTH",
        ] {
            assert!(
                !body.contains(forbidden),
                "{} contains forbidden `{forbidden}`",
                f.display()
            );
        }
        for (idx, line) in body.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.contains("set_max_early_data(") {
                assert!(
                    trimmed.contains(", 0);"),
                    "{}:{}: set_max_early_data must only be called with 0: `{trimmed}`",
                    f.display(),
                    idx + 1
                );
                saw_early_zero += 1;
            }
            if trimmed.contains("SSL_CTX_set_session_cache_mode(") {
                assert!(
                    trimmed.contains("SSL_SESS_CACHE_OFF"),
                    "{}:{}: session cache mode must stay SSL_SESS_CACHE_OFF: `{trimmed}`",
                    f.display(),
                    idx + 1
                );
                saw_cache_off += 1;
            }
            if trimmed.contains("SSL_OP_ALLOW_NO_DHE_KEX") {
                assert!(
                    trimmed.contains("clear_options("),
                    "{}:{}: SSL_OP_ALLOW_NO_DHE_KEX may only appear in clear_options: `{trimmed}`",
                    f.display(),
                    idx + 1
                );
                saw_clear_no_dhe += 1;
            }
        }
    }
    assert!(saw_early_zero >= 3, "expected >= 3 set_max_early_data(..., 0) guards, saw {saw_early_zero}");
    assert!(saw_cache_off >= 2, "expected >= 2 SSL_SESS_CACHE_OFF guards, saw {saw_cache_off}");
    assert!(saw_clear_no_dhe >= 2, "expected >= 2 SSL_OP_ALLOW_NO_DHE_KEX clear guards, saw {saw_clear_no_dhe}");
}

/// B-2424 + B-2444 (`AUD-G01`, `AUD-CE07`):
/// Full handshake -> `tls_ticket_take` -> 1-RTT `psk_dhe_ke` resumption across two server contexts sharing the ring ->
/// hourly rotation (`previous` accepted & re-issued under `current`) -> second rotation wipes retired key ->
/// cold-boot `0x00*16` rejected & `has_previous == 0` -> stale `(lease_epoch, rotation_seq)` rejected ->
/// `> 2h` stops issuing and resuming tickets -> `tls_stek_wipe` cleanses keys -> caller `key_80b` cleansed to all zeros ->
/// full vs resumed handshake timing benchmark -> ASan+UBSan+LSan clean with `tls_sessions_live() == 0`.
#[test]
fn b2424_b2444_stek_1rtt_resumption_rotation_wipe_fence_and_2h_expiry() {
    if !command_exists() {
        skip_77("the openssl command is absent");
    }
    let dir = fresh_dir("b2424_stek");
    make_localhost_certs(&dir);
    std::fs::write(
        dir.join("caiman.toml"),
        "package = \"tls_stek\"\nlayer = 3\ndepends = [\"tls\"]\n",
    )
    .expect("write caiman.toml");

    let src = r#"import std.tls.tls;

fn ctx_id(r: Result[TlsError, Int]): Int {
    match r { Ok(id) => id, Err(_) => -1 }
}

fn err_name(e: TlsError): Str {
    match e {
        TlsError::Io => "Io",
        TlsError::Protocol => "Protocol",
        TlsError::Verify => "Verify",
        TlsError::Handshake => "Handshake",
        _ => "other",
    }
}

fn make_key(tag: Int): Bytes {
    var k = bytes_new(80);
    var i = 0;
    while i < 80 {
        bytes_put_be(k, i, 1, ((i + 1) * 19 + tag * 37) % 255 + 1);
        i = i + 1;
    }
    bytes_put_be(k, 0, 1, tag);
    k
}

fn all_zero(b: borrow Bytes): Bool {
    var i = 0;
    while i < bytes_len(b) {
        if widen(bytes_get(b, i)) != 0 { return false; }
        i = i + 1;
    }
    true
}

fn move_all(from: borrow TlsSession, to: borrow TlsSession, buf: var Bytes): Int with Foreign[Tls] {
    var total = 0;
    var n = tls_mem_out(from, buf, 16384);
    while n > 0 {
        discard tls_mem_feed(to, buf, 0, n);
        total = total + n;
        n = tls_mem_out(from, buf, 16384);
    }
    total
}

fn handshake_and_pump_tickets(c: borrow TlsSession, s: borrow TlsSession, buf: var Bytes): Bool with Foreign[Tls] {
    var cd = false;
    var sd = false;
    var round = 0;
    while round < 100 {
        if !cd {
            match tls_mem_handshake(c, false) {
                Ok(done) => { cd = done; },
                Err(_) => { return false; },
            }
        }
        if !sd {
            match tls_mem_handshake(s, false) {
                Ok(done) => { sd = done; },
                Err(_) => { return false; },
            }
        }
        let m1 = move_all(c, s, buf);
        let m2 = move_all(s, c, buf);
        if cd && sd && m1 == 0 && m2 == 0 {
            var rbuf = bytes_new(64);
            discard move_all(s, c, buf);
            discard tls_mem_recv(c, rbuf, false);
            return true;
        }
        round = round + 1;
    }
    false
}

fn ping_pong(c: borrow TlsSession, s: borrow TlsSession, buf: var Bytes): Bool with Foreign[Tls] {
    var rbuf = bytes_new(64);
    match tls_mem_send(c, bytes_from_str("ping"), 0, 4) {
        Ok(k) => { if k != 4 { return false; } },
        Err(_) => { return false; },
    }
    discard move_all(c, s, buf);
    match tls_mem_recv(s, rbuf, false) {
        Ok(n) => { if n != 4 { return false; } },
        Err(_) => { return false; },
    }
    match tls_mem_send(s, bytes_from_str("pong"), 0, 4) {
        Ok(k) => { if k != 4 { return false; } },
        Err(_) => { return false; },
    }
    discard move_all(s, c, buf);
    match tls_mem_recv(c, rbuf, false) {
        Ok(n) => n == 4,
        Err(_) => false,
    }
}

fn check_bad_keys() with Foreign[Tls] {
    var short_k = bytes_new(79);
    bytes_put_be(short_k, 0, 1, 0xaa);
    let r_short = match tls_stek_ring_new_at(short_k, 1, 1, 1000) { Ok(_) => "Ok", Err(e) => err_name(e) };
    let short_cleansed = all_zero(short_k);

    var zero_name = make_key(1);
    var zi = 0;
    while zi < 16 {
        bytes_put_be(zero_name, zi, 1, 0);
        zi = zi + 1;
    }
    let r_zname = match tls_stek_ring_new_at(zero_name, 1, 1, 1000) { Ok(_) => "Ok", Err(e) => err_name(e) };
    let zname_cleansed = all_zero(zero_name);
    print("bad_keys", r_short, short_cleansed, r_zname, zname_cleansed);
}

fn check_fence(ring: borrow TlsStekRing) with Foreign[Tls] {
    var kf1 = make_key(91);
    let f1 = match tls_stek_rotate_at(ring, kf1, 4, 99, 2000) { Ok(_) => "Ok", Err(e) => err_name(e) };
    let c1 = all_zero(kf1);
    var kf2 = make_key(92);
    let f2 = match tls_stek_rotate_at(ring, kf2, 5, 10, 2000) { Ok(_) => "Ok", Err(e) => err_name(e) };
    let c2 = all_zero(kf2);
    var kf3 = make_key(93);
    let f3 = match tls_stek_rotate_at(ring, kf3, 5, 9, 2000) { Ok(_) => "Ok", Err(e) => err_name(e) };
    let c3 = all_zero(kf3);
    print("fence", f1, c1, f2, c2, f3, c3);
}

fn try_resume_once(cli: Int, srv: Int, tk: borrow TlsTicket, label: Str, do_pp: Bool, check_new_tk: Bool) with Foreign[Tls] {
    var wire = bytes_new(16384);
    match tls_session_new(cli, "localhost") {
        Some(c) => {
            match tls_session_new(srv, "") {
                Some(s) => {
                    let used = tls_ticket_use(c, tk);
                    let ok = handshake_and_pump_tickets(c, s, wire);
                    let rc = tls_session_reused(c);
                    let rs = tls_session_reused(s);
                    if do_pp && check_new_tk {
                        let pp = ping_pong(c, s, wire);
                        let got_tk = match tls_ticket_take(c) { Some(tx) => { discard tx.close(); true }, None => false };
                        print(label, ok, rc, rs, got_tk, pp);
                    } else if do_pp {
                        let pp = ping_pong(c, s, wire);
                        print(label, used, ok, rc, rs, pp);
                    } else if check_new_tk {
                        let got_tk = match tls_ticket_take(c) { Some(tx) => { discard tx.close(); true }, None => false };
                        print(label, ok, rc, rs, got_tk);
                    } else {
                        print(label, used, ok, rc, rs);
                    }
                    discard s.close();
                },
                None => {},
            }
            discard c.close();
        },
        None => {},
    }
}

fn bench_handshakes(cli: Int, srv: Int, tkr: borrow TlsTicket, bench_n: Int) with Foreign[Tls], Clock {
    var wire = bytes_new(16384);
    let t0 = monotonic_ms();
    var i = 0;
    var full_ok = 0;
    while i < bench_n {
        match tls_session_new(cli, "localhost") {
            Some(c) => {
                match tls_session_new(srv, "") {
                    Some(s) => {
                        if handshake_and_pump_tickets(c, s, wire) && !tls_session_reused(c) {
                            full_ok = full_ok + 1;
                        }
                        discard s.close();
                    },
                    None => {},
                }
                discard c.close();
            },
            None => {},
        }
        i = i + 1;
    }
    let full_ms = monotonic_ms() - t0;

    let t1 = monotonic_ms();
    i = 0;
    var res_ok = 0;
    while i < bench_n {
        match tls_session_new(cli, "localhost") {
            Some(c) => {
                match tls_session_new(srv, "") {
                    Some(s) => {
                        discard tls_ticket_use(c, tkr);
                        if handshake_and_pump_tickets(c, s, wire) && tls_session_reused(c) && tls_session_reused(s) {
                            res_ok = res_ok + 1;
                        }
                        discard s.close();
                    },
                    None => {},
                }
                discard c.close();
            },
            None => {},
        }
        i = i + 1;
    }
    let res_ms = monotonic_ms() - t1;
    print("hs_bench", "n", bench_n, "full_ok", full_ok, "full_ms", full_ms, "res_ok", res_ok, "res_ms", res_ms);
}

fn run_clock_ring_and_wipe(cli: Int, bench_n: Int) with Foreign[Tls], Clock {
    var wire = bytes_new(16384);
    var k4 = make_key(4);
    match tls_stek_ring_new(k4, 1, 1) {
        Ok(ring_rt) => {
            let srv_rt = ctx_id(tls_ctx_server_opts("cert.pem", "key.pem", TlsProfile::HighThroughput, true));
            discard tls_stek_attach(srv_rt, ring_rt);
            var k5 = make_key(5);
            let rot_rt = match tls_stek_rotate(ring_rt, k5, 1, 2) { Ok(_) => true, Err(_) => false };
            print("clock_ring_rot", rot_rt, all_zero(k4), all_zero(k5));
            match tls_session_new(cli, "localhost") {
                Some(cb0) => {
                    match tls_session_new(srv_rt, "") {
                        Some(sb0) => {
                            discard handshake_and_pump_tickets(cb0, sb0, wire);
                            match tls_ticket_take(cb0) {
                                Some(tkr) => {
                                    bench_handshakes(cli, srv_rt, tkr, bench_n);
                                    tls_stek_wipe(ring_rt);
                                    try_resume_once(cli, srv_rt, tkr, "after_wipe", false, true);
                                    discard tkr.close();
                                },
                                None => print("missing_tkr"),
                            }
                            discard sb0.close();
                        },
                        None => {},
                    }
                    discard cb0.close();
                },
                None => {},
            }
        },
        Err(_) => print("clock_ring_failed"),
    }
}

fn run_second_rotation_and_expiry(ring: borrow TlsStekRing, cli: Int, srv1: Int, srv2: Int, tk1: borrow TlsTicket, tk2: borrow TlsTicket) with Foreign[Tls] {
    var wire = bytes_new(16384);
    var k3 = make_key(3);
    let rot2 = match tls_stek_rotate_at(ring, k3, 6, 0, 1000 + 5400000) { Ok(_) => true, Err(_) => false };
    print("rot2", rot2, all_zero(k3));

    // Retired K1 must fail to resume (falls back to full handshake)
    try_resume_once(cli, srv1, tk1, "retired_k1_rejected", false, false);

    // Re-issued K2 (now previous) must still resume and re-issue under K3
    match tls_session_new(cli, "localhost") {
        Some(c5) => {
            match tls_session_new(srv2, "") {
                Some(s5) => {
                    discard tls_ticket_use(c5, tk2);
                    let ok5 = handshake_and_pump_tickets(c5, s5, wire);
                    print("reissued_k2_accepted", ok5, tls_session_reused(c5), tls_session_reused(s5));
                    match tls_ticket_take(c5) {
                        Some(tk3) => {
                            // Advance clock > 2h past K3 birth (5401000 + 7200001)
                            tls_stek_set_now_ms(ring, 5401000 + 7200001);
                            try_resume_once(cli, srv1, tk3, "expired_2h", true, true);
                            discard tk3.close();
                        },
                        None => print("missing_tk3"),
                    }
                    discard s5.close();
                },
                None => {},
            }
            discard c5.close();
        },
        None => {},
    }
}

fn run_rotation_chain(ring: borrow TlsStekRing, cli: Int, srv1: Int, srv2: Int, tk1: borrow TlsTicket) with Foreign[Tls] {
    var wire = bytes_new(16384);
    // Cross-node 1-RTT resumption on srv2
    try_resume_once(cli, srv2, tk1, "resume_cross_node", true, false);

    // Cold-boot has_previous == 0: separate ring with K9 does NOT resume tk1
    var k9 = make_key(9);
    match tls_stek_ring_new_at(k9, 1, 1, 1000) {
        Ok(ring_cold) => {
            let srv_cold = ctx_id(tls_ctx_server_opts("cert.pem", "key.pem", TlsProfile::HighThroughput, true));
            discard tls_stek_attach(srv_cold, ring_cold);
            try_resume_once(cli, srv_cold, tk1, "cold_boot_reject", false, false);
        },
        Err(_) => {},
    }

    // Hourly rotation (+3600000 ms): K2 current, K1 previous
    var k2 = make_key(2);
    let rot1 = match tls_stek_rotate_at(ring, k2, 5, 11, 1000 + 3600000) { Ok(_) => true, Err(_) => false };
    print("rot1", rot1, all_zero(k2));

    // Present tk1 (previous K1) -> resume AND re-issue under current K2
    match tls_session_new(cli, "localhost") {
        Some(c3) => {
            match tls_session_new(srv1, "") {
                Some(s3) => {
                    let used = tls_ticket_use(c3, tk1);
                    let ok3 = handshake_and_pump_tickets(c3, s3, wire);
                    let pp3 = ping_pong(c3, s3, wire);
                    print("resume_prev_reissue", used, ok3, tls_session_reused(c3), tls_session_reused(s3), pp3);
                    match tls_ticket_take(c3) {
                        Some(tk2) => {
                            run_second_rotation_and_expiry(ring, cli, srv1, srv2, tk1, tk2);
                            discard tk2.close();
                        },
                        None => print("missing_tk2"),
                    }
                    discard s3.close();
                },
                None => {},
            }
            discard c3.close();
        },
        None => {},
    }
}

fn run_main_ring(ring: borrow TlsStekRing, bench_n: Int) with Foreign[Tls], Clock {
    var wire = bytes_new(16384);
    let srv1 = ctx_id(tls_ctx_server_opts("cert.pem", "key.pem", TlsProfile::ManyIdle, true));
    let srv2 = ctx_id(tls_ctx_server_opts("cert.pem", "key.pem", TlsProfile::HighThroughput, true));
    let srv_notick = ctx_id(tls_ctx_server("cert.pem", "key.pem"));
    let cli = ctx_id(tls_ctx_client("ca.pem"));

    let a1 = match tls_stek_attach(srv1, ring) { Ok(_) => true, Err(_) => false };
    let a2 = match tls_stek_attach(srv2, ring) { Ok(_) => true, Err(_) => false };
    let a_cli = match tls_stek_attach(cli, ring) { Ok(_) => "Ok", Err(e) => err_name(e) };
    let a_nt = match tls_stek_attach(srv_notick, ring) { Ok(_) => "Ok", Err(e) => err_name(e) };
    print("attach", a1, a2, a_cli, a_nt);

    check_fence(ring);

    match tls_session_new(cli, "localhost") {
        Some(c1) => {
            match tls_session_new(srv1, "") {
                Some(s1) => {
                    let ok1 = handshake_and_pump_tickets(c1, s1, wire);
                    let pp1 = ping_pong(c1, s1, wire);
                    print("full_hs", ok1, tls_session_reused(c1), tls_session_reused(s1), tls_version(c1), pp1);
                    match tls_ticket_take(c1) {
                        Some(tk1) => {
                            run_rotation_chain(ring, cli, srv1, srv2, tk1);
                            discard tk1.close();
                        },
                        None => print("missing_tk1"),
                    }
                    discard s1.close();
                },
                None => {},
            }
            discard c1.close();
        },
        None => {},
    }
    run_clock_ring_and_wipe(cli, bench_n);
}

pub fn main() with Foreign[Tls], Clock {
    let mode = arg(0);
    let bench_n = if mode == "san" { 20 } else { 200 };
    check_bad_keys();
    var k1 = make_key(1);
    match tls_stek_ring_new_at(k1, 5, 10, 1000) {
        Ok(ring) => {
            print("k1_cleansed", all_zero(k1));
            run_main_ring(ring, bench_n);
        },
        Err(_) => print("ring_new_failed"),
    }
    print("sessions live", tls_sessions_live());
}
"#;
    std::fs::write(dir.join("main.cm"), src).expect("write main.cm");

    // 1. -O2 run with 200 full vs 200 resumed handshakes benchmark
    let opt = run_c_with_flags(&dir, &["opt"], OPT_FLAGS, false, scaled(300));
    assert_eq!(opt.status.code(), Some(0), "{}", report(&opt));
    let ls = lines(&opt);
    for want in [
        "bad_keys Protocol true Protocol true",
        "k1_cleansed true",
        "attach true true Protocol Protocol",
        "fence Protocol true Protocol true Protocol true",
        "full_hs true false false 772 true",
        "resume_cross_node true true true true true",
        "cold_boot_reject true true false false",
        "rot1 true true",
        "resume_prev_reissue true true true true true",
        "rot2 true true",
        "retired_k1_rejected true true false false",
        "reissued_k2_accepted true true true",
        "expired_2h true false false false true",
        "clock_ring_rot true true true",
        "after_wipe true false false false",
        "sessions live 0",
    ] {
        must_have(&ls, want, &opt);
    }
    let bench = line_starting(&ls, "hs_bench ", &opt);
    assert!(bench.contains("n 200 full_ok 200") && bench.contains("res_ok 200"), "{bench}");
    println!("B-2424/B-2444 (-O2):\n  {bench}");

    // 2. Sanitized ASan+UBSan+LSan pass
    let san = run_c_with_flags(&dir, &["san"], SAN_FLAGS, true, scaled(300));
    assert_eq!(san.status.code(), Some(0), "{}", report(&san));
    no_findings(&san);
    let sls = lines(&san);
    for want in [
        "bad_keys Protocol true Protocol true",
        "k1_cleansed true",
        "attach true true Protocol Protocol",
        "fence Protocol true Protocol true Protocol true",
        "full_hs true false false 772 true",
        "resume_cross_node true true true true true",
        "cold_boot_reject true true false false",
        "rot1 true true",
        "resume_prev_reissue true true true true true",
        "rot2 true true",
        "retired_k1_rejected true true false false",
        "reissued_k2_accepted true true true",
        "expired_2h true false false false true",
        "clock_ring_rot true true true",
        "after_wipe true false false false",
        "sessions live 0",
    ] {
        must_have(&sls, want, &san);
    }
}
