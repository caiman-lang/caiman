//! Multi-part and span I/O writer tests and Fetch-shaped vectored writev benchmark (B-2426).
//! Covers std/io.cm (`io_tcp_write_parts`, `io_file_write_parts`, `io_tcp_write_spans`, `io_file_write_spans`)
//! on both engines (`--engine interp` and sanitized C with ASan+UBSan+LSan), steady-state `CAIMAN_STATS=1`,
//! and runtime `rt_tcp_writev` / `rt_file_writev` copy-avoidance benchmark.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

const SAN_FLAGS: &[&str] = &[
    "-O0",
    "-g",
    "-ffp-contract=off",
    "-fsanitize=address,undefined",
    "-fno-sanitize-recover=undefined",
    "-Wall",
    "-Wextra",
    "-Werror",
];

const OPT_FLAGS: &[&str] = &["-O2", "-Wall", "-Werror"];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").canonicalize().expect("repo root")
}

fn scratch() -> PathBuf {
    common::private_dir(&repo_root().join("scratch/io_write_parts"), "run")
}

fn cc_bin() -> String {
    std::env::var("CC").unwrap_or_else(|_| "cc".to_string())
}

fn is_clang(cc: &str) -> bool {
    Command::new(cc)
        .arg("--version")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("clang"))
        .unwrap_or(false)
}

fn build_cm(name: &str, src: &str, flags: &[&str]) -> (PathBuf, PathBuf) {
    let dir = scratch();
    let cm_path = dir.join(format!("{name}.cm"));
    let c_path = dir.join(format!("{name}.c"));
    let bin_path = dir.join(name);
    fs::write(&cm_path, src).expect("write .cm");
    let emit = Command::new(BIN)
        .arg("--emit-c")
        .arg(&cm_path)
        .arg("-o")
        .arg(&c_path)
        .output()
        .expect("emit-c");
    assert!(
        emit.status.success(),
        "--emit-c {name} failed:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );
    let cc = cc_bin();
    let mut cmd = Command::new(&cc);
    cmd.args(flags)
        .arg("-Wno-unused-parameter")
        .arg("-Wno-missing-field-initializers");
    if is_clang(&cc) {
        cmd.arg("-Wno-unknown-warning-option");
    }
    cmd.arg("-o").arg(&bin_path).arg(&c_path).arg("-lm");
    let out = cmd.output().expect("cc .c");
    assert!(
        out.status.success(),
        "cc {name} failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    (cm_path, bin_path)
}

fn run_bin(bin: &Path, args: &[&str], envs: &[(&str, &str)], san: bool) -> (String, String, i32) {
    let mut cmd = Command::new(bin);
    cmd.args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    if san {
        cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    }
    let out = common::output_within(&mut cmd, common::scaled(90), &bin.display().to_string())
        .unwrap_or_else(|e| panic!("{e}"));
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    if let Some(setup_err) = common::sanitizer_setup_error(&stderr) {
        panic!("{setup_err}");
    }
    if san {
        assert!(
            !stderr.contains("AddressSanitizer")
                && !stderr.contains("LeakSanitizer")
                && !stderr.contains("runtime error:"),
            "sanitizer error in {}:\nstdout:\n{stdout}\nstderr:\n{stderr}",
            bin.display()
        );
    }
    (stdout, stderr, out.status.code().unwrap_or(-1))
}

fn run_interp(cm_path: &Path, args: &[&str]) -> (String, String, i32) {
    let mut cmd = Command::new(BIN);
    cmd.env_remove("CAIMAN_TRACE").arg(cm_path);
    if !args.is_empty() {
        cmd.arg("--").args(args);
    }
    let out = common::output_within(&mut cmd, common::scaled(90), &cm_path.display().to_string())
        .unwrap_or_else(|e| panic!("{e}"));
    (
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
        out.status.code().unwrap_or(-1),
    )
}

fn stat_val(stderr: &str, key: &str) -> Option<u64> {
    let line = stderr.lines().find(|l| l.starts_with("stats:"))?;
    let needle = format!("{key}=");
    let rest = line.split(&needle).nth(1)?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

#[test]
fn io_file_write_parts_and_spans_both_engines_parity() {
    let cm = r#"
import std.io;
import std.data;

fn code_of(r: Result[IoErr, Int]): Int {
    match r {
        Ok(n) => n,
        Err(IoErr::Closed) => -1,
        Err(IoErr::Short) => -2,
        Err(IoErr::Failed) => -3,
        Err(IoErr::Full) => -4,
    }
}

fn run_file_tests(p_parts: Str, p_concat: Str, p_spans: Str): Result[IoError, Int] with Disk {
    // 1. Multi-part vb_ buffer (header + empty + 4 batches) vs concatenation.
    var vb = vb_new(256);
    var cat = bytes_with_cap(256);
    let h = bytes_from_str("HDR:");
    let empty = bytes_new(0);
    let b1 = bytes_from_str("alpha-");
    let b2 = bytes_from_str("beta-");
    let b3 = bytes_from_str("gamma-");
    let b4 = bytes_from_str("delta");
    discard vb_push(vb, h);
    discard vb_push(vb, empty);
    discard vb_push(vb, b1);
    discard vb_push(vb, b2);
    discard vb_push(vb, b3);
    discard vb_push(vb, b4);
    io_w_bytes(cat, h);
    io_w_bytes(cat, b1);
    io_w_bytes(cat, b2);
    io_w_bytes(cat, b3);
    io_w_bytes(cat, b4);

    let f1 = match file_create(p_parts) { Ok(f) => f, Err(e) => { return Err(e); } };
    let w1 = code_of(io_file_write_parts(f1, vb));
    // Empty vb_ on writable file is Ok(0).
    let evb = vb_new(16);
    let w_empty = code_of(io_file_write_parts(f1, evb));
    // Malformed vb_ inputs must fail with Err(Failed) and write 0 bytes.
    let bad_short = bytes_from_str("1234");
    var bad_trunc = bytes_new(12);
    bytes_put_be(bad_trunc, 0, 8, 1);
    bytes_put_be(bad_trunc, 8, 4, 99);
    var bad_trail = bytes_new(10);
    bytes_put_be(bad_trail, 0, 8, 0);
    let m1 = code_of(io_file_write_parts(f1, bad_short));
    let m2 = code_of(io_file_write_parts(f1, bad_trunc));
    let m3 = code_of(io_file_write_parts(f1, bad_trail));
    discard f1.close();

    // Concatenation reference file.
    let f2 = match file_create(p_concat) { Ok(f) => f, Err(e) => { return Err(e); } };
    let w2 = code_of(io_file_append_all(f2, cat));
    discard f2.close();

    // Read-only file must fail even on empty vb_ and empty spans!
    let fro = match file_open_read(p_parts) { Ok(f) => f, Err(e) => { return Err(e); } };
    let ro_empty_parts = code_of(io_file_write_parts(fro, evb));
    let empty_spans: Vec[IoPart] = [];
    let ro_empty_spans = code_of(io_file_write_spans(fro, cat, empty_spans));
    discard fro.close();

    // 2. Spans over shared slab (including out-of-order, repeated, zero-length, and OOB rejection).
    let slab = bytes_from_str("0123456789ABCDEF");
    let spans: Vec[IoPart] = [
        IoPart { off: 10, len: 6 },
        IoPart { off: 0, len: 0 },
        IoPart { off: 0, len: 4 },
        IoPart { off: 16, len: 0 },
        IoPart { off: 4, len: 6 }
    ];
    let f3 = match file_create(p_spans) { Ok(f) => f, Err(e) => { return Err(e); } };
    let ws = code_of(io_file_write_spans(f3, slab, spans));
    let bad_oob1: Vec[IoPart] = [IoPart { off: -1, len: 2 }];
    let bad_oob2: Vec[IoPart] = [IoPart { off: 12, len: 5 }];
    let bad_oob3: Vec[IoPart] = [IoPart { off: 0, len: -1 }];
    let sb1 = code_of(io_file_write_spans(f3, slab, bad_oob1));
    let sb2 = code_of(io_file_write_spans(f3, slab, bad_oob2));
    let sb3 = code_of(io_file_write_spans(f3, slab, bad_oob3));
    discard f3.close();

    // Read back both files and verify bit-exact parity.
    let r_parts = match io_file_read_path(p_parts, 256) { Ok(b) => b, Err(_) => bytes_new(0) };
    let r_concat = match io_file_read_path(p_concat, 256) { Ok(b) => b, Err(_) => bytes_new(0) };
    let r_spans = match io_file_read_path(p_spans, 256) { Ok(b) => b, Err(_) => bytes_new(0) };
    let want_parts = bytes_from_str("HDR:alpha-beta-gamma-delta");
    let want_spans = bytes_from_str("ABCDEF0123456789");

    let peq = bytes_len(r_parts) == bytes_len(r_concat)
        && bytes_len(r_parts) == bytes_len(want_parts)
        && bytes_eq(r_parts, 0, r_concat, 0, bytes_len(r_parts))
        && bytes_eq(r_parts, 0, want_parts, 0, bytes_len(want_parts));
    let seq = bytes_len(r_spans) == bytes_len(want_spans)
        && bytes_eq(r_spans, 0, want_spans, 0, bytes_len(r_spans));
    print("parts_eq", peq, w1, w2, w_empty);
    print("malformed", m1, m2, m3);
    print("readonly", ro_empty_parts, ro_empty_spans);
    print("spans_eq", seq, ws, sb1, sb2, sb3);
    Ok(0)
}

pub fn main() with Disk {
    discard run_file_tests(arg(0), arg(1), arg(2));
}
"#;
    let dir = scratch();
    let (cm_path, bin_path) = build_cm("file_parts_parity", cm, SAN_FLAGS);

    let p1_c = dir.join("c_parts.bin");
    let p2_c = dir.join("c_concat.bin");
    let p3_c = dir.join("c_spans.bin");
    let (out_c, err_c, code_c) = run_bin(
        &bin_path,
        &[p1_c.to_str().unwrap(), p2_c.to_str().unwrap(), p3_c.to_str().unwrap()],
        &[],
        true,
    );
    assert_eq!(code_c, 0, "C stderr:\n{err_c}");

    let p1_i = dir.join("i_parts.bin");
    let p2_i = dir.join("i_concat.bin");
    let p3_i = dir.join("i_spans.bin");
    let (out_i, err_i, code_i) = run_interp(
        &cm_path,
        &[p1_i.to_str().unwrap(), p2_i.to_str().unwrap(), p3_i.to_str().unwrap()],
    );
    assert_eq!(code_i, 0, "interp stderr:\n{err_i}");

    assert_eq!(out_i, out_c, "engine parity mismatch:\ninterp:\n{out_i}\nc:\n{out_c}");
    assert!(out_c.contains("parts_eq true 26 26 0"), "{out_c}");
    assert!(out_c.contains("malformed -3 -3 -3"), "{out_c}");
    assert!(out_c.contains("readonly -3 -3"), "{out_c}");
    assert!(out_c.contains("spans_eq true 16 -3 -3 -3"), "{out_c}");
    assert_eq!(fs::read(&p1_c).unwrap(), b"HDR:alpha-beta-gamma-delta");
    assert_eq!(fs::read(&p2_c).unwrap(), b"HDR:alpha-beta-gamma-delta");
    assert_eq!(fs::read(&p3_c).unwrap(), b"ABCDEF0123456789");
}

#[test]
fn io_tcp_write_parts_and_spans_sanitized_c_deadline_and_steady_stats() {
    let cm = r#"
import std.io;
import std.data;

fn code_of(r: Result[IoErr, Int]): Int {
    match r {
        Ok(n) => n,
        Err(IoErr::Closed) => -1,
        Err(IoErr::Short) => -2,
        Err(IoErr::Failed) => -3,
        Err(IoErr::Full) => -4,
    }
}

fn recv_exact(c: Conn, want: Int): Bytes with Net, Suspend {
    var b = bytes_with_cap(want);
    discard io_tcp_read_exact(c, b, want);
    discard c.close();
    b
}

fn build_fetch_vb(): Bytes {
    var vb = vb_new(512);
    let hdr = bytes_from_str("FETCH_HDR_0001:");
    discard vb_push(vb, hdr);
    var p = 0;
    while p < 8 {
        let piece = bytes_from_str("batch_chunk_payload_1234567890|");
        discard vb_push(vb, piece);
        p = p + 1;
    }
    vb
}

fn build_fetch_expect(): Bytes {
    var expect_parts = bytes_with_cap(512);
    io_w_bytes(expect_parts, bytes_from_str("FETCH_HDR_0001:"));
    var p = 0;
    while p < 8 {
        io_w_bytes(expect_parts, bytes_from_str("batch_chunk_payload_1234567890|"));
        p = p + 1;
    }
    expect_parts
}

fn build_spans(): Vec[IoPart] {
    [
        IoPart { off: 0, len: 7 },
        IoPart { off: 13, len: 6 },
        IoPart { off: 7, len: 6 },
        IoPart { off: 19, len: 11 }
    ]
}

fn client_parts_once(port: Int): Int with Net, Suspend, Clock {
    let vb = build_fetch_vb();
    let c = match tcp_connect(port) { Ok(v) => v, Err(_) => { return -10; } };
    let w = code_of(io_tcp_write_parts(c, vb, 2000));
    let neg = code_of(io_tcp_write_parts(c, vb, -5));
    let bad = code_of(io_tcp_write_parts(c, bytes_from_str("bad"), 1000));
    let evb = vb_new(16);
    let zero_dl = code_of(io_tcp_write_parts(c, evb, 0));
    discard c.close();
    if neg == -3 && bad == -3 && zero_dl == 0 { w } else { -20 }
}

fn client_spans_once(port: Int): Int with Net, Suspend, Clock {
    let slab = bytes_from_str("HEADER|REC01|REC02|REC03|TRAIL");
    let spans = build_spans();
    let c = match tcp_connect(port) { Ok(v) => v, Err(_) => { return -10; } };
    let w = code_of(io_tcp_write_spans(c, slab, spans, 2000));
    let bad_sp: Vec[IoPart] = [IoPart { off: 25, len: 10 }];
    let oob = code_of(io_tcp_write_spans(c, slab, bad_sp, 1000));
    let neg = code_of(io_tcp_write_spans(c, slab, spans, -1));
    discard c.close();
    if oob == -3 && neg == -3 { w } else { -20 }
}

fn steady_server(s: Conn, rounds: Int, expect_len: Int, expect_slen: Int): Int with Net, Suspend {
    var rbuf = bytes_with_cap(512);
    var ok_n = 0;
    var i = 0;
    while i < rounds {
        bytes_clear(rbuf);
        match io_tcp_read_exact(s, rbuf, expect_len) {
            Ok(_) => { ok_n = ok_n + 1; },
            Err(_) => { break; },
        }
        bytes_clear(rbuf);
        match io_tcp_read_exact(s, rbuf, expect_slen) {
            Ok(_) => { ok_n = ok_n + 1; },
            Err(_) => { break; },
        }
        i = i + 1;
    }
    discard s.close();
    ok_n
}

fn steady_client(port: Int, rounds: Int, expect_len: Int, expect_slen: Int): Int with Net, Suspend, Clock {
    let vb = build_fetch_vb();
    let slab = bytes_from_str("HEADER|REC01|REC02|REC03|TRAIL");
    let spans = build_spans();
    let c = match tcp_connect(port) { Ok(v) => v, Err(_) => { return -10; } };
    var i = 0;
    var ok_w = 0;
    while i < rounds {
        if code_of(io_tcp_write_parts(c, vb, 2000)) == expect_len { ok_w = ok_w + 1; }
        if code_of(io_tcp_write_spans(c, slab, spans, 2000)) == expect_slen { ok_w = ok_w + 1; }
        i = i + 1;
    }
    discard c.close();
    ok_w
}

fn run_tcp_tests(rounds: Int): Int with Net, Suspend, Clock, Spawn {
    let l = match tcp_listen(0) { Ok(v) => v, Err(_) => { return -1; } };
    let port = match tcp_listener_port(l) { Ok(p) => p, Err(_) => { discard l.close(); return -2; } };
    let expect_parts = build_fetch_expect();
    let expect_len = bytes_len(expect_parts);
    let expect_spans = bytes_from_str("HEADER|REC02|REC01|REC03|TRAIL");
    let expect_slen = bytes_len(expect_spans);

    let c1_h = spawn client_parts_once(port);
    let s1 = match tcp_accept(l) { Ok(c) => c, Err(_) => { discard c1_h.join(); discard l.close(); return -3; } };
    let r1_h = spawn recv_exact(s1, expect_len);
    let w1 = c1_h.join();
    let got1 = r1_h.join();

    let c2_h = spawn client_spans_once(port);
    let s2 = match tcp_accept(l) { Ok(c) => c, Err(_) => { discard c2_h.join(); discard l.close(); return -4; } };
    let r2_h = spawn recv_exact(s2, expect_slen);
    let w2 = c2_h.join();
    let got2 = r2_h.join();

    let c3_h = spawn steady_client(port, rounds, expect_len, expect_slen);
    let s3 = match tcp_accept(l) { Ok(c) => c, Err(_) => { discard c3_h.join(); discard l.close(); return -5; } };
    let srv_h = spawn steady_server(s3, rounds, expect_len, expect_slen);
    let ok_w = c3_h.join();
    let srv_ok = srv_h.join();
    discard l.close();

    let eq1 = bytes_len(got1) == expect_len && bytes_eq(got1, 0, expect_parts, 0, expect_len);
    let eq2 = bytes_len(got2) == expect_slen && bytes_eq(got2, 0, expect_spans, 0, expect_slen);
    print("tcp_parts_ok", eq1, w1, eq2, w2, ok_w, srv_ok);
    0
}

pub fn main() with Net, Suspend, Clock, Spawn {
    let rounds = match parse_int(arg(0)) { Ok(v) => v, Err(_) => 20 };
    discard run_tcp_tests(rounds);
}
"#;
    let (_cm_path, bin_path) = build_cm("tcp_parts_san", cm, SAN_FLAGS);

    for (label, envs) in [
        ("default_epoll", vec![("CAIMAN_STATS", "1")]),
        ("poll_mode", vec![("CAIMAN_EPOLL", "0"), ("CAIMAN_STATS", "1")]),
        ("iouring_mode", vec![("CAIMAN_IOURING", "1"), ("CAIMAN_STATS", "1")]),
    ] {
        let (out100, err100, c100) = run_bin(&bin_path, &["100"], &envs, true);
        let (out200, err200, c200) = run_bin(&bin_path, &["200"], &envs, true);
        assert_eq!(c100, 0, "{label} 100 stderr:\n{err100}");
        assert_eq!(c200, 0, "{label} 200 stderr:\n{err200}");
        assert!(out100.contains("tcp_parts_ok true 263 true 30 200 200"), "{label}: {out100}");
        assert!(out200.contains("tcp_parts_ok true 263 true 30 400 400"), "{label}: {out200}");
        assert_eq!(stat_val(&err100, "alloc_grow"), Some(0), "{label} 100:\n{err100}");
        assert_eq!(stat_val(&err200, "alloc_grow"), Some(0), "{label} 200:\n{err200}");
        assert_eq!(
            stat_val(&err100, "live"),
            stat_val(&err200, "live"),
            "{label} live grew between 100 and 200 rounds:\n100: {err100}\n200: {err200}"
        );
    }
}

#[test]
fn b2426_fetch_shaped_writev_vs_concat_benchmark() {
    let dir = scratch();
    let rt_tests_dir = repo_root().join("runtime/tests");
    let src_path = dir.join("bench_writev_fetch.c");
    let bin_path = dir.join("bench_writev_fetch");
    let c_src = r#"
#include "harness.h"

int main(void) {
    t_init();
    /* Broker Fetch-shaped frame: 64 B header + 8 x 4 KiB record batches = 32,832 B per frame. */
    enum { NPARTS = 9, BATCH_SZ = 4096, FRAMES = 2000 };
    rt_bytes parts[NPARTS];
    size_t frame_bytes = 64 + 8 * BATCH_SZ;
    parts[0] = rt_bytes_new(64);
    memset(parts[0].p, 'H', 64);
    for (int i = 1; i < NPARTS; i++) {
        parts[i] = rt_bytes_new(BATCH_SZ);
        memset(parts[i].p, (int)('0' + i), BATCH_SZ);
    }
    rt_bytes concat = rt_bytes_new((int64_t)frame_bytes);

    char dir_tpl[] = "/tmp/rt_wv_bench_XXXXXX";
    CHECK(mkdtemp(dir_tpl) != NULL);
    char p_wv[256], p_cat[256];
    snprintf(p_wv, sizeof p_wv, "%s/wv.bin", dir_tpl);
    snprintf(p_cat, sizeof p_cat, "%s/cat.bin", dir_tpl);

    int64_t fwv = -1, fcat = -1, out = 0, sz1 = 0, sz2 = 0;
    CHECK_EQ(rt_file_create((rt_str){p_wv, strlen(p_wv), NULL}, &fwv), 0);
    CHECK_EQ(rt_file_create((rt_str){p_cat, strlen(p_cat), NULL}, &fcat), 0);

    uint64_t ucopy0 = rt_st_copy_user;
    uint64_t wsys0 = rt_st_sys[RT_SYS_WRITE];
    double t0 = t_now_us();
    for (int f = 0; f < FRAMES; f++) {
        CHECK_EQ(rt_file_writev(fwv, parts, NPARTS, &out), 0);
        CHECK_EQ((size_t)out, frame_bytes);
    }
    double wv_us = t_now_us() - t0;
    uint64_t wv_ucopy = rt_st_copy_user - ucopy0;
    uint64_t wv_sys = rt_st_sys[RT_SYS_WRITE] - wsys0;

    ucopy0 = rt_st_copy_user;
    wsys0 = rt_st_sys[RT_SYS_WRITE];
    t0 = t_now_us();
    for (int f = 0; f < FRAMES; f++) {
        size_t off = 0;
        for (int i = 0; i < NPARTS; i++) {
            memcpy(concat.p + off, parts[i].p, (size_t)parts[i].n);
            rt_stat_copy_user((uint64_t)parts[i].n);
            off += (size_t)parts[i].n;
        }
        CHECK_EQ(rt_file_append(fcat, concat, 0, (int64_t)frame_bytes, &out), 0);
        CHECK_EQ((size_t)out, frame_bytes);
    }
    double cat_us = t_now_us() - t0;
    uint64_t cat_ucopy = rt_st_copy_user - ucopy0;
    uint64_t cat_sys = rt_st_sys[RT_SYS_WRITE] - wsys0;

    CHECK_EQ(rt_file_size(fwv, &sz1), 0);
    CHECK_EQ(rt_file_size(fcat, &sz2), 0);
    CHECK_EQ(sz1, sz2);
    CHECK_EQ((size_t)sz1, frame_bytes * (size_t)FRAMES);
    CHECK_EQ(wv_ucopy, 0u);
    CHECK_EQ(cat_ucopy, (uint64_t)(frame_bytes * (size_t)FRAMES));
    CHECK_EQ(wv_sys, (uint64_t)FRAMES);

    printf("fetch_writev_bench: frames=%d frame_bytes=%zu wv_us=%.1f cat_us=%.1f wv_user_copy=%llu cat_user_copy=%llu wv_syscalls=%llu cat_syscalls=%llu\n",
           FRAMES, frame_bytes, wv_us, cat_us,
           (unsigned long long)wv_ucopy, (unsigned long long)cat_ucopy,
           (unsigned long long)wv_sys, (unsigned long long)cat_sys);

    rt_host_close(fwv);
    rt_host_close(fcat);
    unlink(p_wv);
    unlink(p_cat);
    rmdir(dir_tpl);
    for (int i = 0; i < NPARTS; i++) rt_bytes_free(parts[i]);
    rt_bytes_free(concat);
    rt_exit(0);
    return 0;
}
"#;
    fs::write(&src_path, c_src).expect("write bench_writev_fetch.c");
    let cc = cc_bin();
    let mut cmd = Command::new(&cc);
    cmd.arg("-std=gnu11")
        .arg("-pthread")
        .args(OPT_FLAGS)
        .arg("-Wno-unused-parameter");
    if is_clang(&cc) {
        cmd.arg("-Wno-unknown-warning-option");
    }
    if cfg!(target_os = "macos") {
        cmd.arg("-DRT_OS_MACOS");
    }
    cmd.arg("-I")
        .arg(&rt_tests_dir)
        .arg("-o")
        .arg(&bin_path)
        .arg(&src_path)
        .arg("-lm");
    let built = cmd.output().expect("compile writev bench");
    assert!(
        built.status.success(),
        "compile writev bench failed:\n{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let (stdout, stderr, code) = run_bin(&bin_path, &[], &[], false);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert!(stdout.contains("wv_user_copy=0"), "{stdout}");
    eprintln!("{stdout}");
}

#[test]
fn io_tcp_write_parts_deadline_timeout_and_reset() {
    let cm = r#"
import std.io;
import std.data;

fn code_of(r: Result[IoErr, Int]): Int {
    match r {
        Ok(n) => n,
        Err(IoErr::Closed) => -1,
        Err(IoErr::Short) => -2,
        Err(IoErr::Failed) => -3,
        Err(IoErr::Full) => -4,
    }
}

fn hold_peer(c: Conn, gate: Channel[Int]): Int with Net, Suspend {
    discard recv(gate);
    discard c.close();
    0
}

fn echo_peer(c: Conn, want: Int): Int with Net, Suspend {
    var b = bytes_with_cap(want);
    let ok = match io_tcp_read_exact(c, b, want) { Ok(_) => want, Err(_) => -1 };
    discard c.close();
    ok
}

fn stalled_writer(port: Int, gate: Channel[Int]): Int with Net, Suspend, Clock {
    let c = match tcp_connect(port) { Ok(v) => v, Err(_) => { discard send(gate, 1); return -10; } };
    var vb = vb_new(70000);
    let chunk = bytes_new(4096);
    var k = 0;
    while k < 16 {
        discard vb_push(vb, chunk);
        k = k + 1;
    }
    var i = 0;
    var timed_out = 0;
    while i < 512 {
        let rc = code_of(io_tcp_write_parts(c, vb, 40));
        if rc == -3 {
            timed_out = 1;
            break;
        }
        if rc < 0 {
            break;
        }
        i = i + 1;
    }
    discard c.close();
    discard send(gate, 1);
    timed_out
}

fn run_dl_test(): Int with Net, Suspend, Clock, Spawn {
    let l = match tcp_listen(0) { Ok(v) => v, Err(_) => { return -1; } };
    let port = match tcp_listener_port(l) { Ok(p) => p, Err(_) => { discard l.close(); return -2; } };
    let gate = channel(1, Block);
    let wh = spawn stalled_writer(port, gate.clone());
    let s1 = match tcp_accept(l) { Ok(c) => c, Err(_) => { discard send(gate, 1); discard wh.join(); discard l.close(); return -3; } };
    let ph = spawn hold_peer(s1, gate.clone());
    let timed_out = wh.join();
    discard ph.join();

    // Verify net_deadline(0) was restored: a fresh write with deadline_ms=0 succeeds cleanly.
    var small = vb_new(64);
    discard vb_push(small, bytes_from_str("after_timeout_ok"));
    let c2 = match tcp_connect(port) { Ok(v) => v, Err(_) => { discard l.close(); return -4; } };
    let s2 = match tcp_accept(l) { Ok(c) => c, Err(_) => { discard c2.close(); discard l.close(); return -5; } };
    let eh = spawn echo_peer(s2, 16);
    let after_w = code_of(io_tcp_write_parts(c2, small, 0));
    discard c2.close();
    let after_r = eh.join();
    discard l.close();
    print("dl_timeout_ok", timed_out, after_w, after_r);
    0
}

pub fn main() with Net, Suspend, Clock, Spawn {
    discard run_dl_test();
}
"#;
    let (_cm_path, bin_path) = build_cm("tcp_parts_dl_timeout", cm, SAN_FLAGS);
    let (stdout, stderr, code) = run_bin(&bin_path, &[], &[], true);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert!(stdout.contains("dl_timeout_ok 1 16 16"), "stdout:\n{stdout}\nstderr:\n{stderr}");
}
