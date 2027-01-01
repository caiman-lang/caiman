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
    let dir = repo_root().join("scratch/closures_core").join(tag);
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

    let interp = Command::new(BIN).arg(&p).output().expect("run interpreter");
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
fn scala_form_lambdas_captures_and_parity() {
    let dir = scratch("scala_lambdas");
    let src = r#"// modes: new
struct Pair { n: Int }
fn mk(): Pair { Pair { n: 7 } }

fn apply[A, B, E](own x: A, f: fn(own A): B with E): B with E { f(x) }
fn apply2(a: Int, b: Int, f: fn(Int, Int): Int): Int { f(a, b) }
fn call0(f: fn(): Int): Int { f() }
fn call_bytes(b: Bytes, f: fn(Bytes): Int): Int { f(b) }
fn wrap(x: Int, f: fn(Int): Int): Int { apply(x, f) }

pub fn main() {
    let k = 10;
    let buf = bytes_new(5);
    var total = 0;

    // 0-param, 1-param unparenthesized, 2-param, typed block, copy capture
    print(call0(() => 40 + 2));
    print(apply(5, x => x + k));
    print(apply2(3, 4, (a, b) => a * 10 + b));
    print(apply(3, (x: Int) => {
        let t = x + 1;
        t * 2
    }));

    // Borrow capture of Bytes
    print(call_bytes(buf, b => bytes_len(b) + k));

    // Var capture mutated inside closure
    let _ = apply(4, x => {
        total = total + x;
        total
    });
    let _ = apply(6, x => {
        total = total + x;
        total
    });
    print(total);

    // Chained HOF forwarding + temp hoisting case (later arg has temporary base)
    print(wrap(8, x => x + 1));
    print(apply2(apply(1, x => x + k), mk().n, (a, b) => a + b));
}
"#;
    assert_parity(
        &dir,
        "scala_lambdas",
        src,
        "42\n15\n34\n8\n15\n10\n9\n18\n",
    );
}

#[test]
fn lambda_control_flow_rules() {
    let dir = scratch("control_flow");

    let ret_in_lam = r#"fn apply(x: Int, f: fn(Int): Int): Int { f(x) }
pub fn main() {
    print(apply(1, x => { return x + 1; }));
}
"#;
    let out = run_check(&dir, "ret_in_lam", ret_in_lam);
    assert!(!out.status.success(), "return in lambda must be rejected");

    let break_in_lam = r#"fn apply(x: Int, f: fn(Int): Int): Int { f(x) }
pub fn main() {
    var i = 0;
    while i < 2 {
        let _ = apply(1, x => { break; });
        i = i + 1;
    }
}
"#;
    let out = run_check(&dir, "break_in_lam", break_in_lam);
    assert!(!out.status.success(), "break outside inner loop in lambda must be rejected");

    let nested_loop_ok = r#"fn apply(x: Int, f: fn(Int): Int): Int { f(x) }
pub fn main() {
    let res = apply(5, n => {
        var i = 0;
        var sum = 0;
        while i < n {
            i = i + 1;
            if i == 3 { continue; }
            if i == 5 { break; }
            sum = sum + i;
        }
        sum
    });
    print(res);
}
"#;
    assert_parity(&dir, "nested_loop_ok", nested_loop_ok, "7\n");
}

#[test]
fn capture_safety_and_root_checks() {
    let dir = scratch("safety");

    // Resource capture -> E0107
    let res_src = r#"resource type Handle closes IoError {
    id: Int,
    on_unwind(self) { discard close_h(self); }
}
fn close_h(own h: Handle): Result[IoError, Int] {
    let Handle { id } = h;
    Ok(id)
}
fn apply(x: Int, f: fn(Int): Int): Int { f(x) }
pub fn main() {
    let h = Handle { id: 1 };
    print(apply(1, x => {
        let _ = h.id;
        x
    }));
    discard close_h(h);
}
"#;
    let out = run_check(&dir, "resource_cap", res_src);
    assert!(!out.status.success(), "resource capture must fail");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("E0107"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Moving unique outer Bytes out of non-escaping closure -> E0106
    let move_src = r#"fn take_b(own b: Bytes): Int { bytes_len(b) }
fn apply(x: Int, f: fn(Int): Int): Int { f(x) }
pub fn main() {
    let buf = bytes_new(4);
    print(apply(1, x => take_b(buf) + x));
}
"#;
    let out = run_check(&dir, "move_unique_cap", move_src);
    assert!(!out.status.success(), "moving unique outer var in closure must fail");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("E0106"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Double var capture aliasing in one call -> E0118
    let dbl_var = r#"fn both(f: fn(): Int, g: fn(): Int): Int { f() + g() }
pub fn main() {
    var n = 1;
    print(both(() => { n = n + 1; n }, () => { n = n + 2; n }));
}
"#;
    let out = run_check(&dir, "double_var_cap", dbl_var);
    assert!(!out.status.success(), "double var capture must fail E0118");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("E0118"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // B-147 root_check: live borrow across HOF call mutating root -> E0118
    let borrow_across_mut = r#"fn run0(f: fn(): Unit): Unit { f(); }
pub fn main() {
    var buf = bytes_new(8);
    let view = slice(buf, 0, 4);
    run0(() => { bytes_set(buf, 0, 42); });
    print(bytes_len(view));
}
"#;
    let out = run_check(&dir, "borrow_across_mut", borrow_across_mut);
    assert!(!out.status.success(), "live borrow across var-capturing closure must fail E0118");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("E0118"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // B-147 root_check: returning borrow/slice from closure -> E0104
    let ret_slice = r#"// modes: new
fn bad_ret(b: Bytes, f: fn(Bytes): Bytes): Bytes { f(b) }
pub fn main() {
    let buf = bytes_new(8);
    let _ = bad_ret(buf, b => slice(b, 0, 4));
}
"#;
    let out = run_check(&dir, "ret_slice", ret_slice);
    assert!(!out.status.success(), "returning borrow from closure must fail");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("E0104") || stderr.contains("E0105"),
        "expected E0104/E0105, got:\n{stderr}"
    );

    // Escaping closure binding -> supported via defunctionalization (M3)
    let esc_let = r#"pub fn main() {
    let g = (x: Int) => x + 1;
    print(g(41));
}
"#;
    let out = run_check(&dir, "esc_let", esc_let);
    assert!(
        out.status.success(),
        "escaping let closure must succeed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "42\n");
}

#[test]
fn try_isolation_inside_closures() {
    let dir = scratch("try_iso");

    // Result-returning lambda uses `?` inside a non-Result outer function.
    let ok_src = r#"struct AppErr {
    code: Str,
}
impl Error for AppErr {
    code: "E1",
    retryable: false,
    personal: false,
}

fn fallible(x: Int): Result[AppErr, Int] {
    if x < 0 {
        Err(AppErr { code: "neg" })
    } else {
        Ok(x * 3)
    }
}

fn try_apply[E](x: Int, f: fn(Int): Result[AppErr, Int] with E): Result[AppErr, Int] with E {
    f(x)
}

pub fn main() {
    let a = try_apply(4, x => {
        let v = fallible(x)?;
        Ok(v + 1)
    });
    let b = try_apply(-1, x => {
        let v = fallible(x)?;
        Ok(v + 1)
    });
    match a {
        Ok(v) => print(v),
        Err(e) => print(e.code),
    }
    match b {
        Ok(v) => print(v),
        Err(e) => print(e.code),
    }
}
"#;
    assert_parity(&dir, "try_lam_ok", ok_src, "13\nneg\n");

    // `?` inside a non-Result lambda even when enclosing outer function returns Result -> E0502!
    let bad_src = r#"struct AppErr {
    code: Str,
}
impl Error for AppErr {
    code: "E1",
    retryable: false,
    personal: false,
}

fn fallible(x: Int): Result[AppErr, Int] { Ok(x) }
fn apply(x: Int, f: fn(Int): Int): Int { f(x) }

fn outer(): Result[AppErr, Int] {
    let r = apply(1, x => fallible(x)?);
    Ok(r)
}

pub fn main() {
    discard outer();
}
"#;
    let out = run_check(&dir, "try_lam_e0502", bad_src);
    assert!(!out.status.success(), "? in non-Result closure must fail E0502");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("E0502"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn closures_asan_ubsan_lsan_zero_leaks() {
    let dir = scratch("asan_lsan");
    let src = r#"// modes: new
struct MyErr {
    code: Str,
}
impl Error for MyErr {
    code: "E1",
    retryable: false,
    personal: false,
}

fn may_ok(x: Int): Result[MyErr, Int] {
    if x < 0 { Err(MyErr { code: "bad" }) } else { Ok(x + 2) }
}

fn with_buf(b: Bytes, f: fn(Bytes): Int): Int { f(b) }
fn run_mut(f: fn(): Unit): Unit { f(); }
fn try_step(x: Int, f: fn(Int): Result[MyErr, Int]): Result[MyErr, Int] { f(x) }

pub fn main() {
    var acc = 0;
    var i = 0;
    while i < 25 {
        let buf = bytes_new(16);
        let len_v = with_buf(buf, b => bytes_len(b));
        run_mut(() => { acc = acc + len_v; });
        let r = try_step(i, n => {
            let v = may_ok(n)?;
            Ok(v)
        });
        match r {
            Ok(v) => { acc = acc + v; }
            Err(_) => {}
        }
        i = i + 1;
    }
    print(acc);
}
"#;
    let p = dir.join("closures_asan.cm");
    let c = dir.join("closures_asan.c");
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

    let macos_cc = repo_root().join("tools/macos/bin/cc");
    let cc_bin = if cfg!(target_os = "macos") && macos_cc.exists() {
        macos_cc
    } else {
        PathBuf::from("gcc")
    };
    let bin = dir.join("closures_asan_bin");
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

#[test]
fn compose_returning_escaping_lambda() {
    let dir = scratch("compose");
    let src = r#"fn inc(x: Int): Int { x + 1 }
fn dbl(x: Int): Int { x * 2 }

fn compose(f: fn(Int): Int, g: fn(Int): Int): fn(Int): Int {
    x => f(g(x))
}

pub fn main() {
    let h = compose(inc, dbl);
    print(h(5));
    print(h(10));
}
"#;
    assert_parity(&dir, "compose", src, "11\n21\n");
}

#[test]
fn try_fold_different_error_type() {
    let dir = scratch("try_fold_err");
    let src = r#"enum E1 {
    BadItem,
}
impl Error for E1 {
    code: "E1",
    retryable: false,
    personal: false,
}

enum E2 {
    OuterErr,
}
impl Error for E2 {
    code: "E2",
    retryable: false,
    personal: false,
}

impl Convert[E1, E2] for E1 {
    fn convert(self): E2 { E2::OuterErr }
}

fn check_pos(x: Int): Result[E1, Int] {
    if x < 0 { Err(E1::BadItem) } else { Ok(x * 2) }
}

fn sum_doubled(xs: borrow Vec[Int]): Result[E2, Int] {
    let total = xs.iter().try_fold(0, (acc, x) => {
        let v = check_pos(x)?;
        Ok(acc + v)
    })?;
    Ok(total)
}

pub fn main() {
    let ok_v: Vec[Int] = [1, 2, 3];
    let bad_v: Vec[Int] = [1, -1, 3];
    match sum_doubled(ok_v) {
        Ok(n) => print(n),
        Err(_) => print(-1),
    }
    match sum_doubled(bad_v) {
        Ok(n) => print(n),
        Err(_) => print(-99),
    }
}
"#;
    assert_parity(&dir, "try_fold_err", src, "12\n-99\n");
}
