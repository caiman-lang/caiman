//! Lane 161 (checks C1 and C2): Float parity between the interpreter and the C backend, and the libm link for `sqrt`.
//!
//! `tests/float_parity/parity.cm` is written by `tools/float_corpus_161.py` (seed 161) from `tests/float_parity/corpus.txt`.
//! It runs `parse_float` on every corpus text and, for an Ok value, prints the value with `sqrt` and `abs` of it on the
//! same line; four extra lines print special values (-0.0, inf, NaN, sqrt of negatives). The program runs in the
//! interpreter, in C at -O0 under ASan and UBSan (status 0, no report), and in C at -O2; the three stdouts must be
//! byte-identical. Caiman has no Float-to-Str builtin (`int_str` is Int only), so the round trip is done here: each printed
//! value is read back with Rust's parser and its bits are compared with Rust's parse of the corpus text (and with Rust's
//! `sqrt` and `abs` of that value). Every mismatch is listed; the test asserts there is none.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::Instant;

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const RUN_LIMIT_SECS: u64 = 300;
const CORPUS_MIN: usize = 2000;

/// The four special lines of parity.cm, in print order.
const SPECIALS: [&str; 4] = [
    "special:neg_zero -0.0 -0.0 0.0",
    "special:inf inf inf inf",
    "special:nan NaN NaN NaN",
    "special:sqrt_neg NaN NaN NaN",
];

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Run a child with the common time limit and return its output, whatever its status.
fn run(cmd: &mut Command, what: &str) -> Output {
    common::output_within(cmd, common::scaled(RUN_LIMIT_SECS), what).unwrap_or_else(|m| panic!("{m}"))
}

/// Run a child that must succeed with an empty stderr.
fn checked(cmd: &mut Command, what: &str) -> Output {
    let out = run(cmd, what);
    assert!(out.status.success(), "{what} exited with {:?}: {}", out.status, String::from_utf8_lossy(&out.stderr).trim());
    assert!(out.stderr.is_empty(), "{what} wrote to stderr: {}", String::from_utf8_lossy(&out.stderr).trim());
    out
}

/// The byte-identical check, with the first differing line named.
fn assert_same(what: &str, want: &[u8], got: &[u8]) {
    if want == got {
        return;
    }
    let w = String::from_utf8_lossy(want);
    let g = String::from_utf8_lossy(got);
    let (wl, gl): (Vec<&str>, Vec<&str>) = (w.lines().collect(), g.lines().collect());
    let at = wl.iter().zip(gl.iter()).position(|(a, b)| a != b).unwrap_or(wl.len().min(gl.len()));
    panic!(
        "{what}: stdout differs from the interpreter at line {}: interpreter {:?}, {what} {:?} ({} and {} lines)",
        at + 1,
        wl.get(at),
        gl.get(at),
        wl.len(),
        gl.len()
    );
}

/// The value a printed Float reads back as: Caiman's spellings of the non-finite values, else Rust's parse.
fn read_back(s: &str) -> Option<f64> {
    match s {
        "NaN" => Some(f64::NAN),
        "inf" => Some(f64::INFINITY),
        "-inf" => Some(f64::NEG_INFINITY),
        _ => s.parse::<f64>().ok(),
    }
}

/// The printed text is the same number as `want`: equal bits, or both NaN.
fn same(printed: &str, want: f64) -> bool {
    match read_back(printed) {
        Some(v) if want.is_nan() => v.is_nan(),
        Some(v) => v.to_bits() == want.to_bits(),
        None => false,
    }
}

/// C1 and C2 over the corpus: interpreter, C at -O0 with sanitizers, and C at -O2 print the same bytes; every value reads back
/// as Rust's value of the same text, and sqrt and abs agree with Rust's.
#[test]
fn float_parity_161_corpus_matches_across_engines_and_rust() {
    let t0 = Instant::now();
    let dir = manifest_dir().join("tests/float_parity");
    let corpus_text = fs::read_to_string(dir.join("corpus.txt")).expect("tests/float_parity/corpus.txt exists");
    let corpus: Vec<&str> = corpus_text.lines().collect();
    assert!(corpus.len() >= CORPUS_MIN, "corpus has {} lines, need at least {CORPUS_MIN}", corpus.len());
    let mut distinct = corpus.clone();
    distinct.sort_unstable();
    distinct.dedup();
    assert_eq!(distinct.len(), corpus.len(), "corpus lines are not distinct");

    // parity.cm embeds exactly the corpus, in order (regenerate with tools/float_corpus_161.py if this fails).
    let prog = dir.join("parity.cm");
    let src = fs::read_to_string(&prog).expect("tests/float_parity/parity.cm exists");
    let embedded: Vec<&str> = src
        .lines()
        .filter_map(|l| l.trim_start().strip_prefix("pf_line(\"").and_then(|r| r.strip_suffix("\");")))
        .collect();
    assert!(embedded == corpus, "parity.cm does not embed corpus.txt; regenerate with tools/float_corpus_161.py");

    let scratch = common::private_dir(&manifest_dir().join("../scratch/lane161"), "parity");
    let interp = checked(&mut Command::new(BIN).arg(&prog), "the interpreter on parity.cm");

    let c_src = scratch.join("parity.c");
    checked(&mut Command::new(BIN).arg("--emit-c").arg(&prog).arg("-o").arg(&c_src), "--emit-c on parity.cm");

    let bin0 = scratch.join("parity_O0");
    checked(
        Command::new("gcc")
            .args(["-O0", "-fsanitize=address,undefined", "-Wall", "-Werror", "-DRT_FRAME_POISON", "-o"])
            .arg(&bin0)
            .arg(&c_src)
            .arg("-lm"),
        "gcc -O0 with ASan and UBSan",
    );
    let c0 = checked(&mut Command::new(&bin0).env("ASAN_OPTIONS", "detect_leaks=1"), "the C program at -O0 under ASan and UBSan");
    assert_same("the C program at -O0 under ASan and UBSan", &interp.stdout, &c0.stdout);

    let bin2 = scratch.join("parity_O2");
    checked(&mut Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-DRT_FRAME_POISON", "-o"]).arg(&bin2).arg(&c_src).arg("-lm"), "gcc -O2");
    let c2 = checked(&mut Command::new(&bin2), "the C program at -O2");
    assert_same("the C program at -O2", &interp.stdout, &c2.stdout);

    // Round trip: every corpus line is `<text> ok <value> <sqrt> <abs>` and each value is Rust's value of the same text.
    let out = String::from_utf8(interp.stdout).expect("the output is UTF-8");
    let mut lines = out.lines();
    let mut mismatches: Vec<String> = Vec::new();
    let mut values = 0usize;
    for text in &corpus {
        let line = lines.next().unwrap_or_else(|| panic!("no output line for corpus text {text:?}"));
        let toks: Vec<&str> = line.split_whitespace().collect();
        if toks.len() != 5 || toks[0] != *text || toks[1] != "ok" {
            mismatches.push(format!("{text}: line {line:?} is not `<text> ok <value> <sqrt> <abs>`"));
            continue;
        }
        let want: f64 = text.parse().unwrap_or_else(|e| panic!("Rust does not read the corpus text {text:?}: {e}"));
        for (what, printed, expect) in [("parse_float", toks[2], want), ("sqrt", toks[3], want.sqrt()), ("abs", toks[4], want.abs())] {
            values += 1;
            if !same(printed, expect) {
                mismatches.push(format!("{text}: {what} printed {printed:?}, Rust gives {expect:?}"));
            }
        }
    }
    for want in SPECIALS {
        let line = lines.next().unwrap_or_else(|| panic!("no output line for {want:?}"));
        if line != want {
            mismatches.push(format!("special line {line:?}, want {want:?}"));
        }
    }
    assert!(lines.next().is_none(), "the program printed more lines than the corpus and the specials");

    println!("float parity: {} corpus texts, {} values read back, mismatches: {}", corpus.len(), values, mismatches.len());
    assert!(mismatches.is_empty(), "{} mismatches, first ones: {:#?}", mismatches.len(), &mismatches[..mismatches.len().min(20)]);
    eprintln!("float parity: {:.1} s for the corpus test", t0.elapsed().as_secs_f64());
}

/// Lane 161 (B-677): the tie text prints the shortest digits with the last digit rounded half to even, in both engines.
#[test]
fn float_parity_161_tie_prints_the_same_in_both_engines() {
    let scratch = common::private_dir(&manifest_dir().join("../scratch/lane161"), "tie");
    let prog = scratch.join("tie_161.cm");
    fs::write(&prog, "fn main() {\n    print(82.999053955078125);\n}\n").expect("write the tie program");
    let interp = checked(&mut Command::new(BIN).arg(&prog), "the interpreter on the tie");
    assert_eq!(String::from_utf8_lossy(&interp.stdout), "82.99905395507812\n");
    let c = checked(&mut Command::new(BIN).arg("--run-c").arg(&prog).env_remove("CAIMAN_CFLAGS"), "--run-c on the tie");
    assert_eq!(String::from_utf8_lossy(&c.stdout), "82.99905395507812\n");
}

/// C2: a program that calls sqrt links with libm under the default C flags and under CAIMAN_CFLAGS=-O0.
#[test]
fn float_parity_161_sqrt_links_with_default_and_explicit_cflags() {
    let scratch = common::private_dir(&manifest_dir().join("../scratch/lane161"), "sqrt_link");
    let prog = scratch.join("sqrt_link_161.cm");
    fs::write(&prog, "fn main() {\n    print(sqrt(2.0));\n}\n").expect("write the sqrt program");
    let unset = checked(&mut Command::new(BIN).arg("--run-c").arg(&prog).env_remove("CAIMAN_CFLAGS"), "--run-c with CAIMAN_CFLAGS unset");
    assert_eq!(String::from_utf8_lossy(&unset.stdout), "1.4142135623730951\n");
    let o0 = checked(&mut Command::new(BIN).arg("--run-c").arg(&prog).env("CAIMAN_CFLAGS", "-O0"), "--run-c with CAIMAN_CFLAGS=-O0");
    assert_eq!(String::from_utf8_lossy(&o0.stdout), "1.4142135623730951\n");
}
