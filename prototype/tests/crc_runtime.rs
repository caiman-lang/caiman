//! CRC-32C and copy-count checks for the C runtime (DECISIONS.md 75.3, 52.3; prototype/src/cgen.rs).
//!
//! The C runtime has two CRC paths: the SSE4.2 `crc32` instruction, selected at startup when the CPU has it, and the
//! table. `CAIMAN_CRC=table` forces the table, so both can be compared on one machine. The same emitted program must
//! print the same values on both paths, and the standard check value must be 0xE3069283. A static build must link.
//! `CAIMAN_STATS=1` must count the bytes moved by `bytes_copy` and `bytes_from_str` in `bytes_copied`.
//!
//! Generated files go to `scratch/crc_runtime/` at the repository root (git-ignored).

use std::fs;
use std::path::PathBuf;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const CHECK_VALUE_LINE: &str = "prints: 3808858755";

fn scratch_dir() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/crc_runtime");
    fs::create_dir_all(&dir).expect("create scratch/crc_runtime");
    dir
}

/// Emits `src` as C, compiles it with the given gcc flags, and returns the binary path.
fn build(src: &PathBuf, name: &str, flags: &[&str]) -> PathBuf {
    let dir = scratch_dir();
    let c_path = dir.join(format!("{}.c", name));
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(src).arg("-o").arg(&c_path).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", String::from_utf8_lossy(&emit.stderr));
    let bin = dir.join(name);
    let cc = Command::new("gcc").args(flags).args(["-Wall", "-Werror", "-o"]).arg(&bin).arg(&c_path).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    bin
}

/// A `-static` build needs a static libSystem and crt0.o, which macOS does not ship; the static comparison is skipped
/// there with a visible note. Linux always builds it.
fn static_link_available() -> bool {
    !cfg!(target_os = "macos")
}

fn skip_static_note() {
    eprintln!("skip: no static linking on macOS (no crt0.o); the static build is not compared");
}

fn run_with_env(bin: &PathBuf, env: Option<(&str, &str)>) -> String {
    let mut cmd = Command::new(bin);
    cmd.env("CAIMAN_TRACE", "on");
    if let Some((k, v)) = env {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("run the C program");
    assert!(out.status.success(), "C program failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn program_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/programs/bytes_4b_ok_crc32c_random.cm")
}

/// The hardware and table paths agree for the check value and for every length 0 to 70 at offsets 0 to 9 (the
/// program prints all of them), in both a dynamic and a static build, and the table path matches the default.
#[test]
fn crc32c_hardware_and_table_paths_agree() {
    let src = program_path();
    let dynamic = build(&src, "crc_dyn", &["-O2"]);

    let default_run = run_with_env(&dynamic, None);
    let table_run = run_with_env(&dynamic, Some(("CAIMAN_CRC", "table")));

    assert!(default_run.contains(CHECK_VALUE_LINE), "check value 0xE3069283 missing:\n{}", default_run.lines().take(4).collect::<Vec<_>>().join("\n"));
    assert_eq!(default_run, table_run, "hardware and table CRC paths differ");
    if static_link_available() {
        let stat = build(&src, "crc_static", &["-O2", "-static"]);
        let static_run = run_with_env(&stat, None);
        assert_eq!(default_run, static_run, "static build differs");
    } else {
        skip_static_note();
    }
    assert!(default_run.lines().filter(|l| l.contains("prints:")).count() >= 712, "expected 71 lengths x 10 offsets plus two");
}

/// `CAIMAN_STATS=1` reports `bytes_copied`: a 5-byte `bytes_from_str` and a 5-byte `bytes_copy` make 10. The line also
/// reports `bytes_zeroed` after it (DECISIONS 82.4 counter; the field follows the older ones).
#[test]
fn bytes_copied_counts_copies() {
    let dir = scratch_dir();
    let src = dir.join("copies.cm");
    fs::write(&src, "pub fn main() {\n    var d = bytes_new(10);\n    let s = bytes_from_str(\"abcde\");\n    bytes_copy(d, 0, s, 0, 5);\n    print(bytes_len(d));\n}\n").expect("write the program");
    let bin = build(&src, "copies", &["-O0"]);
    let out = Command::new(&bin).env("CAIMAN_TRACE", "on").env("CAIMAN_STATS", "1").output().expect("run");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line");
    let copied = line.split(" bytes_copied=").nth(1).and_then(|r| r.split(' ').next());
    assert_eq!(copied, Some("10"), "unexpected stats line: {}", line);
}

/// Three interleaved chains with the combine step: random buffers of 0 to 128 KB (lengths around the 3 x 4096 and
/// 3 x 256 block edges included), the standard vector, a dynamic and a static build; the table path must agree.
#[test]
fn crc32c_three_chains_match_the_table_on_large_buffers() {
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/programs/bytes_4c_ok_crc32c_large.cm");
    let dynamic = build(&src, "crc_large_dyn", &["-O2"]);
    let hw = run_with_env(&dynamic, None);
    let table = run_with_env(&dynamic, Some(("CAIMAN_CRC", "table")));
    assert!(hw.contains(CHECK_VALUE_LINE), "check value 0xE3069283 missing");
    assert_eq!(hw, table, "three-chain and table CRC differ");
    if static_link_available() {
        let stat = build(&src, "crc_large_static", &["-O2", "-static"]);
        let static_run = run_with_env(&stat, None);
        assert_eq!(hw, static_run, "static build differs");
    } else {
        skip_static_note();
    }
    assert!(hw.lines().filter(|l| l.contains("prints:")).count() >= 300);
}
