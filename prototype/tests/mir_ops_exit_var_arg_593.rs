//! B-2107 (ruling 118.62): the MIR lowering charged a `var` argument's tick before the `TakeVar` ran, while the AST
//! interpreter charges `Op::TakeVar` after every argument (rule T-1: the AST total is the reference). A `?`, `return`,
//! `break`, `continue` or a failure in a later argument skips the `TakeVar`, so `CAIMAN_OPS` differed by one per taken exit.
//! Each program below runs on the AST engine and on `--run-mir` at OPT 0 and OPT 1: the output, the status and the
//! `ops:` line are equal. The sources are in this file and written to the target tmp directory (no repository program).

use std::path::PathBuf;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

const SETS: &str = "fn sets(o: var Int, i: Int): Int { o = i; i }\n";
const SETS_OPT: &str = "fn sets(o: var Option[Str], i: Int): Int { o = Some(int_str(i) + \"zz\"); i }\n\
fn so(a: Option[Str], k: Int): Int { match a { Some(s) => len(s + \"!\") + k, None => k } }\n";

/// (name, source): the p1 (`return`), q1 (overflow failure), q2 (`?`), q3 (`break`) and `continue` shapes, plus an
/// owned (`Option[Str]`) `var` argument with `break` and with `continue`.
fn programs() -> Vec<(&'static str, String)> {
    let int = |body: &str| format!("{SETS}{body}");
    let opt = |body: &str| format!("{SETS_OPT}{body}");
    vec![
        ("p1_return", int("fn f(m: Int): Int { var o = 0; sets(o, match m { 0 => { return 5; 1 }, _ => 2 }) }\npub fn main() { print(f(0)); }\n")),
        ("q1_failure", int("fn f(m: Int): Int { var o = 0; sets(o, 9223372036854775807 + m) }\npub fn main() { print(f(1)); }\n")),
        (
            "q2_try",
            int("fn chk(k: Int): Result[IoError, Int] { if k > 0 { Err(IoError::NotFound) } else { Ok(k) } }\n\
fn f(m: Int): Result[IoError, Int] { var o = 0; Ok(sets(o, chk(m)?)) }\n\
pub fn main() { match f(1) { Ok(v) => print(v), Err(_) => print(7) } }\n"),
        ),
        (
            "q3_break",
            int("fn f(m: Int): Int { var o = 0; var j = 0; while j < 3 { j = j + 1; sets(o, match j { 2 => { break; j }, _ => j }); } o }\npub fn main() { print(f(1)); }\n"),
        ),
        (
            "continue",
            int("fn f(m: Int): Int { var o = 0; var j = 0; var t = 0; while j < 3 { j = j + 1; t = t + sets(o, match j { 2 => { continue; j }, _ => j }); } t + o }\npub fn main() { print(f(1)); }\n"),
        ),
        (
            "owned_break",
            opt("fn f(m: Int): Int { var o = None; var t = 0; var j = 0; while j < 3 { j = j + 1; t = t + so(o, sets(o, match j { 2 => { break; j }, _ => j })); } t }\npub fn main() { print(f(0)); }\n"),
        ),
        (
            "owned_continue",
            opt("fn f(m: Int): Int { var o = None; var t = 0; var j = 0; while j < 3 { j = j + 1; t = t + so(o, sets(o, match j { 1 => { continue; j }, _ => j })); } t }\npub fn main() { print(f(0)); }\n"),
        ),
    ]
}

fn run(file: &PathBuf, engine: &str) -> (Vec<u8>, i32, String) {
    let mut c = Command::new(BIN);
    c.env_remove("CAIMAN_MIR_OPT").env_remove("CAIMAN_STACK_MB").env_remove("CAIMAN_TRACE").env("CAIMAN_OPS", "1");
    match engine {
        "ast" => {}
        "mir" => {
            c.arg("--run-mir");
        }
        "mir-opt" => {
            c.arg("--run-mir").env("CAIMAN_MIR_OPT", "1");
        }
        other => panic!("engine {other}"),
    }
    c.arg(file);
    let o = c.output().expect("run caiman-proto");
    let ops = String::from_utf8_lossy(&o.stderr).lines().filter(|l| l.starts_with("ops:")).collect::<Vec<_>>().join("\n");
    (o.stdout, match o.status.code() { Some(c) => c, None => -1 }, ops)
}

#[test]
fn a_var_argument_is_charged_when_its_take_runs_in_every_engine() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mir_ops_exit_var_arg_593");
    std::fs::create_dir_all(&dir).expect("tmp dir");
    let mut bad = Vec::new();
    for (name, src) in programs() {
        let file = dir.join(format!("{name}.cm"));
        std::fs::write(&file, src).expect("write program");
        let ast = run(&file, "ast");
        assert!(ast.2.starts_with("ops: "), "{name}: the AST engine wrote no ops line: {ast:?}");
        for engine in ["mir", "mir-opt"] {
            let r = run(&file, engine);
            if (&r.0, r.1) != (&ast.0, ast.1) {
                bad.push(format!("{name} [{engine}]: stdout or status differ from the AST engine"));
            }
            if r.2 != ast.2 {
                bad.push(format!("{name} [{engine}]: {} against the AST engine's {}", r.2, ast.2));
            }
        }
    }
    assert!(bad.is_empty(), "ops or output differ:\n{}", bad.join("\n"));
}
