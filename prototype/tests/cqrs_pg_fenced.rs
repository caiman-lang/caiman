//! B-2453 (`std/cqrs_pg/`): Fenced PostgreSQL Event Store (`caiman_events`), Transactional Outbox
//! (`caiman_outbox`), monotonic projection checkpoints (`caiman_proj_ckpt`), static `Registry`
//! SQL projection dispatch (`CQRS_PG_PROJECTORS`), and `broker/s1` idempotent outbox relay.
//! Verified under BOTH `gcc -O2 -ffp-contract=off` and sanitized `-O0 -g -fsanitize=address,undefined`
//! with `ASAN_OPTIONS=detect_leaks=1` and `CAIMAN_STATS=1` (`live == 6`, zero leaked user blocks).

mod common;

use common::{free_ports, output_within, private_dir, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Mutex, OnceLock};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const REL_CFLAGS: &str = "-O2 -ffp-contract=off";
const SAN_CFLAGS: &str =
    "-O0 -g -ffp-contract=off -fsanitize=address,undefined -fno-sanitize-recover=undefined -Wall -Werror";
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

fn std_root() -> PathBuf {
    repo_root().join("std")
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

fn assert_live_eq_6(out: &Output, label: &str) {
    let err = text(&out.stderr);
    let line = err
        .lines()
        .find(|l| l.starts_with("stats:"))
        .unwrap_or_else(|| panic!("{label}: missing CAIMAN_STATS stats line\n{}", report(out)));
    let live: u64 = line
        .split(" live=")
        .nth(1)
        .and_then(|r| r.split(' ').next())
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("{label}: malformed stats line: {line}"));
    assert_eq!(
        live, 6,
        "{label}: expected live=6 (0 leaked user blocks), got {live}: {line}\n{}",
        report(out)
    );
}

fn scratch(label: &str) -> PathBuf {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    let root = ROOT.get_or_init(|| private_dir(&repo_root().join("scratch/cqrs_pg_fenced"), "run"));
    let dir = root.join(label);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn write_app(dir: &Path, main_cm: &str) {
    fs::write(
        dir.join("caiman.toml"),
        "package = \"cqrs_pg_test_app\"\nlayer = 5\ndepends = [\"std\", \"decimal\", \"crypto\", \"postgres\", \"cqrs\", \"cqrs_pg\"]\n",
    )
    .expect("write caiman.toml");
    fs::write(dir.join("main.cm"), main_cm).expect("write main.cm");
}

fn run_both_builds(dir: &Path, expected_stdout: &str) {
    for (label, cflags, san) in [("release -O2", REL_CFLAGS, false), ("sanitized -O0", SAN_CFLAGS, true)] {
        let _g = RUN_C.lock().unwrap_or_else(|e| e.into_inner());
        let mut cmd = Command::new(BIN);
        cmd.args(["--run-c", "main.cm"])
            .env("CAIMAN_STD_ROOT", std_root())
            .env("CAIMAN_CFLAGS", cflags)
            .env("CAIMAN_STATS", "1")
            .current_dir(dir);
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
        assert_live_eq_6(&out, label);
    }
}

fn pg_wire_helpers() -> &'static str {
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

fn w_row_desc_n(out: var Bytes, ncols: Int) {
    var b = bytes_with_cap(4 + ncols * 24);
    bytes_push_be(b, 2, ncols);
    var i = 0;
    while i < ncols {
        io_w_text(b, "c");
        bytes_push_be(b, 1, 48 + i);
        bytes_push_be(b, 1, 0);
        bytes_push_be(b, 4, 0); bytes_push_be(b, 2, 0); bytes_push_be(b, 4, 25);
        bytes_push_be(b, 2, 65535); bytes_push_be(b, 4, 4294967295); bytes_push_be(b, 2, 0);
        i = i + 1;
    }
    w_frame(out, 84, b);
}

fn w_data_row_1(out: var Bytes, val: borrow Bytes) {
    var b = bytes_with_cap(8 + bytes_len(val));
    bytes_push_be(b, 2, 1);
    bytes_push_be(b, 4, bytes_len(val));
    bytes_push_copy(b, val, 0, bytes_len(val));
    w_frame(out, 68, b);
}

fn w_cell(b: var Bytes, val: borrow Bytes) {
    bytes_push_be(b, 4, bytes_len(val));
    bytes_push_copy(b, val, 0, bytes_len(val));
}

fn w_cell_int(b: var Bytes, v: Int) {
    var tmp = bytes_new(24);
    let n = bytes_put_text_int(tmp, 0, v);
    bytes_push_be(b, 4, n);
    bytes_push_copy(b, tmp, 0, n);
}

fn w_cell_str(b: var Bytes, s: Str) {
    let sb = bytes_from_str(s);
    bytes_push_be(b, 4, bytes_len(sb));
    bytes_push_copy(b, sb, 0, bytes_len(sb));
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

fn contains_str(hay: borrow Bytes, needle_s: Str): Bool {
    bd_find(hay, bytes_from_str(needle_s), 0) >= 0
}

fn extract_bind_param(b: borrow Bytes, want_idx: Int): Bytes {
    let n = bytes_len(b);
    var p = 0;
    while p < n && widen(bytes_get(b, p)) != 0 { p = p + 1; }
    p = p + 1;
    while p < n && widen(bytes_get(b, p)) != 0 { p = p + 1; }
    p = p + 1;
    if p + 2 > n { return bytes_new(0); }
    let nf = bytes_get_be(b, p, 2);
    p = p + 2 + nf * 2;
    if p + 2 > n { return bytes_new(0); }
    let np = bytes_get_be(b, p, 2);
    p = p + 2;
    var i = 0;
    while i < np && p + 4 <= n {
        let plen = widen(bytes_get_i32(b, p));
        p = p + 4;
        let step = if plen < 0 { 0 } else { plen };
        if p + step > n { return bytes_new(0); }
        if i == want_idx {
            if plen <= 0 { return bytes_new(0); }
            var out = bytes_new(plen);
            bytes_copy(out, 0, b, p, plen);
            return out;
        }
        p = p + step;
        i = i + 1;
    }
    bytes_new(0)
}

fn parse_ascii_int(b: borrow Bytes): Int {
    let n = bytes_len(b);
    if n == 0 { return -1; }
    var i = 0;
    var neg = false;
    if widen(bytes_get(b, 0)) == 45 { neg = true; i = 1; }
    var acc = 0;
    while i < n {
        let d = widen(bytes_get(b, i));
        if d < 48 || d > 57 { return -1; }
        acc = acc * 10 + (d - 48);
        i = i + 1;
    }
    if neg { 0 - acc } else { acc }
}

fn int_to_ascii(v: Int): Bytes {
    var tmp = bytes_new(24);
    let n = bytes_put_text_int(tmp, 0, v);
    var out = bytes_new(n);
    bytes_copy(out, 0, tmp, 0, n);
    out
}

fn srv_trust_startup(c: borrow Conn): Bool with Net, Suspend {
    let hdr = read_exact_plain(c, 4);
    if bytes_len(hdr) != 4 { return false; }
    let slen = bytes_get_be(hdr, 0, 4);
    if slen < 8 { return false; }
    discard read_exact_plain(c, slen - 4);
    var r = bytes_with_cap(64);
    w_auth_i32(r, 0, bytes_new(0));
    w_backend_key(r, 5150, 9091);
    w_ready(r, 73);
    write_all_plain(c, r);
    true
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

fn s1_broker_helpers() -> &'static str {
    r#"
fn write_produce_v3_resp(c: borrow Conn, corr: Int, topic: borrow Bytes, part: Int, err_code: Int, base_off: Int) with Net, Suspend {
    var body = bytes_with_cap(64 + bytes_len(topic));
    bytes_push_be(body, 4, corr);
    bytes_push_be(body, 4, 1);
    bytes_push_be(body, 2, bytes_len(topic));
    bytes_push_copy(body, topic, 0, bytes_len(topic));
    bytes_push_be(body, 4, 1);
    bytes_push_be(body, 4, part);
    bytes_push_be(body, 2, err_code);
    bytes_push_be(body, 8, base_off);
    bytes_push_be(body, 8, -1);
    bytes_push_be(body, 4, 0);
    var frame = bytes_with_cap(4 + bytes_len(body));
    bytes_push_be(frame, 4, bytes_len(body));
    bytes_push_copy(frame, body, 0, bytes_len(body));
    write_all_plain(c, frame);
}

// Loopback Kafka Produce v3 server enforcing exact broker/s1 producer-epoch fencing & 5-entry dedup ring.
fn s1_broker_loop(ln: Listener, start_off: Int, stats_ch: Channel[Int]) with Net, Suspend {
    match tcp_accept(ln) {
        Ok(c) => {
            var has_prod = false;
            var cur_pid = -1;
            var cur_ep = -1;
            var exp_seq = 0;
            var next_off = start_off;
            var ring_seqs: Vec[Int] = [];
            var ring_offs: Vec[Int] = [];
            var appends = 0;
            var dedups = 0;
            var fenced_47 = 0;
            var bad_crc = 0;
            var running = true;
            while running {
                let szb = read_exact_plain(c, 4);
                if bytes_len(szb) != 4 { running = false; continue; }
                let sz = bytes_get_be(szb, 0, 4);
                if sz < 12 || sz > 1048576 { running = false; continue; }
                let req = read_exact_plain(c, sz);
                if bytes_len(req) != sz { running = false; continue; }
                let corr = bytes_get_be(req, 4, 4);
                let clen = widen(bytes_get_i16(req, 8));
                var p = 10 + (if clen > 0 { clen } else { 0 });
                let txlen = widen(bytes_get_i16(req, p));
                p = p + 2 + (if txlen > 0 { txlen } else { 0 });
                let acks = widen(bytes_get_i16(req, p));
                p = p + 2 + 4 + 4;
                let tlen = bytes_get_be(req, p, 2);
                p = p + 2;
                var topic = bytes_new(tlen);
                bytes_copy(topic, 0, req, p, tlen);
                p = p + tlen + 4;
                let part = bytes_get_be(req, p, 4);
                p = p + 4;
                let blen = bytes_get_be(req, p, 4);
                p = p + 4;
                let crc_got = bytes_get_be(req, p + 17, 4);
                let crc_exp = widen(crc32c(req, p + 21, blen - 21));
                if acks != -1 || crc_got != crc_exp || widen(bytes_get(req, p + 16)) != 2 {
                    bad_crc = bad_crc + 1;
                    write_produce_v3_resp(c, corr, topic, part, 2, -1);
                    continue;
                }
                let pid = widen(bytes_get_i64(req, p + 43));
                let pep = widen(bytes_get_i16(req, p + 51));
                let bseq = widen(bytes_get_i32(req, p + 53));
                let ldelta = widen(bytes_get_i32(req, p + 23));
                if !has_prod || pid > cur_pid || (pid == cur_pid && pep > cur_ep) {
                    has_prod = true;
                    cur_pid = pid;
                    cur_ep = pep;
                    ring_seqs = [];
                    ring_offs = [];
                    let assigned = next_off;
                    next_off = next_off + 1;
                    appends = appends + 1;
                    vec_push(ring_seqs, bseq);
                    vec_push(ring_offs, assigned);
                    exp_seq = (bseq + ldelta + 1) & 2147483647;
                    write_produce_v3_resp(c, corr, topic, part, 0, assigned);
                } else if pid < cur_pid || pep < cur_ep {
                    fenced_47 = fenced_47 + 1;
                    write_produce_v3_resp(c, corr, topic, part, 47, -1);
                } else {
                    var dup_off = -1;
                    var ri = 0;
                    while ri < vec_len(ring_seqs) {
                        if ring_seqs[ri] == bseq { dup_off = ring_offs[ri]; }
                        ri = ri + 1;
                    }
                    if dup_off >= 0 {
                        dedups = dedups + 1;
                        write_produce_v3_resp(c, corr, topic, part, 0, dup_off);
                    } else if bseq == exp_seq {
                        let assigned = next_off;
                        next_off = next_off + 1;
                        appends = appends + 1;
                        vec_push(ring_seqs, bseq);
                        vec_push(ring_offs, assigned);
                        exp_seq = (bseq + ldelta + 1) & 2147483647;
                        write_produce_v3_resp(c, corr, topic, part, 0, assigned);
                    } else {
                        write_produce_v3_resp(c, corr, topic, part, 45, -1);
                    }
                }
            }
            discard send(stats_ch, appends * 10000 + dedups * 100 + fenced_47 * 10 + bad_crc);
            discard c.close();
        },
        Err(_) => { discard send(stats_ch, -1); },
    }
    discard ln.close();
}
"#
}

#[test]
fn t1_manifest_layer4_lint_and_zero_core_comments() {
    let root = repo_root();
    let manifest = fs::read_to_string(root.join("std/cqrs_pg/caiman.toml")).expect("std/cqrs_pg/caiman.toml");
    for expected in [
        "package = \"cqrs_pg\"",
        "layer = 4",
        "depends = [\"std\", \"decimal\", \"postgres\", \"cqrs\"]",
        "shared = [\"std\", \"decimal\", \"postgres\", \"cqrs\"]",
        "exposes = [\"*\"]",
        "opaque = [\"FencedCommitProof\"]",
        "max_exposed = 200",
    ] {
        assert!(manifest.contains(expected), "std/cqrs_pg/caiman.toml missing `{expected}`");
    }

    let mig = fs::read_to_string(root.join("std/cqrs_pg/migrations.sql")).expect("migrations.sql");
    for ddl in [
        "CREATE TABLE IF NOT EXISTS caiman_events",
        "PRIMARY KEY (stream_id, version)",
        "CREATE TABLE IF NOT EXISTS caiman_outbox",
        "published BOOLEAN NOT NULL DEFAULT FALSE",
        "CREATE TABLE IF NOT EXISTS caiman_proj_ckpt",
        "PRIMARY KEY (projector_id, partition_id)",
    ] {
        assert!(mig.contains(ddl), "std/cqrs_pg/migrations.sql missing `{ddl}`");
    }

    for f in ["pg_store.cm", "outbox.cm"] {
        let content = fs::read_to_string(root.join("std/cqrs_pg").join(f)).expect(f);
        assert!(
            !content.contains("// core:"),
            "std/cqrs_pg/{f} MUST NOT contain `// core:` comments"
        );
    }

    // Verify std/cqrs is layer 2 with 0 foreign libs (E1504 O5 isolation).
    let cqrs_manifest = fs::read_to_string(root.join("std/cqrs/caiman.toml")).expect("std/cqrs/caiman.toml");
    assert!(cqrs_manifest.contains("layer = 2"), "std/cqrs must be layer = 2");
    assert!(cqrs_manifest.contains("depends = [\"std\"]"), "std/cqrs must depend only on std");
    assert!(!cqrs_manifest.contains("[foreign."), "std/cqrs must have 0 foreign libraries");

    // Verify --lint-report --lint-deny passes with 0 violations in package cqrs_pg.
    let mut lint = Command::new(BIN);
    lint.args([
        "--lint-report",
        "--lint-deny",
        "std/cqrs_pg/pg_store.cm",
        "std/cqrs_pg/outbox.cm",
    ])
    .env("CAIMAN_STD_ROOT", std_root())
    .current_dir(&root);
    let lint_out = output_within(&mut lint, scaled(120), "lint-report cqrs_pg").unwrap_or_else(|e| panic!("{e}"));
    assert!(lint_out.status.success(), "--lint-report --lint-deny failed:\n{}", report(&lint_out));
    let lint_txt = text(&lint_out.stdout);
    let sec = lint_txt
        .split("package cqrs_pg:")
        .nth(1)
        .and_then(|s| s.split("package ").next())
        .unwrap_or_else(|| panic!("missing package cqrs_pg section in lint report:\n{lint_txt}"));
    for rule in [
        "too_long             0 over the limit",
        "too_deep             0 over the limit",
        "too_many_params      0 over the limit",
        "too_complex          0 over the limit",
        "file_too_long        0 over the limit",
    ] {
        assert!(sec.contains(rule), "cqrs_pg lint violation (`{rule}` missing):\n{sec}");
    }

    // Negative E1504 probe: layer 4 package cannot depend on layer 4 cqrs_pg.
    let d_e1504 = scratch("probe_e1504");
    fs::write(
        d_e1504.join("caiman.toml"),
        "package = \"bad_layer4\"\nlayer = 4\ndepends = [\"std\", \"cqrs_pg\"]\n",
    )
    .unwrap();
    fs::write(
        d_e1504.join("main.cm"),
        "import std.cqrs_pg.pg_store;\npub fn main() { print(1); }\n",
    )
    .unwrap();
    let mut c_e1504 = Command::new(BIN);
    c_e1504.arg("main.cm").env("CAIMAN_STD_ROOT", std_root()).current_dir(&d_e1504);
    let o_e1504 = output_within(&mut c_e1504, scaled(60), "E1504 probe").unwrap();
    assert!(!o_e1504.status.success(), "E1504 probe unexpectedly passed");
    assert!(
        text(&o_e1504.stderr).contains("E1504"),
        "expected E1504 diagnostic:\n{}",
        report(&o_e1504)
    );

    // Negative E0706 probes on opaque FencedCommitProof (construction & field read).
    for (tag, body) in [
        (
            "forge_ctor",
            "import std.cqrs_pg.pg_store;\npub fn main() { let p = FencedCommitProof { topic_hash: 1, partition_id: 0, committed_offset: 5, epoch: 1 }; print(cqrs_pg_proof_offset(p)); }\n",
        ),
        (
            "forge_field",
            "import std.cqrs_pg.pg_store;\nfn peek(p: borrow FencedCommitProof): Int { p.committed_offset }\npub fn main() { print(1); }\n",
        ),
    ] {
        let d_op = scratch(tag);
        fs::write(
            d_op.join("caiman.toml"),
            "package = \"opaque_probe\"\nlayer = 5\ndepends = [\"std\", \"cqrs_pg\"]\n",
        )
        .unwrap();
        fs::write(d_op.join("main.cm"), body).unwrap();
        let mut c_op = Command::new(BIN);
        c_op.arg("main.cm").env("CAIMAN_STD_ROOT", std_root()).current_dir(&d_op);
        let o_op = output_within(&mut c_op, scaled(60), tag).unwrap();
        assert!(!o_op.status.success(), "{tag} unexpectedly passed");
        assert!(
            text(&o_op.stderr).contains("E0706"),
            "{tag}: expected E0706 diagnostic:\n{}",
            report(&o_op)
        );
    }
}

#[test]
fn t2_fenced_acid_events_outbox_ckpt_and_zombie_epoch_rejection() {
    let port = free_ports(1)[0];
    let dir = scratch("t2_fenced_acid");
    let main_cm = format!(
        r#"
import std.io;
import std.data;
import std.classified;
import std.crypto.crypto;
import std.cqrs.core;
import std.cqrs.projector;
import std.postgres.wire_v3;
import std.postgres.scram;
import std.postgres.postgres;
import std.postgres.fenced;
import std.cqrs_pg.pg_store;
import std.cqrs_pg.outbox;

{pg_helpers}

fn pg_acid_server(ln: Listener, stats_ch: Channel[Int]) with Foreign[Crypto], Net, Suspend {{
    match tcp_accept(ln) {{
        Ok(c) => {{
            if srv_scram_plain(c, "cqrs_pw") {{
                var fence_epoch = 1;
                var ev_count = 0;
                var ob_count = 0;
                var ckpt_off = 0;
                var proj_calls = 0;
                var s_fence_epoch = 1;
                var s_ev_count = 0;
                var s_ob_count = 0;
                var s_ckpt_off = 0;
                var idem_k1 = bytes_new(0); var idem_v1 = bytes_new(0);
                var idem_k2 = bytes_new(0); var idem_v2 = bytes_new(0);
                var s_has_idem = false; var s_idem_k = bytes_new(0); var s_idem_v = bytes_new(0);
                var ev1_pay = bytes_new(0); var ev2_pay = bytes_new(0);
                var s_ev1_pay = bytes_new(0); var s_ev2_pay = bytes_new(0);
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
                        var z = 0; while z < bytes_len(body) && widen(bytes_get(body, z)) != 0 {{ z = z + 1; }} z = z + 1;
                        var z2 = z; while z2 < bytes_len(body) && widen(bytes_get(body, z2)) != 0 {{ z2 = z2 + 1; }}
                        bytes_clear(last_sql); bytes_push_copy(last_sql, body, z, z2 - z);
                    }} else if tag == 66 {{
                        bytes_clear(last_bind); bytes_push_copy(last_bind, body, 0, bytes_len(body));
                    }} else if tag == 83 {{
                        var out = bytes_with_cap(256);
                        if contains_str(last_sql, "BEGIN") {{
                            s_fence_epoch = fence_epoch; s_ev_count = ev_count; s_ob_count = ob_count; s_ckpt_off = ckpt_off;
                            s_has_idem = false;
                            bytes_clear(s_ev1_pay); bytes_push_copy(s_ev1_pay, ev1_pay, 0, bytes_len(ev1_pay));
                            bytes_clear(s_ev2_pay); bytes_push_copy(s_ev2_pay, ev2_pay, 0, bytes_len(ev2_pay));
                            w_cmd_done(out, "BEGIN"); w_ready(out, 84);
                        }} else if contains_str(last_sql, "COMMIT") {{
                            fence_epoch = s_fence_epoch; ev_count = s_ev_count; ob_count = s_ob_count; ckpt_off = s_ckpt_off;
                            bytes_clear(ev1_pay); bytes_push_copy(ev1_pay, s_ev1_pay, 0, bytes_len(s_ev1_pay));
                            bytes_clear(ev2_pay); bytes_push_copy(ev2_pay, s_ev2_pay, 0, bytes_len(s_ev2_pay));
                            if s_has_idem {{
                                if bytes_len(idem_k1) == 0 {{
                                    bytes_clear(idem_k1); bytes_push_copy(idem_k1, s_idem_k, 0, bytes_len(s_idem_k));
                                    bytes_clear(idem_v1); bytes_push_copy(idem_v1, s_idem_v, 0, bytes_len(s_idem_v));
                                }} else {{
                                    bytes_clear(idem_k2); bytes_push_copy(idem_k2, s_idem_k, 0, bytes_len(s_idem_k));
                                    bytes_clear(idem_v2); bytes_push_copy(idem_v2, s_idem_v, 0, bytes_len(s_idem_v));
                                }}
                            }}
                            w_cmd_done(out, "COMMIT"); w_ready(out, 73);
                        }} else if contains_str(last_sql, "ROLLBACK") {{
                            w_cmd_done(out, "ROLLBACK"); w_ready(out, 73);
                        }} else if contains_str(last_sql, "UPDATE caiman_fence") {{
                            let ep = parse_ascii_int(extract_bind_param(last_bind, 1));
                            if ep < s_fence_epoch {{
                                w_cmd_done(out, "UPDATE 0"); w_ready(out, 84);
                            }} else {{
                                s_fence_epoch = ep;
                                w_cmd_done(out, "UPDATE 1"); w_ready(out, 84);
                            }}
                        }} else if contains_str(last_sql, "SELECT result FROM caiman_idem") {{
                            let ik = extract_bind_param(last_bind, 0);
                            w_row_desc_1(out, "result");
                            if bytes_len(idem_k1) > 0 && bytes_len(ik) == bytes_len(idem_k1) && bytes_eq(ik, 0, idem_k1, 0, bytes_len(ik)) {{
                                w_data_row_1(out, idem_v1); w_cmd_done(out, "SELECT 1");
                            }} else if bytes_len(idem_k2) > 0 && bytes_len(ik) == bytes_len(idem_k2) && bytes_eq(ik, 0, idem_k2, 0, bytes_len(ik)) {{
                                w_data_row_1(out, idem_v2); w_cmd_done(out, "SELECT 1");
                            }} else {{
                                w_cmd_done(out, "SELECT 0");
                            }}
                            w_ready(out, 84);
                        }} else if contains_str(last_sql, "INSERT INTO caiman_idem") {{
                            s_has_idem = true;
                            let pk = extract_bind_param(last_bind, 0);
                            let pv = extract_bind_param(last_bind, 1);
                            bytes_clear(s_idem_k); bytes_push_copy(s_idem_k, pk, 0, bytes_len(pk));
                            bytes_clear(s_idem_v); bytes_push_copy(s_idem_v, pv, 0, bytes_len(pv));
                            w_cmd_done(out, "INSERT 0 1"); w_ready(out, 84);
                        }} else if contains_str(last_sql, "WITH ev AS") {{
                            let ver = parse_ascii_int(extract_bind_param(last_bind, 1));
                            let pay = extract_bind_param(last_bind, 4);
                            if ver <= s_ev_count {{
                                w_err(out, "23505", "duplicate key caiman_events_pkey");
                                w_ready(out, 69);
                            }} else {{
                                s_ev_count = ver;
                                if ver == 1 {{ bytes_clear(s_ev1_pay); bytes_push_copy(s_ev1_pay, pay, 0, bytes_len(pay)); }}
                                else {{ bytes_clear(s_ev2_pay); bytes_push_copy(s_ev2_pay, pay, 0, bytes_len(pay)); }}
                                s_ob_count = s_ob_count + 1;
                                if contains_str(last_sql, "caiman_proj_ckpt") {{
                                    let coff = parse_ascii_int(extract_bind_param(last_bind, 12));
                                    if coff > s_ckpt_off {{ s_ckpt_off = coff; }}
                                }}
                                w_row_desc_1(out, "seq");
                                w_data_row_1(out, int_to_ascii(s_ob_count));
                                w_cmd_done(out, "SELECT 1");
                                w_ready(out, 84);
                            }}
                        }} else if contains_str(last_sql, "FROM caiman_events") {{
                            w_row_desc_n(out, 6);
                            var row1 = bytes_with_cap(64);
                            bytes_push_be(row1, 2, 6);
                            w_cell_str(row1, "acct:100"); w_cell_int(row1, 1); w_cell_int(row1, 1); w_cell_int(row1, 1); w_cell(row1, ev1_pay); w_cell_int(row1, 2);
                            w_frame(out, 68, row1);
                            var row2 = bytes_with_cap(64);
                            bytes_push_be(row2, 2, 6);
                            w_cell_str(row2, "acct:100"); w_cell_int(row2, 2); w_cell_int(row2, 2); w_cell_int(row2, 1); w_cell(row2, ev2_pay); w_cell_int(row2, 3);
                            w_frame(out, 68, row2);
                            w_cmd_done(out, "SELECT 2");
                            w_ready(out, 73);
                        }} else if contains_str(last_sql, "INSERT INTO caiman_proj_ckpt") {{
                            proj_calls = proj_calls + 1;
                            w_cmd_done(out, "INSERT 0 1");
                            w_ready(out, 73);
                        }}
                        write_all_plain(c, out);
                    }}
                }}
                discard send(stats_ch, ev_count * 10000 + ob_count * 1000 + ckpt_off * 10 + proj_calls);
            }} else {{
                discard send(stats_ch, -1);
            }}
            discard c.close();
        }},
        Err(_) => {{ discard send(stats_ch, -2); }},
    }}
    discard ln.close();
}}

fn run_t2_client(port: Int) with Foreign[Crypto], Net, Spawn, Suspend, Clock {{
    let ln = match tcp_listen_at("127.0.0.1", port) {{ Ok(l) => l, Err(_) => {{ print("listen_fail"); return {{}}; }} }};
    let stats_ch = channel(1, Block);
    let hs = spawn pg_acid_server(ln, stats_ch);

    let pg = match pg_connect("127.0.0.1", port, "caiman", "ledger", classify("cqrs_pw"), 5000) {{
        Ok(c) => c, Err(_) => {{ print("connect_fail"); hs.join(); return {{}}; }}
    }};

    // 1. Single-tx full ACID commit: caiman_events + caiman_outbox + caiman_proj_ckpt (0 2PC)
    let f1 = PgFenceCtx {{ fence_key: "acct:100", epoch: 2, idem_key: "tx-1", deadline_ms: 5000 }};
    let cmd1 = PgAppendCmd {{
        stream_id: "acct:100",
        expected_ver: 0,
        ev_rec: PodEventRec {{ version: 1, event_type: 1, schema_ver: 1, fencing_epoch: 2, arg0: 100, arg1: 840, arg2: 0, arg3: 0 }},
        payload: bytes_from_str("open:100"),
        topic: "ledger.events",
        partition_key: "0",
        producer_id: 1048576,
    }};
    let ok_full = match cqrs_pg_commit_full_tx(pg, f1, cmd1, "proj_bal", 0, 10) {{
        Ok(b) => bytes_eq_str(b, "1"),
        Err(_) => false,
    }};

    // 2. Duplicate idem_key replay -> cached result "1", 0 duplicate writes
    let ok_replay = match cqrs_pg_commit_full_tx(pg, f1, cmd1, "proj_bal", 0, 10) {{
        Ok(b) => bytes_eq_str(b, "1"),
        Err(_) => false,
    }};

    // 3. Optimistic concurrency conflict (expected_ver=0 collides with version 1 -> 23505)
    let f_dup = PgFenceCtx {{ fence_key: "acct:100", epoch: 2, idem_key: "tx-dup-ver", deadline_ms: 5000 }};
    let ok_occ = match cqrs_pg_append_and_outbox(pg, f_dup, cmd1) {{
        Err(PgError::Constraint(23505)) => true,
        _ => false,
    }};

    // 4. Advance epoch to 3 and append version 2
    let f2 = PgFenceCtx {{ fence_key: "acct:100", epoch: 3, idem_key: "tx-2", deadline_ms: 5000 }};
    let cmd2 = PgAppendCmd {{
        stream_id: "acct:100",
        expected_ver: 1,
        ev_rec: PodEventRec {{ version: 2, event_type: 2, schema_ver: 1, fencing_epoch: 3, arg0: 100, arg1: 500, arg2: 0, arg3: 0 }},
        payload: bytes_from_str("hold:500"),
        topic: "ledger.events",
        partition_key: "0",
        producer_id: 1048576,
    }};
    let ok_ev2 = match cqrs_pg_append_and_outbox(pg, f2, cmd2) {{
        Ok(b) => bytes_eq_str(b, "2"),
        Err(_) => false,
    }};

    // 5. Zombie writer at stale epoch 2 < 3 rejected with Err(PgError::Fenced)
    let f_zombie = PgFenceCtx {{ fence_key: "acct:100", epoch: 2, idem_key: "tx-zombie", deadline_ms: 5000 }};
    let cmd3 = PgAppendCmd {{
        stream_id: "acct:100",
        expected_ver: 2,
        ev_rec: PodEventRec {{ version: 3, event_type: 3, schema_ver: 1, fencing_epoch: 2, arg0: 100, arg1: 500, arg2: 0, arg3: 0 }},
        payload: bytes_from_str("cap:500"),
        topic: "ledger.events",
        partition_key: "0",
        producer_id: 1048576,
    }};
    let ok_zombie = match cqrs_pg_append_and_outbox(pg, f_zombie, cmd3) {{
        Err(PgError::Fenced) => true,
        _ => false,
    }};

    // 6. Load committed events back
    let ok_load = match cqrs_pg_load_events(pg, "acct:100", 0, 10, 5000) {{
        Ok(rows) => {{
            let c = pg_rows_count(rows) == 2;
            let v1 = match pg_rows_int(rows, 0, 1) {{ Ok(1) => true, _ => false }};
            let v2 = match pg_rows_int(rows, 1, 1) {{ Ok(2) => true, _ => false }};
            let p2 = match pg_rows_bytes(rows, 1, 4) {{ Ok(b) => bytes_eq_str(b, "hold:500"), Err(_) => false }};
            c && v1 && v2 && p2
        }},
        Err(_) => false,
    }};

    // 7. Static Registry CQRS_PG_PROJECTORS dispatch (all 6 CQRS_EV_* types 1..6 + unknown 99)
    let env1 = EventEnvelope {{ stream_id: "acct:100", version: 1, event_type: 1, schema_ver: 1, fencing_epoch: 2, arg0: 100, arg1: 840, arg2: 0, arg3: 0 }};
    let env2 = EventEnvelope {{ stream_id: "acct:100", version: 2, event_type: 2, schema_ver: 1, fencing_epoch: 3, arg0: 100, arg1: 500, arg2: 0, arg3: 0 }};
    let env3 = EventEnvelope {{ stream_id: "acct:100", version: 3, event_type: 3, schema_ver: 1, fencing_epoch: 3, arg0: 100, arg1: 500, arg2: 0, arg3: 0 }};
    let env4 = EventEnvelope {{ stream_id: "acct:100", version: 4, event_type: 4, schema_ver: 1, fencing_epoch: 3, arg0: 100, arg1: 100, arg2: 0, arg3: 0 }};
    let env5 = EventEnvelope {{ stream_id: "acct:100", version: 5, event_type: 5, schema_ver: 1, fencing_epoch: 3, arg0: 100, arg1: 50, arg2: 0, arg3: 0 }};
    let env6 = EventEnvelope {{ stream_id: "acct:100", version: 6, event_type: 6, schema_ver: 1, fencing_epoch: 3, arg0: 101, arg1: 25, arg2: 0, arg3: 0 }};
    let env_unk = EventEnvelope {{ stream_id: "acct:100", version: 7, event_type: 99, schema_ver: 1, fencing_epoch: 3, arg0: 0, arg1: 0, arg2: 0, arg3: 0 }};
    let ok_reg = (match cqrs_pg_project_dispatch(pg, env1) {{ Ok(1) => true, _ => false }})
        && (match cqrs_pg_project_dispatch(pg, env2) {{ Ok(1) => true, _ => false }})
        && (match cqrs_pg_project_dispatch(pg, env3) {{ Ok(1) => true, _ => false }})
        && (match cqrs_pg_project_dispatch(pg, env4) {{ Ok(1) => true, _ => false }})
        && (match cqrs_pg_project_dispatch(pg, env5) {{ Ok(1) => true, _ => false }})
        && (match cqrs_pg_project_dispatch(pg, env6) {{ Ok(1) => true, _ => false }})
        && (match cqrs_pg_project_dispatch(pg, env_unk) {{ Ok(0) => true, _ => false }});

    // 8. Boundary guards: expected_ver == INT64_MAX -> Err(PgError::Protocol); out-of-range ts_ms -> empty batch
    let cmd_ovf = PgAppendCmd {{
        stream_id: "acct:100",
        expected_ver: 9223372036854775807,
        ev_rec: PodEventRec {{ version: 1, event_type: 1, schema_ver: 1, fencing_epoch: 3, arg0: 0, arg1: 0, arg2: 0, arg3: 0 }},
        payload: bytes_from_str("x"),
        topic: "ledger.events",
        partition_key: "0",
        producer_id: 1048576,
    }};
    let ok_ovf = match cqrs_pg_append_and_outbox(pg, f1, cmd_ovf) {{ Err(PgError::Protocol) => true, _ => false }};
    let bad_row = OutboxRow {{ seq: 0, topic: "ledger.events", partition_id: 0, event_type: 1, schema_ver: 1, payload: bytes_from_str("x"), producer_id: 1048576, producer_epoch: 1 }};
    let ok_bad_batch = bytes_len(cqrs_outbox_build_s1_batch(bad_row, 9223372036854775807)) == 0;

    discard pg_close(pg);
    let srv_code = recv(stats_ch);
    hs.join();
    // ev_count=2, ob_count=2, ckpt_off=10, proj_calls=6 => 22106
    print(ok_full, ok_replay, ok_occ, ok_ev2, ok_zombie, ok_load, ok_reg, ok_ovf, ok_bad_batch, srv_code);
}}

pub fn main() with Foreign[Crypto], Net, Spawn, Suspend, Clock {{
    let hc = spawn run_t2_client({port});
    hc.join();
}}
"#,
        pg_helpers = pg_wire_helpers()
    );
    write_app(&dir, &main_cm);
    run_both_builds(&dir, "true true true true true true true true true 22106\n");
}

#[test]
fn t3_outbox_s1_relay_crash_before_mark_published_and_epoch_fencing() {
    let ports = free_ports(2);
    let pg_port = ports[0];
    let broker_port = ports[1];
    let dir = scratch("t3_outbox_s1_relay");
    let main_cm = format!(
        r#"
import std.io;
import std.data;
import std.classified;
import std.kafka;
import std.kafkanet;
import std.crypto.crypto;
import std.postgres.wire_v3;
import std.postgres.scram;
import std.postgres.postgres;
import std.cqrs_pg.pg_store;
import std.cqrs_pg.outbox;

{pg_helpers}
{s1_helpers}

fn pg_outbox_server(ln: Listener, done_ch: Channel[Int]) with Net, Suspend {{
    match tcp_accept(ln) {{
        Ok(c) => {{
            if srv_trust_startup(c) {{
                var published = false;
                var crash_first_mark = true;
                var mark_attempts = 0;
                var last_sql = bytes_new(0);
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
                        var out = bytes_with_cap(256);
                        if contains_str(last_sql, "FROM caiman_outbox") {{
                            w_row_desc_n(out, 8);
                            if !published {{
                                var row = bytes_with_cap(128);
                                bytes_push_be(row, 2, 8);
                                w_cell_int(row, 1);
                                w_cell_str(row, "ledger.events");
                                w_cell_str(row, "0");
                                w_cell_int(row, 2);
                                w_cell_int(row, 1);
                                w_cell_str(row, "hold:500");
                                w_cell_int(row, 1048576);
                                w_cell_int(row, 3);
                                w_frame(out, 68, row);
                                w_cmd_done(out, "SELECT 1");
                            }} else {{
                                w_cmd_done(out, "SELECT 0");
                            }}
                            w_ready(out, 73);
                        }} else if contains_str(last_sql, "UPDATE caiman_outbox SET published = TRUE") {{
                            mark_attempts = mark_attempts + 1;
                            if crash_first_mark {{
                                // Simulate crash after broker/s1 quorum ack and BEFORE mark_published commits.
                                crash_first_mark = false;
                                w_err(out, "40001", "simulated crash before mark published");
                                w_ready(out, 73);
                            }} else {{
                                published = true;
                                w_cmd_done(out, "UPDATE 1");
                                w_ready(out, 73);
                            }}
                        }}
                        write_all_plain(c, out);
                    }}
                }}
                discard send(done_ch, (if published {{ 100 }} else {{ 0 }}) + mark_attempts);
            }} else {{
                discard send(done_ch, -1);
            }}
            discard c.close();
        }},
        Err(_) => {{ discard send(done_ch, -2); }},
    }}
    discard ln.close();
}}

fn run_t3_client(pg_port: Int, broker_port: Int) with Foreign[Crypto], Net, Spawn, Suspend, Clock {{
    let pg_ln = match tcp_listen_at("127.0.0.1", pg_port) {{ Ok(l) => l, Err(_) => {{ print("pg_ln_fail"); return {{}}; }} }};
    let bk_ln = match tcp_listen_at("127.0.0.1", broker_port) {{ Ok(l) => l, Err(_) => {{ discard pg_ln.close(); print("bk_ln_fail"); return {{}}; }} }};
    let pg_done = channel(1, Block);
    let bk_stats = channel(1, Block);
    let h_pg = spawn pg_outbox_server(pg_ln, pg_done);
    let h_bk = spawn s1_broker_loop(bk_ln, 0, bk_stats);

    let pg = match pg_connect("127.0.0.1", pg_port, "caiman", "ledger", classify("pw"), 5000) {{
        Ok(c) => c, Err(_) => {{ print("pg_conn_fail"); h_pg.join(); h_bk.join(); return {{}}; }}
    }};
    let bk = match kn_connect("127.0.0.1", broker_port) {{
        Ok(c) => c, Err(_) => {{ print("bk_conn_fail"); discard pg_close(pg); h_pg.join(); h_bk.join(); return {{}}; }}
    }};
    var kn_st = kn_state_new();

    // 1. First relay attempt: broker/s1 quorum acks at offset 0, then simulated crash before mark_published!
    let ok_crash1 = match cqrs_outbox_relay_once(pg, bk, kn_st, 16, 5000) {{
        Err(PgError::Serialization) => true,
        _ => false,
    }};

    // 2. Restarted relay: re-fetches seq=1, resends identical (pid, epoch, seq) -> broker/s1 deduplicates (0 dup appends!) and Postgres marks published=TRUE!
    let ok_recover = match cqrs_outbox_relay_once(pg, bk, kn_st, 16, 5000) {{
        Ok(1) => true,
        _ => false,
    }};

    // 3. Third relay: 0 unpublished rows remaining.
    let ok_empty = match cqrs_outbox_relay_once(pg, bk, kn_st, 16, 5000) {{
        Ok(0) => true,
        _ => false,
    }};

    // 4. Stale producerEpoch (2 < 3) rejected by broker/s1 with error 47 -> Err(PgError::Fenced).
    let stale_row = OutboxRow {{
        seq: 2,
        topic: "ledger.events",
        partition_id: 0,
        event_type: 2,
        schema_ver: 1,
        payload: bytes_from_str("zombie"),
        producer_id: 1048576,
        producer_epoch: 2,
    }};
    let ok_fenced47 = match cqrs_outbox_publish_s1(bk, kn_st, stale_row, 5000) {{
        Err(PgError::Fenced) => true,
        _ => false,
    }};

    // 5. Higher producerEpoch (4 > 3) takes over cleanly and yields unforgeable FencedCommitProof.
    let new_row = OutboxRow {{
        seq: 0,
        topic: "ledger.events",
        partition_id: 0,
        event_type: 3,
        schema_ver: 1,
        payload: bytes_from_str("takeover"),
        producer_id: 1048576,
        producer_epoch: 4,
    }};
    let ok_takeover = match cqrs_outbox_publish_s1(bk, kn_st, new_row, 5000) {{
        Ok(proof) => cqrs_pg_proof_offset(proof) == 1 && cqrs_pg_proof_epoch(proof) == 4 && cqrs_pg_proof_partition(proof) == 0,
        Err(_) => false,
    }};

    discard bk.close();
    discard pg_close(pg);
    let pg_code = recv(pg_done);
    let bk_code = recv(bk_stats);
    h_pg.join();
    h_bk.join();
    // pg_code = 102 (published=true, 2 mark attempts)
    // bk_code = appends(2)*10000 + dedups(1)*100 + fenced_47(1)*10 + bad_crc(0) = 20110
    print(ok_crash1, ok_recover, ok_empty, ok_fenced47, ok_takeover, pg_code, bk_code);
}}

pub fn main() with Foreign[Crypto], Net, Spawn, Suspend, Clock {{
    let hc = spawn run_t3_client({pg_port}, {broker_port});
    hc.join();
}}
"#,
        pg_helpers = pg_wire_helpers(),
        s1_helpers = s1_broker_helpers()
    );
    write_app(&dir, &main_cm);
    run_both_builds(&dir, "true true true true true 102 20110\n");
}

#[test]
fn t4_monotonic_projection_checkpoint_and_zero_leaks_on_drain() {
    let ports = free_ports(3);
    let pg_port = ports[0];
    let bk_port = ports[1];
    let uw_port = ports[2];
    let dir = scratch("t4_monotonic_ckpt_drain");
    let main_cm = format!(
        r#"
import std.io;
import std.data;
import std.classified;
import std.kafka;
import std.kafkanet;
import std.crypto.crypto;
import std.postgres.wire_v3;
import std.postgres.scram;
import std.postgres.postgres;
import std.postgres.fenced;
import std.cqrs_pg.pg_store;
import std.cqrs_pg.outbox;

{pg_helpers}
{s1_helpers}

fn pg_ckpt_server(ln: Listener, done_ch: Channel[Int]) with Net, Suspend {{
    match tcp_accept(ln) {{
        Ok(c) => {{
            if srv_trust_startup(c) {{
                var fence_epoch = 5;
                var cur_ckpt = -1;
                var s_ckpt = -1;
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
                        var z = 0; while z < bytes_len(body) && widen(bytes_get(body, z)) != 0 {{ z = z + 1; }} z = z + 1;
                        var z2 = z; while z2 < bytes_len(body) && widen(bytes_get(body, z2)) != 0 {{ z2 = z2 + 1; }}
                        bytes_clear(last_sql); bytes_push_copy(last_sql, body, z, z2 - z);
                    }} else if tag == 66 {{
                        bytes_clear(last_bind); bytes_push_copy(last_bind, body, 0, bytes_len(body));
                    }} else if tag == 83 {{
                        var out = bytes_with_cap(128);
                        if contains_str(last_sql, "BEGIN") {{
                            s_ckpt = cur_ckpt; w_cmd_done(out, "BEGIN"); w_ready(out, 84);
                        }} else if contains_str(last_sql, "COMMIT") {{
                            cur_ckpt = s_ckpt; w_cmd_done(out, "COMMIT"); w_ready(out, 73);
                        }} else if contains_str(last_sql, "ROLLBACK") {{
                            w_cmd_done(out, "ROLLBACK"); w_ready(out, 73);
                        }} else if contains_str(last_sql, "UPDATE caiman_fence") {{
                            let ep = parse_ascii_int(extract_bind_param(last_bind, 1));
                            if ep < fence_epoch {{ w_cmd_done(out, "UPDATE 0"); }}
                            else {{ fence_epoch = ep; w_cmd_done(out, "UPDATE 1"); }}
                            w_ready(out, 84);
                        }} else if contains_str(last_sql, "SELECT result FROM caiman_idem") {{
                            w_row_desc_1(out, "result"); w_cmd_done(out, "SELECT 0"); w_ready(out, 84);
                        }} else if contains_str(last_sql, "INSERT INTO caiman_idem") {{
                            w_cmd_done(out, "INSERT 0 1"); w_ready(out, 84);
                        }} else if contains_str(last_sql, "INSERT INTO caiman_proj_ckpt") {{
                            let new_off = parse_ascii_int(extract_bind_param(last_bind, 2));
                            w_row_desc_1(out, "last_offset");
                            if new_off > s_ckpt {{
                                s_ckpt = new_off;
                                w_data_row_1(out, int_to_ascii(s_ckpt));
                                w_cmd_done(out, "INSERT 0 1");
                            }} else {{
                                w_cmd_done(out, "INSERT 0 0");
                            }}
                            w_ready(out, 84);
                        }}
                        write_all_plain(c, out);
                    }}
                }}
                discard send(done_ch, cur_ckpt);
            }} else {{
                discard send(done_ch, -1);
            }}
            discard c.close();
        }},
        Err(_) => {{ discard send(done_ch, -2); }},
    }}
    discard ln.close();
}}

fn srv_unwind_rb(ln: Listener, rb_ch: Channel[Int]) with Net, Suspend {{
    match tcp_accept(ln) {{
        Ok(c) => {{
            if srv_trust_startup(c) {{
                var buf = bytes_new(0);
                var tmp = bytes_new(4096);
                var saw_rb = false;
                while true {{
                    match tcp_read(c, tmp, 0, 4096) {{
                        Ok(k) => {{
                            if k <= 0 {{ break; }}
                            bytes_push_copy(buf, tmp, 0, k);
                            if contains_str(buf, "BEGIN") {{
                                var out = bytes_with_cap(64); w_cmd_done(out, "BEGIN"); w_ready(out, 84);
                                write_all_plain(c, out);
                                bytes_clear(buf);
                            }} else if contains_str(buf, "ROLLBACK") {{
                                saw_rb = true;
                                break;
                            }}
                        }},
                        Err(_) => {{ break; }},
                    }}
                }}
                discard send(rb_ch, if saw_rb {{ 1 }} else {{ 0 }});
            }} else {{
                discard send(rb_ch, 0);
            }}
            discard c.close();
        }},
        Err(_) => {{ discard send(rb_ch, 0); }},
    }}
    discard ln.close();
}}

fn cancel_tx_worker(port: Int, ready_ch: Channel[Int], park_ch: Channel[Int]) with Foreign[Crypto], Net, Suspend, Clock {{
    match pg_connect("127.0.0.1", port, "caiman", "ledger", classify("pw"), 5000) {{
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

fn run_t4_client(pg_port: Int, bk_port: Int, uw_port: Int) with Foreign[Crypto], Net, Spawn, Suspend, Clock {{
    let pg_ln = match tcp_listen_at("127.0.0.1", pg_port) {{ Ok(l) => l, Err(_) => {{ print("pg_ln_fail"); return {{}}; }} }};
    let bk_ln = match tcp_listen_at("127.0.0.1", bk_port) {{ Ok(l) => l, Err(_) => {{ discard pg_ln.close(); print("bk_ln_fail"); return {{}}; }} }};
    let pg_done = channel(1, Block);
    let bk_stats = channel(1, Block);
    let h_pg = spawn pg_ckpt_server(pg_ln, pg_done);
    let h_bk = spawn s1_broker_loop(bk_ln, 10, bk_stats);

    let pg = match pg_connect("127.0.0.1", pg_port, "caiman", "ledger", classify("pw"), 5000) {{
        Ok(c) => c, Err(_) => {{ print("pg_conn_fail"); h_pg.join(); h_bk.join(); return {{}}; }}
    }};
    let bk = match kn_connect("127.0.0.1", bk_port) {{
        Ok(c) => c, Err(_) => {{ print("bk_conn_fail"); discard pg_close(pg); h_pg.join(); h_bk.join(); return {{}}; }}
    }};
    var kn_st = kn_state_new();

    // Obtain genuine FencedCommitProofs from broker/s1 at offsets 10, 11 (and 10 dedup).
    let r10 = OutboxRow {{ seq: 0, topic: "ledger.events", partition_id: 0, event_type: 1, schema_ver: 1, payload: bytes_from_str("e10"), producer_id: 2097152, producer_epoch: 5 }};
    let p10 = match cqrs_outbox_publish_s1(bk, kn_st, r10, 5000) {{ Ok(p) => p, Err(_) => {{ print("p10_fail"); discard bk.close(); discard pg_close(pg); h_pg.join(); h_bk.join(); return {{}}; }} }};
    let r11 = OutboxRow {{ seq: 1, topic: "ledger.events", partition_id: 0, event_type: 2, schema_ver: 1, payload: bytes_from_str("e11"), producer_id: 2097152, producer_epoch: 5 }};
    let p11 = match cqrs_outbox_publish_s1(bk, kn_st, r11, 5000) {{ Ok(p) => p, Err(_) => {{ print("p11_fail"); discard bk.close(); discard pg_close(pg); h_pg.join(); h_bk.join(); return {{}}; }} }};
    let p10_dup = match cqrs_outbox_publish_s1(bk, kn_st, r10, 5000) {{ Ok(p) => p, Err(_) => {{ print("p10d_fail"); discard bk.close(); discard pg_close(pg); h_pg.join(); h_bk.join(); return {{}}; }} }};

    // 1. Advance checkpoint to 10 -> Ok(true)
    let ok_adv10 = match cqrs_pg_update_ckpt(pg, PgFenceCtx {{ fence_key: "proj:0", epoch: 5, idem_key: "ck-1", deadline_ms: 5000 }}, p10, "proj_bal") {{
        Ok(true) => true, _ => false,
    }};
    // 2. Duplicate offset 10 -> monotonic WHERE ignores -> Ok(false)
    let ok_dup10 = match cqrs_pg_update_ckpt(pg, PgFenceCtx {{ fence_key: "proj:0", epoch: 5, idem_key: "ck-2", deadline_ms: 5000 }}, p10_dup, "proj_bal") {{
        Ok(false) => true, _ => false,
    }};
    // 3. Advance checkpoint to 11 -> Ok(true)
    let ok_adv11 = match cqrs_pg_update_ckpt(pg, PgFenceCtx {{ fence_key: "proj:0", epoch: 5, idem_key: "ck-3", deadline_ms: 5000 }}, p11, "proj_bal") {{
        Ok(true) => true, _ => false,
    }};
    // 4. Stale older offset 10 (< 11) -> monotonic WHERE refuses regression -> Ok(false)
    let ok_stale10 = match cqrs_pg_update_ckpt(pg, PgFenceCtx {{ fence_key: "proj:0", epoch: 5, idem_key: "ck-4", deadline_ms: 5000 }}, p10, "proj_bal") {{
        Ok(false) => true, _ => false,
    }};
    // 5. Proof with epoch 5 < fctx.epoch 6 -> Err(PgError::Fenced)
    let ok_stale_ep = match cqrs_pg_update_ckpt(pg, PgFenceCtx {{ fence_key: "proj:0", epoch: 6, idem_key: "ck-5", deadline_ms: 5000 }}, p11, "proj_bal") {{
        Err(PgError::Fenced) => true, _ => false,
    }};

    discard bk.close();
    discard pg_close(pg);
    let final_ckpt = recv(pg_done);
    let bk_code = recv(bk_stats);
    h_pg.join();
    h_bk.join();

    // 6. Cooperative cancel unwind cleans up open PgTx + sends ROLLBACK with 0 leaked blocks
    let uw_ln = match tcp_listen_at("127.0.0.1", uw_port) {{ Ok(l) => l, Err(_) => {{ print("uw_ln_fail"); return {{}}; }} }};
    let rb_ch = channel(1, Block);
    let ready_ch = channel(1, Block);
    let park_ch = channel(1, Block);
    let h_uw = spawn srv_unwind_rb(uw_ln, rb_ch);
    let h_w = spawn cancel_tx_worker(uw_port, ready_ch, park_ch);
    let began = recv(ready_ch);
    cancel(h_w);
    let saw_rb = recv(rb_ch);
    h_uw.join();

    // final_ckpt = 11, bk_code = 20100 (2 appends, 1 dedup, 0 fenced, 0 bad crc)
    print(ok_adv10, ok_dup10, ok_adv11, ok_stale10, ok_stale_ep, final_ckpt, bk_code, began == 1, saw_rb == 1);
}}

pub fn main() with Foreign[Crypto], Net, Spawn, Suspend, Clock {{
    let hc = spawn run_t4_client({pg_port}, {bk_port}, {uw_port});
    hc.join();
}}
"#,
        pg_helpers = pg_wire_helpers(),
        s1_helpers = s1_broker_helpers()
    );
    write_app(&dir, &main_cm);
    run_both_builds(&dir, "true true true true true 11 20100 true true\n");
}
