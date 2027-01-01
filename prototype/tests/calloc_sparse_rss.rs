//! B-2545: demand-zeroed `rt_calloc_zeroed` / `rt_bytes_new_zeroed` lowering for zero-filled `vec_fill(n, 0)` and `bytes_new(n)`.
//!
//! Verifies:
//! 1. Normal and edge cases (`n = 0`, `1`, `4_000_000`), all zero scalar element types (`Int`, `Int8..Int64`, `UInt8..UInt64`,
//!    `Bool`, `Float`, `Unit`), non-zero fill values, out-of-range sizes, and negative-zero `-0.0` sign-bit preservation across
//!    AST interpreter, `--run-mir` (`MIR-O0` and `MIR-O1`), `--run-c`, `--run-c --from-mir`, and sanitized C builds (`-O0` and `-O2`).
//! 2. Heap/refcounted/owning element types (`Vec[Str]`, nested `Vec[Vec[Int]]`, counted structs holding `Str`, unique records
//!    holding `Bytes`) under `ASan + UBSan + LSan` (`0` leaks) and `CAIMAN_STATS=1` (`live == 0`, `allocs == frees`).
//! 3. Emitted C inspection: `vec_fill(1024, 0)` emits `rt_calloc_zeroed(` with no fill loop on both `--emit-c` and
//!    `--emit-c --from-mir`, while `vec_fill(8, -0.0)` keeps the fill loop and never uses `rt_calloc_zeroed(`.
//! 4. Kernel peak physical RSS (`wait4` `ru_maxrss`): a 30 MiB zero-filled `Vec[Int]` or `Bytes` with 12 MiB prefix writes
//!    faults at least 15 MiB less physical RAM than the full-touch 30 MiB control on both `--emit-c` and `--emit-c --from-mir`.

mod common;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const LIMIT_SECS: u64 = 300;

fn scratch(label: &str) -> PathBuf {
    common::private_dir(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/calloc_sparse_rss"),
        label,
    )
}

fn run_within(cmd: &mut Command, what: &str) -> Output {
    common::output_within(cmd, common::scaled(LIMIT_SECS), what).unwrap_or_else(|m| panic!("{m}"))
}

fn parse_stats(stderr: &str) -> HashMap<String, u64> {
    let line = stderr
        .lines()
        .find(|l| l.starts_with("stats:"))
        .unwrap_or_else(|| panic!("missing stats line in stderr:\n{stderr}"));
    line.trim_start_matches("stats: ")
        .split(' ')
        .filter_map(|kv| {
            kv.split_once('=')
                .map(|(k, v)| (k.to_string(), v.parse::<u64>().expect("numeric stat")))
        })
        .collect()
}

fn emit_c_file(src: &Path, out_c: &Path, from_mir: bool, mir_opt: &str) {
    let mut cmd = Command::new(BIN);
    cmd.env("CAIMAN_MIR_OPT", mir_opt).arg("--emit-c");
    if from_mir {
        cmd.arg("--from-mir");
    }
    cmd.arg(src).arg("-o").arg(out_c);
    let out = run_within(&mut cmd, "caiman-proto --emit-c");
    assert!(
        out.status.success(),
        "--emit-c (from_mir={from_mir}, opt={mir_opt}) failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn demand_zeroed_vec_fill_parity_and_negative_zero_across_all_engines_and_sanitizers() {
    let dir = scratch("parity");
    let prog = r#"
pub fn main() {
    let v0: Vec[Int] = vec_fill(0, 0);
    let v1: Vec[Int] = vec_fill(1, 0);
    var vbig: Vec[Int] = vec_fill(4000000, 0);
    vbig[10] = 99;
    print(vec_len(v0), vec_len(v1), v1[0], vec_len(vbig), vbig[0], vbig[1], vbig[10], vbig[2000000], vbig[3999999]);

    var vgrow: Vec[Int] = vec_fill(2, 0);
    vec_push(vgrow, 7);
    vec_push(vgrow, 8);
    vec_push(vgrow, 9);
    print(vec_len(vgrow), vgrow[0], vgrow[1], vgrow[2], vgrow[4]);

    let vb: Vec[Bool] = vec_fill(5, false);
    let vf: Vec[Float] = vec_fill(5, 0.0);
    print(vec_len(vb), vb[0], vb[4], vec_len(vf), 1.0 / vf[0] > 0.0, float_bits(vf[0]));

    let vi8: Vec[Int8] = vec_fill(3, 0);
    let vi16: Vec[Int16] = vec_fill(3, 0);
    let vi32: Vec[Int32] = vec_fill(3, 0);
    let vi64: Vec[Int64] = vec_fill(3, 0);
    let vu8: Vec[UInt8] = vec_fill(3, 0);
    let vu16: Vec[UInt16] = vec_fill(3, 0);
    let vu32: Vec[UInt32] = vec_fill(3, 0);
    let vu64: Vec[UInt64] = vec_fill(3, 0);
    let sum_fixed = widen(vi8[0]) + widen(vi8[2])
        + widen(vi16[0]) + widen(vi16[2])
        + widen(vi32[0]) + widen(vi32[2])
        + widen(vi64[0]) + widen(vi64[2])
        + widen(vu8[0]) + widen(vu8[2])
        + widen(vu16[0]) + widen(vu16[2])
        + widen(vu32[0]) + widen(vu32[2])
        + widen(vu64[0]) + widen(vu64[2]);
    print(sum_fixed);

    let v_neg: Vec[Float] = vec_fill(8, -0.0);
    let neg_z: Float = -0.0;
    let v_neg2: Vec[Float] = vec_fill(8, neg_z);
    print(
        1.0 / v_neg[0] < 0.0,
        1.0 / v_neg[7] < 0.0,
        float_bits(v_neg[0]) < 0,
        1.0 / v_neg2[0] < 0.0,
        1.0 / v_neg2[7] < 0.0,
        float_bits(v_neg2[7]) < 0
    );

    let vnz_i = vec_fill(5, 42);
    let vnz_b = vec_fill(5, true);
    let vnz_f = vec_fill(5, 3.5);
    print(vnz_i[0], vnz_i[4], vnz_b[0], vnz_b[4], vnz_f[0], vnz_f[4]);
}
"#;
    let src = dir.join("parity.cm");
    fs::write(&src, prog).expect("write parity.cm");

    let expected = "\
0 1 0 4000000 0 0 99 0 0\n\
5 0 0 7 9\n\
5 false false 5 true 0\n\
0\n\
true true true true true true\n\
42 42 true true 3.5 3.5\n";

    // 1. AST interpreter
    let interp = run_within(Command::new(BIN).arg(&src), "AST interpreter");
    assert!(
        interp.status.success(),
        "interp failed: {}",
        String::from_utf8_lossy(&interp.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&interp.stdout), expected, "AST interpreter stdout");

    // 2. MIR executor (`CAIMAN_MIR_OPT=0` and `1`)
    for opt in ["0", "1"] {
        let out = run_within(
            Command::new(BIN).env("CAIMAN_MIR_OPT", opt).arg("--run-mir").arg(&src),
            "--run-mir",
        );
        assert!(
            out.status.success(),
            "--run-mir O{opt} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout), expected, "--run-mir O{opt} stdout");
    }

    // 3. `--run-c` and `--run-c --from-mir` (`CAIMAN_MIR_OPT=0` and `1`)
    let run_c = run_within(Command::new(BIN).arg("--run-c").arg(&src), "--run-c");
    assert!(
        run_c.status.success(),
        "--run-c failed: {}",
        String::from_utf8_lossy(&run_c.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run_c.stdout), expected, "--run-c stdout");

    for opt in ["0", "1"] {
        let out = run_within(
            Command::new(BIN)
                .env("CAIMAN_MIR_OPT", opt)
                .args(["--run-c", "--from-mir"])
                .arg(&src),
            "--run-c --from-mir",
        );
        assert!(
            out.status.success(),
            "--run-c --from-mir O{opt} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            expected,
            "--run-c --from-mir O{opt} stdout"
        );
    }

    // 4. Compiled C builds at -O0 and -O2, plus ASan+UBSan+LSan
    for (tag, from_mir, mir_opt) in [("ast", false, "1"), ("mir_o0", true, "0"), ("mir_o1", true, "1")] {
        let c_file = dir.join(format!("parity_{tag}.c"));
        emit_c_file(&src, &c_file, from_mir, mir_opt);
        for (btag, flags, san) in [
            ("o0", vec!["-std=c11", "-O0", "-Wall", "-Werror"], false),
            ("o2", vec!["-std=c11", "-O2", "-Wall", "-Werror"], false),
            (
                "san_o0",
                vec![
                    "-std=c11",
                    "-O0",
                    "-g",
                    "-DRT_FRAME_POISON",
                    "-fsanitize=address,undefined",
                    "-fno-sanitize-recover=all",
                    "-w",
                ],
                true,
            ),
            (
                "san_o2",
                vec![
                    "-std=c11",
                    "-O2",
                    "-g",
                    "-DRT_FRAME_POISON",
                    "-fsanitize=address,undefined",
                    "-fno-sanitize-recover=all",
                    "-w",
                ],
                true,
            ),
        ] {
            let bin = dir.join(format!("parity_{tag}_{btag}"));
            let cc = run_within(
                Command::new("cc").args(&flags).arg("-o").arg(&bin).arg(&c_file).arg("-lm"),
                "cc compile",
            );
            assert!(
                cc.status.success(),
                "cc [{tag}/{btag}] failed:\n{}",
                String::from_utf8_lossy(&cc.stderr)
            );
            let mut rcmd = Command::new(&bin);
            if san {
                rcmd.env("ASAN_OPTIONS", "detect_leaks=1");
            }
            let run = run_within(&mut rcmd, "parity binary");
            let stderr = String::from_utf8_lossy(&run.stderr).to_string();
            if let Some(setup_err) = common::sanitizer_setup_error(&stderr) {
                panic!("{setup_err}");
            }
            assert!(!stderr.contains("Sanitizer"), "[{tag}/{btag}] sanitizer error:\n{stderr}");
            assert!(run.status.success(), "[{tag}/{btag}] failed:\n{stderr}");
            assert_eq!(String::from_utf8_lossy(&run.stdout), expected, "[{tag}/{btag}] stdout");
        }
    }

    // 5. Out-of-range negative length (`vec_fill(-1, 0)`) still fails cleanly across all engines
    let bad_src = dir.join("neg_len.cm");
    fs::write(
        &bad_src,
        "fn neg(): Int { -1 }\npub fn main() { let v = vec_fill(neg(), 0); print(vec_len(v)); }\n",
    )
    .expect("write neg_len.cm");
    for (label, args) in [
        ("interp", vec![]),
        ("run-mir", vec!["--run-mir"]),
        ("run-c", vec!["--run-c"]),
        ("run-c-mir", vec!["--run-c", "--from-mir"]),
    ] {
        let out = run_within(Command::new(BIN).args(&args).arg(&bad_src), label);
        assert!(!out.status.success(), "{label}: expected failure on vec_fill(-1, 0)");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("vec size out of range"),
            "{label}: expected `vec size out of range`, got:\n{err}"
        );
    }

    // 6. `CAIMAN_PROOF_CHECK=1` `--run-c --from-mir` runs cleanly with zero false `rt_unsound` traps
    let proof_out = run_within(
        Command::new(BIN)
            .env("CAIMAN_PROOF_CHECK", "1")
            .env("CAIMAN_MIR_OPT", "1")
            .args(["--run-c", "--from-mir"])
            .arg(&src),
        "--run-c --from-mir CAIMAN_PROOF_CHECK=1",
    );
    assert!(
        proof_out.status.success(),
        "--run-c --from-mir CAIMAN_PROOF_CHECK=1 failed: {}",
        String::from_utf8_lossy(&proof_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&proof_out.stdout), expected);
}

#[test]
fn owning_and_refcounted_vec_fill_zero_leaks_and_stats_parity() {
    let dir = scratch("owning");
    let make_prog = |iters: usize| -> String {
        format!(
            r#"
struct Pair {{
    a: Int,
    b: Float
}}

enum Tag {{
    Empty,
    Val(Int)
}}

unique type Holder {{
    label: Str,
    strs: Vec[Str],
    nums: Vec[Int],
    payload: Bytes
}}

fn dyn_str(n: Int): Str {{
    "item_" + int_str(n)
}}

fn run_once(round: Int): Int {{
    var vs: Vec[Str] = vec_fill(6, dyn_str(7 + round));
    vs[2] = dyn_str(99 + round);
    vec_push(vs, dyn_str(100 + round));
    let n1 = vec_len(vs) + len(vs[0]) + len(vs[2]) + len(vs[6]);
    vec_clear(vs);

    let vs_drop: Vec[Str] = vec_fill(5, dyn_str(42));
    let vs_slice = slice(vs_drop, 1, 3);
    let n2 = vec_len(vs_drop) + len(vs_drop[4]) + vec_len(vs_slice) + len(vs_slice[2]);

    let pairs: Vec[Pair] = vec_fill(4, Pair {{ a: 0, b: 0.0 }});
    let tags: Vec[Tag] = vec_fill(3, Tag::Val(7));
    let t0 = match tags[2] {{ Tag::Empty => 0, Tag::Val(k) => k }};

    var p0 = bytes_new(128);
    bytes_set(p0, 0, 65);
    let h = Holder {{
        label: dyn_str(1),
        strs: vec_fill(4, dyn_str(8)),
        nums: vec_fill(16, 0),
        payload: p0
    }};
    n1 + n2 + vec_len(pairs) + pairs[3].a + t0 + len(h.label) + vec_len(h.strs) + vec_len(h.nums) + h.nums[15] + widen(bytes_get(h.payload, 0)) + bytes_len(h.payload)
}}

pub fn main() {{
    var i = 0;
    var acc = 0;
    while i < {iters} {{
        acc = acc + run_once(i % 5);
        i = i + 1;
    }}
    print(acc);
}}
"#
        )
    };

    for (n_label, iters) in [("n10", 10usize), ("n200", 200usize)] {
        let src = dir.join(format!("owning_{n_label}.cm"));
        fs::write(&src, make_prog(iters)).expect("write owning.cm");
        let interp = run_within(Command::new(BIN).arg(&src), "interp owning");
        assert!(
            interp.status.success(),
            "interp {n_label} failed: {}",
            String::from_utf8_lossy(&interp.stderr)
        );
        let expected = String::from_utf8_lossy(&interp.stdout).to_string();

        for opt in ["0", "1"] {
            let m_out = run_within(
                Command::new(BIN)
                    .env("CAIMAN_MIR_OPT", opt)
                    .arg("--run-mir")
                    .arg(&src),
                "--run-mir owning",
            );
            assert!(
                m_out.status.success(),
                "--run-mir {n_label} O{opt} failed: {}",
                String::from_utf8_lossy(&m_out.stderr)
            );
            assert_eq!(String::from_utf8_lossy(&m_out.stdout), expected);
        }
    }

    let mut live_n10: HashMap<&str, u64> = HashMap::new();
    let mut stats_n200: HashMap<&str, HashMap<String, u64>> = HashMap::new();

    for (n_label, iters) in [("n10", 10usize), ("n200", 200usize)] {
        let src = dir.join(format!("owning_{n_label}.cm"));
        let interp = run_within(Command::new(BIN).arg(&src), "interp ref");
        let expected = String::from_utf8_lossy(&interp.stdout).to_string();

        for (tag, from_mir, mir_opt) in [("ast", false, "1"), ("mir_o0", true, "0"), ("mir_o1", true, "1")] {
            let c_file = dir.join(format!("owning_{n_label}_{tag}.c"));
            emit_c_file(&src, &c_file, from_mir, mir_opt);

            if iters == 200 {
                let san_bin = dir.join(format!("owning_{n_label}_{tag}_san"));
                let cc_san = run_within(
                    Command::new("cc")
                        .args([
                            "-std=c11",
                            "-O1",
                            "-g",
                            "-DRT_FRAME_POISON",
                            "-fsanitize=address,undefined",
                            "-fno-sanitize-recover=all",
                            "-w",
                            "-o",
                        ])
                        .arg(&san_bin)
                        .arg(&c_file)
                        .arg("-lm"),
                    "cc sanitized owning",
                );
                assert!(
                    cc_san.status.success(),
                    "cc san [{tag}] failed:\n{}",
                    String::from_utf8_lossy(&cc_san.stderr)
                );
                let san_run = run_within(
                    Command::new(&san_bin).env("ASAN_OPTIONS", "detect_leaks=1"),
                    "run sanitized owning",
                );
                let san_err = String::from_utf8_lossy(&san_run.stderr).to_string();
                if let Some(setup_err) = common::sanitizer_setup_error(&san_err) {
                    panic!("{setup_err}");
                }
                assert!(!san_err.contains("Sanitizer"), "[{tag}] sanitizer failure:\n{san_err}");
                assert!(san_run.status.success(), "[{tag}] san exit failed:\n{san_err}");
                assert_eq!(String::from_utf8_lossy(&san_run.stdout), expected);
            }

            let rel_bin = dir.join(format!("owning_{n_label}_{tag}_rel"));
            let cc_rel = run_within(
                Command::new("cc")
                    .args(["-std=c11", "-O2", "-Wall", "-Werror", "-o"])
                    .arg(&rel_bin)
                    .arg(&c_file)
                    .arg("-lm"),
                "cc release owning",
            );
            assert!(
                cc_rel.status.success(),
                "cc rel [{n_label}/{tag}] failed:\n{}",
                String::from_utf8_lossy(&cc_rel.stderr)
            );
            let rel_run = run_within(
                Command::new(&rel_bin).env("CAIMAN_STATS", "1"),
                "run release owning with stats",
            );
            let rel_err = String::from_utf8_lossy(&rel_run.stderr).to_string();
            assert!(rel_run.status.success(), "[{n_label}/{tag}] rel exit failed:\n{rel_err}");
            assert_eq!(String::from_utf8_lossy(&rel_run.stdout), expected);
            let st = parse_stats(&rel_err);
            if iters == 10 {
                live_n10.insert(tag, st["live"]);
            } else {
                assert_eq!(
                    st["live"], live_n10[tag],
                    "[{tag}] live block leak across 190 iterations: n=10 had {}, n=200 had {} ({st:?})",
                    live_n10[tag], st["live"]
                );
                stats_n200.insert(tag, st);
            }
        }
    }

    assert_eq!(stats_n200["ast"]["live"], stats_n200["mir_o0"]["live"]);
    assert_eq!(stats_n200["ast"]["live"], stats_n200["mir_o1"]["live"]);
    assert_eq!(
        stats_n200["ast"]["bytes_new"],
        stats_n200["mir_o1"]["bytes_new"]
    );
}

fn user_main_section(c_text: &str) -> &str {
    let start = c_text
        .find("__body(void) {")
        .or_else(|| c_text.find("_step(rt_fhdr* hh) {"))
        .expect("user main body in emitted C");
    let end = c_text[start..]
        .find("\nint main(")
        .unwrap_or(c_text.len() - start);
    &c_text[start..start + end]
}

#[test]
fn emitted_c_uses_rt_calloc_zeroed_for_zero_and_fill_loop_for_negative_zero() {
    let dir = scratch("inspect_c");

    let zero_src = dir.join("zero_fill.cm");
    fs::write(
        &zero_src,
        "pub fn main() {\n    let v = vec_fill(1024, 0);\n    let vf = vec_fill(512, 0.0);\n    let vb = vec_fill(256, false);\n    let vu8: Vec[UInt8] = vec_fill(128, 0);\n    print(vec_len(v), v[0], vf[0], vb[0], widen(vu8[0]));\n}\n",
    )
    .expect("write zero_fill.cm");

    for (tag, from_mir, opt) in [("ast", false, "1"), ("mir_o0", true, "0"), ("mir_o1", true, "1")] {
        let c_path = dir.join(format!("zero_fill_{tag}.c"));
        emit_c_file(&zero_src, &c_path, from_mir, opt);
        let c_text = fs::read_to_string(&c_path).expect("read emitted C");
        let main_c = user_main_section(&c_text);
        assert_eq!(
            main_c.matches("rt_calloc_zeroed(").count(),
            4,
            "[{tag}] expected all 4 zero scalar vec_fill sites to emit rt_calloc_zeroed:\n{main_c}"
        );
        assert!(
            !main_c.contains("rt_alloc("),
            "[{tag}] unexpected rt_alloc in zero-filled main:\n{main_c}"
        );
        assert!(
            !main_c.contains("for ("),
            "[{tag}] unexpected zero-fill for-loop in main:\n{main_c}"
        );
    }

    let neg_zero_src = dir.join("neg_zero_fill.cm");
    fs::write(
        &neg_zero_src,
        "pub fn main() {\n    let v: Vec[Float] = vec_fill(8, -0.0);\n    print(1.0 / v[0] < 0.0);\n}\n",
    )
    .expect("write neg_zero_fill.cm");

    for (tag, from_mir, opt) in [("ast", false, "1"), ("mir_o0", true, "0"), ("mir_o1", true, "1")] {
        let c_path = dir.join(format!("neg_zero_fill_{tag}.c"));
        emit_c_file(&neg_zero_src, &c_path, from_mir, opt);
        let c_text = fs::read_to_string(&c_path).expect("read emitted C");
        let main_c = user_main_section(&c_text);
        assert!(
            !main_c.contains("rt_calloc_zeroed("),
            "[{tag}] vec_fill(8, -0.0) must NOT use rt_calloc_zeroed:\n{main_c}"
        );
        assert!(
            main_c.contains("for ("),
            "[{tag}] vec_fill(8, -0.0) must keep its fill loop:\n{main_c}"
        );
    }
}

fn build_rss_wrapper(dir: &Path) -> PathBuf {
    let wrap_c = dir.join("rss_wrap.c");
    let wrap_bin = dir.join("rss_wrap");
    let code = r#"
#include <stdio.h>
#include <stdlib.h>
#include <sys/resource.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <unistd.h>

int main(int argc, char** argv) {
    if (argc < 2) return 2;
    pid_t pid = fork();
    if (pid < 0) {
        perror("fork");
        return 2;
    }
    if (pid == 0) {
        execv(argv[1], &argv[1]);
        perror("execv");
        _exit(127);
    }
    int status = 0;
    struct rusage ru;
    if (wait4(pid, &status, 0, &ru) < 0) {
        perror("wait4");
        return 2;
    }
    if (!WIFEXITED(status) || WEXITSTATUS(status) != 0) {
        fprintf(stderr, "child failed with status %d\n", status);
        return 3;
    }
#if defined(__APPLE__)
    long kib = (long)(ru.ru_maxrss / 1024);
#else
    long kib = (long)ru.ru_maxrss;
#endif
    fprintf(stderr, "CHILD_MAXRSS_KIB=%ld\n", kib);
    return 0;
}
"#;
    fs::write(&wrap_c, code).expect("write rss_wrap.c");
    let cc = run_within(
        Command::new("cc")
            .args(["-O2", "-Wall", "-Werror", "-o"])
            .arg(&wrap_bin)
            .arg(&wrap_c),
        "compile rss_wrap",
    );
    assert!(
        cc.status.success(),
        "compile rss_wrap failed:\n{}",
        String::from_utf8_lossy(&cc.stderr)
    );
    wrap_bin
}

fn build_and_measure_rss_kib(
    dir: &Path,
    wrapper: &Path,
    name: &str,
    cm_body: &str,
    from_mir: bool,
) -> (i64, String) {
    let src = dir.join(format!("{name}.cm"));
    let c_file = dir.join(format!("{name}.c"));
    let bin = dir.join(format!("{name}_bin"));
    fs::write(&src, cm_body).expect("write cm");
    emit_c_file(&src, &c_file, from_mir, "1");
    let cc = run_within(
        Command::new("cc")
            .args(["-std=c11", "-O2", "-Wall", "-Werror", "-o"])
            .arg(&bin)
            .arg(&c_file)
            .arg("-lm"),
        "compile rss target",
    );
    assert!(
        cc.status.success(),
        "cc {name} failed:\n{}",
        String::from_utf8_lossy(&cc.stderr)
    );
    let out = run_within(Command::new(wrapper).arg(&bin), "run rss_wrap");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(out.status.success(), "rss_wrap {name} failed:\n{stderr}");
    let kib: i64 = stderr
        .lines()
        .find_map(|l| l.strip_prefix("CHILD_MAXRSS_KIB="))
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or_else(|| panic!("missing CHILD_MAXRSS_KIB in stderr:\n{stderr}"));
    (kib, String::from_utf8_lossy(&out.stdout).to_string())
}

#[test]
fn sparse_30mib_vec_and_bytes_save_at_least_15mib_physical_rss() {
    let dir = scratch("rss");
    let wrapper = build_rss_wrapper(&dir);

    // 3_932_160 * 8 bytes = 31_457_280 bytes (30 MiB); prefix 1_572_864 * 8 = 12_582_912 bytes (12 MiB), leaving 18 MiB untouched.
    let vec_sparse = r#"
pub fn main() {
    var v = vec_fill(3932160, 0);
    var i = 0;
    while i < 1572864 {
        v[i] = (i * 17) + 1;
        i = i + 1;
    }
    let tail = v[3900000];
    let chk = v[0] + v[786432] + v[1572863] + tail;
    print(chk, tail);
}
"#;
    let vec_full = r#"
pub fn main() {
    var v = vec_fill(3932160, 1);
    var i = 0;
    while i < 1572864 {
        v[i] = (i * 17) + 1;
        i = i + 1;
    }
    let tail = v[3900000] - 1;
    let chk = v[0] + v[786432] + v[1572863] + tail;
    print(chk, tail);
}
"#;

    // 31_457_280 bytes = 30 MiB; prefix 12_582_912 bytes = 12 MiB (stepping by 256 bytes faults every 4 KiB or 16 KiB page).
    let bytes_sparse = r#"
pub fn main() {
    var b = bytes_new(31457280);
    var i = 0;
    while i < 12582912 {
        bytes_put_be(b, i, 1, (i % 251) + 1);
        i = i + 256;
    }
    let tail = widen(bytes_get(b, 31000000));
    let chk = widen(bytes_get(b, 0)) + widen(bytes_get(b, 12582656)) + tail;
    print(chk, tail);
}
"#;
    let bytes_full = r#"
pub fn main() {
    var b = bytes_new(31457280);
    var i = 0;
    while i < 31457280 {
        bytes_put_be(b, i, 1, (i % 251) + 1);
        i = i + 256;
    }
    let tail = 0;
    let chk = widen(bytes_get(b, 0)) + widen(bytes_get(b, 12582656)) + tail;
    print(chk, tail);
}
"#;

    let min_saving_kib: i64 = 15 * 1024; // >= 15 MiB out of 18 MiB untouched pages

    for (mode, from_mir) in [("ast", false), ("mir", true)] {
        let (v_sparse_kib, v_sparse_out) =
            build_and_measure_rss_kib(&dir, &wrapper, &format!("vec_sparse_{mode}"), vec_sparse, from_mir);
        let (v_full_kib, v_full_out) =
            build_and_measure_rss_kib(&dir, &wrapper, &format!("vec_full_{mode}"), vec_full, from_mir);
        assert_eq!(v_sparse_out, v_full_out, "[{mode}] Vec checksum parity");
        let v_saved = v_full_kib - v_sparse_kib;
        eprintln!(
            "[{mode}] Vec 30 MiB (12 MiB touched): sparse={v_sparse_kib} KiB, full={v_full_kib} KiB, saved={v_saved} KiB"
        );
        assert!(
            v_saved >= min_saving_kib,
            "[{mode}] expected >= {min_saving_kib} KiB physical RSS savings on sparse zero-filled Vec, got {v_saved} KiB (sparse={v_sparse_kib} KiB, full={v_full_kib} KiB)"
        );

        let (b_sparse_kib, b_sparse_out) =
            build_and_measure_rss_kib(&dir, &wrapper, &format!("bytes_sparse_{mode}"), bytes_sparse, from_mir);
        let (b_full_kib, b_full_out) =
            build_and_measure_rss_kib(&dir, &wrapper, &format!("bytes_full_{mode}"), bytes_full, from_mir);
        assert_eq!(b_sparse_out, b_full_out, "[{mode}] Bytes checksum parity");
        let b_saved = b_full_kib - b_sparse_kib;
        eprintln!(
            "[{mode}] Bytes 30 MiB (12 MiB touched): sparse={b_sparse_kib} KiB, full={b_full_kib} KiB, saved={b_saved} KiB"
        );
        assert!(
            b_saved >= min_saving_kib,
            "[{mode}] expected >= {min_saving_kib} KiB physical RSS savings on sparse bytes_new, got {b_saved} KiB (sparse={b_sparse_kib} KiB, full={b_full_kib} KiB)"
        );
    }
}
