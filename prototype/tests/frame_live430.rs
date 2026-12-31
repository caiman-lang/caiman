//! Lane 430 (B-727, DECISIONS 117.430): the frame liveness analysis (`frame_live.rs`, DECISIONS 103.80) is re-checked against lane 285's
//! direct step calls. A call of a state machine is now `R<k>: ; { int rt_r = X_step(f->h.child); if (rt_r != RT_RET) return rt_r; ... }`,
//! so one label is entered again and again, and a temporary that is first seen inside a looping resume could be read before it is
//! written in the next iteration. This file is a generated sweep of seventeen shapes (loop body, loop condition, nested arguments, the result
//! carried to the next iteration, temporaries before and after the call, `?`, `break` and `continue`, `match` arms, `if` with and
//! without `else`, a chain of three with a loop in the middle, a callee deeper than the direct-call limit, `recv` in the callee, and two shapes in which a value written before a loop is
//! read in the loop only before the resume, the case the loop widening of `analyze` exists for: B-1616).
//!
//! Each program is built with `--emit-c` under `CAIMAN_FRAME_POISON=1` (every demoted local is overwritten with 0xA5 bytes at each
//! resume), with direct calls on and with `CAIMAN_DIRECT_CALLS=0`, compiled with `-fsanitize=undefined,address` and run with leak
//! detection: exit status and stdout must equal the interpreter's. Every program also runs a cancel-at-every-position sweep
//! (`k` = 0 to 12 yields before `cancel`) over the same function, with and without values in its channel.
//!
//! The text rule has one limit (F5 of the goal file, stated as an invariant in `frame_live.rs`): a value read before it is written
//! in the text of a loop body is not seen as loop-carried. The emitter writes a loop-carried temporary before the loop; the unit
//! test `a_temporary_read_before_its_write_in_a_loop_is_the_limit_of_the_text_rule` in `frame_live.rs` pins the pattern that would break it.
//!
//! Generated files go to `scratch/frame_live430/` at the repository root (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const LIMIT_SECS: u64 = 400;
const SAN: [&str; 7] = ["-O1", "-g", "-fsanitize=undefined,address", "-fno-sanitize-recover=all", "-fno-omit-frame-pointer", "-Wall", "-Werror"];
/// A callee deeper than `DIRECT_CALL_DEPTH` (256): the outermost calls keep `return RT_CALL;`.
const DEEP: usize = 262;

fn scratch() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/frame_live430"), "run"))
}

fn output(cmd: &mut Command, what: &str) -> Output {
    common::output_within(cmd, common::scaled(LIMIT_SECS), what).unwrap_or_else(|m| panic!("{m}"))
}

/// What every program can call. `leaf` suspends once; `getv` suspends on `recv`; `leaf_r` suspends and may fail.
const PRELUDE: &str = r#"impl Error for Str { code: "E_STR", retryable: false, personal: false }
fn leaf(x: Int): Int with Suspend { yield(); x + 1 }
fn leaf2(x: Int, y: Int): Int with Suspend { yield(); x * 2 + y }
fn getv(c: Channel[Int]): Int with Suspend { recv(c) }
fn leaf_r(x: Int): Result[Str, Int] with Suspend { yield(); if x > 5 { return Err("big"); } Ok(x + 1) }
"#;

struct Shape {
    name: &'static str,
    /// Extra functions the body calls.
    extra: String,
    /// The body of `fn shape(c: Channel[Int], n: Int): Int with Suspend`.
    body: String,
}

fn shape(name: &'static str, body: &str) -> Shape {
    Shape { name, extra: String::new(), body: body.to_string() }
}

fn shapes() -> Vec<Shape> {
    let mut v = vec![
        shape("loop_body", "var i = 0; var s = 0; while i < 4 { s = s + leaf(i + n); i = i + 1; } s"),
        shape("while_condition", "var i = 0; while leaf(i) < 5 + n { i = i + 1; } i"),
        shape("while_condition_and_body", "var x = n; var k = 0; while leaf(x) < 9 + n && k < 12 { x = leaf(x) + 1; k = k + 1; } x * 100 + k"),
        shape("nested_arguments", "var i = 0; var s = 0; while i < 3 { s = s + leaf2(leaf(i), leaf(n)); i = i + 1; } s + leaf(leaf(n))"),
        shape("result_to_next_iteration", "var i = 0; var p = n; while i < 4 { p = leaf(p) + i; i = i + 1; } p"),
        shape("temp_before_read_after", "var i = 0; var s = 0; while i < 3 { let a = i * 7 + n; let r = leaf(a); s = s + a * r; i = i + 1; } s"),
        shape("temp_after_only", "let r = leaf(n); let b = r * 5 + n; var i = 0; var t = b; while i < 2 { let u = leaf(t) * 3; t = u - 1; i = i + 1; } b - 1 + t"),
        shape("break_and_continue", "var i = 0; var s = 0; while i < 9 { i = i + 1; let r = leaf(i); if r % 2 == 0 { continue; } if r > 6 + n { break; } s = s + r * 10 + i; } s + i"),
        shape(
            "match_arms",
            "var s = 0; var i = 0; while i < 4 { match i % 3 { 0 => { s = s + leaf(n + s); } 1 => { let t = leaf(s) * 2; s = s + t; } _ => { s = s + leaf(i) + leaf(n); } } i = i + 1; } s",
        ),
        shape("if_with_and_without_else", "var s = n; if n % 2 == 0 { s = s + leaf(s); } else { s = s + leaf(n) * 2; } var j = 0; while j < 3 { if s > 4 + j { s = s + leaf(j); } j = j + 1; } s"),
        shape("recv_in_the_callee", "var i = 0; var s = 0; while i < 3 { let a = n + i; s = s + getv(c) + a; i = i + 1; } s"),
        shape("recv_in_a_condition", "var s = 0; while getv(c) % 5 != 0 { s = s + 1; if s > 9 { break; } } s + n"),
    ];
    // `?` after the call: an early exit through the error path out of a loop, with values live across the suspensions.
    v.push(Shape {
        name: "try_after_the_call",
        extra: "fn walk(n: Int): Result[Str, Int] with Suspend {\n    var total = 0;\n    var i = 0;\n    while i < n + 3 {\n        let k = total + 1;\n        total = total + leaf_r(i + k - total - 1)? * 2;\n        i = i + 1;\n    }\n    Ok(total)\n}\n"
            .to_string(),
        body: "match walk(n) { Ok(v) => v, Err(_) => 0 - 1 }".to_string(),
    });
    // A chain of three, the middle function loops over a suspending callee.
    v.push(Shape {
        name: "chain_of_three_loop_in_the_middle",
        extra: "fn cc(x: Int): Int with Suspend { yield(); x + 2 }\nfn bb(x: Int): Int with Suspend {\n    var i = 0;\n    var s = x;\n    while i < 3 {\n        let t = cc(s + i);\n        s = s + t % 5;\n        i = i + 1;\n    }\n    s\n}\nfn aa(x: Int): Int with Suspend {\n    let p = x * 2;\n    let q = bb(p);\n    q + p\n}\n"
            .to_string(),
        body: "var i = 0; var s = 0; while i < 2 { s = s + aa(n + i); i = i + 1; } s".to_string(),
    });
    // A callee deeper than 256: the outer calls stay in the scheduler (`return RT_CALL;`), the inner ones are direct.
    let mut deep = String::new();
    deep.push_str(&format!("fn f{}(x: Int): Int with Suspend {{ yield(); x + 1 }}\n", DEEP - 1));
    for i in (0..DEEP - 1).rev() {
        deep.push_str(&format!("fn f{i}(x: Int): Int with Suspend {{ f{}(x) + 1 }}\n", i + 1));
    }
    v.push(Shape { name: "callee_deeper_than_256", extra: deep, body: "var i = 0; var s = 0; while i < 2 { let a = n + i; let r = f0(a); s = s + r * 3 + a; i = i + 1; } s".to_string() });
    // B-1616 (DECISIONS 117.561): a value written before the loop and read inside it only before the resume. Its last textual occurrence
    // lies before the resume label, so only the loop widening of `analyze` (the end of the loop becomes its last occurrence) keeps it
    // in the frame; without the widening the second iteration reads a poisoned local.
    v.push(shape("widen_read_before_resume", "let a = n * 3 + 1; var i = 0; var s = 0; while i < 4 { s = s + a; let r = leaf(i + n); s = s + r; i = i + 1; } s"));
    v.push(shape(
        "widen_two_values_in_a_nested_if",
        "let a = n * 3 + 1; let b = n * 5 + 2; var i = 0; var s = 0; while i < 4 { if i % 2 == 0 { s = s + a; } else { s = s + b; } let r = leaf(i + n); s = s + r; i = i + 1; } s",
    ));
    v
}

fn program(s: &Shape) -> String {
    format!(
        r#"// Lane 430, shape {name}.
{prelude}{extra}fn shape(c: Channel[Int], n: Int): Int with Suspend {{
{body}
}}
fn fill(c: Channel[Int]) with Suspend {{
    var q = 0;
    while q < 40 {{
        discard send(c, q * 3 + 1);
        q = q + 1;
    }}
}}
pub fn main() with Spawn, Suspend {{
    var n = 0;
    while n < 4 {{
        let c = channel(64, Block);
        fill(c);
        print("shape", n, shape(c, n));
        n = n + 1;
    }}
    var k = 0;
    while k <= 12 {{
        let c2 = channel(64, Block);
        if k % 2 == 1 {{ fill(c2); }}
        let h = spawn shape(c2, k);
        var r = 0;
        while r < k {{
            yield();
            r = r + 1;
        }}
        cancel(h);
        yield();
        print("cancelled at", k);
        k = k + 1;
    }}
    print("done")
}}
"#,
        name = s.name,
        prelude = PRELUDE,
        extra = s.extra,
        body = s.body
    )
}

struct Run {
    stdout: String,
    stderr: String,
    code: Option<i32>,
}

fn run_bin(bin: &Path) -> Run {
    let mut cmd = Command::new(bin);
    cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    let o = output(&mut cmd, "run");
    Run { stdout: String::from_utf8_lossy(&o.stdout).into_owned(), stderr: String::from_utf8_lossy(&o.stderr).into_owned(), code: o.status.code() }
}

fn interpret(cm: &Path) -> Run {
    let o = output(Command::new(BIN).arg(cm), "interpreter");
    Run { stdout: String::from_utf8_lossy(&o.stdout).into_owned(), stderr: String::from_utf8_lossy(&o.stderr).into_owned(), code: o.status.code() }
}

/// `--emit-c` of `cm` with the frame poisoned and direct calls `direct`; `report` adds `CAIMAN_FRAME_REPORT=1`.
fn emit(cm: &Path, direct: bool, report: bool) -> PathBuf {
    let tag = format!("{}{}", if direct { "direct" } else { "old" }, if report { "_report" } else { "" });
    let c = cm.with_extension(format!("{tag}.c"));
    let mut cmd = Command::new(BIN);
    cmd.env("CAIMAN_FRAME_POISON", "1").env("CAIMAN_DIRECT_CALLS", if direct { "1" } else { "0" });
    if report {
        cmd.env("CAIMAN_FRAME_REPORT", "1");
    }
    let o = output(cmd.arg("--emit-c").arg(cm).arg("-o").arg(&c), "--emit-c");
    assert!(o.status.success(), "--emit-c failed for {}: {}", cm.display(), String::from_utf8_lossy(&o.stderr));
    c
}

fn compile(c: &Path) -> Result<PathBuf, String> {
    let bin = c.with_extension("bin");
    let o = output(Command::new("gcc").args(SAN).arg("-o").arg(&bin).arg(c).arg("-lm"), "gcc");
    if o.status.success() {
        Ok(bin)
    } else {
        Err(format!("gcc failed for {}: {}", c.display(), String::from_utf8_lossy(&o.stderr)))
    }
}

/// The failures of one program (an empty list is a pass): both lowerings, poisoned, under the sanitizers, against the interpreter.
fn check(cm: &Path) -> Vec<String> {
    let label = cm.file_stem().unwrap().to_string_lossy().into_owned();
    let want = interpret(cm);
    if want.code != Some(0) {
        return vec![format!("{label}: the interpreter failed: {}", want.stderr)];
    }
    assert!(want.stdout.contains("done"), "{label}: the interpreter did not reach the end: {}", want.stdout);
    let mut bad = Vec::new();
    for direct in [true, false] {
        let what = format!("{label} (direct calls {})", if direct { "on" } else { "off" });
        let c = emit(cm, direct, false);
        let text = fs::read_to_string(&c).unwrap();
        assert_eq!(text.contains("_step(f->h.child)"), direct, "{what}: the lowering is not the one asked for");
        let bin = match compile(&c) {
            Ok(b) => b,
            Err(m) => {
                bad.push(format!("{what}: {m}"));
                continue;
            }
        };
        let run = run_bin(&bin);
        if run.stderr.contains("Sanitizer") || run.stderr.contains("runtime error") {
            bad.push(format!("{what}: sanitizer report: {}", run.stderr.lines().take(12).collect::<Vec<_>>().join(" | ")));
        } else if run.code != want.code {
            bad.push(format!("{what}: exit status {:?}, the interpreter's is {:?}: {}", run.code, want.code, run.stderr));
        } else if run.stdout != want.stdout {
            let first = run.stdout.lines().zip(want.stdout.lines()).enumerate().find(|(_, (a, b))| a != b);
            bad.push(format!("{what}: stdout differs from the interpreter, first at {first:?}"));
        }
        let _ = fs::remove_file(&bin);
    }
    bad
}

#[test]
fn every_shape_of_a_direct_call_matches_the_interpreter_with_poisoned_locals_under_the_sanitizers() {
    let dir = scratch();
    let all = shapes();
    assert!(all.len() >= 17, "the sweep needs at least seventeen shapes");
    let keep = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/frame_live430/shapes");
    fs::create_dir_all(&keep).unwrap();
    let mut failures = Vec::new();
    let mut programs = 0;
    for s in &all {
        let cm = dir.join(format!("{}.cm", s.name));
        fs::write(&cm, program(s)).unwrap();
        let _ = fs::copy(&cm, keep.join(format!("{}.cm", s.name)));
        let bad = check(&cm);
        eprintln!("shape {}: {}", s.name, if bad.is_empty() { "ok".to_string() } else { format!("{} failure(s)", bad.len()) });
        programs += 1;
        failures.extend(bad);
    }
    eprintln!("{programs} programs, each built twice (direct calls on, CAIMAN_DIRECT_CALLS=0), each with the cancel sweep k = 0..=12");
    assert!(failures.is_empty(), "{} failure(s):\n{}", failures.len(), failures.join("\n"));
}

/// The poison is not vacuous: at least one shape has demoted locals (a `0xA5` memset after a resume), and the direct lowering of
/// a state machine call is the shape the sweep covers.
#[test]
fn the_sweep_demotes_locals_and_uses_direct_calls() {
    let dir = scratch();
    let s = &shapes()[0];
    let cm = dir.join("demotes.cm");
    fs::write(&cm, program(s)).unwrap();
    let text = fs::read_to_string(emit(&cm, true, false)).unwrap();
    assert!(text.contains("0xA5"), "no local is demoted in the loop_body shape");
    assert!(text.contains("_step(f->h.child)"));
    assert!(text.contains("f->h.state = -"), "the resume state of a direct call is stored negated");
}

/// The 11 name prefixes `frame_live.rs` knows as runtime helpers (`TRANSIENT`).
const PREFIXES: [&str; 11] = ["memset", "memcpy", "rt_bytes_", "rt_chan_", "rt_file_", "rt_tcp_", "rt_result_copy", "rt_str_", "rt_text_", "ddrop", "rt_vec_"];

/// B-1618 (DECISIONS 117.561): the C identifiers of `text` that end with `name(` and start at a token boundary. Returns how many occurrences
/// are the whole identifier (the byte before is not an ASCII letter, digit or underscore, or the text starts there) and the longer
/// identifiers that merely end with `name` (the module path with the scratch path in front, which a lost `.git` marker gives; a
/// long one is cut and hashed, so a substring test passed or failed by the length of the process id).
fn c_names_ending_with(text: &str, name: &str) -> (usize, Vec<String>) {
    let pat = format!("{name}(");
    let b = text.as_bytes();
    let is_ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let (mut whole, mut longer) = (0, Vec::new());
    for (at, _) in text.match_indices(&pat) {
        let mut start = at;
        while start > 0 && is_ident(b[start - 1]) {
            start -= 1;
        }
        if start == at {
            whole += 1;
        } else {
            longer.push(text[start..at + name.len()].to_string());
        }
    }
    longer.sort();
    longer.dedup();
    (whole, longer)
}

/// D1 of 430a (fix round 430b): a user function's C name starts with its module path, so a module named like a runtime prefix was
/// taken for a transient helper, `&f->v3` stayed a C local and the callee kept a pointer into a dead stack frame. A `var` parameter
/// of a state machine, passed through a yield, the caller never reading the variable again: the callee prints what the interpreter
/// prints, in a module for each prefix, both lowerings, poisoned, under the sanitizers. The directory holds a `.git` marker, so the
/// module path is the file name (the loader shows files relative to the nearest `.git`), which is what a repository root does.
#[test]
fn a_module_named_like_a_runtime_helper_prefix_keeps_its_var_argument_in_the_frame() {
    let dir = scratch().join("prefixes");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(".git"), "").unwrap();
    let mut failures = Vec::new();
    for p in PREFIXES {
        let stem = if p.ends_with('_') { format!("{p}x") } else { format!("{p}_q") };
        let cm = dir.join(format!("{stem}.cm"));
        fs::write(
            &cm,
            "fn bump(var x: Int) with Suspend {\n    yield();\n    print(\"in callee\", x);\n    x = x + 1;\n    print(\"wrote\", x);\n}\npub fn main() with Spawn, Suspend {\n    var a = 41;\n    bump(a);\n    print(\"done\")\n}\n",
        )
        .unwrap();
        // The module part of the C name must be the prefix, or the program does not test the prefix.
        let text = fs::read_to_string(emit(&cm, true, false)).unwrap();
        let (whole, longer) = c_names_ending_with(&text, &format!("{stem}__bump_new"));
        assert!(whole >= 1, "{stem}: the user function is not named `{stem}__bump_new` as a whole name; C names that only end with it: {longer:?}");
        let bad = check(&cm);
        eprintln!("prefix {p}: {}", if bad.is_empty() { "ok".to_string() } else { format!("{} failure(s)", bad.len()) });
        failures.extend(bad);
    }
    assert!(failures.is_empty(), "{} failure(s):\n{}", failures.len(), failures.join("\n"));
}
