//! Lane 592 C1 checks (B-1928, ruling 118.59; lane 587's FINDING 6): templower's `consumer` binds an inert operand first when an operand
//! hoisted above it moves a name it reads. In `g4(m.k, take_k(m), mkn(n).buf)` the bound operand `take_k(m)` runs before the call
//! reads `m.k`, so check 2 refuses the normal form (E0102 on `m`) and restores the whole function as written; lane 576's
//! `let t = r?.buf; let x = t;` beside it then prints wrong lengths from C with no sanitizer report, and the MIR verifier refuses the
//! program. The fix binds `m.k` first, in order, so the function keeps its normal form.
//!
//! Each `tests/programs/tmp592_*.cm` (or `.cm.in`, copied into `scratch/leak_592/` first as leak_576.rs's `main_order_legs_in` does) is
//! one pin of the lane's data (lanes/queue/592-data) and has no loop. Its test asserts, with every failing leg listed in one message:
//!
//! - the interpreter with no trace prints the stdout of main (the README's lines, one value per line);
//! - with the trace on, C at `-O0` and `-O2` with the diff_c.rs flags (`-DRT_FRAME_POISON -fsanitize=undefined,address -Wall -Werror`),
//!   run with `ASAN_OPTIONS=detect_leaks=1`, prints the interpreter's stdout and exit status with no sanitizer report;
//! - `--run-mir` at `CAIMAN_MIR_OPT=0` and `=1` agrees with the interpreter, and `--mir-stats` reports `verify_errors=0`;
//! - `CAIMAN_TEMPS=report caiman-proto --emit-c` prints exactly the `temps: fn ..: N temporaries` line of the pin, so no function is
//!   restored as written.
//!
//! The pins have no `let n = 200;` loop, so there is no live-count leg. Generated files go to `scratch/leak_592/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const REPORTS: [&str; 3] = ["runtime error:", "AddressSanitizer", "LeakSanitizer"];
/// Pins whose MIR leg says `not lowered to MIR yet` (none: tmp592_06 was unlocked by B-692).
const NOT_LOWERED: &[&str] = &[];

fn scratch() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/leak_592");
    fs::create_dir_all(&dir).expect("create scratch/leak_592");
    dir
}

/// The path of pin `tmp592_<name>`: `tests/programs/tmp592_<name>.cm`, or, when only `.cm.in` exists (outside the corpus walks, ruling
/// 118.51's form), a copy of it in `scratch/leak_592/`.
fn program(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/programs");
    let cm = dir.join(format!("tmp592_{name}.cm"));
    if cm.exists() {
        return cm;
    }
    let copy = scratch().join(format!("tmp592_{name}.cm"));
    fs::copy(dir.join(format!("tmp592_{name}.cm.in")), &copy).expect("copy the .cm.in program");
    copy
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).to_string()
}

fn head(s: &str, n: usize) -> String {
    s.chars().take(n).collect::<String>().replace('\n', "|")
}

fn tool(args: &[&str], envs: &[(&str, &str)], src: &Path) -> Output {
    Command::new(BIN).env("CAIMAN_TRACE", "on").envs(envs.iter().copied()).args(args).arg(src).output().expect("run caiman-proto")
}

struct Want {
    stdout: String,
    code: Option<i32>,
}

fn interpreter(name: &str) -> Want {
    let out = tool(&[], &[], &program(name));
    assert!(out.status.success(), "{name}: the interpreter failed: {}", head(&text(&out.stderr), 300));
    Want { stdout: text(&out.stdout), code: out.status.code() }
}

/// Emits the C of `src` into `scratch/leak_592/<stem>.c`, builds it with `flags`, and returns the binary path.
fn build(src: &Path, stem: &str, flags: &[&str]) -> Result<PathBuf, String> {
    let dir = scratch();
    let c = dir.join(format!("{stem}.c"));
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(src).arg("-o").arg(&c).output().expect("run --emit-c");
    if !emit.status.success() {
        return Err(format!("--emit-c failed: {}", head(&text(&emit.stderr), 300)));
    }
    let bin = dir.join(stem);
    let cc = Command::new("gcc").args(flags).arg("-o").arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    let _ = fs::remove_file(&c);
    if cc.status.success() { Ok(bin) } else { Err(format!("gcc failed: {}", head(&text(&cc.stderr), 300))) }
}

/// The C of the program under the diff_c.rs sanitizer flags at `opt`, run with leak detection: stdout and exit status of the
/// interpreter's, no report.
fn c_leg(name: &str, opt: &str, want: &Want) -> Result<(), String> {
    let stem = format!("{}_san{}", &name[..2], opt.trim_start_matches('-'));
    let flags = [opt, "-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-Wall", "-Werror"];
    let bin = build(&program(name), &stem, &flags)?;
    let out = Command::new(&bin)
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .env("CAIMAN_TRACE", "on")
        .env("CAIMAN_STACK_MB", "1024")
        .output()
        .expect("run the program");
    let _ = fs::remove_file(&bin);
    let stderr = text(&out.stderr);
    if let Some(report) = REPORTS.iter().find(|m| stderr.contains(*m)) {
        return Err(format!("C {opt}: sanitizer report `{report}`: {}", head(&stderr, 200)));
    }
    if text(&out.stdout) != want.stdout || out.status.code() != want.code {
        return Err(format!("C {opt}: stdout or exit differs from the interpreter's (exit {:?}): {}", out.status.code(), head(&text(&out.stdout), 120)));
    }
    Ok(())
}

/// `--run-mir` at `mir_opt` prints the interpreter's stdout and exits as it does, or says `not lowered to MIR yet` (`NOT_LOWERED`).
fn mir_leg(name: &str, mir_opt: &str, want: &Want) -> Result<(), String> {
    let out = tool(&["--run-mir"], &[("CAIMAN_MIR_OPT", mir_opt)], &program(name));
    let stderr = text(&out.stderr);
    if NOT_LOWERED.contains(&name) {
        let said = stderr.contains("not lowered to MIR yet");
        return if said { Ok(()) } else { Err(format!("MIR opt {mir_opt}: no `not lowered to MIR yet` message: {}", head(&stderr, 200))) };
    }
    if text(&out.stdout) != want.stdout || out.status.code() != want.code {
        return Err(format!("MIR opt {mir_opt}: exit {:?}, stdout {}; stderr {}", out.status.code(), head(&text(&out.stdout), 80), head(&stderr, 160)));
    }
    Ok(())
}

/// `--mir-stats` reports `verify_errors=0`.
fn verify_leg(name: &str) -> Result<(), String> {
    if NOT_LOWERED.contains(&name) {
        return Ok(());
    }
    let out = tool(&["--mir-stats"], &[], &program(name));
    let stdout = text(&out.stdout);
    let errors = match stdout.split("verify_errors=").nth(1).and_then(|r| r.split(' ').next()) {
        Some(e) => e.trim().to_string(),
        None => "none".to_string(),
    };
    if errors == "0" { Ok(()) } else { Err(format!("--mir-stats: verify_errors={errors}: {}", head(&text(&out.stderr), 120))) }
}

/// `CAIMAN_TEMPS=report caiman-proto --emit-c` prints exactly `want` among its lines.
fn temps_line_leg(name: &str, want: &str) -> Result<(), String> {
    let c = scratch().join(format!("{}_temps_line.c", &name[..2]));
    let out = Command::new(BIN).env("CAIMAN_TEMPS", "report").arg("--emit-c").arg(program(name)).arg("-o").arg(&c).output().expect("run --emit-c");
    let _ = fs::remove_file(&c);
    let stderr = text(&out.stderr);
    if stderr.lines().any(|l| l == want) {
        eprintln!("{name}: CAIMAN_TEMPS=report: {want}");
        Ok(())
    } else {
        Err(format!("CAIMAN_TEMPS=report: no line `{want}`: {}", head(&stderr, 200)))
    }
}

/// All legs of one pin; every failing leg is in the message. The interpreter with no trace prints `expect` (main's stdout, one value per
/// line); with the trace on, C at -O0 and -O2, `--run-mir` at both levels and `--mir-stats` agree with it; `temps` is the exact report line.
fn pin_legs(name: &str, expect: &str, temps: &str) {
    let plain = Command::new(BIN).env_remove("CAIMAN_TRACE").env_remove("CAIMAN_TEMPS").arg(program(name)).output().expect("run caiman-proto");
    let mut bad: Vec<String> = Vec::new();
    if !plain.status.success() || text(&plain.stdout) != expect {
        bad.push(format!("interpreter: exit {:?}, stdout {} (main's: {})", plain.status.code(), head(&text(&plain.stdout), 80), head(expect, 80)));
    }
    let want = interpreter(name);
    for opt in ["-O0", "-O2"] {
        bad.extend(c_leg(name, opt, &want).err());
    }
    for mir_opt in ["0", "1"] {
        bad.extend(mir_leg(name, mir_opt, &want).err());
    }
    bad.extend(verify_leg(name).err());
    bad.extend(temps_line_leg(name, temps).err());
    assert!(bad.is_empty(), "{name}: {} failing leg(s):\n  {}", bad.len(), bad.join("\n  "));
}

const GO2: &str = "temps: fn go: 2 temporaries";

/// FINDING 6 (587b's e06c): `g4(m.k, take_k(m), (if c { mkn(n) } else { u }).buf)` beside `let t = r?.buf; let x = t;`. The base is right
/// (one temporary); lane 587's head restored `go` (C `732 954 -1`, verifier refusal). The bound `take_k(m)` moves `m`, which the earlier
/// inert `m.k` reads, so `m.k` is bound first.
#[test]
fn tmp592_01_bound_operand_moves_the_name_beside_a_name_arm_and_try() {
    pin_legs("01_bound_operand_moves_the_name_beside_a_name_arm_and_try", "737\n961\n-1\n", GO2);
}

/// 587b's e06d, main's own bug: the same with a call base `mkn(n).buf` (C `732 954 -1` on the base).
#[test]
fn tmp592_02_bound_operand_moves_the_name_beside_a_call_base_and_try() {
    pin_legs("02_bound_operand_moves_the_name_beside_a_call_base_and_try", "737\n961\n-1\n", GO2);
}

/// A method call operand `w.eat(m)` that moves `m` (C `982 1224 -1` on the base).
#[test]
fn tmp592_03_method_call_operand_moves_the_name() {
    pin_legs("03_method_call_operand_moves_the_name", "987\n1231\n-1\n", GO2);
}

/// A `match` operand whose arms move `m` (C `742 964 -1` on the base).
#[test]
fn tmp592_04_match_operand_moves_the_name() {
    pin_legs("04_match_operand_moves_the_name", "747\n971\n-1\n", GO2);
}

/// A block operand that moves `m` (C `742 964 -1` on the base).
#[test]
fn tmp592_05_block_operand_moves_the_name() {
    pin_legs("05_block_operand_moves_the_name", "747\n971\n-1\n", GO2);
}

/// `v[0]` is an index read, never inert, so it is bound already and the pin is right on the base and under MIR (B-692).
#[test]
fn tmp592_06_index_read_of_the_moved_name_is_bound_already() {
    pin_legs("06_index_read_of_the_moved_name_is_bound_already", "637\n861\n-1\n", GO2);
}

/// An inert record literal operand `P { a: m.k, z: 4 }` that reads `m` (C `736 958 -1` on the base).
#[test]
fn tmp592_07_record_literal_operand_reads_the_moved_name() {
    pin_legs("07_record_literal_operand_reads_the_moved_name", "741\n965\n-1\n", GO2);
}

/// A trait method call as the consumer, `w.g4m(m.k, take_k(m), mkn(n).buf)`, is checked on copies (`rekey_temp_copies` moves its facts to
/// the originals; C `757 981 -1` on the base).
#[test]
fn tmp592_08_method_consumer_whose_bound_operand_moves_the_name() {
    pin_legs("08_method_consumer_whose_bound_operand_moves_the_name", "762\n988\n-1\n", GO2);
}

/// 587b's e06, no `r?.buf`, in `f`: right on every engine, but lane 587's head restores `f` (`as written (E0102 ..)`), so only the report
/// line differs.
#[test]
fn tmp592_09_bound_operand_moves_the_name_beside_a_name_arm() {
    pin_legs("09_bound_operand_moves_the_name_beside_a_name_arm", "287\n397\n", "temps: fn f: 1 temporaries");
}

/// `gq(m.k, Q { n: m, j: w.k }, take_k(w), mkn(n).buf)`: the literal moves `m` and reads `w`, before the bound `take_k(w)`, so once the
/// rule binds the literal, `m.k` before it is bound too (C `6749 8973 -1` on the base).
#[test]
fn tmp592_10_literal_operand_moves_one_name_and_reads_another() {
    pin_legs("10_literal_operand_moves_one_name_and_reads_another", "6754\n8980\n-1\n", GO2);
}

/// `g4(w.k, take_k(m), mkn(n).buf)`: nothing moves `w`, so `w.k` stays in the call; right on the base and on the head.
#[test]
fn tmp592_11_read_of_a_name_nothing_moves_stays_in_the_call() {
    pin_legs("11_read_of_a_name_nothing_moves_stays_in_the_call", "844\n1070\n-1\n", GO2);
}
