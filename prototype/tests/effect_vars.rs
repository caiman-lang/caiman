use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const REPORTS: [&str; 4] = [
    "ERROR: AddressSanitizer",
    "ERROR: LeakSanitizer",
    "runtime error:",
    "SUMMARY: UndefinedBehaviorSanitizer",
];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn scratch(tag: &str) -> PathBuf {
    let dir = repo_root().join("scratch/effect_vars").join(tag);
    fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn run_check(dir: &Path, name: &str, src: &str) -> std::process::Output {
    let p = dir.join(format!("{name}.cm"));
    fs::write(&p, src).expect("write test source");
    Command::new(BIN)
        .arg(&p)
        .output()
        .expect("run caiman-proto")
}

fn assert_parity(dir: &Path, name: &str, src: &str, expected_stdout: &str) {
    let p = dir.join(format!("{name}.cm"));
    fs::write(&p, src).expect("write test source");

    let interp = Command::new(BIN)
        .arg(&p)
        .output()
        .expect("run interpreter");
    assert!(
        interp.status.success(),
        "{name} interp failed:\n{}",
        String::from_utf8_lossy(&interp.stderr)
    );
    let interp_out = String::from_utf8_lossy(&interp.stdout).to_string();
    assert_eq!(interp_out, expected_stdout, "{name} interp stdout mismatch");

    let mir = Command::new(BIN)
        .args(["--run-mir"])
        .arg(&p)
        .output()
        .expect("run --run-mir");
    assert!(
        mir.status.success(),
        "{name} --run-mir failed:\n{}",
        String::from_utf8_lossy(&mir.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&mir.stdout),
        interp_out,
        "{name} --run-mir parity mismatch"
    );

    let c_mir = Command::new(BIN)
        .args(["--run-c", "--from-mir"])
        .arg(&p)
        .output()
        .expect("run --run-c --from-mir");
    assert!(
        c_mir.status.success(),
        "{name} --run-c --from-mir failed:\n{}",
        String::from_utf8_lossy(&c_mir.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&c_mir.stdout),
        interp_out,
        "{name} --run-c --from-mir parity mismatch"
    );
}

#[test]
fn fn_type_syntax_and_mode_normalization() {
    let dir = scratch("fn_types");
    let src = r#"// modes: new
fn inc(x: Int): Int { x + 1 }
fn byte_count(b: Bytes): Int { bytes_len(b) }
fn bump(x: var Int): Unit { x = x + 5; }
fn ok_check(): Bool { true }

fn apply_int(x: Int, f: fn(Int): Int): Int { f(x) }
fn apply_bytes(b: Bytes, f: fn(Bytes): Int): Int { f(b) }
fn apply_var(x: var Int, f: fn(var Int): Unit): Unit { f(x); }
fn apply_unit(f: fn(): Bool): Bool { f() }

pub fn main() {
    let buf = bytes_new(6);
    var counter = 10;
    apply_var(counter, bump);
    print(apply_int(4, inc));
    print(apply_bytes(buf, byte_count));
    print(counter);
    print(apply_unit(ok_check));
}
"#;
    assert_parity(&dir, "fn_types", src, "5\n6\n15\ntrue\n");
}

#[test]
fn effect_var_substitution_and_mono_stats_sharing() {
    let dir = scratch("eff_sub");
    let src = r#"fn pure_add(x: Int): Int { x + 10 }
fn read_clk(x: Int): Int with Clock {
    let _ = monotonic_ms();
    x + 20
}

fn apply[A, B, E](x: A, f: fn(A): B with E): B with E {
    f(x)
}

fn eff_only[E](x: Int, f: fn(Int): Int with E): Int with E {
    f(x)
}

pub fn main() with Clock {
    print(apply(1, pure_add));
    print(apply(2, pure_add));
    print(eff_only(3, pure_add));
    print(apply(4, read_clk));
}
"#;
    assert_parity(&dir, "eff_sub_pure", src, "11\n12\n13\n24\n");

    let p = dir.join("eff_sub_pure.cm");
    let stats_out = Command::new(BIN)
        .args(["--emit-mono-stats"])
        .arg(&p)
        .output()
        .expect("run --emit-mono-stats");
    assert!(
        stats_out.status.success(),
        "--emit-mono-stats failed:\n{}",
        String::from_utf8_lossy(&stats_out.stderr)
    );
    let stats = String::from_utf8_lossy(&stats_out.stdout);
    assert!(
        stats.contains("apply: 2 instance(s)"),
        "expected 2 shared instances (pure_add shared + read_clk):\n{stats}"
    );
    assert!(
        stats.contains("eff_only: 1 instance(s)"),
        "expected 1 instance for eff_only:\n{stats}"
    );

    // Caller lacks `Net` when passing a `Net` callback through `with E`: must fail E0301.
    let bad_src = r#"fn net_cb(x: Int): Int with Net {
    discard net_call("https://example.com");
    x
}
fn apply[A, B, E](x: A, f: fn(A): B with E): B with E { f(x) }
pub fn main() {
    print(apply(1, net_cb));
}
"#;
    let bad = run_check(&dir, "eff_sub_bad", bad_src);
    assert!(!bad.status.success(), "expected E0301");
    let stderr = String::from_utf8_lossy(&bad.stderr);
    assert!(stderr.contains("E0301"), "expected E0301, got:\n{stderr}");

    // Pure parameter rejects an effectful callback with E0301.
    let pure_mismatch = r#"fn net_cb(x: Int): Int with Net {
    discard net_call("https://example.com");
    x
}
fn apply_pure(x: Int, f: fn(Int): Int): Int { f(x) }
pub fn main() with Net {
    print(apply_pure(1, net_cb));
}
"#;
    let bad2 = run_check(&dir, "eff_pure_mismatch", pure_mismatch);
    assert!(!bad2.status.success(), "expected E0301");
    let stderr2 = String::from_utf8_lossy(&bad2.stderr);
    assert!(stderr2.contains("E0301"), "expected E0301, got:\n{stderr2}");
}

#[test]
fn effect_var_validation_e0303_and_escaping_fn_types() {
    let dir = scratch("e0303");

    let unknown_eff = r#"fn f(g: fn(Int): Int with Frobnicate): Int { g(1) }
pub fn main() {}
"#;
    let out = run_check(&dir, "unknown_eff", unknown_eff);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("E0303"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let bounded_eff = r#"trait Tag { fn tag(self): Int; }
fn f[E: Tag](g: fn(Int): Int with E): Int with E { g(1) }
pub fn main() {}
"#;
    let out = run_check(&dir, "bounded_eff", bounded_eff);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("E0303"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let eff_as_val = r#"fn f[E](x: E, g: fn(Int): Int with E): Int with E { g(1) }
pub fn main() {}
"#;
    let out = run_check(&dir, "eff_as_val", eff_as_val);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("E0303"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let trait_eff = r#"trait Bad {
    fn mix(self, g: fn(Int): Int with E): Int;
}
pub fn main() {}
"#;
    let out = run_check(&dir, "trait_eff", trait_eff);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("E0303"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let stored_in_struct = r#"struct Holder { cb: fn(Int): Int }
pub fn main() {
    let h = Holder { cb: x => x + 1 };
    let cb = h.cb;
    print(cb(41));
}
"#;
    let out = run_check(&dir, "stored_struct", stored_in_struct);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "42\n");

    let returned_fn = r#"fn mk(k: Int): fn(Int): Int { x => x + k }
pub fn main() {
    let f = mk(5);
    print(f(9));
}
"#;
    let out = run_check(&dir, "returned_fn", returned_fn);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "14\n");
}

#[test]
fn idempotent_rejects_fn_param_call_e0408() {
    let dir = scratch("e0408");
    let src = r#"fn add1(x: Int): Int { x + 1 }
idempotent fn bad(x: Int, f: fn(Int): Int): Int { f(x) }
pub fn main() {
    print(bad(1, add1));
}
"#;
    let out = run_check(&dir, "e0408", src);
    assert!(!out.status.success(), "expected E0408");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("E0408"), "expected E0408, got:\n{stderr}");
}

#[test]
fn zero_c_function_pointers_and_asan_lsan_clean() {
    let dir = scratch("c_zero_fnptr");
    let src = r#"// modes: new
fn step(x: Int): Int { x * 2 + 1 }
fn mutate(x: var Int): Unit { x = x + 3; }

fn apply[A, B, E](own x: A, f: fn(own A): B with E): B with E { f(x) }
fn run_mut(x: var Int, f: fn(var Int): Unit): Unit { f(x); }

pub fn main() {
    var acc = 1;
    var i = 0;
    while i < 10 {
        run_mut(acc, mutate);
        acc = apply(acc, step);
        i = i + 1;
    }
    print(acc);
}
"#;
    let p = dir.join("c_zero_fnptr.cm");
    let c = dir.join("c_zero_fnptr.c");
    fs::write(&p, src).expect("write source");

    let interp = Command::new(BIN).arg(&p).output().expect("run interp");
    assert!(interp.status.success(), "{}", String::from_utf8_lossy(&interp.stderr));

    let emit = Command::new(BIN)
        .args(["--emit-c"])
        .arg(&p)
        .arg("-o")
        .arg(&c)
        .output()
        .expect("emit-c");
    assert!(emit.status.success(), "{}", String::from_utf8_lossy(&emit.stderr));

    let c_src = fs::read_to_string(&c).expect("read generated C");
    let generated_section = c_src.split("#line 1 \"caiman_generated.c\"").nth(1).unwrap_or(&c_src);
    let user_fn_ptrs: Vec<&str> = generated_section
        .lines()
        .filter(|l| l.contains("(*") && l.contains(")("))
        .collect();
    assert!(
        user_fn_ptrs.is_empty(),
        "generated C must contain 0 C function pointers in lowered code: {user_fn_ptrs:?}"
    );

    let macos_cc = repo_root().join("tools/macos/bin/cc");
    let cc_bin = if cfg!(target_os = "macos") && macos_cc.exists() {
        macos_cc
    } else {
        PathBuf::from("gcc")
    };
    let bin = dir.join("c_zero_fnptr_bin");
    let cc = Command::new(&cc_bin)
        .args([
            "-O2",
            "-g",
            "-fsanitize=address,undefined",
            "-fno-sanitize-recover=all",
            "-o",
        ])
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("compile C with sanitizers");
    assert!(cc.status.success(), "cc failed: {}", String::from_utf8_lossy(&cc.stderr));

    let out = Command::new(&bin)
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .output()
        .expect("run sanitized binary");
    let stderr = String::from_utf8_lossy(&out.stderr);
    for pat in REPORTS {
        assert!(!stderr.contains(pat), "sanitizer failure {pat}:\n{stderr}");
    }
    assert!(out.status.success(), "binary failed:\n{stderr}");
    assert_eq!(out.stdout, interp.stdout);
}

fn gen_non_closure_chain(n: usize) -> String {
    let mut s = String::from("fn f0(x: Int): Int { x + 1 }\n");
    for i in 1..n {
        s.push_str(&format!("fn f{i}(x: Int): Int {{ f{}(x) + 1 }}\n", i - 1));
    }
    s.push_str(&format!("pub fn main() {{ print(f{}(0)); }}\n", n - 1));
    s
}

fn gen_effect_chain(n: usize) -> String {
    let mut s = String::from(
        "fn apply[A, B, E](x: A, f: fn(A): B with E): B with E { f(x) }\n\
         fn c0(x: Int): Int with Clock { let _ = monotonic_ms(); x + 1 }\n",
    );
    for i in 1..n {
        s.push_str(&format!(
            "fn c{i}(x: Int): Int {{ apply(x, c{}) }}\n",
            i - 1
        ));
    }
    s.push_str(&format!(
        "pub fn main() with Clock {{ print(c{}(0)); }}\n",
        n - 1
    ));
    s
}

fn gen_distinct_closures(k: usize) -> String {
    let mut s = String::from(
        "fn apply(x: Int, f: fn(Int): Int): Int { f(x) }\n\
         pub fn main() {\n\
           var acc = 0;\n",
    );
    for i in 0..k {
        s.push_str(&format!(
            "  let k{i} = {i};\n  acc = acc + apply(1, x => x + k{i});\n"
        ));
    }
    s.push_str("  print(acc);\n}\n");
    s
}

fn time_emit_mono_stats(dir: &Path, name: &str, src: &str) -> (std::time::Duration, String) {
    let p = dir.join(format!("{name}.cm"));
    fs::write(&p, src).expect("write benchmark source");
    let t0 = std::time::Instant::now();
    let out = Command::new(BIN)
        .args(["--emit-mono-stats"])
        .arg(&p)
        .output()
        .expect("run --emit-mono-stats");
    let dt = t0.elapsed();
    assert!(
        out.status.success(),
        "{name} failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    (dt, String::from_utf8_lossy(&out.stdout).to_string())
}

#[test]
fn rn1_to_rn4_effect_and_closure_scaling() {
    let dir = scratch("rn_scaling");

    // RN-1: non-closure programs trigger zero HOF/closure specialization.
    let (_t_non, stats_non) = time_emit_mono_stats(&dir, "rn1_non_closure", &gen_non_closure_chain(500));
    assert!(
        stats_non.contains("total: 0") || !stats_non.contains("instance(s)"),
        "non-closure code must incur zero mono/closure instances:\n{stats_non}"
    );

    // RN-2: N=2000 effect-variable call-graph chain scales linearly vs N=500.
    let (t_n500, _) = time_emit_mono_stats(&dir, "rn2_n500", &gen_effect_chain(500));
    let (t_n2000, _) = time_emit_mono_stats(&dir, "rn2_n2000", &gen_effect_chain(2000));
    let ratio_n = t_n2000.as_secs_f64() / t_n500.as_secs_f64().max(0.001);
    assert!(
        ratio_n <= 8.0,
        "RN-2 N=2000 vs N=500 scaling must stay linear (got {ratio_n:.2}x: {t_n500:?} -> {t_n2000:?})"
    );

    // RN-3 / RN-4: K=800 distinct closures/HOF instantiations scale linearly vs K=200.
    let (t_k200, _) = time_emit_mono_stats(&dir, "rn3_k200", &gen_distinct_closures(200));
    let (t_k800, stats_k800) = time_emit_mono_stats(&dir, "rn3_k800", &gen_distinct_closures(800));
    assert!(
        stats_k800.contains("apply: 800 instance(s)"),
        "expected 800 distinct closure instances:\n{stats_k800}"
    );
    let ratio_k = t_k800.as_secs_f64() / t_k200.as_secs_f64().max(0.001);
    assert!(
        ratio_k <= 8.0,
        "RN-3/RN-4 K=800 vs K=200 scaling must stay linear (got {ratio_k:.2}x: {t_k200:?} -> {t_k800:?})"
    );
}
