//! Lane 512 (B-1298): a `var` parameter forwarded as a borrowed argument is read where its argument stands, not after a
//! later argument ran. Lane 354 (B-908) did this for locals of class Plain or Counted; a `var` parameter is a Borrow-class
//! local, so its `Call` operand read the value late (`fs(s, gs(s))` printed 9003 under `--run-mir`, 1003 elsewhere).
//! Every `forward_` program prints the bytes of the interpreter in the AST interpreter, under `--run-mir`, under
//! `--run-mir` with CAIMAN_MIR_OPT=1 and under `--run-c` (also built with ASan and UBSan at -O0 and -O2). The `pin_`
//! programs agree on the base too. The last test records what the checker says about a `var` parameter that owns a buffer.

use std::path::PathBuf;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN: &str = "-g -fsanitize=address,undefined -fno-sanitize-recover=all";

fn program(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("mir_args_1298").join(name)
}

fn run(file: &PathBuf, engine: &str) -> Output {
    let mut c = Command::new(BIN);
    c.env_remove("CAIMAN_MIR_OPT").env_remove("CAIMAN_CFLAGS");
    match engine {
        "ast" => {}
        "mir" => {
            c.arg("--run-mir");
        }
        "mir-opt" => {
            c.arg("--run-mir").env("CAIMAN_MIR_OPT", "1");
        }
        "c" => {
            c.arg("--run-c");
        }
        "c-san-O0" => {
            c.arg("--run-c").env("CAIMAN_CFLAGS", format!("-O0 {}", SAN)).env("ASAN_OPTIONS", "detect_leaks=1");
        }
        "c-san-O2" => {
            c.arg("--run-c").env("CAIMAN_CFLAGS", format!("-O2 {}", SAN)).env("ASAN_OPTIONS", "detect_leaks=1");
        }
        other => panic!("engine {}", other),
    }
    c.arg(file).output().expect("run caiman-proto")
}

/// All engines print the bytes of the interpreter, which must be `expected`; exit 0.
fn same_everywhere(name: &str, expected: &str) {
    let file = program(name);
    for engine in ["ast", "mir", "mir-opt", "c", "c-san-O0", "c-san-O2"] {
        let r = run(&file, engine);
        let err = String::from_utf8_lossy(&r.stderr).to_string();
        assert!(r.status.success(), "{} [{}]: status {:?}, stderr: {}", name, engine, r.status.code(), err);
        assert_eq!(String::from_utf8_lossy(&r.stdout), expected, "{} [{}]", name, engine);
    }
}

#[test]
fn forward_p09_var_param_is_read_before_a_later_argument_changes_it() {
    // 1 * 1000 + 2 + 1 = 1003; the call leaves `s.x` at 9. Base `--run-mir`: 9003.
    same_everywhere("forward_p09.cm", "1003\n9\n");
}

#[test]
fn forward_p17_var_param_receiver() {
    // The receiver is read first. Base `--run-mir`: `new`.
    same_everywhere("forward_p17.cm", "old\nnew\n");
}

#[test]
fn forward_used_after_the_call() {
    // 1003 + 9 = 1012. Base `--run-mir`: 9012.
    same_everywhere("forward_used_after.cm", "1012\n");
}

#[test]
fn forward_print_with_a_calling_later_argument() {
    // The B-912 shape with a `var` parameter. Base `--run-mir`: `S { x: 2, y: 2 } 1`.
    same_everywhere("forward_print.cm", "S { x: 1, y: 2 } 1\n0\n2\n");
}

#[test]
fn forward_struct_with_a_str_field() {
    // Base `--run-mir`: `after`.
    same_everywhere("forward_str_field.cm", "before\nafter\n2\n");
}

#[test]
fn forward_through_two_levels_of_calls() {
    // mid reads 1003, outer adds 9 * 10000. Base `--run-mir`: 99003.
    same_everywhere("forward_two_levels.cm", "91003\n9\n");
}

#[test]
fn pin_local_receiver_of_lane_354() {
    same_everywhere("pin_local.cm", "1003\n9\n");
}

#[test]
fn pin_the_call_is_not_a_later_argument() {
    same_everywhere("pin_let_k.cm", "9003\n9\n");
}

#[test]
fn pin_pure_later_arguments() {
    // fs(s, 1 + 2) = 1005, fs(s, s.y) = 1004; 1005 + 1004 = 2009.
    same_everywhere("pin_pure_args.cm", "2009\n");
}

#[test]
fn pin_borrow_param_of_the_caller() {
    same_everywhere("pin_borrow_param.cm", "1012\n");
}

#[test]
fn pin_var_param_that_owns_a_buffer_keeps_its_operand() {
    // A copy of the owner would be a second owner; the call reads the parameter itself.
    same_everywhere("pin_owner_var_param.cm", "981\n97\n");
}

/// D1 probe: a `var` parameter that owns a `Bytes`, forwarded the same way. The checker refuses it (R-VAR-4), in every
/// engine, so the lowering never sees the shape; a copy of the owner is not needed.
#[test]
fn pin_var_param_that_owns_a_buffer_is_refused_by_the_checker() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let file = dir.join("mir_args_1298_owner.cm");
    let src = "unique type R { buf: Bytes, k: Int }\n\
               fn peek(p: borrow Bytes): Int { widen(bytes_get(p, 0)) }\n\
               fn poke(r: var R): Int { bytes_set(r.buf, 0, 9); 1 }\n\
               fn fr(r: borrow R, n: Int): Int { peek(r.buf) * 10 + r.k + n }\n\
               fn outer(r: var R): Int { fr(r, poke(r)) }\n\
               pub fn main() { var r = R { buf: bytes_from_str(\"abc\"), k: 1 }; print(outer(r)); print(peek(r.buf)); }\n";
    std::fs::write(&file, src).unwrap();
    for engine in ["ast", "mir", "mir-opt", "c"] {
        let r = run(&file, engine);
        let err = String::from_utf8_lossy(&r.stderr).to_string();
        assert!(!r.status.success(), "[{}] accepted: {}", engine, String::from_utf8_lossy(&r.stdout));
        assert!(err.contains("E0118"), "[{}] stderr: {}", engine, err);
    }
    let _ = std::fs::remove_file(&file);
}
