//! B-2546 (PV-1 Phase 2): flow-sensitive `Vec[T]` range-proof bounds-check elimination (`vec_index`, `vec_set`)
//! and signed 64-bit `Int` interval overflow-check elimination (`+`, `-`, `*`, bitmasks, shifts), plus
//! `CAIMAN_PROOF_CHECK=1` proof-check sanitizer verification and adversarial negative soundness pins.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch() -> PathBuf {
    common::private_dir(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/pv1_vec_range_elim"),
        "run",
    )
}

#[cfg(target_os = "macos")]
fn cc_cmd() -> Command {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let shim = manifest.join("../tools/macos/bin/cc");
    let clang_from_env = std::env::var_os("CAIMAN_MACOS_CLANG").map(PathBuf::from);
    let brew_arm = Path::new("/opt/homebrew/opt/llvm/bin/clang");
    let brew_intel = Path::new("/usr/local/opt/llvm/bin/clang");
    if shim.is_file() && (clang_from_env.as_deref().is_some_and(|p| p.is_file()) || brew_arm.is_file()) {
        return Command::new(shim);
    }
    let inc = manifest.join("../tools/macos/include");
    for cand in clang_from_env.into_iter().chain([brew_arm.to_path_buf(), brew_intel.to_path_buf()]) {
        if cand.is_file() {
            let mut cmd = Command::new(cand);
            if inc.is_dir() {
                cmd.arg("-I").arg(&inc);
            }
            return cmd;
        }
    }
    Command::new("gcc")
}

#[cfg(not(target_os = "macos"))]
fn cc_cmd() -> Command {
    Command::new("gcc")
}

fn stat_field(line: &str, key: &str) -> usize {
    line.split_whitespace()
        .find_map(|w| w.strip_prefix(&format!("{key}=")))
        .unwrap_or_else(|| panic!("missing `{key}=` in `{line}`"))
        .parse()
        .expect("numeric stat field")
}

fn run_proto(args: &[&str], envs: &[(&str, &str)], label: &str) -> (i32, String, String) {
    let mut cmd = Command::new(BIN);
    cmd.args(args)
        .env_remove("CAIMAN_MIR_OPT")
        .env_remove("CAIMAN_PROOF_CHECK")
        .env_remove("CAIMAN_OPS")
        .env_remove("CAIMAN_STATS");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = common::output_within(&mut cmd, common::scaled(120), label).expect("run caiman-proto");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn build_and_run_sanitized(c_path: &Path, tag: &str) -> (i32, String, String, (usize, usize, usize)) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let bin = scratch().join(format!("bin_{}_{}", tag, NEXT.fetch_add(1, Ordering::SeqCst)));
    let mut cc = cc_cmd();
    cc.args([
        "-O1",
        "-fsanitize=address,undefined",
        "-fno-omit-frame-pointer",
        "-Wall",
        "-Werror",
        "-o",
    ])
    .arg(&bin)
    .arg(c_path)
    .arg("-lm");
    let built = common::output_within(&mut cc, common::scaled(180), &format!("cc {tag}")).expect("compile C");
    assert!(
        built.status.success(),
        "C compile failed for {tag}:\n{}",
        String::from_utf8_lossy(&built.stderr)
    );

    let mut run = Command::new(&bin);
    run.env("ASAN_OPTIONS", "detect_leaks=1")
        .env("CAIMAN_STATS", "1");
    let out = common::output_within(&mut run, common::scaled(120), &format!("run {tag}")).expect("run binary");
    let _ = fs::remove_file(&bin);
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    if let Some(setup_err) = common::sanitizer_setup_error(&stderr) {
        panic!("{tag}: {setup_err}");
    }
    assert!(
        !stderr.contains("AddressSanitizer")
            && !stderr.contains("LeakSanitizer")
            && !stderr.contains("UndefinedBehaviorSanitizer")
            && !stderr.contains("rt_unsound"),
        "{tag}: unexpected sanitizer or rt_unsound failure:\n{stderr}"
    );
    let counts = if out.status.success() {
        let stats_line = stderr
            .lines()
            .find(|l| l.starts_with("stats:"))
            .unwrap_or_else(|| panic!("{tag}: missing stats: line in stderr:\n{stderr}"));
        (
            stat_field(stats_line, "allocs"),
            stat_field(stats_line, "frees"),
            stat_field(stats_line, "live"),
        )
    } else {
        (0, 0, 0)
    };
    (out.status.code().unwrap_or(-1), stdout, stderr, counts)
}

const PROVED_CSR_HEAP_KERNEL: &str = "\
fn heap_sift_up(heap: var Vec[Int], pos: Int) {
    let hlen = vec_len(heap);
    if pos <= 0 {
        return {};
    }
    if pos >= hlen {
        return {};
    }
    var cur = pos;
    while cur > 1 {
        let p = cur >> 1;
        let pv = heap[p];
        let cv = heap[cur];
        if pv <= cv {
            break;
        }
        heap[p] = cv;
        heap[cur] = pv;
        cur = p;
    }
}

pub fn main() {
    let n = 16;
    let m = 64;
    var head = vec_fill(n + 1, 0);
    var adj = vec_fill(m, 0);
    var weight = vec_fill(m, 0);
    var dist = vec_fill(16, 1000000);
    var heap = vec_fill(65, 0);

    var u = 0;
    while u < n {
        head[u] = u * 4;
        u = u + 1;
    }
    head[n] = m;

    var e = 0;
    while e < vec_len(adj) {
        adj[e] = (e * 3 + 1) & 15;
        weight[e] = ((e * 7 + 5) & 31) + 1;
        e = e + 1;
    }

    dist[0] = 0;
    var hsize = 0;
    var k = 0;
    while k < 16 {
        let next_sz = k + 1;
        hsize = next_sz;
        let packed = ((16 - k) << 20) | (k & 15);
        heap[next_sz] = packed;
        heap_sift_up(heap, next_sz);
        k = k + 1;
    }

    let top = heap[1];
    let clean_top = if top >= 0 { top } else { 0 };
    let node = clean_top & 15;
    let base_d = clean_top >> 20;
    let s0 = head[node];
    let s1 = head[node + 1];
    let start = if s0 >= 0 { s0 } else { 0 };
    let stop = if s1 <= m { s1 } else { m };
    var ei = start;
    var total = 0;
    while ei < stop {
        let to = adj[ei] & 15;
        let w = weight[ei] & 63;
        let nd = base_d + w;
        if nd < dist[to] {
            dist[to] = nd;
        }
        total = total + nd;
        ei = ei + 1;
    }

    var rev = 15;
    while rev >= 1 {
        total = total + dist[rev];
        rev = rev - 1;
    }
    print(total, dist[1], head[16], hsize);
}
";

#[test]
fn pv1_vec_range_and_overflow_elim_stats_emitted_c_and_proof_check() {
    let dir = scratch();
    let cm_path = dir.join("proved_csr_heap.cm");
    fs::write(&cm_path, PROVED_CSR_HEAP_KERNEL).expect("write kernel");
    let cm = cm_path.to_str().expect("utf-8 path");

    // 1. Verify `--mir-stats` check removal counts at CAIMAN_MIR_OPT=0 vs 1.
    let (rc0, stats0, err0) = run_proto(&["--mir-stats", cm], &[("CAIMAN_MIR_OPT", "0")], "mir-stats O0");
    assert_eq!(rc0, 0, "mir-stats O0 failed: {err0}");
    assert_eq!(stat_field(&stats0, "removed_bounds"), 0);
    assert_eq!(stat_field(&stats0, "removed_overflow"), 0);
    let total_bounds = stat_field(&stats0, "checks_bounds");
    let total_ovf = stat_field(&stats0, "checks_overflow");
    assert!(total_bounds >= 14, "expected >= 14 Vec bounds checks in kernel, got {total_bounds}: {stats0}");
    assert!(total_ovf >= 8, "expected >= 8 overflow checks in kernel, got {total_ovf}: {stats0}");

    let (rc1, stats1, err1) = run_proto(&["--mir-stats", cm], &[("CAIMAN_MIR_OPT", "1")], "mir-stats O1");
    assert_eq!(rc1, 0, "mir-stats O1 failed: {err1}");
    let rem_bounds = stat_field(&stats1, "removed_bounds");
    let rem_ovf = stat_field(&stats1, "removed_overflow");
    assert_eq!(
        rem_bounds, total_bounds,
        "100% of Vec bounds checks in proved CSR+heap kernel must be eliminated: {stats1}"
    );
    assert!(
        rem_ovf >= 7,
        "expected >= 7 signed Int overflow checks eliminated (+, -, bitmask, shift), got {rem_ovf}: {stats1}"
    );

    // 2. AST interpreter vs MIR interpreter (O0 and O1) stdout and CAIMAN_OPS=1 operation-count parity.
    let (rc_ast, out_ast, err_ast) = run_proto(&[cm], &[("CAIMAN_OPS", "1")], "ast interp");
    assert_eq!(rc_ast, 0, "ast failed: {err_ast}");
    let (rc_m0, out_m0, err_m0) = run_proto(
        &["--run-mir", cm],
        &[("CAIMAN_MIR_OPT", "0"), ("CAIMAN_OPS", "1")],
        "mir O0",
    );
    let (rc_m1, out_m1, err_m1) = run_proto(
        &["--run-mir", cm],
        &[("CAIMAN_MIR_OPT", "1"), ("CAIMAN_OPS", "1")],
        "mir O1",
    );
    assert_eq!((rc_m0, rc_m1), (0, 0), "mir failed: {err_m0} / {err_m1}");
    assert_eq!(out_ast, out_m0, "MIR-O0 stdout mismatch");
    assert_eq!(out_ast, out_m1, "MIR-O1 stdout mismatch");
    assert_eq!(err_ast, err_m0, "MIR-O0 CAIMAN_OPS mismatch");
    assert_eq!(err_ast, err_m1, "MIR-O1 CAIMAN_OPS mismatch");

    // 3. Emit C across AST, MIR-O0, MIR-O1, and MIR-O1 + CAIMAN_PROOF_CHECK=1; inspect C & run under ASan+UBSan+LSan.
    let c_ast = dir.join("proved_ast.c");
    let c_m0 = dir.join("proved_mir0.c");
    let c_m1 = dir.join("proved_mir1.c");
    let c_proof = dir.join("proved_mir1_proof.c");

    let (rc, _, e) = run_proto(&["--emit-c", cm, "-o", c_ast.to_str().unwrap()], &[], "emit ast C");
    assert_eq!(rc, 0, "emit ast C failed: {e}");
    let (rc, _, e) = run_proto(
        &["--emit-c", "--from-mir", cm, "-o", c_m0.to_str().unwrap()],
        &[("CAIMAN_MIR_OPT", "0")],
        "emit mir0 C",
    );
    assert_eq!(rc, 0, "emit mir0 C failed: {e}");
    let (rc, _, e) = run_proto(
        &["--emit-c", "--from-mir", cm, "-o", c_m1.to_str().unwrap()],
        &[("CAIMAN_MIR_OPT", "1")],
        "emit mir1 C",
    );
    assert_eq!(rc, 0, "emit mir1 C failed: {e}");
    let (rc, _, e) = run_proto(
        &["--emit-c", "--from-mir", cm, "-o", c_proof.to_str().unwrap()],
        &[("CAIMAN_MIR_OPT", "1"), ("CAIMAN_PROOF_CHECK", "1")],
        "emit mir1 proof C",
    );
    assert_eq!(rc, 0, "emit mir1 proof C failed: {e}");

    let text_m0 = fs::read_to_string(&c_m0).expect("read mir0 C");
    let text_m1 = fs::read_to_string(&c_m1).expect("read mir1 C");
    let text_proof = fs::read_to_string(&c_proof).expect("read mir1 proof C");

    let oob_calls_m0 = text_m0.matches("rt_vec_oob(\"").count();
    let oob_calls_m1 = text_m1.matches("rt_vec_oob(\"").count();
    assert!(oob_calls_m0 >= 14, "MIR-O0 C must emit rt_vec_oob calls, got {oob_calls_m0}");
    assert_eq!(oob_calls_m1, 0, "MIR-O1 C must eliminate all rt_vec_oob calls in proved kernel, got {oob_calls_m1}");
    assert!(
        text_proof.contains("rt_unsound: vec_index") && text_proof.contains("rt_unsound: vec_set"),
        "CAIMAN_PROOF_CHECK=1 C must emit rt_unsound proof assertions"
    );

    let mut ast_counts = None;
    for (tag, path) in [
        ("ast_c", &c_ast),
        ("mir0_c", &c_m0),
        ("mir1_c", &c_m1),
        ("mir1_proof_c", &c_proof),
    ] {
        let (code, stdout, _, counts) = build_and_run_sanitized(path, tag);
        assert_eq!(code, 0, "{tag} exited {code}");
        assert_eq!(stdout, out_ast, "{tag} stdout mismatch vs AST interpreter");
        match ast_counts {
            None => ast_counts = Some(counts),
            Some(want) => assert_eq!(
                counts, want,
                "{tag} CAIMAN_STATS (allocs, frees, live) mismatch vs ast_c"
            ),
        }
    }
}

#[test]
fn pv1_vec_and_int_adversarial_negative_soundness_pins() {
    let dir = scratch();
    // (name, source, kind: "bounds" | "overflow", expected trap substring)
    let pins: [(&str, &str, &str, &str); 8] = [
        (
            "pin1_vec_pop_in_loop",
            "pub fn main() {\n    var v = vec_fill(4, 9);\n    var i = 0;\n    var s = 0;\n    while i < 4 {\n        s = s + v[i];\n        discard vec_pop(v);\n        i = i + 1;\n    }\n    print(s);\n}\n",
            "bounds",
            "index out of range",
        ),
        (
            "pin2_vec_clear",
            "pub fn main() {\n    var v = vec_fill(4, 9);\n    vec_clear(v);\n    print(v[0]);\n}\n",
            "bounds",
            "index out of range",
        ),
        (
            "pin3_var_helper_shrink",
            "fn shrink(v: var Vec[Int]) {\n    discard vec_pop(v);\n}\npub fn main() {\n    var v = vec_fill(2, 5);\n    let n = vec_len(v);\n    shrink(v);\n    print(v[n - 1]);\n}\n",
            "bounds",
            "index out of range",
        ),
        (
            "pin4_off_by_one_le_len",
            "pub fn main() {\n    let v = vec_fill(3, 1);\n    let n = vec_len(v);\n    var i = 0;\n    var s = 0;\n    while i <= n {\n        s = s + v[i];\n        i = i + 1;\n    }\n    print(s);\n}\n",
            "bounds",
            "index out of range",
        ),
        (
            "pin5_le_bound_int_max",
            "fn step(bound: Int): Int {\n    var i = 9223372036854775806;\n    while i <= bound {\n        i = i + 1;\n    }\n    i\n}\npub fn main() {\n    print(step(9223372036854775807));\n}\n",
            "overflow",
            "integer overflow",
        ),
        (
            "pin6_plus_two_lt_int_max",
            "fn step2(bound: Int): Int {\n    var i = 9223372036854775806;\n    while i < bound {\n        i = i + 2;\n    }\n    i\n}\npub fn main() {\n    print(step2(9223372036854775807));\n}\n",
            "overflow",
            "integer overflow",
        ),
        (
            "pin7_neg_bitmask",
            "fn mask_neg(x: Int): Int {\n    let m = x & -1;\n    m + 1\n}\npub fn main() {\n    print(mask_neg(9223372036854775807));\n}\n",
            "overflow",
            "integer overflow",
        ),
        (
            "pin8_neg_shr_index",
            "fn bad_shr(v: borrow Vec[Int], x: Int): Int {\n    let idx = x >> 1;\n    if idx < vec_len(v) {\n        v[idx]\n    } else {\n        0\n    }\n}\npub fn main() {\n    let v = vec_fill(8, 3);\n    print(bad_shr(v, -8));\n}\n",
            "bounds",
            "index out of range",
        ),
    ];

    for (name, src, kind, expect_msg) in pins {
        let cm_path = dir.join(format!("{name}.cm"));
        fs::write(&cm_path, src).expect("write pin");
        let cm = cm_path.to_str().expect("utf-8 path");

        let (rc_st, stats, err_st) = run_proto(&["--mir-stats", cm], &[("CAIMAN_MIR_OPT", "1")], name);
        assert_eq!(rc_st, 0, "{name}: --mir-stats failed: {err_st}");
        if kind == "bounds" {
            assert_eq!(
                stat_field(&stats, "removed_bounds"),
                0,
                "{name}: unproved Vec bounds check must NOT be removed: {stats}"
            );
        } else {
            assert_eq!(
                stat_field(&stats, "removed_overflow"),
                0,
                "{name}: unproved Int overflow check must NOT be removed: {stats}"
            );
        }

        let (rc_ast, _, err_ast) = run_proto(&[cm], &[], &format!("{name} ast"));
        let (rc_mir, _, err_mir) = run_proto(&["--run-mir", cm], &[("CAIMAN_MIR_OPT", "1")], &format!("{name} mir1"));
        assert_eq!(rc_ast, 1, "{name}: AST interpreter must trap");
        assert_eq!(rc_mir, 1, "{name}: MIR-O1 interpreter must trap");
        assert!(err_ast.contains(expect_msg), "{name}: AST expected `{expect_msg}`, got `{err_ast}`");
        assert!(err_mir.contains(expect_msg), "{name}: MIR-O1 expected `{expect_msg}`, got `{err_mir}`");

        let c_proof = dir.join(format!("{name}_proof.c"));
        let (rc_em, _, err_em) = run_proto(
            &["--emit-c", "--from-mir", cm, "-o", c_proof.to_str().unwrap()],
            &[("CAIMAN_MIR_OPT", "1"), ("CAIMAN_PROOF_CHECK", "1")],
            &format!("{name} emit proof C"),
        );
        assert_eq!(rc_em, 0, "{name}: emit proof C failed: {err_em}");
        // Run under ASan+UBSan with CAIMAN_PROOF_CHECK=1: must trap cleanly via normal runtime check, NEVER `rt_unsound`!
        let (rc_c, _, err_c, _) = build_and_run_sanitized(&c_proof, name);
        assert_eq!(rc_c, 1, "{name}: MIR-O1 C binary must trap cleanly with exit code 1");
        assert!(err_c.contains(expect_msg), "{name}: MIR-O1 C expected `{expect_msg}`, got `{err_c}`");
    }
}
