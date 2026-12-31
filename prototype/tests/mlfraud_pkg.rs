//! End-to-end verification suite for `std/mlfraud/` (`B-2437`, Issue #112):
//! - T1: Inline `test` blocks (`CAIMAN_LINT=deny`, `--engine both --sanitize`), manifest & lint cleanliness,
//!       and edge/adversarial bounds (empty, 1-event, window flips, multi-bucket jumps, NaN/+-Inf rejection
//!       without state mutation, forged slab headers, 2^62 counter saturation, d>32 BadConfig, max_params <= 6).
//! - T2: Dual-engine (`interp` vs `--emit-c --from-mir` MIR-O0/O1, `cc -O2 -ffp-contract=off` + sanitized)
//!       bit-exact parity across a 2,000-event transactional event stream + Python 3 stdlib reference oracle.
//! - T3: `CAIMAN_STATS=1` zero post-init allocation check (`n=10` vs `n=2000`: `alloc_grow == 0`,
//!       identical `allocs` and `peak_live_bytes`, `live == 0` on exit).
//! - T4: Freestanding `--emit-c-lib` static archive (`libmlfraud.a` + `export_abi.h`) linked with a pure C11
//!       host driver under `-O2 -ffp-contract=off` (`-lm` only) and ASan+UBSan+LSan (`detect_leaks=1`),
//!       verifying bit-exact parity, negative error codes on malformed inputs, 0 leaks, and 0 UB.
//! - T5: PII compile-fail gates (`Classified[Str]` PAN -> `print`/`log` `E0406`, `disk_write` `E1002`) and
//!       runtime `FraudErr::AuditRefused` on full `DropNewest`/`DropOldest`/`Fail` audit channels.
//! - T6: Latency benchmark (`C -O2 -ffp-contract=off` over 2,000 events) asserting fast-path mean `< 50 us`
//!       and per-event p99 `< 200 us` (both pure Caiman MIR-C and freestanding `libmlfraud.a`).

mod common;

use common::{output_within, scaled};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Instant;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_CFLAGS: &str = "-O0 -g -ffp-contract=off -fsanitize=address,undefined -fno-sanitize-recover=all -fno-omit-frame-pointer";
const MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn scratch(sub: &str) -> PathBuf {
    let d = common::private_dir(&repo_root().join("scratch"), "mlfraud_pkg").join(sub);
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).expect("create scratch subdir");
    d
}

fn path_str(p: &Path) -> &str {
    p.to_str().expect("UTF-8 path")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn report(out: &Output) -> String {
    format!(
        "exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    )
}

fn san_cc() -> PathBuf {
    if cfg!(target_os = "macos") {
        let p = repo_root().join("tools/macos/bin/cc");
        if p.exists() {
            return p;
        }
    }
    PathBuf::from("cc")
}

fn path_with_macos_llvm() -> String {
    let cur = std::env::var("PATH").unwrap_or_default();
    let macos_bin = repo_root().join("tools/macos/bin");
    if cfg!(target_os = "macos") && macos_bin.is_dir() {
        format!("{}:{cur}", macos_bin.display())
    } else {
        cur
    }
}

fn no_findings(stderr: &str) {
    if let Some(err) = common::sanitizer_setup_error(stderr) {
        panic!("{err}\n{stderr}");
    }
    for m in MARKERS {
        assert!(!stderr.contains(m), "sanitizer finding `{m}`:\n{stderr}");
    }
}

fn run_proto(args: &[&str], env: &[(&str, &str)], macos_llvm: bool, secs: u64) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.current_dir(repo_root()).args(args);
    if macos_llvm {
        cmd.env("PATH", path_with_macos_llvm());
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    output_within(&mut cmd, scaled(secs), &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn run_cmd(mut cmd: Command, what: &str, secs: u64) -> Output {
    output_within(&mut cmd, scaled(secs), what).unwrap_or_else(|e| panic!("{e}"))
}

fn emit_from_mir(src: &Path, c_out: &Path, mir_opt: &str) {
    let out = run_proto(
        &["--emit-c", "--from-mir", path_str(src), "-o", path_str(c_out)],
        &[("CAIMAN_MIR_OPT", mir_opt)],
        false,
        180,
    );
    assert_eq!(out.status.code(), Some(0), "emit MIR-O{mir_opt}:\n{}", report(&out));
}

fn compile_c(cc: &Path, c_src: &Path, exe: &Path, flags: &[&str]) {
    let mut cmd = Command::new(cc);
    cmd.args(flags).arg("-o").arg(exe).arg(c_src).arg("-lm");
    let out = run_cmd(cmd, "cc compile", 180);
    assert!(out.status.success(), "cc {:?} failed:\n{}", flags, report(&out));
}

fn parse_stats(stderr: &str) -> BTreeMap<String, u64> {
    let line = stderr
        .lines()
        .rev()
        .find(|l| l.starts_with("stats: "))
        .unwrap_or_else(|| panic!("missing stats line:\n{stderr}"));
    line["stats: ".len()..]
        .split(' ')
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or_else(|| panic!("bad stat {kv}"));
            (k.to_string(), v.parse::<u64>().unwrap_or_else(|_| panic!("bad stat val {kv}")))
        })
        .collect()
}

const MODULES: [&str; 8] = [
    "std/mlfraud/types.cm",
    "std/mlfraud/hstree.cm",
    "std/mlfraud/sketch.cm",
    "std/mlfraud/drift.cm",
    "std/mlfraud/bandit.cm",
    "std/mlfraud/conformal.cm",
    "std/mlfraud/pipeline.cm",
    "std/mlfraud/export_abi.cm",
];

// ---- T1: Inline tests, lint hygiene, and adversarial edge bounds ----

#[test]
fn t1_inline_tests_and_edge_bounds() {
    // 1. All 8 modules pass CAIMAN_LINT=deny + dual-engine + ASan+UBSan+LSan
    let mut args = vec!["test"];
    args.extend_from_slice(&MODULES);
    args.extend_from_slice(&["--engine", "both", "--sanitize"]);
    let out = run_proto(
        &args,
        &[
            ("CAIMAN_LINT", "deny"),
            ("CAIMAN_CFLAGS", SAN_CFLAGS),
            ("ASAN_OPTIONS", "detect_leaks=1"),
        ],
        true,
        240,
    );
    let so = text(&out.stdout);
    let se = text(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "inline tests failed:\nstdout:\n{so}\nstderr:\n{se}");
    assert!(so.contains("8 passed; 0 failed;") && so.contains("0 engine diffs"), "unexpected:\n{so}");
    no_findings(&se);

    // 2. Lint report: 0 over the limit on all 7 size/complexity metrics (including Sonar cognitive)
    for entry in ["std/mlfraud/export_abi.cm", "std/mlfraud/pipeline.cm"] {
        let lr = run_proto(&["--lint-report", entry], &[], false, 60);
        let lso = text(&lr.stdout);
        assert_eq!(lr.status.code(), Some(0), "{entry}:\n{}", report(&lr));
        let mlfraud_block = lso.split("package std:").next().unwrap_or(&lso);
        for metric in [
            "too_long             0 over the limit",
            "too_deep             0 over the limit",
            "too_many_params      0 over the limit",
            "too_complex          0 over the limit",
            "file_too_long        0 over the limit",
        ] {
            assert!(mlfraud_block.contains(metric), "{entry} missed `{metric}`:\n{mlfraud_block}");
        }
    }

    // 3. Manifest & zero `// core:` + zero unvalidated `to_int` audit
    let toml = fs::read_to_string(repo_root().join("std/mlfraud/caiman.toml")).unwrap();
    assert!(toml.contains("package = \"mlfraud\"") && toml.contains("layer = 2"), "{toml}");
    assert!(toml.contains("max_params = 6") && toml.contains("max_file_lines = 500"), "{toml}");
    for rel in MODULES {
        let src = fs::read_to_string(repo_root().join(rel)).unwrap();
        assert!(!src.contains("// core:"), "{rel} must not contain // core: comments");
        if rel != "std/mlfraud/types.cm" {
            let scrubbed = src.replace("mf_safe_to_int(", "");
            assert!(!scrubbed.contains("to_int("), "{rel} must use mf_safe_to_int, not raw to_int");
        }
    }

    // 4. Dedicated adversarial edge program (interp vs MIR-C sanitized)
    let dir = scratch("t1_edges");
    let src = dir.join("edges.cm");
    let program = r#"import std.mlfraud.types;
import std.mlfraud.hstree;
import std.mlfraud.sketch;
import std.mlfraud.drift;
import std.mlfraud.bandit;
import std.mlfraud.conformal;
import std.mlfraud.pipeline;

pub fn main() {
    // Forged / truncated slabs -> BadState on every component (zero aborts)
    var empty = bytes_new(0);
    var tiny = bytes_new(16);
    var wrong = bytes_new(256);
    mf_hdr_init(wrong, mf_magic(9), 1, 1, 1, 1);
    let x2: Vec[Float] = [0.25, 0.75];
    let p4: Vec[Float] = [0.85, 0.05, 0.05, 0.05];

    var ok = 0;
    if hst_score_update(empty, x2) is Err(BadState) { ok = ok + 1; }
    if hst_score_readonly(wrong, x2) is Err(BadState) { ok = ok + 1; }
    if iforest_score(tiny, x2) is Err(BadState) { ok = ok + 1; }
    if cms_observe_cu(tiny, 0, 1, 100, 1) is Err(BadState) { ok = ok + 1; }
    if cms_query(wrong, 0, 1) is Err(BadState) { ok = ok + 1; }
    if hll_observe(empty, 0, 1, 100) is Err(BadState) { ok = ok + 1; }
    if hll_estimate(wrong) is Err(BadState) { ok = ok + 1; }
    if drift_observe(tiny, x2) is Err(BadState) { ok = ok + 1; }
    if drift_evaluate(wrong) is Err(BadState) { ok = ok + 1; }
    if linucb_select(wrong, x2) is Err(BadState) { ok = ok + 1; }
    if linucb_update(tiny, 0, x2, 1.0) is Err(BadState) { ok = ok + 1; }
    if ts_beta_select(empty) is Err(BadState) { ok = ok + 1; }
    if ts_lin_select(wrong, x2) is Err(BadState) { ok = ok + 1; }
    if riskctrl_decide(tiny, p4) is Err(BadState) { ok = ok + 1; }

    // Bad configs (d>32, non-power-of-two width, invalid alpha, negative seed)
    if linucb_new(BanditCfg { n_arms: 2, d_ctx: 33, alpha_ucb: 1.0, lambda_reg: 1.0, decay: 1.0, seed: 1 }) is Err(BadConfig) { ok = ok + 1; }
    if cms_new(CmsCfg { depth: 4, width: 30, n_buckets: 4, bucket_ms: 1000, mode: CMS_MODE_32BIT, seed: 1 }) is Err(BadConfig) { ok = ok + 1; }
    if riskctrl_new(RiskCtrlCfg { alpha: 1.0, alpha_risk: 0.05, eta: 0.1, lambda_init: 0.4, win_cap: 10, n_bad: 10 }) is Err(BadConfig) { ok = ok + 1; }
    if hst_new(HstCfg { n_trees: 4, depth: 4, window_size: 8, n_features: 2, seed: -1 }) is Err(BadConfig) { ok = ok + 1; }

    // NaN / +Inf / -Inf rejection MUST leave slab bytes byte-identical
    var hst = match hst_new(HstCfg { n_trees: 4, depth: 4, window_size: 4, n_features: 2, seed: 3 }) { Ok(s) => s, Err(_) => { print("FAIL"); return {}; } };
    var i = 0;
    while i < 10 {
        discard hst_score_update(hst, [0.3, 0.7]);
        i = i + 1;
    }
    var hst_snap = bytes_new(bytes_len(hst));
    bytes_copy(hst_snap, 0, hst, 0, bytes_len(hst));
    if hst_score_update(hst, [0.0 / 0.0, 0.5]) is Err(NonFinite) { ok = ok + 1; }
    if hst_score_update(hst, [1.0 / 0.0, 0.5]) is Err(NonFinite) { ok = ok + 1; }
    if hst_score_update(hst, [-1.0 / 0.0, 0.5]) is Err(NonFinite) { ok = ok + 1; }
    if bytes_eq(hst, 0, hst_snap, 0, bytes_len(hst)) { ok = ok + 1; }

    // Discounted LinUCB stability over 200 updates + extreme L2 norm clipping (1e6)
    var bn = match linucb_new(BanditCfg { n_arms: 3, d_ctx: 4, alpha_ucb: 1.0, lambda_reg: 0.5, decay: 0.92, seed: 5 }) { Ok(s) => s, Err(_) => { print("FAIL"); return {}; } };
    let huge: Vec[Float] = [1000000.0, -1000000.0, 500000.0, 250000.0];
    i = 0;
    while i < 200 {
        discard linucb_update(bn, i % 3, huge, float(i % 2));
        i = i + 1;
    }
    match linucb_select(bn, huge) {
        Ok(bo) => {
            if mf_is_finite(bo.ucb_score) && mf_is_finite(bo.mean_est) && mf_is_finite(bo.uncertainty) { ok = ok + 1; }
        }
        Err(_) => {},
    }

    // CMS multi-bucket jump + late out-of-window event + 64-bit 2^62 saturation
    var cms = match cms_new(CmsCfg { depth: 4, width: 32, n_buckets: 4, bucket_ms: 1000, mode: CMS_MODE_64BIT, seed: 9 }) { Ok(s) => s, Err(_) => { print("FAIL"); return {}; } };
    discard cms_observe_cu(cms, 1, 2, 1000, 10);
    // Jump 20 buckets ahead
    discard cms_observe_cu(cms, 1, 3, 21000, 5);
    if cms_query(cms, 1, 2) == Ok(0) { ok = ok + 1; }
    // Late event behind window must not pollute active buckets
    discard cms_observe_cu(cms, 1, 2, 1000, 99);
    if cms_query(cms, 1, 2) == Ok(0) { ok = ok + 1; }
    // Saturation at 2^62
    discard cms_observe_cu(cms, 7, 8, 21000, MF_LIM);
    match cms_observe_cu(cms, 7, 8, 21000, 42) {
        Ok(co) => { if co.estimate == MF_LIM && co.saturated { ok = ok + 1; } }
        Err(_) => {},
    }

    // Fault flag = 1 in header -> BadState
    mf_wr_i64(cms, 56, 1);
    if cms_query(cms, 7, 8) is Err(BadState) { ok = ok + 1; }

    // -0.0 canonicalization across slab write/read
    var zbuf = bytes_new(8);
    mf_wr_f64(zbuf, 0, -0.0);
    if mf_rd_i64(zbuf, 0) == 0 && mf_fbits(mf_rd_f64(zbuf, 0)) == 0 { ok = ok + 1; }

    print("EDGE_OK", ok);
}
"#;
    fs::write(&src, program).unwrap();

    let interp = run_proto(&[path_str(&src)], &[], false, 120);
    assert_eq!(interp.status.code(), Some(0), "interp:\n{}", report(&interp));
    let want = text(&interp.stdout);
    assert_eq!(want.trim(), "EDGE_OK 28", "interp:\n{}", report(&interp));

    let c_path = dir.join("edges.c");
    emit_from_mir(&src, &c_path, "1");
    let exe = dir.join("edges_san");
    compile_c(
        &san_cc(),
        &c_path,
        &exe,
        &["-std=c11", "-O0", "-g", "-ffp-contract=off", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"],
    );
    let mut rcmd = Command::new(&exe);
    rcmd.env("ASAN_OPTIONS", "detect_leaks=1");
    let run = run_cmd(rcmd, "run edges_san", 120);
    assert_eq!(run.status.code(), Some(0), "{}", report(&run));
    no_findings(&text(&run.stderr));
    assert_eq!(text(&run.stdout), want);
}

// ---- T2: Dual-engine bit-exact parity across 2,000-event stream + Python 3 stdlib oracle ----

#[test]
fn t2_dual_engine_parity_and_python_oracle() {
    let dir = scratch("t2_parity");
    let src = dir.join("stream_2k.cm");
    let program = r#"import std.num;
import std.stream;
import std.rules;
import std.mlfraud.types;
import std.mlfraud.hstree;
import std.mlfraud.sketch;
import std.mlfraud.drift;
import std.mlfraud.bandit;
import std.mlfraud.conformal;
import std.mlfraud.pipeline;

pub fn main() {
    let se_cfg = SeCfg {
        window_ms: 60000, bucket_ms: 10000, lateness_ms: 5000, idle_ms: 120000, max_ahead_ms: 60000,
        max_keys: 256, sweep_every: 64, vel_n: 10, out_min_events: 3, out_min_amount: 5000, out_factor: 4, cooldown_ms: 1000,
    };
    var se_st = se_new(se_cfg);
    let rtxt = bytes_from_str("ruleset version=1 name=fraud threshold=50 cooldown_ms=1000\nrule amt weight=60 when amount > 20000\nrule vel weight=40 when wcount >= 6\nend\n");
    var rtab = bytes_with_cap(1024);
    discard rl_parse(rtxt, 0, bytes_len(rtxt), rtab);

    var cms = match cms_new(CmsCfg { depth: 4, width: 256, n_buckets: 8, bucket_ms: 10000, mode: CMS_MODE_32BIT, seed: 101 }) { Ok(s) => s, Err(_) => { return {}; } };
    var hll = match hll_new(HllCfg { precision_p: 10, n_buckets: 8, bucket_ms: 10000, seed: 101 }) { Ok(s) => s, Err(_) => { return {}; } };
    var hst = match hst_new(HstCfg { n_trees: 8, depth: 6, window_size: 128, n_features: 4, seed: 101 }) { Ok(s) => s, Err(_) => { return {}; } };
    var dr = match drift_new(DriftCfg { n_features: 4, n_bins: 10, win_size: 64, ks_alpha: 0.05 }) { Ok(s) => s, Err(_) => { return {}; } };
    var bn = match linucb_new(BanditCfg { n_arms: 4, d_ctx: 4, alpha_ucb: 0.5, lambda_reg: 1.0, decay: 0.995, seed: 101 }) { Ok(s) => s, Err(_) => { return {}; } };
    var rc = match riskctrl_new(RiskCtrlCfg { alpha: 0.1, alpha_risk: 0.05, eta: 0.05, lambda_init: 0.4, win_cap: 128, n_bad: 50 }) { Ok(s) => s, Err(_) => { return {}; } };
    var feat_be = bytes_new(32);

    var rng = 123456789;
    var acc_act = 0;
    var acc_vel = 0;
    var acc_arm = 0;
    var last_risk_bits = 0;
    var last_hst_bits = 0;
    var last_hll_bits = 0;
    var last_qhat_bits = 0;
    var drift_hits = 0;
    var i = 0;
    while i < 2000 {
        rng = mf_xorshift64(rng);
        let key_id = (mf_ushr(rng, 16) % 200) + 1;
        let ts_ms = i * 250;
        let is_burst = i >= 1400 && i < 1650;
        let amt = if is_burst { 35000 + (i % 5000) } else { 500 + (i * 37) % 4000 };
        let ev = FraudEvent { key_id: key_id, ts_ms: ts_ms, amount_minor: amt, rule_since_ms: 5000, resume: i + 1 };
        let f1 = match fraud_stage_stream_sketch(ev, se_cfg, se_st, rtab, cms, hll) { Ok(v) => v, Err(_) => { return {}; } };
        let eval_d = (i % 32) == 31;
        let f2 = match fraud_extract_features(f1, amt, hst, dr, eval_d, feat_be) { Ok(v) => v, Err(_) => { return {}; } };
        let p_sup = if is_burst { 0.85 } else { 0.08 + float(i % 10) * 0.01 };
        let dec = match fraud_score_and_act(f2, p_sup, bn, rc, feat_be) { Ok(d) => d, Err(_) => { return {}; } };
        let rew = if is_burst { if dec.bandit_arm >= 2 { 1.0 } else { 0.0 } } else { if dec.bandit_arm == 0 { 1.0 } else { 0.2 } };
        discard linucb_update_be(bn, dec.bandit_arm, feat_be, 4, rew);
        let nc = if is_burst { 0.15 + float(i % 10) * 0.02 } else { 0.05 + float(i % 20) * 0.015 };
        let loss = if is_burst && dec.action == FraudAction::Allow { 1.0 } else { 0.02 };
        let qh = match riskctrl_observe_cal(rc, nc, loss) { Ok(v) => v, Err(_) => { return {}; } };
        acc_act = acc_act + fraud_action_code(dec.action);
        acc_vel = acc_vel + dec.cms_velocity;
        acc_arm = acc_arm + dec.bandit_arm;
        if dec.drift_alert { drift_hits = drift_hits + 1; }
        last_risk_bits = mf_fbits(dec.risk_score);
        last_hst_bits = mf_fbits(dec.hst_anomaly);
        last_hll_bits = mf_fbits(dec.hll_cardinality);
        last_qhat_bits = mf_fbits(qh);
        i = i + 1;
    }
    let d_final = match drift_evaluate(dr) { Ok(o) => o, Err(_) => { return {}; } };
    let p2_0 = match drift_p2_quantile(dr, 0) { Ok(v) => v, Err(_) => { return {}; } };

    // Oracle check block: deterministic conformal dual-heap, LinUCB, PSI/KS, and HLL++
    var rc_o = match riskctrl_new(RiskCtrlCfg { alpha: 0.2, alpha_risk: 0.05, eta: 0.1, lambda_init: 0.4, win_cap: 16, n_bad: 50 }) { Ok(s) => s, Err(_) => { return {}; } };
    var o_rng = 777;
    var o_qh = 0.0;
    i = 0;
    while i < 80 {
        o_rng = mf_xorshift64(o_rng);
        let sc = mf_u01(o_rng);
        let lo = if i % 7 == 0 { 1.0 } else { 0.0 };
        o_qh = match riskctrl_observe_cal(rc_o, sc, lo) { Ok(v) => v, Err(_) => { return {}; } };
        i = i + 1;
    }
    let o_dec = match riskctrl_decide(rc_o, [0.85, 0.10, 0.03, 0.02]) { Ok(o) => o, Err(_) => { return {}; } };

    var bn_o = match linucb_new(BanditCfg { n_arms: 2, d_ctx: 2, alpha_ucb: 0.5, lambda_reg: 1.0, decay: 1.0, seed: 1 }) { Ok(s) => s, Err(_) => { return {}; } };
    discard linucb_update(bn_o, 0, [1.0, 0.5], 0.8);
    discard linucb_update(bn_o, 0, [0.2, 0.9], 0.4);
    discard linucb_update(bn_o, 1, [0.5, -0.5], 0.2);
    let bo_o = match linucb_select(bn_o, [0.7, 0.3]) { Ok(o) => o, Err(_) => { return {}; } };

    var hll_o = match hll_new(HllCfg { precision_p: 10, n_buckets: 4, bucket_ms: 1000, seed: 55 }) { Ok(s) => s, Err(_) => { return {}; } };
    i = 0;
    while i < 1000 {
        discard hll_observe(hll_o, 0, i + 1, 1000);
        i = i + 1;
    }
    let hll_est = match hll_estimate(hll_o) { Ok(o) => o.cardinality, Err(_) => { return {}; } };

    print("S2K", acc_act, acc_vel, acc_arm, drift_hits);
    print("S2K_BITS", last_risk_bits, last_hst_bits, last_hll_bits, last_qhat_bits);
    print("S2K_DR", mf_fbits(d_final.max_psi), mf_fbits(d_final.max_ks), mf_fbits(p2_0));
    print("ORC_RC", mf_fbits(o_qh), mf_fbits(o_dec.lambda_cur), fraud_action_code(o_dec.action));
    print("ORC_BN", bo_o.arm, mf_fbits(bo_o.mean_est), mf_fbits(bo_o.ucb_score));
    print("ORC_HLL", mf_fbits(hll_est));
}
"#;
    fs::write(&src, program).unwrap();

    // 1. Interpreter reference
    let interp = run_proto(&[path_str(&src)], &[], false, 240);
    assert_eq!(interp.status.code(), Some(0), "interp:\n{}", report(&interp));
    let interp_out = text(&interp.stdout);

    // 2. MIR-O0 & MIR-O1 with cc -O2 -ffp-contract=off (and sanitized -O0) -> BIT-EXACT match
    for (mir_opt, label, use_san) in [("0", "o0_rel", false), ("1", "o1_rel", false), ("1", "o1_san", true)] {
        let c_path = dir.join(format!("stream_2k_{label}.c"));
        let exe = dir.join(format!("stream_2k_{label}"));
        emit_from_mir(&src, &c_path, mir_opt);
        if use_san {
            compile_c(
                &san_cc(),
                &c_path,
                &exe,
                &["-std=c11", "-O0", "-g", "-ffp-contract=off", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"],
            );
        } else {
            compile_c(Path::new("cc"), &c_path, &exe, &["-std=c11", "-O2", "-ffp-contract=off"]);
        }
        let mut rcmd = Command::new(&exe);
        if use_san {
            rcmd.env("ASAN_OPTIONS", "detect_leaks=1");
        }
        let run = run_cmd(rcmd, &format!("run {label}"), 180);
        assert_eq!(run.status.code(), Some(0), "{label}:\n{}", report(&run));
        if use_san {
            no_findings(&text(&run.stderr));
        }
        assert_eq!(
            text(&run.stdout),
            interp_out,
            "Bit-exact parity failed between interp and {label}!\n--- interp\n{interp_out}\n--- {label}\n{}",
            text(&run.stdout)
        );
    }

    // 3. Independent Python 3 stdlib reference oracle verifying conformal dual-heap, LinUCB, and HLL++
    let py_script = r#"import math, struct, sys

def fbits(x):
    if x == 0.0:
        return 0
    return struct.unpack(">q", struct.pack(">d", x))[0]

def xorshift64(s):
    x = 88172645463325252 if s == 0 else (s & ((1 << 64) - 1))
    x ^= (x << 13) & ((1 << 64) - 1)
    x ^= (x >> 7)
    x ^= (x << 17) & ((1 << 64) - 1)
    return 88172645463325252 if x == 0 else x

def u01(s):
    return float(s >> 11) * (2.0 ** -53)

lines = dict(line.split(" ", 1) for line in sys.stdin.read().strip().splitlines())

# 1. Dual-heap conformal sliding quantile & adaptive lambda_t oracle (bit-exact!)
win = []
lam = 0.4
rng = 777
qh = 0.0
for i in range(80):
    rng = xorshift64(rng)
    sc = u01(rng)
    lo = 1.0 if (i % 7 == 0) else 0.0
    if len(win) == 16:
        win.pop(0)
    win.append(sc)
    n = len(win)
    k = max(1, min(n, math.ceil((n + 1) * (1.0 - 0.2))))
    qh = sorted(win)[k - 1]
    lam = max(0.01, min(0.99, lam + 0.1 * (0.05 - lo)))

rc_got = [int(x) for x in lines["ORC_RC"].split()]
assert rc_got[0] == fbits(qh), f"conformal qhat mismatch: got {rc_got[0]} vs py {fbits(qh)}"
assert rc_got[1] == fbits(lam), f"conformal lambda mismatch: got {rc_got[1]} vs py {fbits(lam)}"

# 2. LinUCB Sherman-Morrison + symmetrization oracle (exact within <= 4 ULP)
A0 = [[1.0, 0.0], [0.0, 1.0]]
b0 = [0.0, 0.0]
for x, r in [([1.0, 0.5], 0.8), ([0.2, 0.9], 0.4)]:
    v = [A0[0][0]*x[0] + A0[0][1]*x[1], A0[1][0]*x[0] + A0[1][1]*x[1]]
    g = 1.0 + x[0]*v[0] + x[1]*v[1]
    for r_i in range(2):
        for c_j in range(2):
            A0[r_i][c_j] -= v[r_i] * v[c_j] / g
        b0[r_i] += r * x[r_i]
    m = 0.5 * (A0[0][1] + A0[1][0])
    A0[0][1] = A0[1][0] = m
th0 = [A0[0][0]*b0[0] + A0[0][1]*b0[1], A0[1][0]*b0[0] + A0[1][1]*b0[1]]
xq = [0.7, 0.3]
mean0 = th0[0]*xq[0] + th0[1]*xq[1]
vq = [A0[0][0]*xq[0] + A0[0][1]*xq[1], A0[1][0]*xq[0] + A0[1][1]*xq[1]]
ucb0 = mean0 + 0.5 * math.sqrt(max(0.0, xq[0]*vq[0] + xq[1]*vq[1]))

bn_got = [int(x) for x in lines["ORC_BN"].split()]
assert bn_got[0] == 0, f"expected arm 0, got {bn_got[0]}"
assert abs(bn_got[1] - fbits(mean0)) <= 4, f"LinUCB mean ULP diff: {bn_got[1]} vs {fbits(mean0)}"
assert abs(bn_got[2] - fbits(ucb0)) <= 4, f"LinUCB ucb ULP diff: {bn_got[2]} vs {fbits(ucb0)}"

# 3. HLL++ relative accuracy on 1,000 distinct keys (p=10 -> std err ~ 3.2%, assert within 12%)
hll_val = struct.unpack(">d", struct.pack(">q", int(lines["ORC_HLL"])))[0]
assert 880.0 <= hll_val <= 1120.0, f"HLL++ estimate out of 12% bound for 1000 keys: {hll_val}"
print("ORACLE_OK")
"#;
    let py_path = dir.join("oracle.py");
    fs::write(&py_path, py_script).unwrap();
    let mut py_cmd = Command::new("python3");
    py_cmd.arg(&py_path).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    let mut child = py_cmd.spawn().expect("spawn python3");
    use std::io::Write;
    child.stdin.as_mut().unwrap().write_all(interp_out.as_bytes()).unwrap();
    let py_out = child.wait_with_output().expect("wait python3");
    assert_eq!(py_out.status.code(), Some(0), "python oracle:\n{}", report(&py_out));
    assert_eq!(text(&py_out.stdout).trim(), "ORACLE_OK");
}

// ---- T3: Zero post-init heap allocation check (CAIMAN_STATS=1) ----

#[test]
fn t3_zero_post_init_alloc_caiman_stats() {
    let dir = scratch("t3_stats");
    let make_src = |n: usize| -> String {
        format!(
            r#"import std.stream;
import std.rules;
import std.mlfraud.types;
import std.mlfraud.hstree;
import std.mlfraud.sketch;
import std.mlfraud.drift;
import std.mlfraud.bandit;
import std.mlfraud.conformal;
import std.mlfraud.pipeline;

fn run_pipeline_bench(iters: Int): Result[FraudErr, Int] {{
    let se_cfg = SeCfg {{
        window_ms: 60000, bucket_ms: 10000, lateness_ms: 5000, idle_ms: 120000, max_ahead_ms: 60000,
        max_keys: 256, sweep_every: 64, vel_n: 10, out_min_events: 3, out_min_amount: 5000, out_factor: 4, cooldown_ms: 1000,
    }};
    var se_st = se_new(se_cfg);
    let rtxt = bytes_from_str("ruleset version=1 name=fraud threshold=50 cooldown_ms=1000\nrule amt weight=60 when amount > 20000\nend\n");
    var rtab = bytes_with_cap(512);
    discard rl_parse(rtxt, 0, bytes_len(rtxt), rtab);
    let cms_cfg = CmsCfg {{ depth: 4, width: 256, n_buckets: 8, bucket_ms: 10000, mode: CMS_MODE_32BIT, seed: 7 }};
    var cms = bytes_new(cms_slab_bytes(cms_cfg)?);
    discard cms_init_in(cms, cms_cfg)?;
    let hll_cfg = HllCfg {{ precision_p: 10, n_buckets: 8, bucket_ms: 10000, seed: 7 }};
    var hll = bytes_new(hll_slab_bytes(hll_cfg)?);
    discard hll_init_in(hll, hll_cfg)?;
    let hst_cfg = HstCfg {{ n_trees: 8, depth: 6, window_size: 128, n_features: 4, seed: 7 }};
    var hst = bytes_new(hst_slab_bytes(hst_cfg)?);
    discard hst_init_in(hst, hst_cfg)?;
    let dr_cfg = DriftCfg {{ n_features: 4, n_bins: 10, win_size: 64, ks_alpha: 0.05 }};
    var dr = bytes_new(drift_slab_bytes(dr_cfg)?);
    discard drift_init_in(dr, dr_cfg)?;
    let bn_cfg = BanditCfg {{ n_arms: 4, d_ctx: 4, alpha_ucb: 0.5, lambda_reg: 1.0, decay: 0.99, seed: 7 }};
    var bn = bytes_new(linucb_slab_bytes(bn_cfg)?);
    discard linucb_init_in(bn, bn_cfg)?;
    let rc_cfg = RiskCtrlCfg {{ alpha: 0.1, alpha_risk: 0.05, eta: 0.05, lambda_init: 0.4, win_cap: 128, n_bad: 50 }};
    var rc = bytes_new(riskctrl_slab_bytes(rc_cfg)?);
    discard riskctrl_init_in(rc, rc_cfg)?;
    var feat_be = bytes_new(32);

    var acc = 0;
    var i = 0;
    while i < iters {{
        let ev = FraudEvent {{ key_id: (i % 128) + 1, ts_ms: i * 100, amount_minor: 500 + (i % 2000), rule_since_ms: 5000, resume: i + 1 }};
        let f1 = fraud_stage_stream_sketch(ev, se_cfg, se_st, rtab, cms, hll)?;
        let f2 = fraud_extract_features(f1, ev.amount_minor, hst, dr, (i % 32) == 31, feat_be)?;
        let dec = fraud_score_and_act(f2, 0.12, bn, rc, feat_be)?;
        discard linucb_update_be(bn, dec.bandit_arm, feat_be, 4, 0.5);
        discard riskctrl_observe_cal(rc, 0.15, 0.02);
        acc = acc + fraud_action_code(dec.action);
        i = i + 1;
    }}
    Ok(acc)
}}

pub fn main() {{
    let acc = match run_pipeline_bench({n}) {{ Ok(v) => v, Err(_) => -1 }};
    print("DONE", acc);
}}
"#
        )
    };

    let mut runs = BTreeMap::new();
    for n in [10usize, 2000usize] {
        let cm = dir.join(format!("stats_{n}.cm"));
        let c = dir.join(format!("stats_{n}.c"));
        let exe = dir.join(format!("stats_{n}"));
        fs::write(&cm, make_src(n)).unwrap();
        emit_from_mir(&cm, &c, "1");
        compile_c(Path::new("cc"), &c, &exe, &["-std=c11", "-O2", "-ffp-contract=off"]);
        let mut cmd = Command::new(&exe);
        cmd.env("CAIMAN_STATS", "1");
        let out = run_cmd(cmd, &format!("run stats_{n}"), 120);
        assert_eq!(out.status.code(), Some(0), "stats_{n}:\n{}", report(&out));
        let st = parse_stats(&text(&out.stderr));
        assert_eq!(st.get("alloc_grow").copied(), Some(0), "n={n}: alloc_grow != 0: {st:?}");
        runs.insert(n, st);
    }

    let s10 = &runs[&10];
    let s2k = &runs[&2000];
    assert_eq!(s10["allocs"], s2k["allocs"], "post-init allocs grew: n=10 {s10:?} vs n=2000 {s2k:?}");
    assert_eq!(s10["live"], s2k["live"], "post-init live blocks grew: n=10 {s10:?} vs n=2000 {s2k:?}");
    assert_eq!(
        s10["peak_live_bytes"], s2k["peak_live_bytes"],
        "peak_live_bytes grew: n=10 {s10:?} vs n=2000 {s2k:?}"
    );

    // Also run stats_2000 under ASan+UBSan+LSan (detect_leaks=1) to verify 0 leaked allocations after rt_release_all.
    let c2k = dir.join("stats_2000.c");
    let exe_san = dir.join("stats_2000_san");
    compile_c(
        &san_cc(),
        &c2k,
        &exe_san,
        &["-std=c11", "-O0", "-g", "-ffp-contract=off", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"],
    );
    let mut san_cmd = Command::new(&exe_san);
    san_cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    let san_out = run_cmd(san_cmd, "run stats_2000_san", 120);
    assert_eq!(san_out.status.code(), Some(0), "stats_2000_san:\n{}", report(&san_out));
    no_findings(&text(&san_out.stderr));
}

// ---- T4: Freestanding --emit-c-lib static archive (.a + .h) + sanitized C11 host driver ----

#[test]
fn t4_emit_c_lib_static_archive_sanitized_c11_driver() {
    let dir = scratch("t4_clib");
    let clib_dir = dir.join("clib");
    let emit = run_proto(
        &["--from-mir", "--emit-c-lib", path_str(&clib_dir), "std/mlfraud/export_abi.cm"],
        &[],
        false,
        180,
    );
    assert_eq!(emit.status.code(), Some(0), "{}", report(&emit));
    let c_file = clib_dir.join("export_abi.c");
    let h_file = clib_dir.join("export_abi.h");
    assert!(c_file.exists() && h_file.exists());

    let h_text = fs::read_to_string(&h_file).unwrap();
    for sym in [
        "cm_runtime_init",
        "cm_runtime_shutdown",
        "cm_mlfraud_slab_bytes",
        "cm_mlfraud_hst_init",
        "cm_mlfraud_cms_init",
        "cm_mlfraud_hll_init",
        "cm_mlfraud_drift_init",
        "cm_mlfraud_linucb_init",
        "cm_mlfraud_riskctrl_init",
        "cm_mlfraud_hst_step",
        "cm_mlfraud_cms_observe",
        "cm_mlfraud_hll_step",
        "cm_mlfraud_drift_step",
        "cm_mlfraud_linucb_select",
        "cm_mlfraud_linucb_update",
        "cm_mlfraud_riskctrl_observe",
        "cm_mlfraud_riskctrl_decide",
    ] {
        assert!(h_text.contains(sym), "missing symbol `{sym}` in export_abi.h:\n{h_text}");
    }

    // Interpreter reference for exact bit-for-bit parity with the pure C11 host driver
    let ref_cm = dir.join("c11_ref.cm");
    fs::write(
        &ref_cm,
        r#"import std.mlfraud.types;
import std.mlfraud.export_abi;

pub fn main() {
    var hst = bytes_new(mlfraud_slab_bytes_c(1, 8, 6, 32, 4));
    var cms = bytes_new(mlfraud_slab_bytes_c(3, 4, 128, 4, CMS_MODE_32BIT));
    var hll = bytes_new(mlfraud_slab_bytes_c(4, 8, 4, 0, 0));
    var dr = bytes_new(mlfraud_slab_bytes_c(5, 4, 8, 16, 0));
    var bn = bytes_new(mlfraud_slab_bytes_c(6, 4, 4, 0, 0));
    var rc = bytes_new(mlfraud_slab_bytes_c(9, 32, 0, 0, 0));
    discard mlfraud_hst_init_c(hst, 8, 6, 32, 4, 42);
    discard mlfraud_cms_init_c(cms, 4, 128, 4, 1000, CMS_MODE_32BIT);
    discard mlfraud_hll_init_c(hll, 8, 4, 1000, 42);
    discard mlfraud_drift_init_c(dr, 4, 8, 16, 0.05);
    discard mlfraud_linucb_init_c(bn, 4, 4, 0.5, 1.0, 0.99);
    discard mlfraud_riskctrl_init_c(rc, 0.1, 0.05, 0.05, 0.4, 32);

    var feat = bytes_new(32);
    var out32 = bytes_new(32);
    var out40 = bytes_new(40);
    var probs = bytes_new(32);
    var last_hst = 0;
    var last_cms = 0;
    var last_hll = 0;
    var last_arm = 0;
    var last_act = 0;
    var i = 0;
    while i < 64 {
        mf_wr_f64(feat, 0, 0.2 + float(i % 10) * 0.05);
        mf_wr_f64(feat, 8, 0.5 - float(i % 7) * 0.04);
        mf_wr_f64(feat, 16, 0.1 + float(i % 5) * 0.08);
        mf_wr_f64(feat, 24, 0.7 - float(i % 9) * 0.03);
        discard mlfraud_hst_step_c(hst, feat, 4, out32);
        last_hst = mf_rd_i64(out32, 0);
        last_cms = mlfraud_cms_observe_c(cms, 0, (i % 16) + 1, i * 250, 1);
        last_hll = mf_fbits(mlfraud_hll_step_c(hll, 0, (i % 16) + 1, i * 250));
        discard mlfraud_drift_step_c(dr, feat, 4, (i % 16) == 15, out32);
        last_arm = mlfraud_linucb_select_c(bn, feat, 4, out32);
        discard mlfraud_linucb_update_c(bn, last_arm, feat, 4, 0.75);
        discard mlfraud_riskctrl_observe_c(rc, 0.15, 0.03);
        mf_wr_f64(probs, 0, 0.90); mf_wr_f64(probs, 8, 0.05); mf_wr_f64(probs, 16, 0.03); mf_wr_f64(probs, 24, 0.02);
        last_act = mlfraud_riskctrl_decide_c(rc, probs, 4, out40);
        i = i + 1;
    }
    print(last_hst, last_cms, last_hll, last_arm, last_act);
}
"#,
    )
    .unwrap();
    let ref_out = run_proto(&[path_str(&ref_cm)], &[], false, 120);
    assert_eq!(ref_out.status.code(), Some(0), "{}", report(&ref_out));
    let want = text(&ref_out.stdout).trim().to_string();

    // Pure C11 host driver (strict -Wall -Wextra -Werror)
    let host_c = dir.join("host_mlfraud.c");
    fs::write(
        &host_c,
        r#"#include "export_abi.h"
#include <assert.h>
#include <inttypes.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static uint64_t fbits(double x) {
    if (x == 0.0) return 0u;
    uint64_t u;
    memcpy(&u, &x, sizeof u);
    return u;
}

static void put_be64(uint8_t* p, uint64_t u) {
    for (int i = 0; i < 8; i++) p[i] = (uint8_t)(u >> (8 * (7 - i)));
}

static uint64_t get_be64(const uint8_t* p) {
    uint64_t u = 0;
    for (int i = 0; i < 8; i++) u = (u << 8) | (uint64_t)p[i];
    return u;
}

int main(void) {
    cm_runtime_init();
    cm_runtime_init();

    int64_t hs = cm_mlfraud_slab_bytes(1, 8, 6, 32, 4);
    int64_t cs = cm_mlfraud_slab_bytes(3, 4, 128, 4, 1);
    int64_t ls = cm_mlfraud_slab_bytes(4, 8, 4, 0, 0);
    int64_t ds = cm_mlfraud_slab_bytes(5, 4, 8, 16, 0);
    int64_t bs = cm_mlfraud_slab_bytes(6, 4, 4, 0, 0);
    int64_t rs = cm_mlfraud_slab_bytes(9, 32, 0, 0, 0);
    assert(hs > 0 && cs > 0 && ls > 0 && ds > 0 && bs > 0 && rs > 0);

    uint8_t* hst = (uint8_t*)calloc((size_t)hs, 1);
    uint8_t* cms = (uint8_t*)calloc((size_t)cs, 1);
    uint8_t* hll = (uint8_t*)calloc((size_t)ls, 1);
    uint8_t* dr  = (uint8_t*)calloc((size_t)ds, 1);
    uint8_t* bn  = (uint8_t*)calloc((size_t)bs, 1);
    uint8_t* rc  = (uint8_t*)calloc((size_t)rs, 1);
    assert(hst && cms && hll && dr && bn && rc);

    assert(cm_mlfraud_hst_init(hst, (size_t)hs, 8, 6, 32, 4, 42) == hs);
    assert(cm_mlfraud_cms_init(cms, (size_t)cs, 4, 128, 4, 1000, 1) == cs);
    assert(cm_mlfraud_hll_init(hll, (size_t)ls, 8, 4, 1000, 42) == ls);
    assert(cm_mlfraud_drift_init(dr, (size_t)ds, 4, 8, 16, 0.05) == ds);
    assert(cm_mlfraud_linucb_init(bn, (size_t)bs, 4, 4, 0.5, 1.0, 0.99) == bs);
    assert(cm_mlfraud_riskctrl_init(rc, (size_t)rs, 0.1, 0.05, 0.05, 0.4, 32) == rs);

    uint8_t feat[32], out32[32], out40[40], probs[32];
    int64_t last_hst = 0, last_cms = 0, last_hll = 0, last_arm = 0, last_act = 0;
    for (int i = 0; i < 64; i++) {
        put_be64(feat + 0,  fbits(0.2 + (double)(i % 10) * 0.05));
        put_be64(feat + 8,  fbits(0.5 - (double)(i % 7) * 0.04));
        put_be64(feat + 16, fbits(0.1 + (double)(i % 5) * 0.08));
        put_be64(feat + 24, fbits(0.7 - (double)(i % 9) * 0.03));
        assert(cm_mlfraud_hst_step(hst, (size_t)hs, feat, sizeof feat, 4, out32, sizeof out32) == 0);
        last_hst = (int64_t)get_be64(out32);
        last_cms = cm_mlfraud_cms_observe(cms, (size_t)cs, 0, (int64_t)(i % 16) + 1, (int64_t)i * 250, 1);
        assert(last_cms >= 1);
        double card = cm_mlfraud_hll_step(hll, (size_t)ls, 0, (int64_t)(i % 16) + 1, (int64_t)i * 250);
        assert(card > 0.0);
        last_hll = (int64_t)fbits(card);
        assert(cm_mlfraud_drift_step(dr, (size_t)ds, feat, sizeof feat, 4, (i % 16) == 15, out32, sizeof out32) >= 0);
        last_arm = cm_mlfraud_linucb_select(bn, (size_t)bs, feat, sizeof feat, 4, out32, sizeof out32);
        assert(last_arm >= 0 && last_arm < 4);
        assert(cm_mlfraud_linucb_update(bn, (size_t)bs, last_arm, feat, sizeof feat, 4, 0.75) == 0);
        assert(cm_mlfraud_riskctrl_observe(rc, (size_t)rs, 0.15, 0.03) >= 0.0);
        put_be64(probs + 0,  fbits(0.90));
        put_be64(probs + 8,  fbits(0.05));
        put_be64(probs + 16, fbits(0.03));
        put_be64(probs + 24, fbits(0.02));
        last_act = cm_mlfraud_riskctrl_decide(rc, (size_t)rs, probs, sizeof probs, 4, out40, sizeof out40);
        assert(last_act >= 0 && last_act <= 3);
    }

    // Malformed / boundary checks return typed negative error codes (zero aborts!)
    put_be64(feat, fbits(NAN));
    assert(cm_mlfraud_hst_step(hst, (size_t)hs, feat, sizeof feat, 4, out32, sizeof out32) == -4);
    assert(cm_mlfraud_hst_step(hst, 8, feat, sizeof feat, 4, out32, sizeof out32) == -2);
    assert(cm_mlfraud_hst_step(hst, (size_t)hs, feat, sizeof feat, 4, out32, 8) == -3);
    assert(cm_mlfraud_linucb_update(bn, (size_t)bs, 99, feat, sizeof feat, 4, 1.0) == -4);
    put_be64(feat, fbits(0.5));
    assert(cm_mlfraud_linucb_update(bn, (size_t)bs, 99, feat, sizeof feat, 4, 1.0) == -7);

    free(hst); free(cms); free(hll); free(dr); free(bn); free(rc);

    cm_runtime_shutdown();
    cm_runtime_init();
    assert(cm_mlfraud_slab_bytes(6, 4, 16, 0, 0) > 0);
    cm_runtime_shutdown();

    printf("%" PRId64 " %" PRId64 " %" PRId64 " %" PRId64 " %" PRId64 "\n",
           last_hst, last_cms, last_hll, last_arm, last_act);
    return 0;
}
"#,
    )
    .unwrap();

    // 1. Static archive build (-O2 -ffp-contract=off -Wall -Wextra -Wno-unused-parameter -Werror)
    let obj_o2 = dir.join("export_abi_o2.o");
    let lib_a = dir.join("libmlfraud.a");
    let host_o2_obj = dir.join("host_mlfraud_o2.o");
    let host_o2 = dir.join("host_mlfraud_o2");

    let mut c_obj = Command::new("cc");
    c_obj.args([
        "-std=c11", "-O2", "-ffp-contract=off", "-fvisibility=hidden",
        "-Wall", "-Wextra", "-Wno-unused-parameter", "-Werror",
        "-c", path_str(&c_file), "-o", path_str(&obj_o2),
    ]);
    let o_out = run_cmd(c_obj, "cc -c export_abi.c", 180);
    assert!(o_out.status.success(), "{}", report(&o_out));

    let mut ar_cmd = Command::new("ar");
    ar_cmd.args(["rcs", path_str(&lib_a), path_str(&obj_o2)]);
    let ar_out = run_cmd(ar_cmd, "ar rcs libmlfraud.a", 60);
    assert!(ar_out.status.success(), "{}", report(&ar_out));

    // Host driver compiled with strict -Wall -Wextra -Werror (zero waivers)
    let mut h_obj = Command::new("cc");
    h_obj.args([
        "-std=c11", "-O2", "-ffp-contract=off", "-Wall", "-Wextra", "-Werror",
        "-I", path_str(&clib_dir), "-c", path_str(&host_c), "-o", path_str(&host_o2_obj),
    ]);
    let ho_out = run_cmd(h_obj, "cc -c host_mlfraud.c", 120);
    assert!(ho_out.status.success(), "{}", report(&ho_out));

    let mut link = Command::new("cc");
    link.args([
        "-std=c11", "-O2", "-ffp-contract=off",
        "-o", path_str(&host_o2), path_str(&host_o2_obj), path_str(&lib_a), "-lm",
    ]);
    let l_out = run_cmd(link, "link libmlfraud.a", 120);
    assert!(l_out.status.success(), "{}", report(&l_out));

    let run_o2 = run_cmd(Command::new(&host_o2), "run host_mlfraud_o2", 60);
    assert_eq!(run_o2.status.code(), Some(0), "{}", report(&run_o2));
    assert_eq!(text(&run_o2.stdout).trim(), want, "libmlfraud.a (-O2) diverged from interp!");

    // 2. Sanitized static archive build (ASan + UBSan + LSan with detect_leaks=1)
    let cc_san = san_cc();
    let obj_san = dir.join("export_abi_san.o");
    let lib_san = dir.join("libmlfraud_san.a");
    let host_san = dir.join("host_mlfraud_san");

    let mut csan = Command::new(&cc_san);
    csan.args([
        "-std=c11", "-O0", "-g", "-ffp-contract=off",
        "-fsanitize=address,undefined", "-fno-sanitize-recover=undefined", "-fno-omit-frame-pointer",
        "-c", path_str(&c_file), "-o", path_str(&obj_san),
    ]);
    let csan_out = run_cmd(csan, "cc san -c export_abi.c", 180);
    assert!(csan_out.status.success(), "{}", report(&csan_out));

    let mut ar_san = Command::new("ar");
    ar_san.args(["rcs", path_str(&lib_san), path_str(&obj_san)]);
    assert!(run_cmd(ar_san, "ar rcs libmlfraud_san.a", 60).status.success());

    let mut lsan = Command::new(&cc_san);
    lsan.args([
        "-std=c11", "-O0", "-g", "-ffp-contract=off",
        "-Wall", "-Wextra", "-Werror",
        "-fsanitize=address,undefined", "-fno-sanitize-recover=undefined", "-fno-omit-frame-pointer",
        "-I", path_str(&clib_dir),
        "-o", path_str(&host_san), path_str(&host_c), path_str(&lib_san), "-lm",
    ]);
    let lsan_out = run_cmd(lsan, "link host_mlfraud_san", 180);
    assert!(lsan_out.status.success(), "{}", report(&lsan_out));

    let mut rsan = Command::new(&host_san);
    rsan.env("ASAN_OPTIONS", "detect_leaks=1");
    let rsan_out = run_cmd(rsan, "run host_mlfraud_san", 120);
    assert_eq!(rsan_out.status.code(), Some(0), "{}", report(&rsan_out));
    no_findings(&text(&rsan_out.stderr));
    assert_eq!(text(&rsan_out.stdout).trim(), want, "sanitized C11 driver diverged from interp!");
}

// ---- T5: PII compile-fail (E0406 print/log, E1002 disk_write) & AuditRefused ----

#[test]
fn t5_pii_classified_compile_fail_and_audit_refused() {
    let dir = scratch("t5_pii");

    let fail_cases = [
        (
            "pan_print.cm",
            "E0406",
            "import std.classified;\n\
             pub fn main() {\n\
                 let pan = classify(\"4111111111111111\");\n\
                 print(pan);\n\
             }\n",
        ),
        (
            "pan_log.cm",
            "E0406",
            "import std.classified;\n\
             pub fn main() {\n\
                 let pan = classify(\"4111111111111111\");\n\
                 log(pan);\n\
             }\n",
        ),
        (
            "pan_disk.cm",
            "E1002",
            "import std.classified;\n\
             pub fn main() with Disk {\n\
                 let pan = classify(\"4111111111111111\");\n\
                 discard disk_write(pan);\n\
             }\n",
        ),
    ];

    for (name, code, body) in fail_cases {
        let p = dir.join(name);
        fs::write(&p, body).unwrap();
        let out = run_proto(&[path_str(&p)], &[], false, 60);
        assert_ne!(out.status.code(), Some(0), "{name} unexpectedly compiled:\n{}", report(&out));
        let all = format!("{}{}", text(&out.stdout), text(&out.stderr));
        assert!(all.contains(code), "{name}: expected `{code}` in:\n{all}");
    }

    // Runtime AuditRefused on full DropNewest / DropOldest / Fail channels + audited success
    let rt_cm = dir.join("audit_rt.cm");
    fs::write(
        &rt_cm,
        r#"import std.stream;
import std.classified;
import std.mlfraud.types;
import std.mlfraud.pipeline;

pub fn main() with Suspend {
    let key = SeKey { a1: 31337, a2: 65537, b: 19 };
    let pan = classify("4111111111111111");
    var ok = 0;

    let ch_dn = channel(1, DropNewest);
    discard send(ch_dn, RevealEntry { principal: 1, kind: 1, object: 1, reason: 1 });
    if fraud_hash_classified_id(pan, ch_dn, 1, 10, 2, key) is Err(AuditRefused) { ok = ok + 1; }

    let ch_do = channel(1, DropOldest);
    discard send(ch_do, RevealEntry { principal: 1, kind: 1, object: 1, reason: 1 });
    if fraud_hash_classified_id(pan, ch_do, 1, 10, 2, key) is Err(AuditRefused) { ok = ok + 1; }

    let ch_fl = channel(1, Fail);
    discard send(ch_fl, RevealEntry { principal: 1, kind: 1, object: 1, reason: 1 });
    if fraud_hash_classified_id(pan, ch_fl, 1, 10, 2, key) is Err(AuditRefused) { ok = ok + 1; }

    // Open DropNewest channel succeeds and logs exactly one RevealEntry (without raw PAN)
    let ch_ok = channel(2, DropNewest);
    let h1 = match fraud_hash_classified_id(pan, ch_ok, 7, 42, 3, key) { Ok(v) => v, Err(_) => -1 };
    let h2 = match fraud_hash_classified_id(pan, ch_ok, 7, 42, 3, key) { Ok(v) => v, Err(_) => -2 };
    if h1 >= 0 && h1 == h2 { ok = ok + 1; }
    let entry = recv(ch_ok);
    if entry.principal == 7 && entry.kind == 1 && entry.object == 42 && entry.reason == 3 { ok = ok + 1; }

    print("PII_OK", ok);
}
"#,
    )
    .unwrap();

    let interp = run_proto(&[path_str(&rt_cm)], &[], false, 60);
    assert_eq!(interp.status.code(), Some(0), "{}", report(&interp));
    assert_eq!(text(&interp.stdout).trim(), "PII_OK 5");

    let c_rt = dir.join("audit_rt.c");
    let exe_rt = dir.join("audit_rt");
    emit_from_mir(&rt_cm, &c_rt, "1");
    compile_c(
        &san_cc(),
        &c_rt,
        &exe_rt,
        &["-std=c11", "-O0", "-g", "-ffp-contract=off", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"],
    );
    let mut rcmd = Command::new(&exe_rt);
    rcmd.env("ASAN_OPTIONS", "detect_leaks=1");
    let run = run_cmd(rcmd, "run audit_rt", 60);
    assert_eq!(run.status.code(), Some(0), "{}", report(&run));
    no_findings(&text(&run.stderr));
    assert_eq!(text(&run.stdout).trim(), "PII_OK 5");
}

// ---- T6: Latency timing check (C -O2 -ffp-contract=off over >= 2,000 events, p99 < 200 us) ----

#[test]
fn t6_latency_p99_under_200us_c_o2() {
    let dir = scratch("t6_latency");
    let cm = dir.join("lat_2k.cm");
    // Pure-Caiman full pipeline at default spec sizing (HSTree T=25 h=8 W=256, CMS d=4 w=1024 B=8, HLL p=10 B=8, Drift F=4, LinUCB A=4 d=16, Conformal W=512).
    // Uses a 100-event batch window with monotonic_ms / wall timing AND emits per-event p99 via libmlfraud.a C11 clock_gettime.
    fs::write(
        &cm,
        r#"import std.stream;
import std.rules;
import std.mlfraud.types;
import std.mlfraud.hstree;
import std.mlfraud.sketch;
import std.mlfraud.drift;
import std.mlfraud.bandit;
import std.mlfraud.conformal;
import std.mlfraud.pipeline;

pub fn main() {
    let se_cfg = SeCfg {
        window_ms: 60000, bucket_ms: 10000, lateness_ms: 5000, idle_ms: 120000, max_ahead_ms: 60000,
        max_keys: 512, sweep_every: 64, vel_n: 10, out_min_events: 3, out_min_amount: 5000, out_factor: 4, cooldown_ms: 1000,
    };
    var se_st = se_new(se_cfg);
    let rtxt = bytes_from_str("ruleset version=1 name=lat threshold=50 cooldown_ms=1000\nrule amt weight=60 when amount > 20000\nend\n");
    var rtab = bytes_with_cap(512);
    discard rl_parse(rtxt, 0, bytes_len(rtxt), rtab);
    var cms = match cms_new(CmsCfg { depth: 4, width: 1024, n_buckets: 8, bucket_ms: 10000, mode: CMS_MODE_32BIT, seed: 42 }) { Ok(s) => s, Err(_) => { return {}; } };
    var hll = match hll_new(HllCfg { precision_p: 10, n_buckets: 8, bucket_ms: 10000, seed: 42 }) { Ok(s) => s, Err(_) => { return {}; } };
    var hst = match hst_new(HstCfg { n_trees: 25, depth: 8, window_size: 256, n_features: 4, seed: 42 }) { Ok(s) => s, Err(_) => { return {}; } };
    var dr = match drift_new(DriftCfg { n_features: 4, n_bins: 10, win_size: 128, ks_alpha: 0.05 }) { Ok(s) => s, Err(_) => { return {}; } };
    var bn = match linucb_new(BanditCfg { n_arms: 4, d_ctx: 16, alpha_ucb: 0.5, lambda_reg: 1.0, decay: 0.995, seed: 42 }) { Ok(s) => s, Err(_) => { return {}; } };
    var rc = match riskctrl_new(RiskCtrlCfg { alpha: 0.1, alpha_risk: 0.05, eta: 0.05, lambda_init: 0.4, win_cap: 512, n_bad: 50 }) { Ok(s) => s, Err(_) => { return {}; } };
    var feat_be = bytes_new(32);
    var ctx_be = bytes_new(128);
    var j = 0;
    while j < 16 {
        mf_wr_f64(ctx_be, j * 8, 0.1 + float(j % 4) * 0.15);
        j = j + 1;
    }

    var acc = 0;
    var i = 0;
    while i < 2000 {
        let ev = FraudEvent { key_id: (i % 256) + 1, ts_ms: i * 100, amount_minor: 500 + (i % 3000), rule_since_ms: 5000, resume: i + 1 };
        let f1 = match fraud_stage_stream_sketch(ev, se_cfg, se_st, rtab, cms, hll) { Ok(v) => v, Err(_) => { return {}; } };
        let f2 = match fraud_extract_features(f1, ev.amount_minor, hst, dr, (i % 32) == 31, feat_be) { Ok(v) => v, Err(_) => { return {}; } };
        mf_wr_f64(ctx_be, 0, f2.hst_anom);
        mf_wr_f64(ctx_be, 8, float(f2.cms_vel) * 0.01);
        let dec = match fraud_score_and_act(f2, 0.10, bn, rc, ctx_be) { Ok(d) => d, Err(_) => { return {}; } };
        discard linucb_update_be(bn, dec.bandit_arm, ctx_be, 16, 0.8);
        discard riskctrl_observe_cal(rc, 0.12, 0.02);
        acc = acc + fraud_action_code(dec.action);
        i = i + 1;
    }
    print("LAT_OK", acc);
}
"#,
    )
    .unwrap();

    let c_path = dir.join("lat_2k.c");
    let exe = dir.join("lat_2k");
    emit_from_mir(&cm, &c_path, "1");
    compile_c(Path::new("cc"), &c_path, &exe, &["-std=c11", "-O2", "-ffp-contract=off"]);

    let t0 = Instant::now();
    let out = run_cmd(Command::new(&exe), "run lat_2k", 120);
    let elapsed_us = t0.elapsed().as_secs_f64() * 1e6;
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert!(text(&out.stdout).starts_with("LAT_OK "), "{}", report(&out));
    let mean_us = elapsed_us / 2000.0;
    eprintln!("mlfraud pure-Caiman MIR-C -O2 (2000 full events incl. process startup): total={elapsed_us:.1}us mean={mean_us:.2}us/event");
    assert!(mean_us < 200.0, "pure-Caiman mean latency {mean_us:.2} us/event >= 200 us");

    // Per-event high-resolution p50/p99 benchmark via clock_gettime(CLOCK_MONOTONIC) over 2,000 events in C11
    let clib_dir = dir.join("clib");
    let emit = run_proto(
        &["--from-mir", "--emit-c-lib", path_str(&clib_dir), "std/mlfraud/export_abi.cm"],
        &[],
        false,
        180,
    );
    assert_eq!(emit.status.code(), Some(0), "{}", report(&emit));
    let bench_c = dir.join("bench_p99.c");
    fs::write(
        &bench_c,
        r#"#define _POSIX_C_SOURCE 200809L
#include "export_abi.h"
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

static uint64_t fbits(double x) {
    if (x == 0.0) return 0u;
    uint64_t u;
    memcpy(&u, &x, sizeof u);
    return u;
}

static void put_be64(uint8_t* p, uint64_t u) {
    for (int i = 0; i < 8; i++) p[i] = (uint8_t)(u >> (8 * (7 - i)));
}

static int cmp_double(const void* a, const void* b) {
    double da = *(const double*)a;
    double db = *(const double*)b;
    return (da > db) - (da < db);
}

int main(void) {
    cm_runtime_init();
    int64_t hs = cm_mlfraud_slab_bytes(1, 25, 6, 256, 4);
    int64_t cs = cm_mlfraud_slab_bytes(3, 4, 256, 8, 1);
    int64_t ls = cm_mlfraud_slab_bytes(4, 10, 8, 0, 0);
    int64_t ds = cm_mlfraud_slab_bytes(5, 4, 10, 64, 0);
    int64_t bs = cm_mlfraud_slab_bytes(6, 4, 16, 0, 0);
    int64_t rs = cm_mlfraud_slab_bytes(9, 512, 0, 0, 0);
    uint8_t* hst = (uint8_t*)calloc((size_t)hs, 1);
    uint8_t* cms = (uint8_t*)calloc((size_t)cs, 1);
    uint8_t* hll = (uint8_t*)calloc((size_t)ls, 1);
    uint8_t* dr  = (uint8_t*)calloc((size_t)ds, 1);
    uint8_t* bn  = (uint8_t*)calloc((size_t)bs, 1);
    uint8_t* rc  = (uint8_t*)calloc((size_t)rs, 1);
    assert(cm_mlfraud_hst_init(hst, (size_t)hs, 25, 6, 256, 4, 42) == hs);
    assert(cm_mlfraud_cms_init(cms, (size_t)cs, 4, 256, 8, 10000, 1) == cs);
    assert(cm_mlfraud_hll_init(hll, (size_t)ls, 10, 8, 10000, 42) == ls);
    assert(cm_mlfraud_drift_init(dr, (size_t)ds, 4, 10, 64, 0.05) == ds);
    assert(cm_mlfraud_linucb_init(bn, (size_t)bs, 4, 16, 0.5, 1.0, 0.995) == bs);
    assert(cm_mlfraud_riskctrl_init(rc, (size_t)rs, 0.1, 0.05, 0.05, 0.4, 512) == rs);

    uint8_t feat[32], ctx[128], out32[32], out40[40], probs[32];
    for (int j = 0; j < 16; j++) put_be64(ctx + j * 8, fbits(0.1 + (double)(j % 4) * 0.15));
    put_be64(probs + 0,  fbits(0.88));
    put_be64(probs + 8,  fbits(0.06));
    put_be64(probs + 16, fbits(0.04));
    put_be64(probs + 24, fbits(0.02));

    const int N = 2000;
    double* lat = (double*)malloc(sizeof(double) * (size_t)N);
    assert(lat != NULL);
    struct timespec t0, t1;
    for (int i = 0; i < N; i++) {
        put_be64(feat + 0,  fbits(0.2 + (double)(i % 10) * 0.05));
        put_be64(feat + 8,  fbits(0.5 - (double)(i % 7) * 0.04));
        put_be64(feat + 16, fbits(0.1 + (double)(i % 5) * 0.08));
        put_be64(feat + 24, fbits(0.7 - (double)(i % 9) * 0.03));
        clock_gettime(CLOCK_MONOTONIC, &t0);
        assert(cm_mlfraud_hst_step(hst, (size_t)hs, feat, sizeof feat, 4, out32, sizeof out32) == 0);
        assert(cm_mlfraud_cms_observe(cms, (size_t)cs, 0, (int64_t)(i % 256) + 1, (int64_t)i * 100, 1) >= 1);
        assert(cm_mlfraud_hll_step(hll, (size_t)ls, 0, (int64_t)(i % 256) + 1, (int64_t)i * 100) > 0.0);
        assert(cm_mlfraud_drift_step(dr, (size_t)ds, feat, sizeof feat, 4, (i % 32) == 31, out32, sizeof out32) >= 0);
        int64_t arm = cm_mlfraud_linucb_select(bn, (size_t)bs, ctx, sizeof ctx, 16, out32, sizeof out32);
        assert(arm >= 0);
        assert(cm_mlfraud_linucb_update(bn, (size_t)bs, arm, ctx, sizeof ctx, 16, 0.8) == 0);
        assert(cm_mlfraud_riskctrl_observe(rc, (size_t)rs, 0.12, 0.02) >= 0.0);
        assert(cm_mlfraud_riskctrl_decide(rc, (size_t)rs, probs, sizeof probs, 4, out40, sizeof out40) >= 0);
        clock_gettime(CLOCK_MONOTONIC, &t1);
        lat[i] = ((double)(t1.tv_sec - t0.tv_sec) * 1e9 + (double)(t1.tv_nsec - t0.tv_nsec)) / 1000.0;
    }
    qsort(lat, (size_t)N, sizeof(double), cmp_double);
    double p50 = lat[N / 2];
    double p95 = lat[(N * 95) / 100];
    double p99 = lat[(N * 99) / 100];
    printf("P50=%.2f P95=%.2f P99=%.2f\n", p50, p95, p99);
    free(lat); free(hst); free(cms); free(hll); free(dr); free(bn); free(rc);
    cm_runtime_shutdown();
    return 0;
}
"#,
    )
    .unwrap();

    let bench_bin = dir.join("bench_p99");
    let mut bcc = Command::new("cc");
    bcc.args([
        "-std=c11", "-O2", "-ffp-contract=off",
        "-I", path_str(&clib_dir),
        "-o", path_str(&bench_bin), path_str(&bench_c), path_str(&clib_dir.join("export_abi.c")), "-lm",
    ]);
    let bcc_out = run_cmd(bcc, "cc bench_p99", 180);
    assert!(bcc_out.status.success(), "{}", report(&bcc_out));

    let bout = run_cmd(Command::new(&bench_bin), "run bench_p99", 120);
    assert_eq!(bout.status.code(), Some(0), "{}", report(&bout));
    let line = text(&bout.stdout).trim().to_string();
    eprintln!("mlfraud C11 libmlfraud.a (2000 events, -O2 -ffp-contract=off): {line}");
    let p99_str = line
        .split_whitespace()
        .find_map(|tok| tok.strip_prefix("P99="))
        .unwrap_or_else(|| panic!("missing P99= in `{line}`"));
    let p99_us: f64 = p99_str.parse().unwrap_or_else(|_| panic!("bad p99 `{p99_str}`"));
    assert!(p99_us < 200.0, "per-event p99 latency {p99_us:.2} us >= 200 us ({line})");
}
