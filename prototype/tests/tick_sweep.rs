//! Lane 541 (B-1004): C charges an `on_unwind` deadline for a `while` loop, a `match`, a block that holds only `var`s and a `var`
//! argument as the interpreter does, so a deadline cuts a handler at the same place in every engine.
//!
//! - `sweep_*`: `tools/tick_sweep.py` runs the 24 shapes of the lane goal (F2) that differed on the base, the 22 pins and the extra
//!   shapes of step 1 at every deadline from 1 to the end of the run, in the interpreter, `--run-mir` and C at -O0 and -O2, and
//!   compares each engine with the interpreter at the same deadline. `pin_*` runs the pins alone (they passed before the change).
//! - `live_*`: the n-loop program (`programs/leak541_nloop_d75.cm`, n = 200 and 400) prints in C what the interpreter prints (no `uw`
//!   line) and leaves the live blocks of its control (`_d1000`).
//! - `san_*`: the repros inside their old windows, built with ASan and UBSan at -O0 and -O2, print the interpreter's output with no
//!   report (leak detection on, under a systemd scope when one is available).
//!
//! Generated files go to `target/tick_sweep_541/` (git-ignored).

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn scratch() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tick_sweep_541"), "run"))
}

fn program(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/programs").join(format!("{name}.cm"))
}

/// The sweep tool on the given arguments: its stdout, and whether it exited 0.
fn sweep(args: &[&str]) -> (bool, String) {
    let mut cmd = Command::new("python3");
    cmd.arg(root().join("tools/tick_sweep.py")).args(["--new", BIN]).args(args);
    let o = common::output_within(&mut cmd, common::scaled(3000), "tools/tick_sweep.py").unwrap_or_else(|e| panic!("{e}"));
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    (o.status.success(), format!("{out}\n{}", String::from_utf8_lossy(&o.stderr)))
}

#[test]
fn sweep_every_shape_prints_what_the_interpreter_prints_at_every_deadline() {
    let (ok, out) = sweep(&[]);
    assert!(ok, "a deadline differs from the interpreter:\n{out}");
    for g in ["fail: 24 MATCH 0 DIFFER", "pin: 22 MATCH 0 DIFFER"] {
        assert!(out.contains(g), "{g} missing:\n{out}");
    }
    assert!(out.contains("extra: 25 MATCH 0 DIFFER"), "the extra shapes did not all run:\n{out}");
}

#[test]
fn pin_shapes_agree_in_every_engine() {
    let (ok, out) = sweep(&["--group", "pin"]);
    assert!(ok, "a pin differs from the interpreter:\n{out}");
    assert!(out.contains("pin: 22 MATCH 0 DIFFER"), "all 22 pins ran:\n{out}");
}

/// The interpreter on a program text (written to the scratch directory).
fn interp_text(name: &str, text: &str) -> String {
    let p = scratch().join(format!("{name}.cm"));
    std::fs::write(&p, text).expect("write program");
    let o = common::output_within(Command::new(BIN).arg(&p), common::scaled(300), &format!("{name}: interpreter")).unwrap_or_else(|e| panic!("{e}"));
    assert!(o.status.success(), "{name}: the interpreter failed: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).to_string()
}

/// `--emit-c` of a program text, built with gcc and the given flags; returns the binary.
fn build_c(name: &str, text: &str, flags: &[&str]) -> PathBuf {
    let src = scratch().join(format!("{name}.cm"));
    std::fs::write(&src, text).expect("write program");
    let c = scratch().join(format!("{name}.c"));
    let emit = Command::new(BIN).arg("--emit-c").arg(&src).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "{name}: --emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = scratch().join(format!("{name}.bin"));
    let cc = Command::new("gcc").args(flags).arg("-o").arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "{name}: gcc {:?} failed: {}", flags, String::from_utf8_lossy(&cc.stderr));
    bin
}

fn live_blocks(stderr: &str, stdout: &str) -> usize {
    let l = format!("{stderr}{stdout}");
    let at = l.find(" live=").unwrap_or_else(|| panic!("no stats line in:\n{l}")) + " live=".len();
    l[at..].chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().expect("live count")
}

/// The n-loop program with n riverflows; `deadline` is in the file name.
fn nloop(deadline: u32, n: u32) -> String {
    let t = std::fs::read_to_string(program(&format!("leak541_nloop_d{deadline}"))).expect("read leak541 program");
    assert!(t.contains("let n = 200;"), "the program holds `let n = 200;`");
    t.replace("let n = 200;", &format!("let n = {n};"))
}

#[test]
fn live_the_n_loop_prints_the_interpreters_output_and_leaves_the_controls_live_blocks() {
    let mut lives = Vec::new();
    for (deadline, n) in [(75, 200), (75, 400), (1000, 200), (1000, 400)] {
        let name = format!("nloop_d{deadline}_n{n}");
        let text = nloop(deadline, n);
        let want = interp_text(&name, &text);
        let uw = want.lines().filter(|l| l.starts_with("uw")).count();
        assert_eq!(uw, if deadline == 75 { 0 } else { n as usize }, "{name}: the interpreter prints the `uw` lines of a handler that ends in time");
        let bin = build_c(&name, &text, &["-O2", "-w"]);
        let plain = common::output_within(&mut Command::new(&bin), common::scaled(120), &name).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(String::from_utf8_lossy(&plain.stdout), want, "{name}: C (-O2) prints what the interpreter prints");
        let st = common::output_within(Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1"), common::scaled(120), &name).unwrap_or_else(|e| panic!("{e}"));
        lives.push(live_blocks(&String::from_utf8_lossy(&st.stderr), &String::from_utf8_lossy(&st.stdout)));
    }
    assert!(lives.iter().all(|l| *l == lives[0]), "live blocks at n = 200 and 400, deadlines 75 and 1000: {lives:?}");
    assert_eq!(lives[0], 6, "the live blocks of the control (deadline 1000) are 6: {lives:?}");
}

/// A command inside a systemd scope with a memory cap when `systemd-run` works here (`ulimit -v` breaks AddressSanitizer).
fn scoped(bin: &Path) -> Command {
    static OK: OnceLock<bool> = OnceLock::new();
    let ok = *OK.get_or_init(|| {
        Command::new("systemd-run")
            .args(["--user", "--scope", "-q", "-p", "MemoryMax=6G", "-p", "MemorySwapMax=0", "true"])
            .output()
            .map_or(false, |o| o.status.success())
    });
    if ok {
        let mut c = Command::new("systemd-run");
        c.args(["--user", "--scope", "-q", "-p", "MemoryMax=6G", "-p", "MemorySwapMax=0"]).arg(bin);
        c
    } else {
        Command::new(bin)
    }
}

fn san_case(name: &str, text: &str) {
    let want = interp_text(name, text);
    for opt in ["-O0", "-O2"] {
        let flags = [opt, "-g", "-DRT_FRAME_POISON", "-fsanitize=address,undefined", "-fno-sanitize-recover=all", "-Wall", "-Werror"];
        let bin = build_c(&format!("{name}{opt}"), text, &flags);
        let o = common::output_within(scoped(&bin).env("ASAN_OPTIONS", "detect_leaks=1"), common::scaled(300), &format!("{name} {opt}")).unwrap_or_else(|e| panic!("{e}"));
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(
            !err.contains("AddressSanitizer") && !err.contains("runtime error:") && !err.contains("LeakSanitizer"),
            "{name} {opt}: sanitizer report: {err}"
        );
        assert_eq!(o.status.code(), Some(0), "{name} {opt}: exit status; stderr: {err}");
        assert_eq!(String::from_utf8_lossy(&o.stdout), want, "{name} {opt}: C prints what the interpreter prints");
    }
}

fn file_text(name: &str) -> String {
    std::fs::read_to_string(program(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

#[test]
fn san_p09_at_225_and_p02_at_200() {
    san_case("san_p09", &file_text("c541_f23_p09_d225"));
    san_case("san_p02", &file_text("c541_f24_p02_d200"));
}

#[test]
fn san_the_n_loop_at_deadline_75() {
    san_case("san_nloop", &nloop(75, 3));
}

#[test]
fn san_nested_loop_and_match_binder_inside_their_old_windows() {
    san_case("san_f06", &file_text("c541_f06_nested_d89"));
    san_case("san_f12", &file_text("c541_f12_match_binder_d13"));
}
