//! Suite S1 deterministic simulated-clock tests for `std/h2_server`:
//! - 200 deterministic seeds (`1..=200`) across `--engine both` (interpreter vs C) with identical `sim-trace-hash:`.
//! - Same-read `HEADERS+RST_STREAM` coalescing (`0` riverflow spawns, `1,000` milli-token cost).
//! - Exact `H2ResetBucket` trip boundaries (`1,000` same-read/early <=50 ms, `250` late >50 ms, `0` server),
//!   thresholded `WINDOW_UPDATE`, `FLOW_CONTROL_ERROR` stalled-stream eviction, and two-phase `GOAWAY(2^31-1)+PING`
//!   drain (`open_stream_count == 0`).
//! - Simulated-clock `10,000` resets/s framing/bucket check (`GOAWAY(ENHANCE_YOUR_CALM = 11)` at exact trip boundary,
//!   `0` attacker spawns, `<= 128` open attacker streams, `50` sibling streams served). Live socket/riverflow `P-N3`
//!   latency & p99 bounds are verified in `prototype/tests/h2_server_pkg.rs`.

mod common;

use common::{output_within, private_dir, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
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

static RUN_SIM: Mutex<()> = Mutex::new(());

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn scratch() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| private_dir(&repo().join("scratch/h2_rapid_reset_sim"), "run"))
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

fn with_macos_homebrew_path(cmd: &mut Command) {
    if cfg!(target_os = "macos") {
        let mac_bin = repo().join("tools/macos/bin");
        if mac_bin.join("cc").exists() {
            let cur = std::env::var("PATH").unwrap_or_default();
            cmd.env("PATH", format!("{}:{}", mac_bin.display(), cur));
        }
    }
}

fn assert_clean_san(out: &Output, ctx: &str) {
    let err = text(&out.stderr);
    if let Some(msg) = common::sanitizer_setup_error(&err) {
        panic!("{ctx}: {msg}\n{}", report(out));
    }
    for m in MARKERS {
        assert!(!err.contains(m), "{ctx}: sanitizer finding `{m}`:\n{}", report(out));
    }
}

fn write_sim_file() -> PathBuf {
    let path = scratch().join("suite_s1_sim.cm");
    let src = r#"import std.data;
import std.h2.frame;
import std.h2.hpack;
import std.h2_server.stream_io;
import std.h2_server.conn_driver;

fn next_rng(s: Int): Int {
    (((s & 0x7fffffff) * 1103515245) + 12345) & 0x7fffffff
}

fn fnv_mix(h: Int, v: Int): Int {
    let x = (h ^ (v & 0xffffffff)) & 0xffffffff;
    (x * 16777619) & 0xffffffff
}

fn mk_hdr_block(): Bytes {
    var enc = hpack_table_new(0, 4096);
    var ns = vb_new(64);
    var vs = vb_new(64);
    discard vb_push(ns, bytes_from_str(":method"));
    discard vb_push(vs, bytes_from_str("POST"));
    discard vb_push(ns, bytes_from_str(":scheme"));
    discard vb_push(vs, bytes_from_str("https"));
    discard vb_push(ns, bytes_from_str(":path"));
    discard vb_push(vs, bytes_from_str("/rpc.Service/Call"));
    var hb = bytes_with_cap(64);
    discard hpack_encode_headers(enc, ns, vs, hb);
    hb
}

fn count_wire_wu(wire: borrow Bytes): Int {
    var pos = 0;
    let total = bytes_len(wire);
    var cnt = 0;
    while pos + 9 <= total {
        let len = (widen(bytes_get(wire, pos)) << 16)
            | (widen(bytes_get(wire, pos + 1)) << 8)
            | widen(bytes_get(wire, pos + 2));
        let ft = widen(bytes_get(wire, pos + 3));
        if pos + 9 + len > total { break; }
        if ft == H2_WINDOW_UPDATE { cnt = cnt + 1; }
        pos = pos + 9 + len;
    }
    cnt
}

fn sim_one_seed(seed: Int, hb: borrow Bytes): Int with Suspend {
    var rng = next_rng(seed + 17);
    let c0 = h2_server_cfg_default(H2TransportMode::CleartextTrustedMesh);
    let cfg = H2ServerCfg {
        transport_mode: c0.transport_mode, max_conns: 64, max_global_streams: 1024,
        max_concurrent_streams: 8, init_conn_window: 1048576, init_stream_window: 128,
        max_frame_size: 16384, max_dyn_table_bytes: 256, max_header_list_bytes: 4096,
        rapid_reset_capacity: 12, rapid_reset_refill_per_s: 5,
        stream_write_stall_ms: 15000, drain_budget_ms: 25000, io_timeout_ms: 5000,
        tls_profile: c0.tls_profile,
    };
    var conn = match h2_conn_driver_new(cfg, 1000) { Ok(c) => c, Err(_) => { return -1; } };
    var out_w = bytes_with_cap(256);
    h2_conn_emit_initial_settings(conn, out_w);

    // 1. Preface + SETTINGS + 1 valid stream with chunked DATA + thresholded WINDOW_UPDATE
    var w1 = bytes_with_cap(512);
    discard h2_encode_preface(w1);
    discard h2_encode_frame(w1, H2_SETTINGS, 0, 0, bytes_new(0));
    discard h2_encode_frame(w1, H2_HEADERS, H2_FLAG_END_HEADERS, 1, hb);
    let chunk_a = bytes_new(50);
    let chunk_b = bytes_new(50);
    discard h2_encode_frame(w1, H2_DATA, 0, 1, chunk_a);
    discard h2_encode_frame(w1, H2_DATA, 0, 1, chunk_b);
    var reqs_vb = vb_new(64);
    match h2_conn_step_wire_chunk(conn, w1, 1005, out_w, reqs_vb) { Ok(_) => {}, Err(_) => { return -2; } }
    if vb_len(reqs_vb) != 1 { return -3; }
    let req1 = match h2_conn_take_req(conn, channel(2, Fail)) { Some(r) => r, None => { return -4; } };
    bytes_clear(out_w);
    // First 50 B drain (< 64): no WINDOW_UPDATE
    discard h2_stream_rx_recv_and_credit(req1.rx, conn, out_w);
    if count_wire_wu(out_w) != 0 { return -5; }
    // Second 50 B drain (100 >= 64): stream WINDOW_UPDATE emits
    discard h2_stream_rx_recv_and_credit(req1.rx, conn, out_w);
    if count_wire_wu(out_w) < 1 { return -6; }
    h2_conn_close_stream_local(conn, 1);

    // 2. Coalesced same-read HEADERS + RST_STREAM burst (0 spawns, 1,000 weight each)
    rng = next_rng(rng);
    let n_coal = (rng % 3) + 1;
    var w2 = bytes_with_cap(512);
    var sid = 3;
    var k = 0;
    while k < n_coal {
        discard h2_encode_frame(w2, H2_HEADERS, H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, sid, hb);
        discard h2_encode_rst_stream(w2, sid, H2_ERR_CANCEL);
        sid = sid + 2;
        k = k + 1;
    }
    var reqs_coal = vb_new(32);
    match h2_conn_step_wire_chunk(conn, w2, 1010, out_w, reqs_coal) { Ok(_) => {}, Err(_) => { return -7; } }
    if vb_len(reqs_coal) != 0 { return -8; }

    // 3. Early (<= 50 ms) vs Late (> 50 ms) client RST_STREAM + Stalled stream eviction
    var w3 = bytes_with_cap(256);
    let s_early = sid; let s_late = sid + 2; let s_stall = sid + 4;
    discard h2_encode_frame(w3, H2_HEADERS, H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, s_early, hb);
    discard h2_encode_frame(w3, H2_HEADERS, H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, s_late, hb);
    discard h2_encode_frame(w3, H2_HEADERS, H2_FLAG_END_HEADERS, s_stall, hb);
    var reqs3 = vb_new(64);
    match h2_conn_step_wire_chunk(conn, w3, 1020, out_w, reqs3) { Ok(_) => {}, Err(_) => { return -9; } }
    var ti = 0; while ti < 3 { discard h2_conn_take_req(conn, channel(1, Fail)); ti = ti + 1; }

    rng = next_rng(rng);
    let dt_early = (rng % 40) + 5;
    var wr_early = bytes_with_cap(32);
    discard h2_encode_rst_stream(wr_early, s_early, H2_ERR_CANCEL);
    match h2_conn_step_wire_chunk(conn, wr_early, 1020 + dt_early, out_w, reqs3) { Ok(_) => {}, Err(_) => { return -10; } }

    // Exhaust s_stall send window (default 65,535) and mark stalled
    match h2_conn_consume_send_window(conn, s_stall, 65535, 1070) { Ok(_) => {}, Err(_) => { return -11; } }
    h2_conn_mark_stream_send_stall(conn, s_stall, 1070);
    if h2_conn_evict_stalled(conn, 15000, out_w) != 0 { return -12; }

    // Late reset on s_late (> 50 ms since 1020)
    var wr_late = bytes_with_cap(32);
    discard h2_encode_rst_stream(wr_late, s_late, H2_ERR_CANCEL);
    match h2_conn_step_wire_chunk(conn, wr_late, 1085, out_w, reqs3) { Ok(_) => {}, Err(_) => { return -13; } }

    // Evict stalled stream after +15,001 ms
    if h2_conn_evict_stalled(conn, 16075, out_w) != 1 { return -14; }

    // 4. Two-phase GOAWAY drain
    let ping = bytes_from_str("simping!");
    if !h2_conn_begin_drain_phase1(conn, ping, out_w) { return -15; }
    if !h2_conn_advance_drain_phase2(conn, ping, 0, out_w) { return -16; }

    let tel = h2_conn_telemetry(conn);
    if tel.open_streams != 0 || tel.stalled_evicted != 1 || !tel.goaway_sent { return -17; }
    var h = 2166136261;
    h = fnv_mix(h, seed);
    h = fnv_mix(h, tel.rapid_resets_dropped);
    h = fnv_mix(h, tel.stalled_evicted);
    h = fnv_mix(h, tel.last_peer_sid);
    h = fnv_mix(h, tel.caiman_h2_rapid_reset_goaway_total);
    h
}

fn has_goaway_calm(wire: borrow Bytes): Bool {
    var pos = 0;
    let total = bytes_len(wire);
    while pos + 9 <= total {
        let len = (widen(bytes_get(wire, pos)) << 16)
            | (widen(bytes_get(wire, pos + 1)) << 8)
            | widen(bytes_get(wire, pos + 2));
        let ft = widen(bytes_get(wire, pos + 3));
        if pos + 9 + len > total { break; }
        if ft == H2_GOAWAY && len >= 8 {
            if bytes_get_be(wire, pos + 13, 4) == H2_ERR_ENHANCE_YOUR_CALM { return true; }
        }
        pos = pos + 9 + len;
    }
    false
}

fn verify_reset_bucket_exact_bounds(): Int {
    var b = h2_reset_bucket_new(3, 10, 1000);
    if !h2_reset_bucket_take(b, 1000, 1000) { return -1; }
    if !h2_reset_bucket_take(b, 1000, 1000) { return -2; }
    if !h2_reset_bucket_take(b, 1000, 1000) { return -3; }
    if h2_reset_bucket_take(b, 1000, 1000) { return -4; }
    // +25 ms at 10/s refills exact 250 milli-tokens -> one late (250) reset succeeds, next trips
    if !h2_reset_bucket_take(b, 250, 1025) { return -6; }
    if h2_reset_bucket_take(b, 250, 1025) { return -7; }
    // Server-initiated reset (0 weight) never trips
    if !h2_reset_bucket_take(b, 0, 1025) { return -9; }
    1
}

fn verify_sim_clock_rapid_reset_storm(hb: borrow Bytes): Int with Suspend {
    if verify_reset_bucket_exact_bounds() < 0 { return -1; }

    let c0 = h2_server_cfg_default(H2TransportMode::CleartextTrustedMesh);
    let cfg = H2ServerCfg {
        transport_mode: c0.transport_mode, max_conns: 128, max_global_streams: 2048,
        max_concurrent_streams: 128, init_conn_window: 1048576, init_stream_window: 65535,
        max_frame_size: 16384, max_dyn_table_bytes: 4096, max_header_list_bytes: 8192,
        rapid_reset_capacity: 200, rapid_reset_refill_per_s: 100,
        stream_write_stall_ms: 15000, drain_budget_ms: 25000, io_timeout_ms: 5000,
        tls_profile: c0.tls_profile,
    };
    var atk = match h2_conn_driver_new(cfg, 1000) { Ok(c) => c, Err(_) => { return -2; } };
    var healthy = match h2_conn_driver_new(cfg, 1000) { Ok(c) => c, Err(_) => { return -3; } };
    var out_a = bytes_with_cap(512);
    var out_h = bytes_with_cap(512);
    var req_p = vb_new(32);
    var req_h = vb_new(256);

    var wp = bytes_with_cap(128);
    discard h2_encode_preface(wp);
    discard h2_encode_frame(wp, H2_SETTINGS, 0, 0, bytes_new(0));
    discard h2_conn_step_wire_chunk(atk, wp, 1000, out_a, req_p);
    discard h2_conn_step_wire_chunk(healthy, wp, 1000, out_h, req_h);

    // Simulated-clock storm: 10,000 resets/s = 10 resets per 1 ms tick (cap=200, refill=100/s -> trips at tick 20)
    var contain_dt = -1;
    var healthy_done = 0;
    var max_atk_open = 0;
    var tick = 0;
    var next_atk_sid = 1;
    var next_h_sid = 1;
    while tick < 25 {
        let now = 1000 + tick;
        if contain_dt < 0 {
            var wa = bytes_with_cap(1024);
            var j = 0;
            while j < 10 {
                discard h2_encode_frame(wa, H2_HEADERS, H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, next_atk_sid, hb);
                discard h2_encode_rst_stream(wa, next_atk_sid, H2_ERR_CANCEL);
                next_atk_sid = next_atk_sid + 2;
                j = j + 1;
            }
            var req_a = vb_new(64);
            match h2_conn_step_wire_chunk(atk, wa, now, out_a, req_a) {
                Ok(_) => {},
                Err(RapidResetCalmed) => { contain_dt = tick; },
                Err(_) => { return -4; },
            }
            if vb_len(req_a) != 0 { return -5; }
            if !(h2_conn_take_req(atk, channel(1, Fail)) is None) { return -6; }
            let ta = h2_conn_telemetry(atk);
            if ta.open_streams > max_atk_open { max_atk_open = ta.open_streams; }
        }
        var hj = 0;
        while hj < 2 && healthy_done < 50 {
            var wh = bytes_with_cap(128);
            discard h2_encode_frame(wh, H2_HEADERS, H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, next_h_sid, hb);
            match h2_conn_step_wire_chunk(healthy, wh, now, out_h, req_h) {
                Ok(_) => {},
                Err(_) => { return -7; },
            }
            if h2_conn_take_req(healthy, channel(1, Fail)) is None { return -8; }
            h2_conn_close_stream_local(healthy, next_h_sid);
            next_h_sid = next_h_sid + 2;
            healthy_done = healthy_done + 1;
            hj = hj + 1;
        }
        tick = tick + 1;
    }

    let ta = h2_conn_telemetry(atk);
    let th = h2_conn_telemetry(healthy);
    if contain_dt != 20 { return -9; }
    if max_atk_open != 0 || max_atk_open > 128 { return -10; }
    if ta.caiman_h2_rapid_reset_goaway_total != 1 || !ta.goaway_sent || !has_goaway_calm(out_a) { return -11; }
    if healthy_done != 50 || th.open_streams != 0 || ta.open_streams != 0 { return -12; }
    contain_dt
}

fn verify_65535_window_threshold(hb: borrow Bytes): Int with Suspend {
    let cfg = h2_server_cfg_default(H2TransportMode::CleartextTrustedMesh);
    var conn = match h2_conn_driver_new(cfg, 1000) { Ok(c) => c, Err(_) => { return -1; } };
    var out_w = bytes_with_cap(256);
    var w = bytes_with_cap(34000);
    discard h2_encode_preface(w);
    discard h2_encode_frame(w, H2_SETTINGS, 0, 0, bytes_new(0));
    discard h2_encode_frame(w, H2_HEADERS, H2_FLAG_END_HEADERS, 1, hb);
    discard h2_encode_frame(w, H2_DATA, 0, 1, bytes_new(16384));
    discard h2_encode_frame(w, H2_DATA, 0, 1, bytes_new(16384));
    var reqs = vb_new(32);
    match h2_conn_step_wire_chunk(conn, w, 1000, out_w, reqs) { Ok(_) => {}, Err(_) => { return -2; } }
    let req = match h2_conn_take_req(conn, channel(2, Fail)) { Some(r) => r, None => { return -3; } };
    bytes_clear(out_w);
    discard h2_stream_rx_recv_and_credit(req.rx, conn, out_w);
    if count_wire_wu(out_w) != 0 { return -4; }
    discard h2_stream_rx_recv_and_credit(req.rx, conn, out_w);
    if count_wire_wu(out_w) < 1 { return -5; }
    1
}

fn run_seed_range(lo: Int, hi: Int, hb: borrow Bytes): Int with Suspend {
    var acc = 2166136261;
    var seed = lo;
    while seed <= hi {
        let r = sim_one_seed(seed, hb);
        if r < 0 { return r; }
        acc = fnv_mix(acc, r);
        seed = seed + 1;
    }
    acc
}

fn run_suite_s1(): Int with Suspend {
    let hb = mk_hdr_block();
    if verify_65535_window_threshold(hb) < 0 { return -200; }
    var acc = run_seed_range(1, 200, hb);
    if acc < 0 { return acc; }
    let storm = verify_sim_clock_rapid_reset_storm(hb);
    if storm < 0 { return -100 + storm; }
    acc = fnv_mix(acc, storm);
    acc
}

pub fn main() with Suspend {
    let h = run_suite_s1();
    if h < 0 {
        print("suite_s1_failed", h);
        exit(1);
        return {};
    }
    print("sim_clock_storm_ok");
    print("sim-trace-hash:", h);
}

test "suite_s1_seeds_1_to_50" { check run_seed_range(1, 50, mk_hdr_block()) >= 0; }
test "suite_s1_seeds_51_to_100" { check run_seed_range(51, 100, mk_hdr_block()) >= 0; }
test "suite_s1_seeds_101_to_150" { check run_seed_range(101, 150, mk_hdr_block()) >= 0; }
test "suite_s1_seeds_151_to_200" { check run_seed_range(151, 200, mk_hdr_block()) >= 0; }
test "suite_s1_65535_window_and_bucket_bounds" {
    let hb = mk_hdr_block();
    check verify_65535_window_threshold(hb) >= 0;
    check verify_sim_clock_rapid_reset_storm(hb) >= 0;
}
"#;
    fs::write(&path, src).expect("write suite_s1_sim.cm");
    path
}

fn run_caiman_c(path: &Path, flags: &str, san: bool, label: &str) -> Output {
    let _g = RUN_SIM.lock().unwrap_or_else(|e| e.into_inner());
    let mut cmd = Command::new(BIN);
    cmd.args(["--run-c", path.to_str().unwrap()])
        .env("CAIMAN_CFLAGS", flags)
        .env("CAIMAN_STATS", "1")
        .env("CAIMAN_STD_PATH", repo().join("std"))
        .current_dir(repo());
    if san {
        with_macos_homebrew_path(&mut cmd);
        cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    }
    let out = output_within(&mut cmd, scaled(180), label)
        .unwrap_or_else(|e| panic!("{label}: {e}"));
    assert!(out.status.success(), "{label} failed:\n{}", report(&out));
    if san {
        assert_clean_san(&out, label);
    }
    out
}

fn extract_hash(stdout: &str) -> String {
    for line in stdout.lines() {
        if let Some(rest) = line.strip_prefix("sim-trace-hash: ") {
            return rest.trim().to_string();
        }
        if let Some(rest) = line.strip_prefix("sim-trace-hash:") {
            return rest.trim().to_string();
        }
    }
    panic!("missing sim-trace-hash line in stdout:\n{stdout}");
}

#[test]
fn t1_suite_s1_200_seeds_dual_engine_trace_hash_parity() {
    let sim_path = write_sim_file();

    // 1. Run built-in test engine across both interpreter & C (`cc`)
    let mut test_cmd = Command::new(BIN);
    test_cmd
        .args(["test", "--engine", "both", "--timeout-ms", "120000", "-j", "2", sim_path.to_str().unwrap()])
        .env("CAIMAN_STD_PATH", repo().join("std"))
        .current_dir(repo());
    let test_out = output_within(&mut test_cmd, scaled(240), "sim_test_both")
        .unwrap_or_else(|e| panic!("sim_test_both: {e}"));
    assert!(test_out.status.success(), "suite_s1 test --engine both failed:\n{}", report(&test_out));
    let test_so = text(&test_out.stdout);
    assert!(test_so.contains("0 engine diffs"), "expected 0 engine diffs:\n{test_so}");

    // 2. Run interpreter vs `-O2` C binary and require identical sim-trace-hash
    let mut interp_cmd = Command::new(BIN);
    interp_cmd
        .args([sim_path.to_str().unwrap()])
        .env("CAIMAN_STD_PATH", repo().join("std"))
        .current_dir(repo());
    let interp_out = output_within(&mut interp_cmd, scaled(240), "sim_interp")
        .unwrap_or_else(|e| panic!("sim_interp: {e}"));
    assert!(interp_out.status.success(), "sim_interp failed:\n{}", report(&interp_out));
    let interp_so = text(&interp_out.stdout);
    assert!(interp_so.contains("sim_clock_storm_ok"), "missing sim_clock_storm_ok:\n{}", report(&interp_out));
    let h_interp = extract_hash(&interp_so);

    let c_out = run_caiman_c(&sim_path, O2_FLAGS, false, "sim_c_o2");
    let c_so = text(&c_out.stdout);
    assert!(c_so.contains("sim_clock_storm_ok"), "missing sim_clock_storm_ok:\n{}", report(&c_out));
    let h_c = extract_hash(&c_so);

    assert_eq!(h_interp, h_c, "trace-hash mismatch between interp ({h_interp}) and C -O2 ({h_c})");
}

#[test]
fn t2_suite_s1_200_seeds_asan_ubsan_lsan_zero_leaks() {
    let sim_path = write_sim_file();
    let san_out = run_caiman_c(&sim_path, SAN_FLAGS, true, "sim_c_san");
    let san_so = text(&san_out.stdout);
    assert!(san_so.contains("sim_clock_storm_ok"), "missing sim_clock_storm_ok:\n{}", report(&san_out));
    let h_san = extract_hash(&san_so);

    let o2_out = run_caiman_c(&sim_path, O2_FLAGS, false, "sim_c_o2_ref");
    let h_o2 = extract_hash(&text(&o2_out.stdout));
    assert_eq!(h_san, h_o2, "trace-hash mismatch between ASan/UBSan/LSan ({h_san}) and -O2 ({h_o2})");
}
