//! Lane 587 C1 checks (B-1928, ruling 118.38, the normal form of value expressions): a field or index read of a value expression whose
//! roots are only names its own evaluation moves (`(if c { mkn(i) } else { m }).buf`, `(match .. { .. => m, .. }).buf`, `{ m }.buf`) is a
//! temporary, so templower binds it by a hidden `let` before every engine sees it, as it does the named twin
//! `let h = if c { mkn(i) } else { m }; let t = h.buf;`. Before it, the C of such a read freed the moved node twice (a heap-use-after-free
//! at -O0 and -O2 and a double free in the plain build). Each `tests/programs/tmp587_*.cm` is a loop program of the lane's data (x1928c,
//! x1928e, b1928_a, b1928_b) or a shape of its goal (D4), and its test asserts, with every failing leg listed in one message:
//!
//! - the C of `--emit-c`, built with gcc at `-O0` and at `-O2` with the diff_c.rs flags (`-DRT_FRAME_POISON
//!   -fsanitize=undefined,address -Wall -Werror`) and run with leak detection, has the interpreter's stdout and exit status and no
//!   sanitizer report (`runtime error:`, `AddressSanitizer`, `LeakSanitizer`);
//! - `--run-mir` at `CAIMAN_MIR_OPT=0` and `=1` prints the interpreter's stdout with its exit status (a program of `NOT_LOWERED` must
//!   say `not lowered to MIR yet` instead), and `--mir-stats` reports `verify_errors=0` (not asked of `NOT_LOWERED`);
//! - the live blocks of its C (`gcc -O2 -Wall -Werror`, `CAIMAN_STATS=1`) at n=200 and n=400 equal each other and equal those of its
//!   control (`tmp587_ctl*.cm`: the same prelude and loop, the base bound by a hand-named `let`), which leaves the runtime's baseline;
//! - for tmp587_01 to tmp587_08, `CAIMAN_TEMPS=report caiman-proto --emit-c` prints a `temps: fn main: N temporaries` line with N of at
//!   least 1 (the base has no line: the checker recorded no temporary); tmp587_07 pins `1 temporaries` exactly.
//!
//! Fix round 1 (587b, ruling 118.57): tmp587_12 to tmp587_14 have no loop. Each is a function with lane 576's `r?.buf` temporary and an
//! operand that reads a name a later base moves (587x V2's p07_combined, p07_base_class and q06). Its test pins the stdout to main's,
//! then runs the C, MIR and verify legs and checks the exact report line. Before the fix, check 2 restored `go` as written. That made C
//! print `90 98 -1` and the MIR verifier refuse the program.
//!
//! tmp587_ctl, tmp587_10 and tmp587_11 (x1928d, the plain-record twins x1928f and b1928_b) are right on the base and stay right: no
//! temporaries leg. Base (before the fix of lane 587): tmp587_01 to tmp587_03 fail with a sanitizer report, an abort or live blocks
//! above the control's. Generated files go to `scratch/leak_587/` (git-ignored) and are removed after each leg.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const COUNT_LINE: &str = "let n = 200;";
const REPORTS: [&str; 3] = ["runtime error:", "AddressSanitizer", "LeakSanitizer"];
/// Control programs whose MIR leg is not exercised (`01_b1928_a_vec_prelude` and `09_vec_index_name_arm` were unlocked by B-692 and now run `--run-mir`).
const NOT_LOWERED: &[&str] = &["ctl_01", "ctl_09"];

/// What the interpreter prints for a program, and how it exits.
struct Want {
    stdout: String,
    code: Option<i32>,
}

fn scratch() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/leak_587");
    fs::create_dir_all(&dir).expect("create scratch/leak_587");
    dir
}

fn program(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/programs").join(format!("tmp587_{name}.cm"))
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

fn interpreter(name: &str) -> Want {
    let out = tool(&[], &[], &program(name));
    assert!(out.status.success(), "{name}: the interpreter failed: {}", head(&text(&out.stderr), 300));
    Want { stdout: text(&out.stdout), code: out.status.code() }
}

/// Emits the C of `src` into `scratch/leak_587/<name>_<tag>.c`, builds it with `flags`, and returns the binary path.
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
    let stem = format!("{name}_san{}", opt.trim_start_matches('-'));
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

/// The live blocks at exit of the C of the program at `src` with its loop count set to `n` (`gcc -O2 -Wall -Werror`, `CAIMAN_STATS=1`).
fn live(src: &Path, name: &str, n: u32) -> Result<u64, String> {
    let body = fs::read_to_string(src).expect("read the program");
    assert!(body.contains(COUNT_LINE), "{} has no `{COUNT_LINE}` line to set the count", src.display());
    let prog = scratch().join(format!("{name}_{n}.cm"));
    fs::write(&prog, body.replace(COUNT_LINE, &format!("let n = {n};"))).expect("write the program");
    let bin = build(&prog, &format!("{name}_{n}"), &["-O2", "-Wall", "-Werror"]);
    let _ = fs::remove_file(&prog);
    let out = Command::new(bin?.as_path()).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run the program");
    let _ = fs::remove_file(scratch().join(format!("{name}_{n}")));
    let stderr = text(&out.stderr);
    if !out.status.success() {
        return Err(format!("{name} at n={n}: exit {:?}: {}", out.status.code(), head(&stderr, 200)));
    }
    let line = stderr.lines().find(|l| l.starts_with("stats:")).ok_or_else(|| format!("{name} at n={n}: no stats line"))?;
    line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).and_then(|v| v.parse().ok()).ok_or_else(|| format!("{name} at n={n}: no live count"))
}

/// The live blocks of `name` at n=200 and n=400 equal each other and the control's.
fn live_leg(name: &str, control: &str) -> Result<(), String> {
    let (small, large) = (live(&program(name), name, 200)?, live(&program(name), name, 400)?);
    let (ctl_small, ctl_large) = (live(&program(control), &format!("{name}__{control}"), 200)?, live(&program(control), &format!("{name}__{control}"), 400)?);
    eprintln!("{name}: n=200 live={small}; n=400 live={large}; control {control}: n=200 live={ctl_small}; n=400 live={ctl_large}");
    if small != large || (small, large) != (ctl_small, ctl_large) {
        return Err(format!("live blocks n=200: {small}, n=400: {large}; control {control}: {ctl_small} and {ctl_large}"));
    }
    Ok(())
}

/// `CAIMAN_TEMPS=report caiman-proto --emit-c` names function `func` with at least one temporary (`temps: fn main: N temporaries`): the
/// checker recorded the base of the field or index read as a temporary, so templower wrote it as its named twin.
fn temps_leg(name: &str, func: &str) -> Result<(), String> {
    let c = scratch().join(format!("{name}_temps.c"));
    let out = Command::new(BIN).env("CAIMAN_TEMPS", "report").arg("--emit-c").arg(program(name)).arg("-o").arg(&c).output().expect("run --emit-c");
    let _ = fs::remove_file(&c);
    let stderr = text(&out.stderr);
    let prefix = format!("temps: fn {func}: ");
    let count = stderr.lines().find_map(|l| l.strip_prefix(prefix.as_str())).and_then(|r| r.split(' ').next()).and_then(|v| v.parse::<u64>().ok());
    match count {
        Some(n) if n >= 1 => {
            eprintln!("{name}: CAIMAN_TEMPS=report: fn {func}: {n} temporaries");
            Ok(())
        }
        _ => Err(format!("CAIMAN_TEMPS=report: no `temps: fn {func}: N temporaries` line: {}", head(&stderr, 200))),
    }
}

/// `CAIMAN_TEMPS=report caiman-proto --emit-c` prints exactly `want` among its lines: pins the restore line of a function that check 2
/// puts back as written.
fn temps_line_leg(name: &str, want: &str) -> Result<(), String> {
    let c = scratch().join(format!("{name}_temps_line.c"));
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

/// All legs of one program; a loop program (a `let n = 200;` line) names its control, and `temps` names the function whose temporaries
/// the report must count. Every failing leg is in the message.
fn legs(name: &str, control: &str, temps: Option<&str>) {
    legs_with(name, control, temps.map(|func| temps_leg(name, func)));
}

/// `legs` with the result of the report leg already computed (`None`: no report leg).
fn legs_with(name: &str, control: &str, temps: Option<Result<(), String>>) {
    let is_loop = fs::read_to_string(program(name)).expect("read the program").contains(COUNT_LINE);
    assert!(is_loop, "{name}: every tmp587 program is a loop program with a `{COUNT_LINE}` line");
    let want = interpreter(name);
    let mut bad: Vec<String> = Vec::new();
    for opt in ["-O0", "-O2"] {
        bad.extend(c_leg(name, opt, &want).err());
    }
    for mir_opt in ["0", "1"] {
        bad.extend(mir_leg(name, mir_opt, &want).err());
    }
    bad.extend(verify_leg(name).err());
    bad.extend(live_leg(name, control).err());
    if let Some(r) = temps {
        bad.extend(r.err());
    }
    assert!(bad.is_empty(), "{name}: {} failing leg(s):\n  {}", bad.len(), bad.join("\n  "));
}

// The programs of the name arm: the `if`, the `match` and the block that move `m`.

#[test]
fn tmp587_01_b1928_a_vec_prelude_if_name_arm() {
    legs("01_b1928_a_vec_prelude", "ctl_01", Some("main"));
}

#[test]
fn tmp587_02_if_name_arm_x1928c() {
    legs("02_if_name_arm", "ctl", Some("main"));
}

#[test]
fn tmp587_03_match_name_arm_x1928e() {
    legs("03_match_name_arm", "ctl", Some("main"));
}

#[test]
fn tmp587_04_block_yields_a_moved_name() {
    legs("04_block_yields_moved_name", "ctl", Some("main"));
}

#[test]
fn tmp587_05_match_with_two_name_arms_and_a_call_arm() {
    legs("05_match_two_name_arms", "ctl", Some("main"));
}

#[test]
fn tmp587_06_name_arm_as_a_borrow_argument() {
    legs("06_borrow_argument", "ctl", Some("main"));
}

/// The form `g(m.k, (if c { mkn(i) } else { m }).buf)`: templower's consumer binds `m.k` before the hidden `let` that moves `m` (fix round
/// 1, ruling 118.57), so check 2 accepts the normal form and the report counts the one temporary. Before the fix the line was
/// `as written (E0102 at line 12, not on a tmp# name)`.
#[test]
fn tmp587_07_earlier_operand_reads_the_moved_name() {
    let name = "07_earlier_operand_reads_moved_name";
    let line = temps_line_leg(name, "temps: fn main: 1 temporaries");
    legs_with(name, "ctl", Some(line));
}

#[test]
fn tmp587_08_holder_name_arm() {
    legs("08_holder_arm", "ctl_08", Some("main"));
}

#[test]
fn tmp587_09_vec_index_read_of_a_name_arm() {
    legs("09_vec_index_name_arm", "ctl_09", None);
}

// No-change pins: right on the base and on the head.

#[test]
fn tmp587_10_plain_record_if_name_arm_x1928f() {
    legs("10_record_if_name_arm", "ctl", None);
}

#[test]
fn tmp587_11_plain_record_twin_b1928_b() {
    legs("11_record_twin_b1928_b", "ctl", None);
}

/// The named twin itself (x1928d), against its own control: itself.
#[test]
fn tmp587_ctl_named_twin_x1928d() {
    legs("ctl", "ctl", None);
}

// Fix round 1 (587b, ruling 118.57): an operand before a temporary that reads a name the temporary's base moves is bound first.

/// A program with no loop: the interpreter, with no trace and the pass on, prints `expect`, which is main's stdout. With the trace on,
/// C at -O0 and -O2 (diff_c.rs flags, no sanitizer report), `--run-mir` at both levels and `--mir-stats` (`verify_errors=0`) agree with
/// the interpreter, and `CAIMAN_TEMPS=report` prints `temps` exactly, so no function is restored as written.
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

/// 587x V2's p07_combined: `g(m.k, (if c { mkn(n) } else { m }).buf)` beside `let t = r?.buf; let x = t;` in one function. The base is
/// right on every engine. The pre-fix head restored `go` (E0102 on `m`), so C printed `90 98 -1` and the MIR verifier refused it.
#[test]
fn tmp587_12_earlier_operand_beside_a_question_mark_temporary() {
    pin_legs("12_earlier_operand_beside_a_question_mark_temporary", "95\n105\n-1\n", "temps: fn go: 2 temporaries");
}

/// The older class (p07_base_class): `(if c { take(m) } else { mkn(n) }).buf` has no roots and moves `m` in an arm, after `m.k`. Wrong
/// on the base and on the pre-fix head (C `90 98 -1`, MIR verifier refusal).
#[test]
fn tmp587_13_take_arm_after_an_earlier_operand() {
    pin_legs("13_take_arm_after_an_earlier_operand", "95\n105\n-1\n", "temps: fn go: 2 temporaries");
}

/// 587x q06: a `take(m)` arm and a name arm in one statement, each after an operand that reads the name it moves. Wrong on the base and
/// on the pre-fix head (C `178 192 -1`, MIR verifier refusal).
#[test]
fn tmp587_14_take_arm_and_name_arm_in_one_statement() {
    pin_legs("14_take_arm_and_name_arm_in_one_statement", "183\n199\n-1\n", "temps: fn go: 3 temporaries");
}
