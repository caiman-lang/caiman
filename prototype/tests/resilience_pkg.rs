//! B-2473..B-2477 (`std/resilience/`): zero-allocation GCRA rate limiter, 3-state sliding-ring circuit breaker,
//! deterministic integer-ppm adaptive concurrency limiter, bounded bulkheads, and cancellation-safe hedged reads.

mod common;

use common::{output_within, private_dir, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const O2_FLAGS: &str = "-O2 -ffp-contract=off";
const SAN_FLAGS: &str = "-O0 -g -ffp-contract=off -fsanitize=address,undefined -fno-omit-frame-pointer";
const SAN_MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];
const RESILIENCE_FILES: [&str; 7] = [
    "types.cm",
    "gcra.cm",
    "breaker.cm",
    "adaptive.cm",
    "bulkhead.cm",
    "hedge.cm",
    "resilience.cm",
];

fn repo_root() -> PathBuf {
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
    if let Some(msg) = common::sanitizer_setup_error(&err) {
        panic!("{msg}\n{}", report(out));
    }
    for marker in SAN_MARKERS {
        assert!(!err.contains(marker), "sanitized run reported `{marker}`\n{}", report(out));
    }
}

fn parse_live(out: &Output, label: &str) -> u64 {
    let err = text(&out.stderr);
    let line = err
        .lines()
        .find(|l| l.starts_with("stats:"))
        .unwrap_or_else(|| panic!("{label}: missing stats line\n{}", report(out)));
    line.split(" live=")
        .nth(1)
        .and_then(|r| r.split(' ').next())
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("{label}: malformed stats line: {line}"))
}

fn assert_zero_live(out: &Output, label: &str) {
    let live = parse_live(out, label);
    // Process-init runtime tables allocate 6 fixed blocks (0 user leaks).
    assert_eq!(live, 6, "{label}: leaked user blocks beyond 6 process-init blocks\n{}", report(out));
}

fn run_bin(args: &[&str], env: &[(&str, &str)], limit: Duration) -> Output {
    let root = repo_root();
    let std_root = root.join("std");
    let mut cmd = Command::new(BIN);
    cmd.args(args)
        .current_dir(&root)
        .env("CAIMAN_STD_ROOT", &std_root);
    for (k, v) in env {
        cmd.env(k, v);
    }
    output_within(&mut cmd, limit, &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn compile_and_run_c(
    src: &Path,
    dir: &Path,
    tag: &str,
    emit_extra: &[&str],
    cflags: &str,
    extra_env: &[(&str, &str)],
) -> Output {
    let c_path = dir.join(format!("{tag}.c"));
    let bin_path = dir.join(tag);
    let mut emit_args: Vec<&str> = Vec::new();
    emit_args.push("--emit-c");
    for a in emit_extra {
        emit_args.push(a);
    }
    emit_args.push(src.to_str().unwrap());
    emit_args.push("-o");
    emit_args.push(c_path.to_str().unwrap());

    let emit = run_bin(&emit_args, &[], scaled(120));
    assert!(emit.status.success(), "{tag}: --emit-c failed\n{}", report(&emit));

    let mut cc = Command::new("gcc");
    cc.args(cflags.split_whitespace())
        .args([
            "-Wall",
            "-Wextra",
            "-Werror",
            "-Wno-unused-parameter",
            "-Wno-unused-function",
            "-Wno-unused-variable",
            "-Wno-missing-field-initializers",
            "-o",
        ])
        .arg(&bin_path)
        .arg(&c_path)
        .arg("-lm");
    let cc_out = output_within(&mut cc, scaled(120), &format!("gcc {tag}")).unwrap_or_else(|e| panic!("{e}"));
    assert!(cc_out.status.success(), "{tag}: gcc failed\n{}", report(&cc_out));

    let mut run = Command::new(&bin_path);
    run.env("CAIMAN_STATS", "1");
    for (k, v) in extra_env {
        run.env(k, v);
    }
    output_within(&mut run, scaled(180), &format!("run {tag}")).unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn t1_manifest_lint_and_hygiene() {
    let root = repo_root();
    let manifest = fs::read_to_string(root.join("std/resilience/caiman.toml")).expect("caiman.toml");
    for expected in [
        "package = \"resilience\"",
        "layer = 2",
        "depends = [\"std\"]",
        "shared = [\"std\"]",
        "exposes = [\"*\"]",
        "\"RateLimiter\"",
        "\"CircuitBreaker\"",
        "\"ProbePermit\"",
        "\"AdaptiveLimiter\"",
        "\"ConcurrencyPermit\"",
        "\"Bulkhead\"",
        "\"BulkheadPermit\"",
        "\"IdempotentReadWitness\"",
        "max_exposed = 200",
        "max_fn_lines = 60",
        "max_nesting = 4",
        "max_params = 6",
        "max_file_lines = 500",
    ] {
        assert!(manifest.contains(expected), "missing `{expected}` in caiman.toml");
    }

    let forbidden_rm = concat!("hk", "_", "remove");
    let host_prefix = concat!("/ho", "me/");
    let two_slash_core = concat!("// ", "core:");
    for fname in RESILIENCE_FILES {
        let s = fs::read_to_string(root.join("std/resilience").join(fname)).expect(fname);
        let lines: Vec<&str> = s.lines().collect();
        assert!(lines.len() <= 450, "std/resilience/{fname} has {} lines (limit 450)", lines.len());
        assert!(!s.contains("test_clock_advance"), "std/resilience/{fname} must not call test_clock_advance");
        assert!(!s.contains(host_prefix), "std/resilience/{fname} must not contain host paths");
        assert!(!s.contains("h.join()"), "std/resilience/{fname} must not call cancel(h); h.join()");
        if fname == "gcra.cm" {
            assert!(!s.contains(forbidden_rm), "std/resilience/gcra.cm must not reference forbidden removal helper");
        }
        for (idx, line) in lines.iter().enumerate() {
            let trimmed = line.trim_start();
            assert!(
                !trimmed.starts_with(two_slash_core),
                "std/resilience/{fname}:{} uses two-slash core comment; use three-slash `/// core:`",
                idx + 1
            );
            if trimmed.starts_with("pub fn ") || trimmed.starts_with("idempotent pub fn ") {
                let prev = if idx > 0 { lines[idx - 1].trim_start() } else { "" };
                assert!(
                    prev.starts_with("/// core: id=std.resilience."),
                    "std/resilience/{fname}:{} missing `/// core:` doc comment above `{trimmed}`",
                    idx + 1
                );
            }
        }
    }

    let lint = run_bin(
        &[
            "--lint-report",
            "--lint-deny",
            "std/resilience/types.cm",
            "std/resilience/gcra.cm",
            "std/resilience/breaker.cm",
            "std/resilience/adaptive.cm",
            "std/resilience/bulkhead.cm",
            "std/resilience/hedge.cm",
            "std/resilience/resilience.cm",
        ],
        &[("CAIMAN_LINT", "deny")],
        scaled(120),
    );
    assert!(lint.status.success(), "lint-deny failed\n{}", report(&lint));
    let out = text(&lint.stdout);
    assert!(out.contains("package resilience:"), "{out}");
    for rule in ["too_long", "too_deep", "too_many_params", "too_complex", "file_too_long"] {
        let line = out
            .lines()
            .find(|l| l.trim_start().starts_with(rule))
            .unwrap_or_else(|| panic!("missing lint line for {rule}:\n{out}"));
        assert!(line.contains("0 over the limit"), "{line}");
    }
}

#[test]
fn t2_dual_engine_unit_tests_sanitized_and_zero_leaks() {
    for (rel, max_rt_lazy) in [
        ("std/resilience/types.cm", 0u64),
        ("std/resilience/gcra.cm", 0u64),
        ("std/resilience/breaker.cm", 0u64),
        ("std/resilience/adaptive.cm", 0u64),
        ("std/resilience/bulkhead.cm", 0u64),
        ("std/resilience/hedge.cm", 2u64),
        ("std/resilience/resilience.cm", 2u64),
    ] {
        let out = run_bin(
            &["test", "--engine", "both", "--sanitize", "--json", rel],
            &[("CAIMAN_LINT", "deny"), ("ASAN_OPTIONS", "detect_leaks=1")],
            scaled(300),
        );
        assert!(out.status.success(), "{rel}: dual-engine sanitized test failed\n{}", report(&out));
        let stdout = text(&out.stdout);
        let mut interp_pass = 0usize;
        let mut c_pass = 0usize;
        for line in stdout.lines().filter(|l| l.starts_with('{')) {
            assert!(
                line.contains("\"verdict\":\"pass\"") && line.contains("\"agree\":true"),
                "{rel}: unit failed or engines disagreed:\n{line}"
            );
            if line.contains("\"engine\":\"interp\"") {
                interp_pass += 1;
            } else if line.contains("\"engine\":\"c\"") {
                let live_val: u64 = line
                    .split("\"live\":")
                    .nth(1)
                    .and_then(|r| r.split(',').next())
                    .and_then(|v| v.parse().ok())
                    .unwrap_or_else(|| panic!("{rel}: missing live field:\n{line}"));
                assert!(
                    live_val <= max_rt_lazy,
                    "{rel}: C unit leaked (live={live_val}, cap={max_rt_lazy}):\n{line}"
                );
                c_pass += 1;
            }
        }
        assert!(
            interp_pass >= 1 && c_pass >= 1 && interp_pass == c_pass,
            "{rel}: expected >= 1 passing unit on both engines, got interp={interp_pass} c={c_pass}"
        );
    }
}

#[test]
fn t3_steady_state_100k_zero_alloc_all_primitives_o2_and_san() {
    let dir = private_dir(&repo_root().join("scratch/resilience_pkg"), "steady100k");
    fs::write(
        dir.join("caiman.toml"),
        "package = \"resil_steady\"\nlayer = 3\ndepends = [\"std\", \"resilience\"]\n",
    )
    .unwrap();
    let src = dir.join("steady.cm");
    fs::write(
        &src,
        r#"import std.resilience.types;
import std.resilience.gcra;
import std.resilience.breaker;
import std.resilience.adaptive;
import std.resilience.bulkhead;

fn check_gcra_100k(): Int with Clock {
    var lim = match gcra_new(1024, 8, 1000, 10, FullPolicy::EvictExpired) {
        Ok(x) => x,
        Err(_) => { return -1; },
    };
    if gcra_table_bytes(lim) != 56 + 34 * 1024 { return -2; }
    var lim16 = match gcra_new(64, 16, 1000, 5, FullPolicy::Reject) {
        Ok(x) => x,
        Err(_) => { return -3; },
    };
    if gcra_table_bytes(lim16) != 56 + 42 * 64 { return -4; }
    var warm = 0;
    while warm < 1024 {
        discard gcra_check_int_at(lim, warm, 1000000000);
        warm = warm + 1;
    }
    let a0 = runtime_stat(0);
    var i = 0;
    var ok_cnt = 0;
    while i < 100000 {
        let now = 2000000000 + i * 2000000;
        let k = if (i & 31) == 0 { 10000 + i } else { i & 1023 };
        match gcra_check_int_at(lim, k, now) {
            Ok(d) => { if d.allowed { ok_cnt = ok_cnt + 1; } },
            Err(_) => {},
        }
        i = i + 1;
    }
    let a1 = runtime_stat(0);
    if a1 != a0 { return -5; }
    if ok_cnt < 99000 { return -6; }
    1
}

fn check_breaker_100k(): Int with Clock {
    let cfg = breaker_config_default();
    var cb = match breaker_new(cfg) {
        Ok(x) => x,
        Err(_) => { return -1; },
    };
    if breaker_ring_bytes(cb) != 960 { return -2; }
    let a0 = runtime_stat(0);
    var i = 0;
    while i < 100000 {
        let now = 1000000000 + i * 100000;
        match breaker_allow_at(cb, now) {
            Ok(p) => { discard breaker_finish_ok_at(cb, p, now); },
            Err(_) => { return -3; },
        }
        i = i + 1;
    }
    let a1 = runtime_stat(0);
    if a1 != a0 { return -4; }
    1
}

fn check_adaptive_100k(): Int with Clock {
    var lim = match adaptive_new(4, 20, 100) {
        Ok(x) => x,
        Err(_) => { return -1; },
    };
    let a0 = runtime_stat(0);
    var i = 0;
    while i < 100000 {
        match adaptive_try_acquire_at(lim, 100 + i) {
            Ok(p) => { discard adaptive_release_ns(lim, p, 2000000); },
            Err(_) => { return -2; },
        }
        i = i + 1;
    }
    let a1 = runtime_stat(0);
    if a1 != a0 { return -3; }
    if adaptive_in_flight(lim) != 0 { return -4; }
    1
}

fn check_bulkhead_100k(): Int with Clock, Suspend {
    let cfg = BulkheadConfig {
        max_concurrent: 1, queue_capacity: 1,
        policy: BulkheadQueuePolicy::QueueFail, retry_after_ms: 10,
    };
    let bh = match bulkhead_new(cfg) {
        Ok(x) => x,
        Err(_) => { return -1; },
    };
    let held = match bulkhead_try_acquire(bh) {
        Ok(p) => p,
        Err(_) => { return -2; },
    };
    let a0 = runtime_stat(0);
    var r = 0;
    var bad_acq = false;
    while r < 100000 {
        match bulkhead_try_acquire(bh) {
            Ok(p) => { discard bulkhead_release(bh, p); bad_acq = true; },
            Err(_) => {},
        }
        r = r + 1;
    }
    let a1 = runtime_stat(0);
    discard bulkhead_release(bh, held);
    if bad_acq { return -3; }
    if a1 != a0 { return -4; }

    // Warm 1 pooled coroutine frame for bulkhead_release, then run 100k acquire+release with 0 live growth.
    match bulkhead_try_acquire(bh) {
        Ok(p) => { discard bulkhead_release(bh, p); },
        Err(_) => { return -5; },
    }
    let l0 = runtime_stat(2);
    var i = 0;
    while i < 100000 {
        match bulkhead_try_acquire(bh) {
            Ok(p) => { discard bulkhead_release(bh, p); },
            Err(_) => { return -6; },
        }
        i = i + 1;
    }
    let l1 = runtime_stat(2);
    if l1 != l0 { return -7; }
    if bulkhead_available(bh) != 1 { return -8; }
    1
}

pub fn main() with Clock, Suspend {
    let g = check_gcra_100k();
    let b = check_breaker_100k();
    let a = check_adaptive_100k();
    let h = check_bulkhead_100k();
    print(g, b, a, h);
}
"#,
    )
    .unwrap();

    let o2 = compile_and_run_c(&src, &dir, "steady_o2", &[], O2_FLAGS, &[]);
    assert!(o2.status.success(), "O2 100k failed\n{}", report(&o2));
    assert_eq!(text(&o2.stdout).trim(), "1 1 1 1", "{}", report(&o2));
    assert!(text(&o2.stderr).contains("alloc_grow=0 "), "expected alloc_grow=0\n{}", report(&o2));
    assert_zero_live(&o2, "steady_o2");

    let san = compile_and_run_c(
        &src,
        &dir,
        "steady_san",
        &[],
        SAN_FLAGS,
        &[("ASAN_OPTIONS", "detect_leaks=1")],
    );
    assert!(san.status.success(), "ASan 100k failed\n{}", report(&san));
    assert_eq!(text(&san.stdout).trim(), "1 1 1 1", "{}", report(&san));
    assert!(text(&san.stderr).contains("alloc_grow=0 "), "expected alloc_grow=0\n{}", report(&san));
    assert_zero_live(&san, "steady_san");
    no_findings(&san);
}

#[test]
fn t4_adaptive_1000_seeded_samples_bit_identical_and_bounded_oscillation() {
    let dir = private_dir(&repo_root().join("scratch/resilience_pkg"), "adaptive_1000");
    fs::write(
        dir.join("caiman.toml"),
        "package = \"resil_adp1000\"\nlayer = 3\ndepends = [\"std\", \"resilience\"]\n",
    )
    .unwrap();
    let src = dir.join("adp1000.cm");
    fs::write(
        &src,
        r#"import std.resilience.adaptive;
import std.resilience.types;

fn lcg_step(s: Int): Int {
    ((s * 1103515245) + 12345) & 2147483647
}

pub fn main() {
    var lim = match adaptive_new(4, 20, 100) {
        Ok(x) => x,
        Err(_) => { print("ERR_NEW"); return {}; },
    };
    var rng = 42;
    var acc = 0;
    var phase_a_ok = true;
    var phase_b_dropped = false;
    var steady_lo = 1000000;
    var steady_hi = 0;

    var i = 0;
    while i < 1000 {
        rng = lcg_step(rng);
        let rtt_ns = if i < 100 {
            0
        } else if i < 250 {
            35000000 + (rng % 15000000)
        } else {
            8000000 + (rng % 400000)
        };
        match adaptive_try_acquire_at(lim, i) {
            Ok(p) => { discard adaptive_release_ns(lim, p, rtt_ns); },
            Err(_) => { print("ERR_ACQ"); return {}; },
        }
        let eff = adaptive_limit(lim);
        let ppm = adaptive_limit_ppm(lim);
        acc = ((acc * 31) + (ppm & 1048575)) & 2147483647;
        if i < 100 && eff < 20 { phase_a_ok = false; }
        if i == 249 && eff < 20 { phase_b_dropped = true; }
        if i >= 850 {
            if eff < steady_lo { steady_lo = eff; }
            if eff > steady_hi { steady_hi = eff; }
        }
        i = i + 1;
    }
    let osc_ok = steady_lo > 0 && (steady_hi - steady_lo) * 100 <= steady_hi * 15 && adaptive_noload_ns(lim) >= 6000000;
    print(phase_a_ok, phase_b_dropped, osc_ok, acc, adaptive_limit_ppm(lim), adaptive_noload_ns(lim));
}
"#,
    )
    .unwrap();

    let interp = run_bin(&[src.to_str().unwrap()], &[], scaled(120));
    assert!(interp.status.success(), "interp adaptive 1000 failed\n{}", report(&interp));
    let want = text(&interp.stdout).trim().to_string();
    assert!(want.starts_with("true true true "), "unexpected adaptive invariants: {want}");

    let o2 = compile_and_run_c(&src, &dir, "adp1000_o2", &[], O2_FLAGS, &[]);
    assert!(o2.status.success(), "O2 adaptive 1000 failed\n{}", report(&o2));
    assert_eq!(text(&o2.stdout).trim(), want, "O2 diverged from interp");
    assert_zero_live(&o2, "adp1000_o2");

    let san = compile_and_run_c(
        &src,
        &dir,
        "adp1000_san",
        &[],
        SAN_FLAGS,
        &[("ASAN_OPTIONS", "detect_leaks=1")],
    );
    assert!(san.status.success(), "ASan adaptive 1000 failed\n{}", report(&san));
    assert_eq!(text(&san.stdout).trim(), want, "ASan diverged from interp");
    assert_zero_live(&san, "adp1000_san");
    no_findings(&san);
}

#[test]
fn t5_test_clock_30d_and_hedged_read_cancel_unwind_o2_and_san() {
    let dir = private_dir(&repo_root().join("scratch/resilience_pkg"), "clock_hedge");
    fs::write(
        dir.join("caiman.toml"),
        "package = \"resil_clock_hedge\"\nlayer = 3\ndepends = [\"std\", \"resilience\"]\n",
    )
    .unwrap();
    let src = dir.join("clock_hedge.cm");
    fs::write(
        &src,
        r#"import std.resilience.types;
import std.resilience.gcra;
import std.resilience.breaker;
import std.resilience.adaptive;
import std.resilience.bulkhead;
import std.resilience.hedge;

fn backup_waiter(io_ran: Channel[Int]) with Clock, Suspend {
    hedge_wait_stagger_ms(25);
    discard send(io_ran, 1);
}

fn check_clock_primitives(): Bool with Clock {
    var rl = match gcra_new(16, 8, 100, 2, FullPolicy::Reject) {
        Ok(x) => x,
        Err(_) => { return false; },
    };
    if !(gcra_check_int(rl, 1) == Ok(RateDecision { allowed: true, retry_after_ns: 0 })) { return false; }
    if !(gcra_check_int(rl, 1) == Ok(RateDecision { allowed: true, retry_after_ns: 0 })) { return false; }
    if !(gcra_check_int(rl, 1) == Ok(RateDecision { allowed: true, retry_after_ns: 0 })) { return false; }
    if !(gcra_check_int(rl, 1) == Ok(RateDecision { allowed: false, retry_after_ns: 10000000 })) { return false; }
    test_clock_advance(2592000000);
    if !(gcra_check_int(rl, 1) == Ok(RateDecision { allowed: true, retry_after_ns: 0 })) { return false; }

    let cfg = BreakerConfig {
        ring_len: 4, bucket_ns: 1000000000, min_samples: 1, failure_bps: 5000,
        open_duration_ns: 5000000000, max_probes: 1, success_threshold: 1,
    };
    var cb = match breaker_new(cfg) {
        Ok(x) => x,
        Err(_) => { return false; },
    };
    match breaker_allow(cb) {
        Ok(p) => { discard breaker_finish_err(cb, p); },
        Err(_) => { return false; },
    }
    test_clock_advance(4999);
    match breaker_allow(cb) {
        Ok(p) => { discard p.close(); return false; },
        Err(e) => { if resilience_http_status(e) != 503 { return false; } },
    }
    test_clock_advance(1);
    match breaker_allow(cb) {
        Ok(p) => { discard breaker_finish_ok(cb, p); },
        Err(_) => { return false; },
    }
    if breaker_state(cb) != BreakerState::Closed { return false; }

    var adp = match adaptive_new(2, 10, 40) {
        Ok(x) => x,
        Err(_) => { return false; },
    };
    var k = 0;
    while k < 10 {
        match adaptive_try_acquire(adp) {
            Ok(p) => { discard adaptive_release(adp, p); },
            Err(_) => { return false; },
        }
        k = k + 1;
    }
    adaptive_limit(adp) >= 10
}

fn check_hedge_stagger_cancel(): Bool with Clock, Suspend, Spawn {
    let io_ran: Channel[Int] = channel(1, Fail);
    let h = spawn backup_waiter(io_ran.clone());
    yield();
    test_clock_advance(24);
    yield();
    cancel(h);
    yield();
    yield();
    let cancelled_before_io = match try_recv(io_ran) {
        Some(_) => false,
        None => true,
    };
    if !cancelled_before_io { return false; }

    let io_ran2: Channel[Int] = channel(1, Block);
    let _h2 = spawn backup_waiter(io_ran2.clone());
    yield();
    test_clock_advance(25);
    yield();
    let fired_at_25 = recv(io_ran2) == 1;
    let t6 = hedge_sim_trace6(42) == 1;
    let hr = match hedged_read_call() {
        Ok(b) => bytes_eq_str(b, "hedge:primary"),
        Err(_) => false,
    };
    fired_at_25 && t6 && hr
}

pub fn main() with Clock, Suspend, Spawn {
    let ok1 = check_clock_primitives();
    let ok2 = check_hedge_stagger_cancel();
    let l0 = runtime_stat(2);
    var k = 0;
    var ok3 = true;
    while k < 10 {
        if hedge_sim_trace6(42 + k) != 1 { ok3 = false; }
        k = k + 1;
    }
    let l1 = runtime_stat(2);
    if ok1 && ok2 && ok3 {
        if l1 == l0 { print("CLOCK_HEDGE_OK_ZERO_GROWTH"); }
        else { print("CLOCK_HEDGE_OK_SEEDED"); }
    } else {
        print("FAIL", ok1, ok2, ok3, l0, l1);
    }
}
"#,
    )
    .unwrap();

    // 1. Unseeded --test-clock: exact 0 live-block growth (l1 == l0) and <= 8 live blocks on O2 + ASan+UBSan+LSan.
    let interp_unseeded = run_bin(&["--test-clock", src.to_str().unwrap()], &[], scaled(120));
    assert!(interp_unseeded.status.success(), "interp --test-clock failed\n{}", report(&interp_unseeded));
    assert_eq!(text(&interp_unseeded.stdout).trim(), "CLOCK_HEDGE_OK_ZERO_GROWTH", "{}", report(&interp_unseeded));

    let o2_unseeded = compile_and_run_c(&src, &dir, "clock_hedge_o2", &["--test-clock"], O2_FLAGS, &[]);
    assert!(o2_unseeded.status.success(), "O2 --test-clock failed\n{}", report(&o2_unseeded));
    assert_eq!(text(&o2_unseeded.stdout).trim(), "CLOCK_HEDGE_OK_ZERO_GROWTH", "{}", report(&o2_unseeded));
    // 6 process-init blocks + 2 one-time rt_jw race waiter-table blocks (0 growth across 10 iters verified via l1 == l0).
    assert!(parse_live(&o2_unseeded, "clock_hedge_o2") <= 8, "{}", report(&o2_unseeded));

    let san_unseeded = compile_and_run_c(
        &src,
        &dir,
        "clock_hedge_san",
        &["--test-clock"],
        SAN_FLAGS,
        &[("ASAN_OPTIONS", "detect_leaks=1")],
    );
    assert!(san_unseeded.status.success(), "ASan --test-clock failed\n{}", report(&san_unseeded));
    assert_eq!(text(&san_unseeded.stdout).trim(), "CLOCK_HEDGE_OK_ZERO_GROWTH", "{}", report(&san_unseeded));
    assert!(parse_live(&san_unseeded, "clock_hedge_san") <= 8, "{}", report(&san_unseeded));
    no_findings(&san_unseeded);

    // 2. Seeded --test-clock --seed 42 (channel-delay fault injection): passes on interp, O2, and ASan+UBSan+LSan.
    let interp_seeded = run_bin(&["--test-clock", "--seed", "42", src.to_str().unwrap()], &[], scaled(120));
    assert!(interp_seeded.status.success(), "interp --test-clock --seed 42 failed\n{}", report(&interp_seeded));
    assert!(text(&interp_seeded.stdout).contains("CLOCK_HEDGE_OK_"), "{}", report(&interp_seeded));

    let o2_seeded = compile_and_run_c(
        &src,
        &dir,
        "clock_hedge_seed_o2",
        &["--test-clock"],
        O2_FLAGS,
        &[("CAIMAN_SEED", "42")],
    );
    assert!(o2_seeded.status.success(), "O2 --test-clock CAIMAN_SEED=42 failed\n{}", report(&o2_seeded));
    assert!(text(&o2_seeded.stdout).contains("CLOCK_HEDGE_OK_"), "{}", report(&o2_seeded));

    let san_seeded = compile_and_run_c(
        &src,
        &dir,
        "clock_hedge_seed_san",
        &["--test-clock"],
        SAN_FLAGS,
        &[("CAIMAN_SEED", "42"), ("ASAN_OPTIONS", "detect_leaks=1")],
    );
    assert!(san_seeded.status.success(), "ASan --test-clock CAIMAN_SEED=42 failed\n{}", report(&san_seeded));
    assert!(text(&san_seeded.stdout).contains("CLOCK_HEDGE_OK_"), "{}", report(&san_seeded));
    no_findings(&san_seeded);
}

#[test]
fn t6_compile_fail_idempotence_opaque_and_recursion_guards() {
    let dir = private_dir(&repo_root().join("scratch/resilience_pkg"), "compile_fail");
    fs::write(
        dir.join("caiman.toml"),
        "package = \"resil_cf\"\nlayer = 3\ndepends = [\"std\", \"resilience\"]\n",
    )
    .unwrap();

    let cases: [(&str, &str, &str); 10] = [
        (
            "e0405_retry_non_idem.cm",
            "E0405",
            "import std.resilience.types;\nfn charge_card(): Result[ResilienceErr, Int] with Net { Ok(1) }\npub fn main() with Net { discard retry(charge_card); }\n",
        ),
        (
            "e0408_idem_clock.cm",
            "E0408",
            "import std.resilience.types;\nidempotent fn bad_ts(): Int with Clock { wall_clock_ms() }\npub fn main() with Clock { print(bad_ts()); }\n",
        ),
        (
            "e0408_idem_spawn.cm",
            "E0408",
            "import std.resilience.types;\nfn work(): Int with Suspend { yield(); 1 }\nidempotent fn bad_sp(): Int with Spawn, Suspend { let h = spawn work(); h.join() }\npub fn main() with Spawn, Suspend { print(bad_sp()); }\n",
        ),
        (
            "e0706_forge_witness.cm",
            "E0706",
            "import std.resilience.types;\npub fn main() { let w = IdempotentReadWitness { digest: 1 }; print(hedge_witness_digest(w)); }\n",
        ),
        (
            "e0706_read_rate_limiter.cm",
            "E0706",
            "import std.resilience.gcra;\npub fn main() { match gcra_new(4, 8, 10, 1, FullPolicy::Reject) { Ok(lim) => print(lim.emission_ns), Err(_) => {} } }\n",
        ),
        (
            "e0706_read_breaker.cm",
            "E0706",
            "import std.resilience.breaker;\npub fn main() { let cfg = breaker_config_default(); match breaker_new(cfg) { Ok(cb) => print(cb.epoch), Err(_) => {} } }\n",
        ),
        (
            "e0706_read_probe_permit.cm",
            "E0706",
            "import std.resilience.breaker;\npub fn main() { let cfg = breaker_config_default(); match breaker_new(cfg) { Ok(mut_cb) => { var cb = mut_cb; match breaker_allow_at(cb, 1000) { Ok(p) => { print(p.epoch); discard p.close(); }, Err(_) => {} } }, Err(_) => {} } }\n",
        ),
        (
            "e0706_read_bulkhead_permit.cm",
            "E0706",
            "import std.resilience.bulkhead;\npub fn main() with Suspend { let cfg = BulkheadConfig { max_concurrent: 1, queue_capacity: 0, policy: BulkheadQueuePolicy::FailImmediate, retry_after_ms: 10 }; match bulkhead_new(cfg) { Ok(bh) => { match bulkhead_try_acquire(bh) { Ok(p) => { print(p.tok); discard p.close(); }, Err(_) => {} } }, Err(_) => {} } }\n",
        ),
        (
            "e1101_recursive_retry.cm",
            "E1101",
            "import std.resilience.types;\nidempotent fn rec_try(): Result[ResilienceErr, Int] with Suspend { yield(); retry(rec_try) }\npub fn main() with Suspend { discard rec_try(); }\n",
        ),
        (
            "e1101_recursive_race.cm",
            "E1101",
            "import std.resilience.types;\nfn fast_leg(): Int with Suspend { yield(); 1 }\nfn rec_leg(): Int with Spawn, Suspend { race(fast_leg, rec_leg) }\npub fn main() with Spawn, Suspend { print(rec_leg()); }\n",
        ),
    ];

    for (fname, want_code, body) in cases {
        let path = dir.join(fname);
        fs::write(&path, body).unwrap();
        let out = run_bin(&[path.to_str().unwrap()], &[], scaled(60));
        assert!(
            !out.status.success(),
            "{fname}: expected compile failure {want_code}, but succeeded\n{}",
            report(&out)
        );
        let stderr = text(&out.stderr);
        assert!(
            stderr.contains(want_code),
            "{fname}: expected error code {want_code}\n{}",
            report(&out)
        );
    }
}
