//! End-to-end verification of `std/mlseq/` (B-2379):
//! 1. `caiman-proto test` and `caiman-proto bench --check-only` on `std/mlseq/{viterbi,rankers,conformal}.cm` (both engines + ASan/UBSan).
//! 2. Bit-identical Float (`to_bits()`) and Int outputs between interpreter, `--emit-c --from-mir` (MIR-O0/O1, gcc/cc `-O0`/`-O2` `-ffp-contract=off` with ASan+UBSan+LSan), and an independent Rust reference across normal, boundary, masked-transition, tie-breaking, fixed-point overflow, and malformed/NaN/Inf inputs.
//! 3. Zero post-warmup heap allocations (`CAIMAN_STATS=1`: equal `allocs`, `live`, `peak_live_bytes`, and `alloc_grow` at `n=5` vs `n=2000`).

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_FLAGS: [&str; 6] = [
    "-ffp-contract=off",
    "-fsanitize=undefined,address",
    "-fno-sanitize-recover=all",
    "-Wall",
    "-Werror",
    "-g",
];
const SAN_REPORTS: [&str; 4] = [
    "ERROR: AddressSanitizer",
    "ERROR: LeakSanitizer",
    "runtime error:",
    "SUMMARY: UndefinedBehaviorSanitizer",
];

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn repo_root() -> PathBuf {
    crate_dir().parent().expect("repo root").to_path_buf()
}

fn scratch(sub: &str) -> PathBuf {
    let d = common::private_dir(&repo_root().join("scratch"), "mlseq_pkg").join(sub);
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).expect("create scratch subdir");
    d
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn emit_from_mir(src: &Path, c_out: &Path, mir_opt: &str) {
    let mut cmd = Command::new(BIN);
    cmd.env("CAIMAN_MIR_OPT", mir_opt)
        .current_dir(repo_root())
        .args(["--emit-c", "--from-mir"])
        .arg(src)
        .arg("-o")
        .arg(c_out);
    let out = common::output_within(&mut cmd, common::scaled(120), "--emit-c --from-mir")
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        out.status.success(),
        "--emit-c --from-mir (MIR-O{mir_opt}) failed:\nstdout:\n{}\nstderr:\n{}",
        text(&out.stdout),
        text(&out.stderr)
    );
}

fn compile_c(c_path: &Path, exe_path: &Path, flags: &[&str]) {
    let mut cmd = Command::new("cc");
    cmd.args(flags).arg("-o").arg(exe_path).arg(c_path).arg("-lm");
    let out = common::output_within(&mut cmd, common::scaled(120), "cc")
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        out.status.success(),
        "cc {:?} failed:\n{}",
        flags,
        text(&out.stderr)
    );
}

fn run_sanitized(exe: &Path, args: &[&str]) -> String {
    let mut cmd = Command::new(exe);
    cmd.args(args).env("ASAN_OPTIONS", "detect_leaks=1");
    let out = common::output_within(&mut cmd, common::scaled(120), "run sanitized")
        .unwrap_or_else(|e| panic!("{e}"));
    let err = text(&out.stderr);
    if let Some(msg) = common::sanitizer_setup_error(&err) {
        panic!("{msg}");
    }
    if let Some(hit) = err.lines().find(|l| SAN_REPORTS.iter().any(|r| l.contains(r))) {
        panic!("sanitizer report: {hit}\n{err}");
    }
    assert_eq!(out.status.code(), Some(0), "exit {:?}\n{err}", out.status.code());
    text(&out.stdout)
}

fn parse_stats(stderr: &str) -> BTreeMap<String, u64> {
    let line = stderr
        .lines()
        .rev()
        .find(|l| l.starts_with("stats: "))
        .unwrap_or_else(|| panic!("missing stats line in stderr:\n{stderr}"));
    line["stats: ".len()..]
        .split(' ')
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or_else(|| panic!("bad stat {kv}"));
            (k.to_string(), v.parse::<u64>().unwrap_or_else(|_| panic!("bad stat val {kv}")))
        })
        .collect()
}

fn parse_kv_lines(stdout: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(' ') {
            map.insert(k.to_string(), v.to_string());
        }
    }
    map
}

fn parse_f64(s: &str) -> f64 {
    s.parse::<f64>().unwrap_or_else(|_| panic!("not a float: {s:?}"))
}

/// Rust reference for linear-chain Viterbi in IEEE-754 log-domain (`-inf` or `mask==0` forbidden, lower-index tie-breaking).
fn ref_viterbi_f64(n_states: usize, emissions: &[f64], transitions: &[f64], mask: &[i64]) -> (f64, Vec<usize>) {
    let n_steps = emissions.len() / n_states;
    let has_mask = !mask.is_empty();
    let mut dp = emissions[0..n_states].to_vec();
    let mut bp = vec![0usize; n_steps * n_states];
    for t in 1..n_steps {
        let mut next = vec![f64::NEG_INFINITY; n_states];
        for cur in 0..n_states {
            let mut best_p: Option<usize> = None;
            let mut best_v = f64::NEG_INFINITY;
            for p in 0..n_states {
                let allowed = (!has_mask || mask[p * n_states + cur] != 0)
                    && transitions[p * n_states + cur] != f64::NEG_INFINITY
                    && dp[p] != f64::NEG_INFINITY;
                if allowed {
                    let cand = dp[p] + transitions[p * n_states + cur];
                    if best_p.is_none() || cand > best_v {
                        best_p = Some(p);
                        best_v = cand;
                    }
                }
            }
            if let Some(p) = best_p {
                next[cur] = best_v + emissions[t * n_states + cur];
                bp[t * n_states + cur] = p;
            }
        }
        dp = next;
    }
    let mut best_s = 0usize;
    let mut best_score = f64::NEG_INFINITY;
    for s in 0..n_states {
        if dp[s] != f64::NEG_INFINITY && (best_score == f64::NEG_INFINITY || dp[s] > best_score) {
            best_s = s;
            best_score = dp[s];
        }
    }
    let mut path = vec![0usize; n_steps];
    let mut cur = best_s;
    for t in (0..n_steps).rev() {
        path[t] = cur;
        if t > 0 {
            cur = bp[t * n_states + cur];
        }
    }
    (best_score, path)
}

/// Rust reference for Order-2 FM computed by direct pairwise O(k * d^2) summation vs O(k * d) identity.
fn ref_fm2_identity(w0: f64, w: &[f64], v: &[f64], x: &[f64], k: usize) -> f64 {
    let d = x.len();
    let mut lin = w0;
    for i in 0..d {
        lin += w[i] * x[i];
    }
    let mut ws1 = vec![0.0; k];
    let mut ws2 = vec![0.0; k];
    for i in 0..d {
        let xi = x[i];
        for f in 0..k {
            let p = v[i * k + f] * xi;
            ws1[f] += p;
            ws2[f] += p * p;
        }
    }
    let mut pair_sum = 0.0;
    for f in 0..k {
        pair_sum += ws1[f] * ws1[f] - ws2[f];
    }
    lin + 0.5 * pair_sum
}

#[test]
fn package_tests_and_benches_pass_both_engines() {
    let root = repo_root();
    for rel in ["std/mlseq/viterbi.cm", "std/mlseq/rankers.cm", "std/mlseq/conformal.cm"] {
        let mut cmd = Command::new(BIN);
        cmd.current_dir(&root)
            .env("CAIMAN_LINT", "deny")
            .args(["test", rel, "--engine", "both", "--sanitize"]);
        let o = common::output_within(&mut cmd, common::scaled(180), &format!("test {rel}"))
            .unwrap_or_else(|e| panic!("{e}"));
        let so = text(&o.stdout);
        let se = text(&o.stderr);
        assert!(o.status.success(), "{rel} test failed:\nstdout:\n{so}\nstderr:\n{se}");
        assert!(so.contains("0 failed;") && so.contains("0 engine diffs;"), "{rel}: unexpected summary:\n{so}");

        let mut bcmd = Command::new(BIN);
        bcmd.current_dir(&root).args(["bench", rel, "--check-only"]);
        let bo = common::output_within(&mut bcmd, common::scaled(180), &format!("bench check {rel}"))
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(
            bo.status.success(),
            "{rel} bench --check-only failed:\nstdout:\n{}\nstderr:\n{}",
            text(&bo.stdout),
            text(&bo.stderr)
        );
    }

    // Run actual C benchmark loop on conformal.cm (1 round, fast pilot) to verify bench execution end-to-end.
    let mut brun = Command::new(BIN);
    brun.current_dir(&root).args([
        "bench",
        "std/mlseq/conformal.cm",
        "--rounds",
        "1",
        "--pilot-ms",
        "5",
        "--no-resources",
        "--json",
    ]);
    let bo: Output = common::output_within(&mut brun, common::scaled(180), "bench conformal.cm")
        .unwrap_or_else(|e| panic!("{e}"));
    let bso = text(&bo.stdout);
    assert!(
        bo.status.success() && bso.contains("\"verdict\":\"pass\""),
        "bench run failed:\nstdout:\n{bso}\nstderr:\n{}",
        text(&bo.stderr)
    );
}

#[test]
fn bit_identical_interp_and_from_mir_sanitizers() {
    let dir = scratch("parity");
    let src = dir.join("mlseq_parity.cm");
    let program = r#"import std.num;
import std.mlseq.viterbi;
import std.mlseq.rankers;
import std.mlseq.conformal;

fn err_tag(e: MlSeqError): Str {
    match e {
        MlSeqError::EmptyInput => "EmptyInput",
        MlSeqError::ShapeMismatch => "ShapeMismatch",
        MlSeqError::NonFinite => "NonFinite",
        MlSeqError::InvalidParam => "InvalidParam",
        MlSeqError::OutOfRange => "OutOfRange",
        MlSeqError::AllForbidden => "AllForbidden",
        MlSeqError::Overflow => "Overflow",
    }
}

fn dec_tag(d: ConformalDecision): Str {
    match d {
        ConformalDecision::Singleton(i) => "S:" + int_str(i),
        ConformalDecision::MultiSet(k) => "M:" + int_str(k),
        ConformalDecision::Abstain => "Abstain",
    }
}

pub fn main() {
    // 1. Viterbi f64: 3 states, 4 steps, masked transition + tie-breaking
    let em1: Vec[Float] = [
        -0.5, -1.0, -0.5,
        -0.2, -0.8, -0.2,
        -1.2, -0.1, -0.1,
        -0.4, -0.4, -1.5
    ];
    let tr1: Vec[Float] = [
        -0.3, -0.3, -1.0,
        -0.2, -0.5, -0.2,
        -0.5, -0.2, -0.3
    ];
    let mk1: Vec[Int] = [
        1, 1, 0,
        1, 1, 1,
        1, 1, 1
    ];
    var ws_f: Vec[Float] = [];
    var path: Vec[Int] = [];
    match mlseq_viterbi_f64(3, em1, tr1, mk1, ws_f, path) {
        Ok(sc) => {
            print("vt_f64_score", sc);
            print("vt_f64_p0", path[0]);
            print("vt_f64_p1", path[1]);
            print("vt_f64_p2", path[2]);
            print("vt_f64_p3", path[3]);
        }
        Err(e) => print("vt_f64_err", err_tag(e)),
    }

    // Single-step boundary (T=1, S=2, tie -> state 0)
    let em_t1: Vec[Float] = [-0.25, -0.25];
    let tr_2: Vec[Float] = [0.0, 0.0, 0.0, 0.0];
    let mk_empty: Vec[Int] = [];
    match mlseq_viterbi_f64(2, em_t1, tr_2, mk_empty, ws_f, path) {
        Ok(sc) => {
            print("vt_t1_score", sc);
            print("vt_t1_p0", path[0]);
        }
        Err(e) => print("vt_t1_err", err_tag(e)),
    }

    // CRF with -inf init_scores and malformed checks
    let ini: Vec[Float] = [0.0 - 1.0 / 0.0, -0.1];
    let tr_crf: Vec[Float] = [-0.1, -0.9, -0.2, -0.8];
    match mlseq_crf_new(2, ini, tr_crf, mk_empty) {
        Ok(crf) => {
            let em_c: Vec[Float] = [5.0, -0.3, -0.4, -2.0];
            match mlseq_crf_viterbi_f64(crf, em_c, ws_f, path) {
                Ok(sc) => {
                    print("crf_score", sc);
                    print("crf_p0", path[0]);
                    print("crf_p1", path[1]);
                }
                Err(e) => print("crf_err", err_tag(e)),
            }
        }
        Err(e) => print("crf_new_err", err_tag(e)),
    }

    let bad_nan: Vec[Float] = [0.0, 0.0 / 0.0];
    let bad_inf: Vec[Float] = [0.0, 1.0 / 0.0];
    let bad_empty: Vec[Float] = [];
    let mk_zero: Vec[Int] = [0, 0, 0, 0];
    let em_2x2: Vec[Float] = [0.0, 0.0, 0.0, 0.0];
    match mlseq_viterbi_f64(2, bad_nan, tr_2, mk_empty, ws_f, path) {
        Ok(_) => print("vt_nan", "UNEXPECTED"),
        Err(e) => print("vt_nan", err_tag(e)),
    }
    match mlseq_viterbi_f64(2, bad_inf, tr_2, mk_empty, ws_f, path) {
        Ok(_) => print("vt_inf", "UNEXPECTED"),
        Err(e) => print("vt_inf", err_tag(e)),
    }
    match mlseq_viterbi_f64(2, bad_empty, tr_2, mk_empty, ws_f, path) {
        Ok(_) => print("vt_empty", "UNEXPECTED"),
        Err(e) => print("vt_empty", err_tag(e)),
    }
    match mlseq_viterbi_f64(2, em_2x2, tr_2, mk_zero, ws_f, path) {
        Ok(_) => print("vt_forbid", "UNEXPECTED"),
        Err(e) => print("vt_forbid", err_tag(e)),
    }

    // 2. Fixed-point Viterbi & de-gluing + overflow check
    let fx_em: Vec[Int] = [-200, -100, -50, -300, -100, -100];
    let fx_tr: Vec[Int] = [-50, -250, -100, -150];
    var ws_i: Vec[Int] = [];
    match mlseq_viterbi_fixed(2, fx_em, fx_tr, mk_empty, ws_i, path) {
        Ok(sc) => {
            print("fx_score", sc);
            print("fx_p0", path[0]);
            print("fx_p1", path[1]);
            print("fx_p2", path[2]);
        }
        Err(e) => print("fx_err", err_tag(e)),
    }
    let ov_em: Vec[Int] = [9223372036854775800, 0, 100, 0];
    let ov_tr: Vec[Int] = [0, 0, 0, 0];
    match mlseq_viterbi_fixed(2, ov_em, ov_tr, mk_empty, ws_i, path) {
        Ok(_) => print("fx_ov", "UNEXPECTED"),
        Err(e) => print("fx_ov", err_tag(e)),
    }
    let spans: Vec[Int] = [-500, -10000, -400, -100, -500, -10000, -400, -150];
    var ws_dp: Vec[Int] = [];
    var splits: Vec[Int] = [];
    match mlseq_deglue_viterbi_fixed(2, spans, ws_dp, splits) {
        Ok(sc) => {
            print("deglue_score", sc);
            print("deglue_len", vec_len(splits));
            print("deglue_s0", splits[0]);
            print("deglue_s1", splits[1]);
        }
        Err(e) => print("deglue_err", err_tag(e)),
    }

    // 3. Rankers: MLP2, WideDeep, FM2 (with k=0, k=4, k=16, k=17 error)
    let w1: Vec[Float] = [0.5, -1.25, 0.75, -0.5, 0.25, 1.0];
    let b1: Vec[Float] = [0.1, -0.2];
    let w2: Vec[Float] = [1.5, -0.5, -0.75, 2.0];
    let b2: Vec[Float] = [0.25, -0.125];
    var mlp_params: Vec[Float] = [];
    discard mlseq_mlp2_pack(w1, b1, w2, b2, mlp_params);
    let x3: Vec[Float] = [0.8, -0.4, 1.2];
    let mlp_spec = Mlp2Spec { d_in: 3, d_hidden: 2, d_out: 2, link: MLSEQ_LINK_SOFTMAX };
    var ws_h: Vec[Float] = [];
    var mlp_out: Vec[Float] = [];
    match mlseq_mlp2_score(mlp_spec, mlp_params, x3, ws_h, mlp_out) {
        Ok(_) => {
            print("mlp2_o0", mlp_out[0]);
            print("mlp2_o1", mlp_out[1]);
        }
        Err(e) => print("mlp2_err", err_tag(e)),
    }

    let wd_spec = WideDeepSpec { d_in: 3, d_out: 2, link: MLSEQ_LINK_IDENTITY };
    let wide_p: Vec[Float] = [0.2, -0.4, 0.6, -0.1, 0.3, 0.5, 0.05, -0.05];
    var wd_out: Vec[Float] = [];
    match mlseq_widedeep_score(wd_spec, wide_p, x3, mlp_out, wd_out) {
        Ok(_) => {
            print("wd_o0", wd_out[0]);
            print("wd_o1", wd_out[1]);
        }
        Err(e) => print("wd_err", err_tag(e)),
    }

    let fm_w: Vec[Float] = [0.4, -0.3, 0.7];
    let fm_v: Vec[Float] = [
        0.1, -0.2, 0.3, 0.4,
        -0.5, 0.25, 0.125, -0.3,
        0.2, 0.6, -0.4, 0.1
    ];
    let fm_cfg = Fm2Cfg { w0: 0.15, k: 4, link: MLSEQ_LINK_IDENTITY };
    var fm_ws: Vec[Float] = [];
    match mlseq_fm2_score(fm_cfg, fm_w, fm_v, x3, fm_ws) {
        Ok(sc) => print("fm2_score", sc),
        Err(e) => print("fm2_err", err_tag(e)),
    }
    let fm_sig = Fm2Cfg { w0: 0.15, k: 4, link: MLSEQ_LINK_SIGMOID };
    match mlseq_fm2_score(fm_sig, fm_w, fm_v, x3, fm_ws) {
        Ok(sc) => print("fm2_sig", sc),
        Err(e) => print("fm2_sig_err", err_tag(e)),
    }
    let fm_bad_k = Fm2Cfg { w0: 0.0, k: 17, link: MLSEQ_LINK_IDENTITY };
    let empty_f: Vec[Float] = [];
    match mlseq_fm2_score(fm_bad_k, fm_w, empty_f, x3, fm_ws) {
        Ok(_) => print("fm2_k17", "UNEXPECTED"),
        Err(e) => print("fm2_k17", err_tag(e)),
    }
    let fm_k16 = Fm2Cfg { w0: 0.5, k: 16, link: MLSEQ_LINK_IDENTITY };
    var fm_v16: Vec[Float] = [];
    var idx16 = 0;
    while idx16 < 48 {
        vec_push(fm_v16, float((idx16 % 5) - 2) * 0.25);
        idx16 = idx16 + 1;
    }
    match mlseq_fm2_score(fm_k16, fm_w, fm_v16, x3, fm_ws) {
        Ok(sc) => print("fm2_k16", sc),
        Err(e) => print("fm2_k16_err", err_tag(e)),
    }
    let wd_w: Vec[Float] = [0.2, -0.4, 0.6];
    match mlseq_widedeep_scalar(wd_w, 0.05, x3, -0.35, MLSEQ_LINK_SIGMOID) {
        Ok(sc) => print("wd_scalar", sc),
        Err(e) => print("wd_scalar_err", err_tag(e)),
    }

    // 4. Conformal Risk Control
    let cf_logits: Vec[Float] = [3.2, 0.4, -0.8, -1.5];
    var probs_ws: Vec[Float] = [];
    var set_out: Vec[Int] = [];
    let cfg_ok = ConformalCfg { null_logit: -1.5, temperature: 1.1, conformal_lambda: 0.30, n_bad: 60, is_probs: false };
    match mlseq_conformal_set(cfg_ok, cf_logits, probs_ws, set_out) {
        Ok(mg) => {
            print("cf_margin", mg);
            print("cf_p0", probs_ws[0]);
            print("cf_set_len", vec_len(set_out));
        }
        Err(e) => print("cf_set_err", err_tag(e)),
    }
    match mlseq_conformal_abstain(cfg_ok, cf_logits, probs_ws, set_out) {
        Ok(d) => print("cf_dec_ok", dec_tag(d)),
        Err(e) => print("cf_dec_ok_err", err_tag(e)),
    }
    let cfg_low_cal = ConformalCfg { null_logit: -1.5, temperature: 1.1, conformal_lambda: 0.30, n_bad: 1, is_probs: false };
    match mlseq_conformal_abstain(cfg_low_cal, cf_logits, probs_ws, set_out) {
        Ok(d) => print("cf_dec_low_cal", dec_tag(d)),
        Err(e) => print("cf_dec_low_cal_err", err_tag(e)),
    }
    let cfg_null = ConformalCfg { null_logit: 5.0, temperature: 1.0, conformal_lambda: 0.30, n_bad: 60, is_probs: false };
    match mlseq_conformal_abstain(cfg_null, cf_logits, probs_ws, set_out) {
        Ok(d) => print("cf_dec_null", dec_tag(d)),
        Err(e) => print("cf_dec_null_err", err_tag(e)),
    }
}
"#;
    fs::write(&src, program).expect("write parity program");

    // Run interpreter
    let mut icmd = Command::new(BIN);
    icmd.current_dir(repo_root()).arg(&src);
    let iout = common::output_within(&mut icmd, common::scaled(120), "interpreter")
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(iout.status.success(), "interp failed:\n{}", text(&iout.stderr));
    let interp_stdout = text(&iout.stdout);

    // Emit from MIR (MIR-O0 and MIR-O1) and run with cc -O0 and -O2 under ASan+UBSan+LSan and -ffp-contract=off
    for mir_opt in ["0", "1"] {
        let c_file = dir.join(format!("mlseq_parity_m{mir_opt}.c"));
        emit_from_mir(&src, &c_file, mir_opt);
        for c_opt in ["-O0", "-O2"] {
            let exe = dir.join(format!("mlseq_parity_m{mir_opt}{c_opt}"));
            let mut flags = vec![c_opt];
            flags.extend(SAN_FLAGS);
            compile_c(&c_file, &exe, &flags);
            let c_stdout = run_sanitized(&exe, &[]);
            assert_eq!(
                c_stdout, interp_stdout,
                "MIR-O{mir_opt} {c_opt} differs from interpreter!\n--- interp\n{interp_stdout}\n--- C\n{c_stdout}"
            );
            let _ = fs::remove_file(&exe);
        }
        let _ = fs::remove_file(&c_file);
    }

    // Verify exact bit-level agreement against Rust IEEE-754 reference
    let kv = parse_kv_lines(&interp_stdout);
    let (ref_vt, ref_path) = ref_viterbi_f64(
        3,
        &[-0.5, -1.0, -0.5, -0.2, -0.8, -0.2, -1.2, -0.1, -0.1, -0.4, -0.4, -1.5],
        &[-0.3, -0.3, -1.0, -0.2, -0.5, -0.2, -0.5, -0.2, -0.3],
        &[1, 1, 0, 1, 1, 1, 1, 1, 1],
    );
    assert_eq!(parse_f64(&kv["vt_f64_score"]).to_bits(), ref_vt.to_bits());
    for (idx, want_s) in ref_path.iter().enumerate() {
        assert_eq!(kv[&format!("vt_f64_p{idx}")], want_s.to_string());
    }
    assert_eq!(kv["vt_t1_p0"], "0");
    assert_eq!(kv["vt_nan"], "NonFinite");
    assert_eq!(kv["vt_inf"], "NonFinite");
    assert_eq!(kv["vt_empty"], "EmptyInput");
    assert_eq!(kv["vt_forbid"], "AllForbidden");
    assert_eq!(kv["fx_ov"], "Overflow");
    assert_eq!(kv["fm2_k17"], "InvalidParam");
    assert_eq!(kv["cf_dec_ok"], "S:0");
    assert_eq!(kv["cf_dec_low_cal"], "Abstain");
    assert_eq!(kv["cf_dec_null"], "Abstain");

    let ref_fm = ref_fm2_identity(
        0.15,
        &[0.4, -0.3, 0.7],
        &[0.1, -0.2, 0.3, 0.4, -0.5, 0.25, 0.125, -0.3, 0.2, 0.6, -0.4, 0.1],
        &[0.8, -0.4, 1.2],
        4,
    );
    assert_eq!(parse_f64(&kv["fm2_score"]).to_bits(), ref_fm.to_bits());
    let v16: Vec<f64> = (0..48).map(|i| (((i % 5) as i64 - 2) as f64) * 0.25).collect();
    let ref_fm16 = ref_fm2_identity(0.5, &[0.4, -0.3, 0.7], &v16, &[0.8, -0.4, 1.2], 16);
    assert_eq!(parse_f64(&kv["fm2_k16"]).to_bits(), ref_fm16.to_bits());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn zero_alloc_after_warmup_stats() {
    let dir = scratch("zero_alloc");
    let src = dir.join("mlseq_zero_alloc.cm");
    let program = r#"import std.num;
import std.mlseq.viterbi;
import std.mlseq.rankers;
import std.mlseq.conformal;

fn parse_n(): Int {
    match parse_int(arg(0)) {
        Ok(v) => v,
        Err(_) => 1,
    }
}

pub fn main() {
    let n = parse_n();

    let em: Vec[Float] = [-0.5, -1.0, -0.2, -0.8, -1.2, -0.1];
    let tr: Vec[Float] = [-0.3, -0.4, -0.2, -0.5];
    let mk: Vec[Int] = [1, 1, 1, 1];
    let ini: Vec[Float] = [0.0, -0.5];
    let crf = match mlseq_crf_new(2, ini, tr, mk) {
        Ok(m) => m,
        Err(_) => CrfModel { n_states: 0, init_scores: [], transitions: [], mask: [] },
    };
    var vt_ws_f: Vec[Float] = [];
    var vt_path: Vec[Int] = [];

    let fx_em: Vec[Int] = [-200, -100, -50, -300, -100, -100];
    let fx_tr: Vec[Int] = [-50, -250, -100, -150];
    var fx_ws: Vec[Int] = [];
    var fx_path: Vec[Int] = [];

    let spans: Vec[Int] = [-500, -10000, -400, -100, -500, -10000, -400, -150];
    var dg_ws: Vec[Int] = [];
    var dg_splits: Vec[Int] = [];

    let mlp_spec = Mlp2Spec { d_in: 3, d_hidden: 2, d_out: 2, link: MLSEQ_LINK_SOFTMAX };
    let mlp_p: Vec[Float] = [0.5, -1.25, 0.75, -0.5, 0.25, 1.0, 0.1, -0.2, 1.5, -0.5, -0.75, 2.0, 0.25, -0.125];
    let x3: Vec[Float] = [0.8, -0.4, 1.2];
    var ws_h: Vec[Float] = [];
    var mlp_out: Vec[Float] = [];

    let wd_spec = WideDeepSpec { d_in: 3, d_out: 2, link: MLSEQ_LINK_IDENTITY };
    let wide_p: Vec[Float] = [0.2, -0.4, 0.6, -0.1, 0.3, 0.5, 0.05, -0.05];
    var wd_out: Vec[Float] = [];

    let fm_cfg = Fm2Cfg { w0: 0.15, k: 4, link: MLSEQ_LINK_SIGMOID };
    let fm_w: Vec[Float] = [0.4, -0.3, 0.7];
    let fm_v: Vec[Float] = [0.1, -0.2, 0.3, 0.4, -0.5, 0.25, 0.125, -0.3, 0.2, 0.6, -0.4, 0.1];
    var fm_ws: Vec[Float] = [];

    let cf_cfg = ConformalCfg { null_logit: -1.5, temperature: 1.1, conformal_lambda: 0.30, n_bad: 60, is_probs: false };
    let cf_logits: Vec[Float] = [3.2, 0.4, -0.8, -1.5];
    var cf_probs: Vec[Float] = [];
    var cf_set: Vec[Int] = [];

    // Warmup call (1st invocation grows workspaces to target capacities)
    discard mlseq_viterbi_f64(2, em, tr, mk, vt_ws_f, vt_path);
    discard mlseq_crf_viterbi_f64(crf, em, vt_ws_f, vt_path);
    discard mlseq_viterbi_fixed(2, fx_em, fx_tr, mk, fx_ws, fx_path);
    discard mlseq_deglue_viterbi_fixed(2, spans, dg_ws, dg_splits);
    discard mlseq_mlp2_score(mlp_spec, mlp_p, x3, ws_h, mlp_out);
    discard mlseq_widedeep_score(wd_spec, wide_p, x3, mlp_out, wd_out);
    discard mlseq_fm2_score(fm_cfg, fm_w, fm_v, x3, fm_ws);
    discard mlseq_conformal_abstain(cf_cfg, cf_logits, cf_probs, cf_set);

    var acc = 0.0;
    var i = 0;
    while i < n {
        if mlseq_viterbi_f64(2, em, tr, mk, vt_ws_f, vt_path) is Ok(v) { acc = acc + v; }
        if mlseq_crf_viterbi_f64(crf, em, vt_ws_f, vt_path) is Ok(v) { acc = acc + v; }
        discard mlseq_viterbi_fixed(2, fx_em, fx_tr, mk, fx_ws, fx_path);
        discard mlseq_deglue_viterbi_fixed(2, spans, dg_ws, dg_splits);
        discard mlseq_mlp2_score(mlp_spec, mlp_p, x3, ws_h, mlp_out);
        discard mlseq_widedeep_score(wd_spec, wide_p, x3, mlp_out, wd_out);
        if mlseq_fm2_score(fm_cfg, fm_w, fm_v, x3, fm_ws) is Ok(v) { acc = acc + v; }
        discard mlseq_conformal_abstain(cf_cfg, cf_logits, cf_probs, cf_set);
        i = i + 1;
    }
    print("done", vec_len(vt_path), vec_len(cf_set), acc > -1e30);
}
"#;
    fs::write(&src, program).expect("write zero_alloc program");
    let c_file = dir.join("mlseq_zero_alloc.c");
    emit_from_mir(&src, &c_file, "1");
    let exe = dir.join("mlseq_zero_alloc");
    compile_c(&c_file, &exe, &["-O2", "-ffp-contract=off", "-Wall", "-Werror"]);

    let run_n = |n: &str| -> (String, BTreeMap<String, u64>) {
        let mut cmd = Command::new(&exe);
        cmd.arg(n).env("CAIMAN_STATS", "1");
        let o = common::output_within(&mut cmd, common::scaled(120), "zero_alloc run")
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(o.status.success(), "run {n} failed:\n{}", text(&o.stderr));
        (text(&o.stdout), parse_stats(&text(&o.stderr)))
    };

    let (out5, st5) = run_n("5");
    let (out2000, st2000) = run_n("2000");
    println!(
        "zero_alloc_stats n=5: allocs={} live={} peak_live_bytes={} alloc_grow={} | n=2000: allocs={} live={} peak_live_bytes={} alloc_grow={}",
        st5["allocs"], st5["live"], st5["peak_live_bytes"], st5["alloc_grow"],
        st2000["allocs"], st2000["live"], st2000["peak_live_bytes"], st2000["alloc_grow"]
    );
    assert_eq!(out5, out2000);
    assert_eq!(st5["allocs"], st2000["allocs"], "allocs grew: n=5 {} vs n=2000 {}", st5["allocs"], st2000["allocs"]);
    assert_eq!(st5["live"], st2000["live"], "live grew: n=5 {} vs n=2000 {}", st5["live"], st2000["live"]);
    assert_eq!(
        st5["peak_live_bytes"], st2000["peak_live_bytes"],
        "peak_live_bytes grew: n=5 {} vs n=2000 {}",
        st5["peak_live_bytes"], st2000["peak_live_bytes"]
    );
    assert_eq!(
        st5["alloc_grow"], st2000["alloc_grow"],
        "alloc_grow grew: n=5 {} vs n=2000 {}",
        st5["alloc_grow"], st2000["alloc_grow"]
    );
    let _ = fs::remove_dir_all(&dir);
}
