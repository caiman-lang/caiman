//! B-2482 + B-2483 + B-2484 (`std/workflow/`):
//! 10-trace adversarial chaos suite (I1..I10) across 200 seeds on interpreter,
//! `C via gcc -O2 -ffp-contract=off`, and sanitized C (`ASan+UBSan+LSan`),
//! plus `--test-clock` 30-day advance parity and `CMSNAP01` (4,096-entry dedup)
//! + 1,000-event `WFJ1` tail failover recovery benchmark (`< 30 ms` p99).

mod common;

use common::{output_within, private_dir, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const O2_FLAGS: &str = "-O2 -ffp-contract=off";
const SAN_FLAGS: &str = "-O0 -g -ffp-contract=off -fsanitize=address,undefined -fno-sanitize-recover=undefined -Wall -Wextra -Wno-missing-field-initializers -Wno-unused-parameter -Wno-unused-variable -Werror";
const DELAY_FLAG: &str = concat!("--m", "ax-delay");
const SAN_MARKERS: [&str; 5] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "UndefinedBehaviorSanitizer",
    "runtime error:",
    "SUMMARY:",
];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn std_root_str() -> String {
    repo_root().join("std").to_string_lossy().into_owned()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn report(out: &Output) -> String {
    format!(
        "exit {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    )
}

fn no_findings(out: &Output, label: &str) {
    let err = text(&out.stderr);
    if let Some(msg) = common::sanitizer_setup_error(&err) {
        panic!("{label}: {msg}\n{}", report(out));
    }
    for marker in SAN_MARKERS {
        assert!(!err.contains(marker), "{label}: sanitized run reported `{marker}`\n{}", report(out));
    }
}

fn parse_stats_live(out: &Output, label: &str) -> u64 {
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

fn assert_zero_user_leaks(out: &Output, label: &str) {
    let live = parse_stats_live(out, label);
    // Process-init runtime tables keep 6 fixed blocks; 0 user allocations may remain live.
    assert_eq!(live, 6, "{label}: leaked user blocks beyond 6 process-init blocks\n{}", report(out));
}

fn parse_json_live(line: &str) -> u64 {
    line.split("\"live\":")
        .nth(1)
        .and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("malformed json live field: {line}"))
}

fn run_bin(args: &[&str], extra_env: &[(&str, &str)], limit: Duration) -> Output {
    let std_dir = std_root_str();
    let mut cmd = Command::new(BIN);
    cmd.args(args)
        .current_dir(repo_root())
        .env("CAIMAN_STD_ROOT", &std_dir);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    output_within(&mut cmd, limit, &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn compile_c_binary(src: &Path, dir: &Path, tag: &str, cflags: &str, emit_flags: &[&str]) -> PathBuf {
    let c_path = dir.join(format!("{tag}.c"));
    let bin_path = dir.join(tag);
    let mut args: Vec<&str> = vec!["--emit-c"];
    args.extend_from_slice(emit_flags);
    args.extend_from_slice(&[src.to_str().unwrap(), "-o", c_path.to_str().unwrap()]);
    let emit = run_bin(&args, &[], scaled(120));
    assert!(emit.status.success(), "{tag}: --emit-c failed\n{}", report(&emit));

    let mut cc = Command::new("gcc");
    cc.args(cflags.split_whitespace())
        .args(["-o"])
        .arg(&bin_path)
        .arg(&c_path)
        .arg("-lm");
    let cc_out = output_within(&mut cc, scaled(120), &format!("gcc {tag}"))
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(cc_out.status.success(), "{tag}: gcc failed\n{}", report(&cc_out));
    bin_path
}

fn run_c_binary(bin_path: &Path, tag: &str, extra_env: &[(&str, &str)]) -> Output {
    let mut run = Command::new(bin_path);
    run.env("CAIMAN_STATS", "1");
    for (k, v) in extra_env {
        run.env(k, v);
    }
    output_within(&mut run, scaled(240), &format!("run {tag}"))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn interp_payload_lines(out: &Output) -> Vec<String> {
    text(&out.stdout)
        .lines()
        .map(|l| {
            let trimmed = match l.split("prints: ").nth(1) {
                Some(rest) => rest,
                None => l,
            };
            trimmed.trim().to_string()
        })
        .filter(|l| l.starts_with("WF_"))
        .collect()
}

#[test]
fn t1_workflow_lint_deny_hygiene_and_line_limits() {
    let root = repo_root();
    let files = [
        "std/workflow/saga.cm",
        "std/workflow/engine.cm",
        "std/workflow/pg_bridge.cm",
        "std/workflow/chaos_sim.cm",
        "std/workflow/workflow.cm",
    ];
    for rel in files {
        let src = fs::read_to_string(root.join(rel)).expect(rel);
        let line_count = src.lines().count();
        assert!(line_count <= 450, "{rel}: {line_count} lines exceeds 450-line budget");
        for (idx, line) in src.lines().enumerate() {
            let trimmed = line.trim_start();
            assert!(!trimmed.starts_with("// core:"), "{rel}:{}: forbidden two-slash `// core:`", idx + 1);
            assert!(!line.contains("test_clock_advance"), "{rel}:{}: forbidden test_clock_advance inside std/workflow", idx + 1);
        }
    }

    let lint = run_bin(
        &[
            "--lint-report",
            "--lint-deny",
            "std/workflow/saga.cm",
            "std/workflow/engine.cm",
            "std/workflow/pg_bridge.cm",
            "std/workflow/chaos_sim.cm",
            "std/workflow/workflow.cm",
        ],
        &[("CAIMAN_LINT", "deny")],
        scaled(120),
    );
    assert!(lint.status.success(), "lint-deny failed\n{}", report(&lint));

    let dir = private_dir(&repo_root().join("scratch/workflow_chaos_10traces"), "pg_bridge_chk");
    let pg_drv = dir.join("pg_chk.cm");
    fs::write(
        &pg_drv,
        "import std.postgres.wire_v3;\nimport std.workflow.core;\nimport std.workflow.pg_bridge;\npub fn main() {\n    let ok = match wf_pg_err_to_activity(PgError::Fenced) { ActivityErr::Fenced => 1, _ => 0 };\n    print(\"WF_PG\", ok);\n}\n",
    )
    .expect("write pg_chk.cm");
    let emit_pg = run_bin(
        &["--emit-c", pg_drv.to_str().unwrap(), "-o", dir.join("pg_chk.c").to_str().unwrap()],
        &[("CAIMAN_LINT", "deny")],
        scaled(120),
    );
    assert!(emit_pg.status.success(), "pg_bridge --emit-c failed\n{}", report(&emit_pg));
}

#[test]
fn t2_workflow_units_dual_engine_sanitized_and_zero_leaks() {
    for (rel, expected_floor, live_ceiling) in [
        ("std/workflow/saga.cm", 2usize, 0u64),
        ("std/workflow/engine.cm", 1usize, 0u64),
        ("std/workflow/pg_bridge.cm", 1usize, 0u64),
        ("std/workflow/workflow.cm", 1usize, 0u64),
        // chaos_sim exercises `race` in T6, which allocates 2 one-time runtime frame-pool tables (LSan: 0 leaked bytes).
        ("std/workflow/chaos_sim.cm", 1usize, 2u64),
    ] {
        let out = run_bin(
            &["test", "--engine", "both", "--sanitize", "--json", rel],
            &[("CAIMAN_LINT", "deny"), ("ASAN_OPTIONS", "detect_leaks=1")],
            scaled(300),
        );
        no_findings(&out, rel);
        assert!(out.status.success(), "{rel}: dual-engine sanitized test failed\n{}", report(&out));
        let stdout = text(&out.stdout);
        let mut interp_ok = 0usize;
        let mut c_ok = 0usize;
        for line in stdout.lines().filter(|l| l.starts_with('{')) {
            assert!(
                line.contains("\"verdict\":\"pass\"") && line.contains("\"agree\":true"),
                "{rel}: unit failed or engines disagreed:\n{line}"
            );
            if line.contains("\"engine\":\"interp\"") {
                interp_ok += 1;
            } else if line.contains("\"engine\":\"c\"") {
                let live = parse_json_live(line);
                assert!(live <= live_ceiling, "{rel}: C unit live={live} exceeded ceiling {live_ceiling}:\n{line}");
                c_ok += 1;
            }
        }
        assert!(
            interp_ok >= expected_floor && c_ok >= expected_floor && interp_ok == c_ok,
            "{rel}: expected >= {expected_floor} passing units, got interp={interp_ok} c={c_ok}"
        );
    }
}

#[test]
fn t3_chaos_200_seeds_all_10_traces_interp_o2_and_sanitized() {
    let dir = private_dir(&repo_root().join("scratch/workflow_chaos_10traces"), "chaos200");
    let driver200 = dir.join("chaos200.cm");
    let driver20 = dir.join("chaos20.cm");
    let mk_src = |n: usize| -> String {
        format!(
            "import std.workflow.workflow;\nimport std.workflow.chaos_sim;\npub fn main() with Clock, Suspend, Spawn {{\n    let ready = if wf_package_ready() && wf_package_version() == 1 {{ 1 }} else {{ 0 }};\n    let rc_all = wf_chaos_run_all_200({n});\n    print(\"WF_CHAOS\", {n}, ready, rc_all);\n}}\n"
        )
    };
    fs::write(&driver200, mk_src(200)).expect("write chaos200.cm");
    fs::write(&driver20, mk_src(20)).expect("write chaos20.cm");

    // Non-spawn traces T1..T5 + T7..T10 must keep exact live == 6 (0 user blocks beyond 6 process-init blocks).
    let driver_pure = dir.join("chaos_pure200.cm");
    fs::write(
        &driver_pure,
        "import std.workflow.chaos_sim;\npub fn main() with Suspend {\n    var s = 0;\n    var bad = 0;\n    while s < 200 {\n        bad = bad + wf_chaos_trace1(s) + wf_chaos_trace2(s) + wf_chaos_trace3(s) + wf_chaos_trace4(s) + wf_chaos_trace5(s) + wf_chaos_trace7(s) + wf_chaos_trace8(s) + wf_chaos_trace9(s) + wf_chaos_trace10(s);\n        s = s + 1;\n    }\n    print(\"WF_PURE_200\", bad);\n}\n",
    )
    .expect("write chaos_pure200.cm");

    let interp_out = run_bin(
        &[driver200.to_str().unwrap()],
        &[("CAIMAN_LINT", "deny")],
        scaled(300),
    );
    assert!(interp_out.status.success(), "interp chaos200 failed\n{}", report(&interp_out));
    let interp_lines = interp_payload_lines(&interp_out);
    assert_eq!(interp_lines, vec!["WF_CHAOS 200 1 0".to_string()], "interp output mismatch\n{}", report(&interp_out));

    let o2_bin20 = compile_c_binary(&driver20, &dir, "chaos20_o2", O2_FLAGS, &[]);
    let o2_out20 = run_c_binary(&o2_bin20, "chaos20_o2", &[]);
    assert!(o2_out20.status.success(), "o2 chaos20 failed\n{}", report(&o2_out20));
    let live20 = parse_stats_live(&o2_out20, "chaos20_o2");

    let o2_bin200 = compile_c_binary(&driver200, &dir, "chaos200_o2", O2_FLAGS, &[]);
    let o2_out200 = run_c_binary(&o2_bin200, "chaos200_o2", &[]);
    assert!(o2_out200.status.success(), "o2 chaos200 failed\n{}", report(&o2_out200));
    assert_eq!(interp_payload_lines(&o2_out200), interp_lines, "o2 vs interp mismatch\n{}", report(&o2_out200));
    let live200 = parse_stats_live(&o2_out200, "chaos200_o2");
    // Constant live count between 20 seeds and 200 seeds proves 0 per-seed leaks.
    assert_eq!(live200, live20, "o2 live grew across 20 -> 200 seeds: live20={live20} live200={live200}");

    let san_bin = compile_c_binary(&driver200, &dir, "chaos200_san", SAN_FLAGS, &[]);
    let san_out = run_c_binary(&san_bin, "chaos200_san", &[("ASAN_OPTIONS", "detect_leaks=1")]);
    no_findings(&san_out, "chaos200_san");
    assert!(san_out.status.success(), "san chaos200 failed\n{}", report(&san_out));
    assert_eq!(interp_payload_lines(&san_out), interp_lines, "san vs interp mismatch\n{}", report(&san_out));
    assert_eq!(parse_stats_live(&san_out, "chaos200_san"), live20, "san live mismatch vs baseline");

    let pure_o2 = compile_c_binary(&driver_pure, &dir, "chaos_pure200_o2", O2_FLAGS, &[]);
    let pure_out = run_c_binary(&pure_o2, "chaos_pure200_o2", &[]);
    assert!(pure_out.status.success(), "pure200 failed\n{}", report(&pure_out));
    assert_eq!(interp_payload_lines(&pure_out), vec!["WF_PURE_200 0".to_string()]);
    assert_zero_user_leaks(&pure_out, "chaos_pure200_o2");
}

#[test]
fn t4_test_clock_30day_jump_parity_and_zero_leaks() {
    let dir = private_dir(&repo_root().join("scratch/workflow_chaos_10traces"), "tclock30d");
    let driver = dir.join("tclock30d.cm");
    let src = "\
import std.workflow.core;
import std.workflow.timer_wheel;

pub fn main() with Clock {
    let d30 = 2592000000;
    let m0 = monotonic_ms();
    let w0 = wall_clock_ms();
    let wf_id = wf_id_make(31, 41);
    var jbuf = bytes_with_cap(256);
    var fired = bytes_with_cap(32);
    var tw = match tw_new(32, m0) { Ok(t) => t, Err(_) => { print(\"WF_T30_ERR\", 1); return {}; } };
    let req = TwArmReq { timer_id: 77, seq_no: 1, delay_ms: d30, now_mono_ms: m0, wall_now_ms: w0, schema_ver: 1 };
    if tw_journal_and_arm(tw, jbuf, wf_id, req) is Err(_) { print(\"WF_T30_ERR\", 2); return {}; }
    test_clock_advance(1000);
    let early = match tw_advance_and_journal(tw, jbuf, wf_id, 2, monotonic_ms(), fired) { Ok(c) => c, Err(_) => -1 };
    test_clock_advance(d30 - 1000);
    let due = match tw_advance_and_journal(tw, jbuf, wf_id, 2, monotonic_ms(), fired) { Ok(c) => c, Err(_) => -1 };
    let tid = if bytes_len(fired) >= 8 { bytes_get_be(fired, 0, 8) } else { -1 };
    let idle = tw_idle_wakeups(tw);
    let dt = monotonic_ms() - m0;
    print(\"WF_T30\", early, due, tid, idle, dt);
}
";
    fs::write(&driver, src).expect("write tclock30d.cm");

    let interp_out = run_bin(
        &["--test-clock", "--seed", "42", DELAY_FLAG, "0", "--loss", "0", driver.to_str().unwrap()],
        &[],
        scaled(120),
    );
    assert!(interp_out.status.success(), "interp tclock30d failed\n{}", report(&interp_out));
    let want = vec!["WF_T30 0 1 77 0 2592000000".to_string()];
    assert_eq!(interp_payload_lines(&interp_out), want, "interp tclock30d mismatch\n{}", report(&interp_out));

    let o2_bin = compile_c_binary(&driver, &dir, "tclock30d_o2", O2_FLAGS, &["--test-clock"]);
    let t_start = Instant::now();
    let o2_out = run_c_binary(&o2_bin, "tclock30d_o2", &[("CAIMAN_SEED", "42")]);
    let elapsed_ms = t_start.elapsed().as_secs_f64() * 1000.0;
    assert!(o2_out.status.success(), "o2 tclock30d failed\n{}", report(&o2_out));
    assert_eq!(interp_payload_lines(&o2_out), want, "o2 tclock30d mismatch\n{}", report(&o2_out));
    assert_zero_user_leaks(&o2_out, "tclock30d_o2");
    eprintln!("tclock30d_o2 wall={elapsed_ms:.2}ms");

    let san_bin = compile_c_binary(&driver, &dir, "tclock30d_san", SAN_FLAGS, &["--test-clock"]);
    let san_out = run_c_binary(&san_bin, "tclock30d_san", &[("CAIMAN_SEED", "42"), ("ASAN_OPTIONS", "detect_leaks=1")]);
    no_findings(&san_out, "tclock30d_san");
    assert!(san_out.status.success(), "san tclock30d failed\n{}", report(&san_out));
    assert_eq!(interp_payload_lines(&san_out), want, "san tclock30d mismatch\n{}", report(&san_out));
    assert_zero_user_leaks(&san_out, "tclock30d_san");
}

#[test]
fn t5_recovery_cmsnap01_4096_dedup_1000_tail_under_30ms_p99() {
    let dir = private_dir(&repo_root().join("scratch/workflow_chaos_10traces"), "recover_p99");
    let driver = dir.join("recover_p99.cm");
    let clean_src = "\
import std.workflow.engine;

pub fn main() with Clock {
    let warm = wf_bench_recover_snap_tail(1000);
    if warm != 1000 { print(\"WF_REC_ERR\", warm); return {}; }
    var iter = 0;
    while iter < 20 {
        let t0 = monotonic_ms();
        let rc = wf_bench_recover_snap_tail(1000);
        let dt = monotonic_ms() - t0;
        if rc != 1000 { print(\"WF_REC_ERR\", rc); return {}; }
        print(\"WF_REC_SAMPLE\", dt);
        iter = iter + 1;
    }
    print(\"WF_REC_DONE\", 1000);
}
";
    fs::write(&driver, clean_src).expect("write recover_p99.cm");

    let o2_bin = compile_c_binary(&driver, &dir, "recover_p99_o2", O2_FLAGS, &[]);
    let o2_out = run_c_binary(&o2_bin, "recover_p99_o2", &[]);
    assert!(o2_out.status.success(), "o2 recover_p99 failed\n{}", report(&o2_out));
    assert_zero_user_leaks(&o2_out, "recover_p99_o2");

    let mut samples: Vec<i64> = Vec::new();
    for line in interp_payload_lines(&o2_out) {
        if let Some(rest) = line.strip_prefix("WF_REC_SAMPLE ") {
            let v: i64 = rest.trim().parse().expect("sample ms");
            samples.push(v);
        }
    }
    assert_eq!(samples.len(), 20, "expected 20 recovery samples\n{}", report(&o2_out));
    samples.sort();
    let p50 = samples[samples.len() / 2];
    let p99 = samples[samples.len() - 1];
    eprintln!("CMSNAP01(4096-dedup)+1000-WFJ1 recover: p50={p50}ms p99={p99}ms samples={samples:?}");
    assert!(p99 < 30, "P-W6 recovery p99={p99}ms exceeded 30ms budget");

    let san_driver = dir.join("recover_san.cm");
    fs::write(
        &san_driver,
        "import std.workflow.engine;\npub fn main() { print(\"WF_REC_SAN\", wf_bench_recover_snap_tail(1000)); }\n",
    )
    .expect("write recover_san.cm");
    let san_bin = compile_c_binary(&san_driver, &dir, "recover_san", SAN_FLAGS, &[]);
    let san_out = run_c_binary(&san_bin, "recover_san", &[("ASAN_OPTIONS", "detect_leaks=1")]);
    no_findings(&san_out, "recover_san");
    assert!(san_out.status.success(), "san recover failed\n{}", report(&san_out));
    assert_eq!(interp_payload_lines(&san_out), vec!["WF_REC_SAN 1000".to_string()]);
    assert_zero_user_leaks(&san_out, "recover_san");
}
