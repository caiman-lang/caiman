//! Lane 029, check C3: `decode` of a fixed-width integer field (the C runtime's `rt_dec_int`, now free of `__int128`)
//! equals the interpreter and an independent oracle at every width: bounds and their neighbours, signs, `-0`, leading
//! zeros, empty and malformed text, and values past 2^63, 2^64 and 2^100 (where the old accumulator stopped).
//!
//! One program per width (`struct Rec { a: T }`, `decode[Rec](raw_input(arg(0)))`) is emitted and compiled once
//! (`gcc -O2 -fsanitize=undefined`), then run for every text. Generated files go to `scratch/dec_edges/` (git-ignored).

use std::fs;
use std::path::PathBuf;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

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

/// The texts tried at a width.
fn texts(lo: i128, hi: i128) -> Vec<String> {
    let mut v: Vec<String> = vec![];
    for n in [lo, lo + 1, lo - 1, hi, hi - 1, hi + 1, 0, 1, -1, 127, 128, -128, -129, 255, 256, 65535, 65536, 1i128 << 31, 1i128 << 32, (1i128 << 63) - 1, 1i128 << 63, -(1i128 << 63), -(1i128 << 63) - 1, (1i128 << 64) - 1, 1i128 << 64, (1i128 << 64) + 1] {
        v.push(n.to_string());
    }
    v.push(format!("+{}", hi));
    for s in ["", "+", "-", "+-1", "--1", "1x", "x1", "1 ", " 1", "1.0", "0x10", "-0", "+0", "000", "0012", "-0012", "007", "99999999999999999999", "18446744073709551616", "18446744073709551615", "-18446744073709551615", "340282366920938463463374607431768211456", "99999999999999999999999999999999999999999999999999", "-99999999999999999999999999999999999999999999999999", "1267650600228229401496703205376", "1267650600228229401496703205377"] {
        v.push(s.to_string());
    }
    v
}

/// What the program must print: the value when the text is `[+-]digits` and in range, else `decode failed`.
fn oracle(t: &str, lo: i128, hi: i128) -> String {
    let body = t.strip_prefix('+').or_else(|| t.strip_prefix('-')).unwrap_or(t);
    let ok_text = !body.is_empty() && body.bytes().all(|b| b.is_ascii_digit());
    if !ok_text {
        return "decode failed".to_string();
    }
    match t.parse::<i128>() {
        Ok(n) if n >= lo && n <= hi => n.to_string(),
        _ => "decode failed".to_string(),
    }
}

fn run_width(ty: &str, bits: u32, signed: bool, scratch: &PathBuf) -> Vec<String> {
    let (lo, hi) = range(bits, signed);
    let src = format!("struct Rec {{\n    a: {ty},\n}}\npub fn main() {{\n    match decode[Rec](raw_input(arg(0))) {{\n        Ok(r) => print(r.a),\n        Err(_) => print(\"decode failed\"),\n    }}\n}}\n");
    let cm = scratch.join(format!("{ty}.cm"));
    let cp = scratch.join(format!("{ty}.c"));
    let bin = scratch.join(ty);
    fs::write(&cm, src).unwrap();
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&cm).arg("-o").arg(&cp).output().unwrap();
    assert!(emit.status.success(), "{ty}: --emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let text = fs::read_to_string(&cp).unwrap();
    assert!(!text.contains("__int128"), "{ty}: 128-bit type in the emitted C");
    let cc = Command::new("gcc").args(["-O2", "-fsanitize=undefined", "-fno-sanitize-recover=undefined", "-w", "-o"]).arg(&bin).arg(&cp).arg("-lm").output().unwrap();
    assert!(cc.status.success(), "{ty}: gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let mut bad = Vec::new();
    for t in texts(lo, hi) {
        let arg = format!("a={}", t);
        let interp = Command::new(BIN).env("CAIMAN_TRACE", "on").arg(&cm).arg(&arg).output().unwrap();
        let c = Command::new(&bin).env("CAIMAN_TRACE", "on").arg(&arg).env("UBSAN_OPTIONS", "halt_on_error=1").output().unwrap();
        let (io, co) = (String::from_utf8_lossy(&interp.stdout).to_string(), String::from_utf8_lossy(&c.stdout).to_string());
        // Lane 256 (D2): drop the one `trace: stack N MiB (path)` line the C program writes to stderr under CAIMAN_TRACE=on.
        let c_err: String = String::from_utf8_lossy(&c.stderr).lines().filter(|l| !l.starts_with("trace: stack ")).collect();
        let want = oracle(&t, lo, hi);
        let last = |s: &str| s.lines().filter_map(|l| l.split_once("prints: ").map(|x| x.1.to_string())).last().unwrap_or_default();
        let (li, lc) = (last(&io), last(&co));
        if li != want || lc != want || interp.status.code() != c.status.code() || !c_err.is_empty() {
            bad.push(format!("{ty} `{t}`: want `{want}`, interpreter `{li}` (exit {:?}), C `{lc}` (exit {:?}) {}", interp.status.code(), c.status.code(), c_err));
        }
    }
    bad
}

#[test]
fn decode_of_fixed_width_ints_matches_the_interpreter_and_the_oracle_at_every_width() {
    let scratch = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/dec_edges");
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
