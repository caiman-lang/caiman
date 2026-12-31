//! Lane 354 (B-908): a borrowed scalar struct argument is read where its argument stands, not after the later arguments
//! ran. The program of the row (`fs(s, gs(s))`) and two positive controls print the same bytes in the AST interpreter,
//! under `--run-mir`, under `--run-mir` with CAIMAN_MIR_OPT=1 and under `--run-c`. B-912 (`print(b, g(b))`, the same
//! mechanism through `print`) is covered by the last test, but this lane does not close its row.

use std::path::PathBuf;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn program(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("mir_args_908").join(name)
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
            c.arg("--run-c");
        }
        other => panic!("engine {}", other),
    }
    c.arg(file).output().expect("run caiman-proto")
}

/// All four engines print the bytes of the interpreter, which must be `expected`; exit 0.
fn same_everywhere(name: &str, expected: &str) {
    let file = program(name);
    for engine in ["ast", "mir", "mir-opt", "c"] {
        let r = run(&file, engine);
        let err = String::from_utf8_lossy(&r.stderr).to_string();
        assert!(r.status.success(), "{} [{}]: status {:?}, stderr: {}", name, engine, r.status.code(), err);
        assert_eq!(String::from_utf8_lossy(&r.stdout), expected, "{} [{}]", name, engine);
    }
}

#[test]
fn a_borrowed_struct_is_read_before_a_later_argument_changes_it() {
    // 1 * 1000 + 2 + 1 = 1003; the call leaves `s.x` at 9.
    same_everywhere("f2_borrow_then_var_call.cm", "1003\n9\n");
}

#[test]
fn control_pure_later_arguments() {
    same_everywhere("pos_pure_later_args.cm", "1005\n1004\n");
}

#[test]
fn control_later_call_that_does_not_touch_the_struct() {
    same_everywhere("pos_call_not_touching.cm", "1012\n4006\n");
}
