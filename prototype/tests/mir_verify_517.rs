//! Lane 517 (lane 502v FINDINGS 502v-1 and 502v-2): the MIR verifier gives the same verdict at `CAIMAN_MIR_OPT=0` and `1`.
//! The programs are written under the target directory (a tracked `.cm` that exits 3 would fail `mir_diff` and `diff_c_mir`,
//! which run every tracked program: DECISIONS 117.517 D3). Each refused program is run through the four commands that
//! verify (`--run-mir`, `--emit-mir`, `--emit-c --from-mir`, `--mir-stats`) at both levels.
//! Six of the programs (family_b_b01 to b05 and family_a_a07) are refused by the front end since lane 578 (E0118 and E0104),
//! before any MIR is built: ruling 118.50 and its addendum give those six tests the form of `refused_by_front_end`
//! (exit 1, the code and its text). The MIR verifier's verdict on their MIR stays pinned in prototype/src/mir_own_tests.rs
//! (`lower_unchecked_517` and `refused_the_same_unchecked_517`).

use std::path::PathBuf;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

const HEAD: &str = "fn ln(b: borrow Bytes): Int { bytes_len(b) }\n\
unique type R { buf: Bytes }\n\
fn mkr(i: Int): R { R { buf: bytes_new(4 + i) } }\n\
fn eatr(n: R): Int { bytes_len(n.buf) }\n";

const NODE: &str = "unique type N { buf: Bytes, next: Option[N] }\n\
fn mkn(i: Int): N { N { buf: bytes_new(4 + i), next: None } }\n\
fn eatn(n: N): Int { bytes_len(n.buf) }\n";

/// A program written to the scratch directory of this test target; returns its path.
fn write(name: &str, head: &str, body: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mir_verify_517");
    std::fs::create_dir_all(&dir).expect("scratch directory");
    let p = dir.join(format!("{}.cm", name));
    std::fs::write(&p, format!("{}{}\n", head, body)).expect("write probe");
    p
}

fn run(args: &[&str], file: &PathBuf, level: &str) -> Output {
    Command::new(BIN).args(args).arg(file).env("CAIMAN_MIR_OPT", level).output().expect("run caiman-proto")
}

/// The `mir verify:` lines of stderr.
fn verify_lines(o: &Output) -> Vec<String> {
    String::from_utf8_lossy(&o.stderr).lines().filter(|l| l.starts_with("mir verify: ")).map(str::to_string).collect()
}

fn stats_errors(file: &PathBuf, level: &str) -> u32 {
    let o = run(&["--mir-stats"], file, level);
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    let tail = out.split("verify_errors=").nth(1).unwrap_or_else(|| panic!("no verify_errors in: {}", out));
    tail.split(|c: char| !c.is_ascii_digit()).next().unwrap().parse().expect("number")
}

const COMMANDS: [&[&str]; 3] = [&["--run-mir"], &["--emit-mir"], &["--emit-c", "--from-mir"]];

/// Every command exits 3 at both levels with the same `mir verify:` lines, each naming `verb` and R-VAR-4;
/// `--mir-stats` counts errors at both levels.
fn refused(name: &str, head: &str, body: &str, verb: &str) {
    let file = write(name, head, body);
    for cmd in COMMANDS {
        let o0 = run(cmd, &file, "0");
        let o1 = run(cmd, &file, "1");
        for (level, o) in [("0", &o0), ("1", &o1)] {
            let err = String::from_utf8_lossy(&o.stderr).to_string();
            assert_eq!(o.status.code(), Some(3), "{} {:?} at CAIMAN_MIR_OPT={}: stderr {}", name, cmd, level, err);
            let lines = verify_lines(o);
            assert!(!lines.is_empty(), "{} {:?} at {}: no `mir verify:` line: {}", name, cmd, level, err);
            for l in &lines {
                assert!(l.contains(&format!(" is {} while the view ", verb)) && l.ends_with("(R-VAR-4)"), "{} {:?} at {}: {}", name, cmd, level, l);
            }
            assert!(o.stdout.is_empty(), "{} {:?} at {}: wrote to stdout", name, cmd, level);
        }
        assert_eq!(verify_lines(&o0), verify_lines(&o1), "{} {:?}: the two levels print different lines", name, cmd);
    }
    for level in ["0", "1"] {
        assert!(stats_errors(&file, level) > 0, "{} --mir-stats at CAIMAN_MIR_OPT={}: verify_errors is 0", name, level);
    }
}

/// Ruling 118.50 (and its addendum): the front end refuses the program (lane 578), so every command at both levels, `--mir-stats`
/// included, exits 1 with `error[code]:` and `text` on stderr and nothing on stdout. The verifier's verdict on the MIR of these programs
/// is pinned in prototype/src/mir_own_tests.rs (`refused_the_same_unchecked_517`).
fn refused_by_front_end(name: &str, head: &str, body: &str, code: &str, text: &str) {
    let file = write(name, head, body);
    let mut commands: Vec<&[&str]> = COMMANDS.to_vec();
    commands.push(&["--mir-stats"]);
    for cmd in commands {
        for level in ["0", "1"] {
            let o = run(cmd, &file, level);
            let err = String::from_utf8_lossy(&o.stderr).to_string();
            assert_eq!(o.status.code(), Some(1), "{} {:?} at CAIMAN_MIR_OPT={}: stderr {}", name, cmd, level, err);
            assert!(err.contains(&format!("error[{}]:", code)) && err.contains(text), "{} {:?} at {}: expected `{}` with `{}`: {}", name, cmd, level, code, text, err);
            assert!(o.stdout.is_empty(), "{} {:?} at {}: wrote to stdout", name, cmd, level);
        }
    }
}

#[test]
fn family_a_a01_a_view_of_a_dropped_owner_is_refused_at_both_levels() {
    refused("a01", HEAD, "pub fn main() { let c = 1; let x = { let w = { mkr(1) }.buf; let v = if c > 0 { w } else { w }; print(ln(w)); v }; print(ln(x)); }", "dropped");
}

#[test]
fn family_a_a02_without_braces() {
    refused("a02", HEAD, "pub fn main() { let c = 1; let x = { let w = mkr(1).buf; let v = if c > 0 { w } else { w }; print(ln(w)); v }; print(ln(x)); }", "dropped");
}

#[test]
fn family_a_a03_an_arena_owner() {
    refused(
        "a03",
        HEAD,
        "pub fn main() { let c = 1; let x = { let w = arena ar budget 10 { mkr(1).buf }; let v = if c > 0 { w } else { w }; print(ln(w)); v }; let y = x; print(ln(x), ln(y)); }",
        "dropped",
    );
}

#[test]
fn family_a_a04_a_loop_and_a_match() {
    let body = "pub fn main() { let c = 1; var i = 0; while i < 3 { let x = { let w = { mkn(i) }.buf; let v = match c { 1 => w, _ => w }; print(ln(w)); v }; print(ln(x)); i = i + 1; } }";
    refused("a04", &format!("{}{}", HEAD, NODE), body, "dropped");
}

#[test]
fn family_a_a05_in_a_function() {
    refused(
        "a05",
        HEAD,
        "fn g(c: Int): Int { let x = { let w = mkr(1).buf; let v = if c > 0 { w } else { w }; print(ln(w)); v }; ln(x) }\npub fn main() { print(g(1)); }",
        "dropped",
    );
}

#[test]
fn family_a_a06_a_match_of_three_arms() {
    refused("a06", HEAD, "pub fn main() { let c = 2; let x = { let w = mkr(1).buf; let v = match c { 1 => w, 2 => w, _ => w }; print(ln(w)); v }; print(ln(x)); }", "dropped");
}

#[test]
fn family_b_b01_a_view_of_a_moved_parameter_field() {
    refused_by_front_end("b01", HEAD, "fn f(n: R): Int { let a = arena ar budget 10 { n.buf }; let s = eatr(n); s + ln(a) }\npub fn main() { print(f(R { buf: bytes_new(5) })); }", "E0118", "is moved while the borrow `a` of it is in scope");
}

#[test]
fn family_b_b02_a_view_of_a_moved_local() {
    refused_by_front_end(
        "b02",
        &format!("{}{}", HEAD, NODE),
        "pub fn main() { let nd = N { buf: bytes_new(4), next: None }; let a = arena ar budget 10 { nd.buf }; print(eatn(nd)); print(ln(a)); }",
        "E0118", "is moved while the borrow `a` of it is in scope",
    );
}

#[test]
fn family_b_b03_a_view_of_a_moved_node_parameter() {
    refused_by_front_end("b03", &format!("{}{}", HEAD, NODE), "fn f(n: N): Int { let a = arena ar budget 10 { n.buf }; let s = eatn(n); s + ln(a) }\npub fn main() { print(f(mkn(1))); }", "E0118", "is moved while the borrow `a` of it is in scope");
}

const QREC: &str = "unique type Q { r: R, k: Int }\nfn mkq(i: Int): Q { Q { r: R { buf: bytes_new(4 + i) }, k: i } }\nfn eatq(n: Q): Int { bytes_len(n.r.buf) }\n";

// The join through an owned temporary: an `arena` tail whose arms read the same field (Sonnet validation of lane 517).
#[test]
fn family_b_b04_an_if_join_in_an_arena_tail_over_a_moved_parameter() {
    refused_by_front_end("b04", HEAD, "fn f(n: R, c: Int): Int { let a = arena ar budget 10 { if c > 0 { n.buf } else { n.buf } }; let s = eatr(n); s + ln(a) }\npub fn main() { print(f(mkr(1), 1)); }", "E0118", "is moved while the borrow `a` of it is in scope");
}

#[test]
fn family_b_b05_a_three_arm_match_in_an_arena_tail_over_a_field_of_a_field() {
    refused_by_front_end(
        "b05",
        &format!("{}{}", HEAD, QREC),
        "fn f(q: Q, c: Int): Int { let a = arena ar budget 10 { match c { 1 => q.r.buf, 2 => q.r.buf, _ => q.r.buf } }; let s = eatq(q); s + ln(a) }\npub fn main() { print(f(mkq(1), 1)); }",
        "E0118", "is moved while the borrow `a` of it is in scope",
    );
}

#[test]
fn family_a_a07_an_arena_join_view_leaves_the_block_that_owns_its_record() {
    refused_by_front_end(
        "a07",
        &format!("{}{}", HEAD, QREC),
        "pub fn main() { let c = 1; let x = { let q = mkq(1); let a = arena ar budget 10 { if c > 0 { q.r.buf } else { q.r.buf } }; a }; print(ln(x)); }",
        "E0104", "a borrow of `q`, declared in this block, is the block's value",
    );
}

/// Pins: programs that verify at both levels still do, with the lines of the interpreter.
#[test]
fn pins_accepted_programs_still_run_at_both_levels() {
    let pins = [
        ("ok1", "pub fn main() { let c = 1; let x = { let w = mkr(1).buf; let v = if c > 0 { w } else { w }; ln(v) + ln(w) }; print(x); }", "10\n"),
        ("ok2", "pub fn main() { let c = 1; let w = mkr(1).buf; let v = if c > 0 { w } else { w }; print(ln(v)); print(ln(w)); }", "5\n5\n"),
        ("ok3", "pub fn main() { let c = 1; let w = mkr(1).buf; let v = match c { 1 => w, _ => w }; print(ln(w)); print(ln(v)); }", "5\n5\n"),
    ];
    for (name, body, want) in pins {
        let file = write(name, HEAD, body);
        let plain = Command::new(BIN).arg(&file).output().expect("interpreter");
        assert_eq!(String::from_utf8_lossy(&plain.stdout), want, "{}: interpreter", name);
        for level in ["0", "1"] {
            let o = run(&["--run-mir"], &file, level);
            assert_eq!(o.status.code(), Some(0), "{} at {}: {}", name, level, String::from_utf8_lossy(&o.stderr));
            assert_eq!(String::from_utf8_lossy(&o.stdout), want, "{} at {}", name, level);
            assert_eq!(run(&["--emit-mir"], &file, level).status.code(), Some(0), "{} --emit-mir at {}", name, level);
            assert_eq!(stats_errors(&file, level), 0, "{} --mir-stats at {}", name, level);
        }
    }
}
