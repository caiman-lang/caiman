//! Lane 531 (B-1276): `raw_line(b: Bytes)` reads `b` (R-OUT-1 in docs/spec/STD_BUILTINS.md: "read, not moved"), but the MIR lowering
//! moved a named local into the call, so the MIR verifier refused any later use of it (`--run-mir` exited 3 with `use of moved
//! local`) on programs that the checker accepts and the interpreter and C run. Every `lend_` program prints the interpreter's
//! bytes with exit 0 in the interpreter, under `--run-mir`, under `--run-mir` with CAIMAN_MIR_OPT=1 and under `--run-c`, and
//! verifies clean under `--mir-stats`; the `pin_` programs agree on the base too. The shape of mir_args_908.rs.

use std::path::PathBuf;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn program(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("mir_raw_line_1276").join(name)
}

fn run(file: &PathBuf, engine: &str) -> Output {
    let mut c = Command::new(BIN);
    c.env_remove("CAIMAN_MIR_OPT");
    match engine {
        "ast" => {}
        "mir" => {
            c.arg("--run-mir");
        }
        "mir-opt" => {
            c.arg("--run-mir").env("CAIMAN_MIR_OPT", "1");
        }
        "c" => {
            c.arg("--run-c")
                .env("CAIMAN_CFLAGS", "-O1 -g -fsanitize=address,undefined -fno-omit-frame-pointer -fno-sanitize-recover=all")
                .env("ASAN_OPTIONS", "detect_leaks=1");
        }
        other => panic!("engine {}", other),
    }
    c.arg(file).output().expect("run caiman-proto")
}

/// All four engines print the bytes of the interpreter, which must be `expected`; exit 0; and `--mir-stats` reports no verifier error.
fn same_everywhere(name: &str, expected: &str) {
    let file = program(name);
    for engine in ["ast", "mir", "mir-opt", "c"] {
        let r = run(&file, engine);
        let err = String::from_utf8_lossy(&r.stderr).to_string();
        if engine == "c" {
            for marker in ["ERROR: AddressSanitizer", "ERROR: LeakSanitizer", "runtime error:", "SUMMARY: UndefinedBehaviorSanitizer"] {
                assert!(!err.contains(marker), "{} [{}]: sanitizer report `{}`:\n{}", name, engine, marker, err);
            }
        }
        assert!(r.status.success(), "{} [{}]: status {:?}, stderr: {}", name, engine, r.status.code(), err);
        assert_eq!(String::from_utf8_lossy(&r.stdout), expected, "{} [{}]", name, engine);
    }
    let s = Command::new(BIN).arg("--mir-stats").arg(&file).env_remove("CAIMAN_MIR_OPT").output().expect("run caiman-proto --mir-stats");
    let text = String::from_utf8_lossy(&s.stdout).to_string() + &String::from_utf8_lossy(&s.stderr);
    assert!(text.contains("verify_errors=0"), "{}: --mir-stats: {}", name, text);
}

#[test]
fn lend_f1_var() {
    // F1: the row's repro, a `var` local.
    same_everywhere("lend_f1_var.cm", "h\n0\n");
}

#[test]
fn lend_f1_let() {
    // F1: the `let` form.
    same_everywhere("lend_f1_let.cm", "hi\n2\n");
}

#[test]
fn lend_a_twice() {
    // F2 (a): twice with a push between.
    same_everywhere("lend_a_twice.cm", "h\nhi\n0\n");
}

#[test]
fn lend_b_loop_reuse() {
    // F2 (b): one buffer reused in a loop.
    same_everywhere("lend_b_loop_reuse.cm", "a\nb\nc\n1\n");
}

#[test]
fn lend_c_loop_fresh() {
    // F2 (c): a fresh buffer each iteration.
    same_everywhere("lend_c_loop_fresh.cm", "h\nh\nh\n3\n");
}

#[test]
fn lend_d_helper() {
    // F2 (d): read through a helper after the call.
    same_everywhere("lend_d_helper.cm", "h\n1\n");
}

#[test]
fn lend_e_match() {
    // F2 (e): a buffer bound by a `match` arm.
    same_everywhere("lend_e_match.cm", "hi\n2\n");
}

#[test]
fn lend_f_if() {
    // F2 (f): `raw_line` inside an `if`, then again.
    same_everywhere("lend_f_if.cm", "h\nhi\n2\n");
}

#[test]
fn lend_g_owned_param() {
    // F2 (g): an owned parameter.
    same_everywhere("lend_g_owned_param.cm", "h\n1\n");
}

#[test]
fn lend_h_arena() {
    // F2 (h): an arena buffer.
    same_everywhere("lend_h_arena.cm", "hi\n2\n");
}

#[test]
fn lend_i_helper_loop() {
    // F2 (i): a helper called twice.
    same_everywhere("lend_i_helper_loop.cm", "h\ni\n2\n");
}

#[test]
fn pin_var_param() {
    // F3: p05b, a `var Bytes` parameter.
    same_everywhere("pin_var_param.cm", "h\n0\n");
}

#[test]
fn pin_borrow_param() {
    // F3: a `borrow Bytes` parameter read after the call.
    same_everywhere("pin_borrow_param.cm", "hey\n3\n3\n");
}

#[test]
fn pin_last_use() {
    // F3: the last use of a local.
    same_everywhere("pin_last_use.cm", "h\n");
}

#[test]
fn pin_slice_view() {
    // F3: a `slice` view.
    same_everywhere("pin_slice_view.cm", "he\n2\n5\n");
}

#[test]
fn pin_eprint() {
    // F3: `eprint` of the F1 local.
    same_everywhere("pin_eprint.cm", "1\n0\n");
}
