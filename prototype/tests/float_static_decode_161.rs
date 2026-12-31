//! Lane 161 (check C4, item F4): static Float literals and `decode` of a Float field.
//!
//! Each program in `tests/float_static_decode/` runs in the interpreter, in C at -O0 under ASan and UBSan, in C at -O2,
//! and on the MIR engine (`--run-mir`). Every stdout must be byte-identical to the interpreter's, and the interpreter's
//! stdout must be the text pinned here. The C programs must exit 0 with an empty stderr, so a sanitizer report fails the
//! test. `decode_malformed` shows that a malformed Float field is a DecodeError value and the program runs on.

use std::path::PathBuf;
use std::process::{Command, Output};

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const RUN_LIMIT_SECS: u64 = 300;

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

/// Run one program on all four engines and check the interpreter's stdout is `expect`.
fn parity(name: &str, expect: &str) {
    let dir = manifest_dir().join("tests/float_static_decode");
    let prog = dir.join(format!("{name}.cm"));
    let scratch = common::private_dir(&manifest_dir().join("../scratch/lane161"), name);

    let interp = checked(&mut Command::new(BIN).arg(&prog), &format!("the interpreter on {name}.cm"));
    assert_eq!(String::from_utf8_lossy(&interp.stdout), expect, "{name}: the interpreter's stdout");

    let c_src = scratch.join(format!("{name}.c"));
    checked(Command::new(BIN).arg("--emit-c").arg(&prog).arg("-o").arg(&c_src), &format!("--emit-c on {name}.cm"));

    let bin0 = scratch.join(format!("{name}_O0"));
    checked(
        Command::new("gcc")
            .args(["-O0", "-fsanitize=address,undefined", "-Wall", "-Werror", "-DRT_FRAME_POISON", "-o"])
            .arg(&bin0)
            .arg(&c_src)
            .arg("-lm"),
        &format!("gcc -O0 with ASan and UBSan for {name}"),
    );
    let c0 = checked(&mut Command::new(&bin0).env("ASAN_OPTIONS", "detect_leaks=1"), &format!("the C program {name} at -O0 under ASan and UBSan"));
    assert_same(&format!("the C program {name} at -O0 under ASan and UBSan"), &interp.stdout, &c0.stdout);

    let bin2 = scratch.join(format!("{name}_O2"));
    checked(
        Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-DRT_FRAME_POISON", "-o"]).arg(&bin2).arg(&c_src).arg("-lm"),
        &format!("gcc -O2 for {name}"),
    );
    let c2 = checked(&mut Command::new(&bin2), &format!("the C program {name} at -O2"));
    assert_same(&format!("the C program {name} at -O2"), &interp.stdout, &c2.stdout);

    let mir = checked(Command::new(BIN).arg("--run-mir").arg(&prog), &format!("--run-mir on {name}.cm"));
    assert_same(&format!("the MIR engine on {name}.cm"), &interp.stdout, &mir.stdout);
}

#[test]
fn float_static_decode_161_static_floats_print_the_same_in_all_engines() {
    parity("static_float", "2.5\n-2.5\n-0.0\n1e300\n5e-324\n-5\n");
}

#[test]
fn float_static_decode_161_negative_static_float_in_arithmetic_is_the_same_in_all_engines() {
    parity("static_arith", "-5.0\n-9.5\n0.5\ntrue\n");
}

#[test]
fn float_static_decode_161_decode_reads_float_fields_in_all_engines() {
    parity("decode_round_trip", "a 2.5\nb -1000.0\nc 0.1\nd 1.0\ne 5e-324\n");
}

#[test]
fn float_static_decode_161_malformed_float_field_is_a_decode_error_and_the_program_goes_on() {
    parity(
        "decode_malformed",
        "Err(DecodeError::Malformed)\nErr(DecodeError::Malformed)\nErr(DecodeError::Malformed)\nErr(DecodeError::Malformed)\nErr(DecodeError::Malformed)\nstill running\n",
    );
}
