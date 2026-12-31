//! Lane 063 (DECISIONS 103.60): recursion of functions that cannot suspend runs on the C stack with a bounded-stack check.
//! Linear recursion 1,000,000 deep returns under the default budget; a smaller budget (CAIMAN_STACK_MB) ends the program
//! with the explicit error naming the function, exit status 1, no segfault. A recursive function that can suspend is rejected by the checker (R-RVR-1), so no state machine recurses.
//! Lane 065 (reduced by 065d): R-TCE-1 self and mutual tail calls; plain recursion is lane 063's, unchanged.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch() -> PathBuf {
    let d = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("scratch").join("recursion_depth");
    fs::create_dir_all(&d).expect("scratch dir");
    d
}

/// Emits C for `src`, compiles it with the given flags, returns the binary.
fn build(name: &str, src: &str, flags: &[&str]) -> PathBuf {
    let d = scratch();
    let cm = d.join(format!("{}.cm", name));
    fs::write(&cm, src).expect("write program");
    let c = d.join(format!("{}.c", name));
    let r = Command::new(BIN).arg("--emit-c").arg(&cm).arg("-o").arg(&c).output().expect("emit");
    assert!(r.status.success(), "emit failed: {}", String::from_utf8_lossy(&r.stderr));
    let exe = d.join(name);
    let g = Command::new("gcc").args(flags).arg("-o").arg(&exe).arg(&c).arg("-lm").output().expect("gcc");
    assert!(g.status.success(), "gcc failed: {}", String::from_utf8_lossy(&g.stderr));
    exe
}

fn linear(depth: u64) -> String {
    format!("fn sum(n: Int): Int {{ if n == 0 {{ 0 }} else {{ n + sum(n - 1) }} }}\npub fn main() {{ print(\"sum\", sum({})); }}\n", depth)
}

#[test]
fn depth_one_million_returns_under_the_default_budget() {
    let exe = build("deep_1m", &linear(1_000_000), &["-O2"]);
    let r = Command::new(&exe).output().expect("run");
    assert!(r.status.success(), "stderr: {}", String::from_utf8_lossy(&r.stderr));
    assert!(String::from_utf8_lossy(&r.stdout).contains("sum 500000500000"));
}

#[test]
fn exhausted_budget_is_an_explicit_error_naming_the_function() {
    let exe = build("deep_10m", &linear(10_000_000), &["-O2"]);
    // 8 MiB cannot hold 10 million frames: the check fires. Exit 1, the message names `sum`, no signal.
    let r = Command::new(&exe).env("CAIMAN_STACK_MB", "8").output().expect("run");
    assert_eq!(r.status.code(), Some(1), "stderr: {}", String::from_utf8_lossy(&r.stderr));
    let err = String::from_utf8_lossy(&r.stderr).to_string();
    assert!(err.contains("recursion too deep in `sum`"), "stderr: {}", err);
    // A budget big enough for 10 million frames lets it return (the interpreter returns here too).
    let r = Command::new(&exe).env("CAIMAN_STACK_MB", "2048").output().expect("run");
    assert!(r.status.success(), "stderr: {}", String::from_utf8_lossy(&r.stderr));
    assert!(String::from_utf8_lossy(&r.stdout).contains("sum 50000005000000"));
}

#[test]
fn exhausted_budget_under_asan_is_the_explicit_error_not_a_sanitizer_report() {
    let exe = build("deep_asan", &linear(10_000_000), &["-O0", "-fsanitize=address,undefined"]);
    let r = Command::new(&exe).env("CAIMAN_STACK_MB", "16").output().expect("run");
    let err = String::from_utf8_lossy(&r.stderr).to_string();
    assert_eq!(r.status.code(), Some(1), "stderr: {}", err);
    assert!(err.contains("recursion too deep in `sum`") && !err.contains("AddressSanitizer"), "stderr: {}", err);
}

// ----- Lane 065: R-TCE-1 tail calls -----

fn tail_program(depth: u64) -> String {
    format!(
        "fn sum_acc(n: Int, acc: Int): Int {{\n    if n == 0 {{ acc }} else {{ sum_acc(n - 1, acc + n) }}\n}}\n\
         fn count(b: borrow Bytes, i: Int, acc: Int): Int {{\n    if i == bytes_len(b) {{ acc }} else {{ count(b, i + 1, acc + 1) }}\n}}\n\
         impl Error for String {{ code: \"E_STR\", retryable: false, personal: false }}\n\
         fn walk(b: borrow Bytes, i: Int): Result[String, Int] {{\n    if i == bytes_len(b) {{ Ok(i) }} else {{ walk(b, i + 1) }}\n}}\n\
         pub fn main() {{\n    print(\"sum\", sum_acc({d}, 0));\n    let b = bytes_new({d});\n    print(\"count\", count(b, 0, 0));\n    match walk(b, 0) {{ Ok(v) => print(\"walk\", v), Err(e) => print(e) }}\n}}\n",
        d = depth
    )
}

/// The C text of the definition of function `name` (its header ends with `) {`), up to its closing brace at column 0.
fn c_function<'a>(c: &'a str, name: &str) -> &'a str {
    let tag = format!("__{}(", name);
    let start = c.lines().scan(0, |off, l| { let at = *off; *off += l.len() + 1; Some((at, l)) })
        .find(|(_, l)| l.contains(&tag) && l.ends_with(") {")).map(|(at, _)| at)
        .unwrap_or_else(|| panic!("no definition of `{}` in the emitted C", name));
    let rest = &c[start..];
    let end = rest.find("\n}\n").expect("the function ends");
    &rest[..end]
}

#[test]
fn tail_self_calls_run_in_one_place_at_o0_o2_and_under_asan() {
    let src = tail_program(10_000_000);
    for (name, flags) in [("tail_o0", vec!["-O0"]), ("tail_o2", vec!["-O2"]), ("tail_asan", vec!["-O0", "-fsanitize=address,undefined"])] {
        let exe = build(name, &src, &flags);
        // 2 MiB of stack: 10 million plain frames would need far more, so the jump is what lets this return.
        let r = Command::new(&exe).env("CAIMAN_STACK_MB", "2").output().expect("run");
        let out = String::from_utf8_lossy(&r.stdout).to_string();
        let err = String::from_utf8_lossy(&r.stderr).to_string();
        assert!(r.status.success(), "{}: stderr: {}", name, err);
        assert!(!err.contains("runtime error:") && !err.contains("AddressSanitizer"), "{}: stderr: {}", name, err);
        assert_eq!(out.lines().collect::<Vec<_>>(), vec!["sum 50000005000000", "count 10000000", "walk 10000000"], "{}", name);
    }
}

#[test]
fn tail_self_call_is_a_jump_in_the_emitted_c() {
    let d = scratch();
    let cm = d.join("tail_jump.cm");
    fs::write(&cm, tail_program(10)).expect("write program");
    let c = d.join("tail_jump.c");
    let r = Command::new(BIN).arg("--emit-c").arg(&cm).arg("-o").arg(&c).output().expect("emit");
    assert!(r.status.success(), "emit failed: {}", String::from_utf8_lossy(&r.stderr));
    let text = fs::read_to_string(&c).expect("read the C");
    for name in ["sum_acc", "count", "walk"] {
        let f = c_function(&text, name);
        assert!(f.contains("goto tc_top;"), "`{}` has no jump:\n{}", name, f);
        // The only occurrence of the function's name in its own body is its header: no self call remains.
        assert_eq!(f.matches(&format!("__{}(", name)).count(), 1, "`{}` still calls itself:\n{}", name, f);
    }
}

#[test]
fn non_tail_version_still_stops_with_the_budget_error() {
    // The mutant: the last operation is `0 + ...`, so the call is not in tail position, keeps its place, and the budget stops it.
    let src = "fn sum_acc(n: Int, acc: Int): Int {\n    if n == 0 { acc } else { 0 + sum_acc(n - 1, acc + n) }\n}\npub fn main() { print(\"sum\", sum_acc(10000000, 0)); }\n";
    let exe = build("tail_mutant", src, &["-O0"]);
    let r = Command::new(&exe).env("CAIMAN_STACK_MB", "8").output().expect("run");
    let err = String::from_utf8_lossy(&r.stderr).to_string();
    assert_eq!(r.status.code(), Some(1), "stderr: {}", err);
    assert!(err.contains("recursion too deep in `sum_acc`"), "stderr: {}", err);
}

#[test]
fn excluded_tail_calls_warn_with_the_reason_and_plain_calls_do_not() {
    let d = scratch();
    let cm = d.join("tail_warn.cm");
    let src = "fn fill(n: Int, out: var Bytes): Int {\n    if n == 0 { bytes_len(out) } else { fill(n - 1, out) }\n}\n\
               fn sum(n: Int): Int {\n    if n == 0 { 0 } else { n + sum(n - 1) }\n}\n\
               pub fn main() { var b = bytes_new(3); print(fill(4, b)); print(sum(4)); }\n";
    fs::write(&cm, src).expect("write program");
    let r = Command::new(BIN).arg(&cm).output().expect("run");
    let err = String::from_utf8_lossy(&r.stderr).to_string();
    assert!(err.contains("warning[W1610]: `fill` calls itself as its last step"), "stderr: {}", err);
    assert!(err.contains("because an argument points at a variable of this call"), "stderr: {}", err);
    assert!(!err.contains("`sum`"), "a plain call is not warned: {}", err);
}

#[test]
fn interpreter_runs_ten_million_tail_calls_in_bounded_memory() {
    // The interpreter replaces the frame of a tail call. Under a 256 MB address-space cap, 10 million
    // frames pushed one by one would not fit; the tail version finishes. Skipped where prlimit is absent.
    if Command::new("prlimit").arg("--version").output().is_err() {
        eprintln!("prlimit not found: skipped");
        return;
    }
    let d = scratch();
    let cm = d.join("interp_tail_10m.cm");
    let src = "fn sum_acc(n: Int, acc: Int): Int {\n    if n == 0 { acc } else { sum_acc(n - 1, acc + n) }\n}\npub fn main() { print(\"sum\", sum_acc(10000000, 0)); }\n";
    fs::write(&cm, src).expect("write program");
    let r = Command::new("prlimit").args(["--as=268435456", "--"]).arg(BIN).arg(&cm).output().expect("run");
    assert!(r.status.success(), "stderr: {}", String::from_utf8_lossy(&r.stderr));
    assert!(String::from_utf8_lossy(&r.stdout).contains("sum 50000005000000"));
}

// Lane 065, probe (e) (DECISIONS 103.68-update): mutual tail calls between plain scalar functions of one call cycle are
// jumps in C (`__attribute__((musttail))`) and frame replacements in the interpreter. Excluded shapes warn (W1611).

fn even_odd_program(n: u64) -> String {
    format!(
        "fn is_even(n: Int): Bool {{\n    if n == 0 {{ true }} else {{ is_odd(n - 1) }}\n}}\n\
         fn is_odd(n: Int): Bool {{\n    if n == 0 {{ false }} else {{ is_even(n - 1) }}\n}}\n\
         pub fn main() {{ print(\"even\", is_even({n})); print(\"odd\", is_odd({n})); }}\n",
        n = n
    )
}

#[test]
fn mutual_tail_calls_at_100_million_return_at_o0_o2_and_under_asan_in_c_and_the_interpreter() {
    // The probe bar (docs/plans/RECURSION_V1_PREREGISTER.md): 100 million levels, the default budget, no env override.
    let src = even_odd_program(100_000_000);
    let want = vec!["even true", "odd false"];
    for (name, flags) in [("eo_o0", vec!["-O0"]), ("eo_o2", vec!["-O2"]), ("eo_asan", vec!["-O0", "-fsanitize=address,undefined"])] {
        let exe = build(name, &src, &flags);
        let r = Command::new(&exe).output().expect("run");
        let err = String::from_utf8_lossy(&r.stderr).to_string();
        assert!(r.status.success(), "{}: stderr: {}", name, err);
        assert!(!err.contains("runtime error:") && !err.contains("AddressSanitizer"), "{}: stderr: {}", name, err);
        assert_eq!(String::from_utf8_lossy(&r.stdout).lines().collect::<Vec<_>>(), want, "{}", name);
    }
    if Command::new("prlimit").arg("--version").output().is_err() {
        eprintln!("prlimit not found: the interpreter run is skipped");
        return;
    }
    let cm = scratch().join("eo_interp.cm");
    fs::write(&cm, &src).expect("write program");
    let r = Command::new("prlimit").args(["--as=268435456", "--"]).arg(BIN).arg(&cm).output().expect("run");
    assert!(r.status.success(), "interpreter: stderr: {}", String::from_utf8_lossy(&r.stderr));
    assert_eq!(String::from_utf8_lossy(&r.stdout).lines().collect::<Vec<_>>(), want, "interpreter");
}

#[test]
fn mutual_tail_call_is_a_musttail_return_in_the_emitted_c() {
    let d = scratch();
    let cm = d.join("eo_musttail.cm");
    fs::write(&cm, even_odd_program(10)).expect("write program");
    let c = d.join("eo_musttail.c");
    let r = Command::new(BIN).arg("--emit-c").arg(&cm).arg("-o").arg(&c).output().expect("emit");
    assert!(r.status.success(), "emit failed: {}", String::from_utf8_lossy(&r.stderr));
    let text = fs::read_to_string(&c).expect("read the C");
    for (name, callee) in [("is_even", "is_odd"), ("is_odd", "is_even")] {
        let f = c_function(&text, name);
        let jump = f.lines().any(|l| l.contains("__attribute__((musttail)) return ") && l.contains(&format!("{}(", callee)));
        assert!(jump, "`{}` has no musttail call of `{}`:\n{}", name, callee, f);
    }
}

#[test]
fn excluded_mutual_tail_call_warns_and_at_a_small_budget_is_the_explicit_error() {
    // ping's call to pong has a `let` on its path (something may need release), so it stays a call: W1611, and the
    // chain is budgeted. pong's call to ping is accepted and jumps.
    let d = scratch();
    let cm = d.join("mutual_excluded.cm");
    let src = "fn ping(n: Int): Int {\n    if n == 0 { 0 } else { let k = n; pong(k - 1) }\n}\n\
               fn pong(n: Int): Int {\n    if n == 0 { 1 } else { ping(n - 1) }\n}\n\
               pub fn main() { print(ping(10000000)); }\n";
    fs::write(&cm, src).expect("write program");
    let r = Command::new(BIN).arg(&cm).output().expect("run");
    let err = String::from_utf8_lossy(&r.stderr).to_string();
    assert!(err.contains("warning[W1611]: this call is the last step but may use stack: `ping` calls `pong`"), "stderr: {}", err);
    assert!(err.contains("because something may need to be released after the call"), "stderr: {}", err);
    assert!(!err.contains("`pong` calls `ping`"), "an accepted mutual call is not warned: {}", err);
    // About 5,000,000 plain ping-to-pong frames is more than the default depth bound L = 1,046,496 (DECISIONS 116.289),
    // so the interpreter stops with the C runtime's message: the A3 band accepted in DECISIONS 117.4 (train T17).
    assert_eq!(r.status.code(), Some(1), "stderr: {}", err);
    assert!(err.contains("recursion too deep in `pong` (stack exhausted; CAIMAN_STACK_MB raises it)"), "stderr: {}", err);
    let exe = build("mutual_excluded", src, &["-O0"]);
    let r = Command::new(&exe).env("CAIMAN_STACK_MB", "2").output().expect("run");
    let err = String::from_utf8_lossy(&r.stderr).to_string();
    assert_eq!(r.status.code(), Some(1), "stderr: {}", err);
    assert!(err.contains("recursion too deep in"), "stderr: {}", err);
}

#[test]
fn mutual_call_with_a_string_parameter_warns_and_stays_a_call() {
    // A Str parameter is not in the register-only scalar shape gcc accepts for musttail: the call is excluded.
    let d = scratch();
    let cm = d.join("mutual_str.cm");
    let src = "fn a(n: Int, s: Str): Int {\n    if n == 0 { 0 } else { b(n - 1, s) }\n}\n\
               fn b(n: Int, s: Str): Int {\n    if n == 0 { 1 } else { a(n - 1, s) }\n}\n\
               pub fn main() { print(a(5, \"x\")); }\n";
    fs::write(&cm, src).expect("write program");
    let r = Command::new(BIN).arg(&cm).output().expect("run");
    let err = String::from_utf8_lossy(&r.stderr).to_string();
    assert!(err.contains("warning[W1611]: this call is the last step but may use stack: `a` calls `b`"), "stderr: {}", err);
    assert!(err.contains("do not share a register-only scalar signature"), "stderr: {}", err);
    assert!(String::from_utf8_lossy(&r.stdout).contains("1"), "stdout: {}", String::from_utf8_lossy(&r.stdout));
    let text = {
        let c = d.join("mutual_str.c");
        let e = Command::new(BIN).arg("--emit-c").arg(&cm).arg("-o").arg(&c).output().expect("emit");
        assert!(e.status.success(), "emit failed: {}", String::from_utf8_lossy(&e.stderr));
        fs::read_to_string(&c).expect("read the C")
    };
    assert!(!text.contains("musttail"), "an excluded call must not be a musttail return");
}

#[test]
fn non_tail_mutual_version_still_stops_with_the_budget_error() {
    // The mutant of the mutual tail call: `1 + b(..)` is not the last step, so nothing is lowered, no warning is due, and the
    // lane 063 stack check stops the chain.
    let src = "fn a(n: Int): Int {\n    if n == 0 { 0 } else { 1 + b(n - 1) }\n}\n\
               fn b(n: Int): Int {\n    if n == 0 { 0 } else { 1 + a(n - 1) }\n}\n\
               pub fn main() { print(a(10000000)); }\n";
    let exe = build("mutual_mutant", src, &["-O0"]);
    assert!(!fs::read_to_string(scratch().join("mutual_mutant.c")).expect("read the C").contains("musttail"));
    let r = Command::new(&exe).env("CAIMAN_STACK_MB", "8").output().expect("run");
    let err = String::from_utf8_lossy(&r.stderr).to_string();
    assert_eq!(r.status.code(), Some(1), "stderr: {}", err);
    assert!(err.contains("recursion too deep in `"), "stderr: {}", err);
}

/// Lane 065d C1: plain recursion is lane 063's. No function takes a hidden depth parameter and every recursive function
/// starts with the frame-address check, so the emitted C of a program without tail calls is the same text as before lane 065.
#[test]
fn plain_recursion_has_the_lane_063_stack_check_and_no_hidden_parameter() {
    let d = scratch();
    let cm = d.join("plain_check.cm");
    let src = "fn fib(n: Int): Int { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }\n\
               fn ev(n: Int): Bool { if n == 0 { true } else { !od(n - 1) } }\n\
               fn od(n: Int): Bool { if n == 0 { false } else { !ev(n - 1) } }\n\
               pub fn main() { print(fib(10)); print(ev(10)); }\n";
    fs::write(&cm, src).expect("write program");
    let c = d.join("plain_check.c");
    let r = Command::new(BIN).arg("--emit-c").arg(&cm).arg("-o").arg(&c).output().expect("emit");
    assert!(r.status.success(), "emit failed: {}", String::from_utf8_lossy(&r.stderr));
    let text = fs::read_to_string(&c).expect("read the C");
    for name in ["fib", "ev", "od"] {
        let f = c_function(&text, name);
        assert!(f.contains("RT_STACK_CHECK(\""), "`{}` has no stack check:\n{}", name, f);
        assert!(!f.contains("uint32_t d_") && !f.contains(", d_"), "`{}` takes a depth parameter:\n{}", name, f);
    }
    assert!(!text.contains("rt_depth_limit") && !text.contains("RT_DEPTH_CHECK"), "the depth budget is not in v1");
}
