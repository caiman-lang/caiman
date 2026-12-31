//! Lane 021, check C2, and the backend-parametric conformance suite of B-434: the checked integer arithmetic of every
//! execution engine equals an independent 128-bit oracle and every other engine, on an edge table at every width: add,
//! subtract, multiply, divide, remainder and negation over the minimum, maximum, their neighbours, zero, one, minus one
//! and the square-root boundary (mixed signs).
//!
//! One program per (width, operation) reads its operands from `arg(0)` as `a=<n>;b=<n>` (decoded into a record with
//! range-checked fields), so each program is emitted and compiled once (`gcc -O2 -fsanitize=undefined`) and run for
//! every pair. The oracle says whether the exact result fits; an overflow or a bad divisor must stop the program with
//! the matching message in every engine of `ENGINES`, and no engine may differ from the first one.
//!
//! A new backend adds one `ENGINES` entry and must pass this suite (docs/spec/CHECK_PRIMITIVES.md, section 7).
//!
//! Generated files go to `scratch/arith_edges/` at the repository root (git-ignored).

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

/// What the engines need from the build of one (width, operation) program.
struct Artifacts {
    /// The Caiman source, read by the interpreter and by `--run-mir`.
    cm: PathBuf,
    /// The binary gcc built from the C that `--emit-c` wrote for `cm`.
    c_bin: PathBuf,
}

/// One execution engine: it runs the program on one argument and returns its output and exit status.
type Runner = fn(&Artifacts, &str) -> Output;

fn run_interpreter(a: &Artifacts, arg: &str) -> Output {
    Command::new(BIN).env("CAIMAN_TRACE", "on").arg(&a.cm).arg(arg).output().unwrap()
}

fn run_mir(a: &Artifacts, arg: &str) -> Output {
    Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--run-mir").arg(&a.cm).arg(arg).output().unwrap()
}

fn run_c(a: &Artifacts, arg: &str) -> Output {
    Command::new(&a.c_bin).env("CAIMAN_TRACE", "on").arg(arg).env("UBSAN_OPTIONS", "halt_on_error=1").output().unwrap()
}

/// Every engine the suite checks, by the name its failure messages use. The first entry is the reference: each other
/// engine must match it, and every engine must match the oracle. A new backend adds one entry here.
const ENGINES: &[(&str, Runner)] = &[
    ("interpreter", run_interpreter),
    ("--run-mir", run_mir),
    ("C", run_c),
];

/// (Caiman type name, bits, signed).
const WIDTHS: &[(&str, u32, bool)] = &[
    ("Int8", 8, true),
    ("Int16", 16, true),
    ("Int32", 32, true),
    ("Int64", 64, true),
    ("Int", 64, true),
    ("UInt8", 8, false),
    ("UInt16", 16, false),
    ("UInt32", 32, false),
    ("UInt64", 64, false),
];

fn range(bits: u32, signed: bool) -> (i128, i128) {
    if signed {
        (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1)
    } else {
        (0, (1i128 << bits) - 1)
    }
}

/// The edge values of a width: bounds, neighbours, zero, one, minus one, half, and the square-root boundary.
fn edges(bits: u32, signed: bool) -> Vec<i128> {
    let (lo, hi) = range(bits, signed);
    let r = 1i128 << (bits / 2);
    let mut v = vec![lo, lo + 1, -1, 0, 1, 2, 3, hi / 2, hi / 2 + 1, hi - 1, hi, r, r - 1, -r, -r + 1, r + 1, hi / 3];
    v.retain(|x| *x >= lo && *x <= hi);
    v.sort();
    v.dedup();
    v
}

/// The exact answer: `Ok(value)` or the failure message the program must stop with.
fn oracle(op: &str, a: i128, b: i128, lo: i128, hi: i128) -> Result<i128, &'static str> {
    let r = match op {
        "+" => a + b,
        "-" => a - b,
        // 2^64 - 1 squared does not fit i128: a failed checked product is an overflow of every width.
        "*" => match a.checked_mul(b) {
            Some(r) => r,
            None => return Err("integer overflow"),
        },
        "/" | "%" => {
            if b == 0 {
                return Err("division by zero or overflow");
            }
            let q = a / b;
            if q < lo || q > hi {
                return Err("division by zero or overflow");
            }
            if op == "/" { q } else { a % b }
        }
        "neg" => -a,
        _ => unreachable!(),
    };
    if r < lo || r > hi {
        Err("integer overflow")
    } else {
        Ok(r)
    }
}

fn program(ty: &str, op: &str) -> String {
    let (decl, call) = if op == "neg" {
        (format!("fn op(a: {ty}): {ty} {{ -a }}"), "op(r.a)".to_string())
    } else {
        (format!("fn op(a: {ty}, b: {ty}): {ty} {{ a {op} b }}"), "op(r.a, r.b)".to_string())
    };
    format!(
        "struct Rec {{\n    a: {ty},\n    b: {ty},\n}}\n{decl}\npub fn main() {{\n    match decode[Rec](raw_input(arg(0))) {{\n        Ok(r) => print({call}),\n        Err(_) => print(\"decode failed\"),\n    }}\n}}\n"
    )
}

/// The result line an engine printed last (`... prints: <n>` or `... fails: <message>`), or empty.
fn result_line(stdout: &str) -> &str {
    stdout.lines().filter(|l| l.contains("prints:") || l.contains("fails:")).last().unwrap_or("")
}

fn run_width(ty: &str, bits: u32, signed: bool, scratch: &PathBuf) -> Vec<String> {
    let (lo, hi) = range(bits, signed);
    let vals = edges(bits, signed);
    let mut bad = Vec::new();
    let mut ops = vec!["+", "-", "*", "/", "%"];
    if signed {
        ops.push("neg");
    }
    for op in ops {
        let tag = format!("{}_{}", ty, if op == "neg" { "neg" } else { ["add", "sub", "mul", "div", "rem"][["+", "-", "*", "/", "%"].iter().position(|x| *x == op).unwrap()] });
        let cm = scratch.join(format!("{tag}.cm"));
        let cp = scratch.join(format!("{tag}.c"));
        let bin = scratch.join(&tag);
        fs::write(&cm, program(ty, op)).unwrap();
        let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&cm).arg("-o").arg(&cp).output().unwrap();
        assert!(emit.status.success(), "{tag}: --emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
        let text = fs::read_to_string(&cp).unwrap();
        assert!(!text[text.find("int main").unwrap_or(0)..].contains("__int128 r_"), "{tag}: 128-bit arithmetic left in the user code");
        let cc = Command::new("gcc").args(["-O2", "-fsanitize=undefined", "-fno-sanitize-recover=undefined", "-w", "-o"]).arg(&bin).arg(&cp).arg("-lm").output().unwrap();
        assert!(cc.status.success(), "{tag}: gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
        let art = Artifacts { cm: cm.clone(), c_bin: bin.clone() };
        for &a in &vals {
            for &b in &vals {
                if op == "neg" && b != vals[0] {
                    continue;
                }
                let arg = format!("a={};b={}", a, b);
                let tail = match oracle(op, a, b, lo, hi) {
                    Ok(v) => format!("prints: {}", v),
                    Err(m) => format!("fails: {}", m),
                };
                // Every engine against the oracle: its stdout must end a line with the expected result and it must
                // not report UBSan's `runtime error:`.
                let mut runs: Vec<(&str, Output)> = Vec::new();
                for &(name, runner) in ENGINES {
                    let out = runner(&art, &arg);
                    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
                    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
                    if !stdout.lines().any(|l| l.ends_with(&tail)) || stderr.contains("runtime error:") {
                        bad.push(format!(
                            "{ty} {a} {op} {b}: engine `{name}` want `{tail}`, got `{}` (exit {:?}){}",
                            result_line(&stdout),
                            out.status.code(),
                            if stderr.contains("runtime error:") { format!(", stderr `{}`", stderr.lines().find(|l| l.contains("runtime error:")).unwrap_or("")) } else { String::new() }
                        ));
                    }
                    runs.push((name, out));
                }
                // Every engine against the first one, stdout and exit status in full.
                let (ref_name, ref_out) = &runs[0];
                let ref_stdout = String::from_utf8_lossy(&ref_out.stdout).to_string();
                for (name, out) in &runs[1..] {
                    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
                    if stdout != ref_stdout || out.status.code() != ref_out.status.code() {
                        bad.push(format!(
                            "{ty} {a} {op} {b}: engine `{name}` differs from `{ref_name}`: `{name}` `{}` (exit {:?}), `{ref_name}` `{}` (exit {:?})",
                            result_line(&stdout),
                            out.status.code(),
                            result_line(&ref_stdout),
                            ref_out.status.code()
                        ));
                    }
                }
            }
        }
    }
    bad
}

#[test]
fn checked_arithmetic_edges_match_the_oracle_and_every_engine_at_every_width() {
    let scratch = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/arith_edges");
    fs::create_dir_all(&scratch).unwrap();
    let handles: Vec<_> = WIDTHS
        .iter()
        .map(|&(ty, bits, signed)| {
            let s = scratch.clone();
            std::thread::spawn(move || run_width(ty, bits, signed, &s))
        })
        .collect();
    let bad: Vec<String> = handles.into_iter().flat_map(|h| h.join().unwrap()).collect();
    assert!(bad.is_empty(), "{} mismatches, first 20:\n{}", bad.len(), bad.iter().take(20).cloned().collect::<Vec<_>>().join("\n"));
}
