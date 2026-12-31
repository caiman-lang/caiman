//! Lane 572 (DECISIONS 117.572; 535x FINDING 1): a name that starts with two underscores is reserved for the code the compiler
//! writes. A source file that writes `__unit`, `__bench` or a generated name (`__unit_1`, `__f`, `__key`) is E1501 under every
//! command, as `__cls_unwrap` is (lanes 342 and 351); the code the compiler generates (`todo`, a body-less `@foreign` function,
//! test blocks, `examples`, benches) is built as syntax trees and keeps working.
//!
//! The trees are written at run time under `scratch/reserved_572/run_<process id>/` (inside the checkout, git-ignored) and removed
//! at the end of each test: no refused program is a tracked file (DECISIONS 117.54).

mod common;

use common::{output_within, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const APP_MANIFEST: &str = "package = \"app\"\nlayer = 3\nexposes = [\"main\"]\n";

fn proto() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn repo() -> PathBuf {
    proto().parent().expect("the repository root").to_path_buf()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn all(out: &Output) -> String {
    format!("{}{}", text(&out.stdout), text(&out.stderr))
}

fn report(out: &Output) -> String {
    format!("exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}", out.status.code(), text(&out.stdout), text(&out.stderr))
}

/// A fresh, empty tree under `scratch/reserved_572/run_<pid>/`, removed on drop.
struct Tree(PathBuf);

impl Tree {
    fn new(name: &str) -> Tree {
        let dir = repo().join("scratch/reserved_572").join(format!("run_{}", std::process::id())).join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create the tree");
        Tree(dir)
    }
    fn write(&self, rel: &str, body: &str) -> PathBuf {
        let p = self.0.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).expect("create the directory");
        std::fs::write(&p, body).expect("write the file");
        p
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
        // the per-run directory and `scratch/reserved_572` go when they are empty (remove_dir fails otherwise)
        if let Some(run) = self.0.parent() {
            let _ = std::fs::remove_dir(run);
        }
    }
}

/// `caiman-proto [args] file`, run from the directory of the file.
fn run(args: &[&str], file: &Path) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).arg(file).env_remove("CAIMAN_TRACE").current_dir(file.parent().unwrap());
    output_within(&mut cmd, scaled(240), &format!("caiman-proto {:?} {}", args, file.display())).unwrap_or_else(|e| panic!("{e}"))
}

/// The commands that load a file: the interpreter, `--run-c`, `--run-mir`, `--emit-c` and `test`.
fn every_command(file: &Path) -> Vec<(&'static str, Output)> {
    let c = file.with_extension("c");
    let emit = {
        let mut cmd = Command::new(BIN);
        cmd.arg("--emit-c").arg(file).arg("-o").arg(&c).current_dir(file.parent().unwrap());
        output_within(&mut cmd, scaled(240), "--emit-c").unwrap_or_else(|e| panic!("{e}"))
    };
    let _ = std::fs::remove_file(&c);
    vec![
        ("interpreter", run(&[], file)),
        ("--run-c", run(&["--run-c"], file)),
        ("--run-mir", run(&["--run-mir"], file)),
        ("--emit-c", emit),
        ("test", run(&["test"], file)),
    ]
}

/// D1's text for `name`, without the line.
fn reserved_msg(name: &str) -> String {
    format!("`{name}` is reserved for the code the compiler writes: a source file may not use a name that starts with `__` at line ")
}

/// Refused: a non-zero exit, `error[E1501]` and D1's text naming `name`.
fn assert_reserved(case: &str, engine: &str, out: &Output, name: &str) {
    let a = all(out);
    assert_ne!(out.status.code(), Some(0), "{case} {engine}: {}", report(out));
    assert!(a.contains("error[E1501]"), "{case} {engine}: wanted error[E1501]: {}", report(out));
    assert!(a.contains(&reserved_msg(name)), "{case} {engine}: wanted `{name}` reserved: {}", report(out));
}

fn refused_everywhere(case: &str, file: &Path, name: &str) {
    for (engine, out) in every_command(file) {
        assert_reserved(case, engine, &out, name);
    }
}

// ---------- the refusals (C1) ----------

/// 535x u08: the call of `g(b)` grows `b` after the record is made, and the three engines write different stderr.
const U08: &str = "fn g(b: var Bytes): Int { bytes_push_be(b, 1, 7); 1 }\npub fn main() { var b = bytes_new(1); __unit(\"foreign\", b, \"stop\", g(b)); print(bytes_len(b)); }\n";
const U09: &str = "pub fn main() { var b = bytes_new(1); __unit(\"foreign\", b, \"stop\", 1); print(bytes_len(b)); }\n";
/// F2: a forged `todo` record at the start of a test body turns the test's failing `check` into a TODO verdict.
const FORGED_TODO: &str = "fn two(): Int { 2 }\ntest \"forged todo\" {\n    __unit(\"todo\", \"two\", \"todo\", 2);\n    check two() == 3;\n}\ntest \"the record alone\" {\n    __unit(\"todo\", \"two\", \"todo\", 2);\n}\n";

#[test]
fn reserved_572_u08_and_u09_are_e1501_under_every_command() {
    let t = Tree::new("u08");
    refused_everywhere("u08", &t.write("u08.cm", U08), "__unit");
    refused_everywhere("u09", &t.write("u09.cm", U09), "__unit");
}

#[test]
fn reserved_572_a_forged_todo_record_in_a_test_body_is_e1501_and_not_a_todo_verdict() {
    let t = Tree::new("forged");
    let f = t.write("forged.cm", FORGED_TODO);
    refused_everywhere("forged todo", &f, "__unit");
    let out = run(&["test", "--engine", "interp"], &f);
    assert!(!all(&out).contains("TODO"), "no TODO verdict: {}", report(&out));
}

#[test]
fn reserved_572_a_bench_marker_a_unit_function_and_a_generated_local_are_e1501_under_every_command() {
    let t = Tree::new("names");
    refused_everywhere("__bench", &t.write("bench.cm", "pub fn main() { __bench(1, 2); print(7); }\n"), "__bench");
    refused_everywhere("fn __unit_1", &t.write("unit_fn.cm", "fn __unit_1(): Int { 4 }\npub fn main() { print(__unit_1()); }\n"), "__unit_1");
    refused_everywhere("let __f", &t.write("let_f.cm", "pub fn main() { let __f = 2; print(__f); }\n"), "__f");
}

#[test]
fn reserved_572_a_unit_call_in_a_named_packages_file_is_e1501_under_every_command() {
    let t = Tree::new("named");
    t.write("app/caiman.toml", APP_MANIFEST);
    refused_everywhere("named package", &t.write("app/main.cm", U08), "__unit");
    t.write("app2/caiman.toml", APP_MANIFEST);
    refused_everywhere("named package, a test", &t.write("app2/main.cm", FORGED_TODO), "__unit");
}

#[test]
fn reserved_572_a_reserved_name_in_a_module_a_named_package_imports_is_e1501() {
    let t = Tree::new("import");
    t.write("app/caiman.toml", APP_MANIFEST);
    t.write("app/helper.cm", "pub fn helper(): Int {\n    let __key = 1;\n    __key\n}\n");
    let f = t.write("app/main.cm", "import helper;\npub fn main() {\n    print(helper());\n}\n");
    for (engine, out) in [("interpreter", run(&[], &f)), ("--run-mir", run(&["--run-mir"], &f)), ("test", run(&["test"], &f))] {
        assert_reserved("imported module", engine, &out, "__key");
    }
}

// ---------- the generated paths keep working (C2 positive controls) ----------

#[test]
fn reserved_572_a_failing_check_is_fail_and_not_todo() {
    let t = Tree::new("fail");
    let f = t.write("fail.cm", "fn two(): Int { 2 }\ntest \"bad\" { check two() == 3; }\ntest \"good\" { check two() == 2; }\n");
    for args in [&["test", "--engine", "interp"][..], &["test"][..]] {
        let out = run(args, &f);
        let a = all(&out);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {}", report(&out));
        assert!(a.contains("FAIL ") && a.contains("two() = 2"), "{args:?}: {}", report(&out));
        assert!(a.contains("1 passed; 1 failed; 0 todo; 0 errors; 0 engine diffs"), "{args:?}: {}", report(&out));
        assert!(!a.contains("TODO") && !a.contains("E1501"), "{args:?}: {}", report(&out));
    }
}

#[test]
fn reserved_572_a_reached_todo_prints_not_implemented_and_exits_70_on_every_engine() {
    let t = Tree::new("todo_run");
    let f = t.write("todo.cm", "fn later(x: Int): Int = todo;\npub fn main() { print(1); print(later(2)); }\n");
    for (engine, args) in [("interpreter", &[][..]), ("--run-mir", &["--run-mir"][..]), ("--run-c", &["--run-c"][..])] {
        let out = run(args, &f);
        let (o, a) = (text(&out.stdout), all(&out));
        assert!(o.starts_with('1'), "{engine}: {}", report(&out));
        assert!(a.contains("not implemented: later") && !a.contains("E1501"), "{engine}: {}", report(&out));
        assert_eq!(out.status.code(), Some(70), "{engine}: {}", report(&out));
    }
}

#[test]
fn reserved_572_a_test_of_a_todo_function_is_todo() {
    let t = Tree::new("todo_test");
    let f = t.write("todo_test.cm", "fn later(x: Int): Int = todo;\ntest \"calls a todo\" { check later(1) == 2; }\n");
    let out = run(&["test", "--engine", "interp"], &f);
    let a = all(&out);
    assert!(a.contains("TODO ") && a.contains("not implemented: later"), "{}", report(&out));
    assert!(a.contains("0 passed; 0 failed; 1 todo; 0 errors"), "{}", report(&out));
    assert!(!a.contains("E1501"), "{}", report(&out));
}

#[test]
fn reserved_572_an_examples_block_runs_its_rows() {
    let t = Tree::new("examples");
    let f = t.write("examples.cm", "fn double(x: Int): Int { x * 2 }\nexamples double { 1 => 2; 21 => 42; 5 => 11; }\n");
    let out = run(&["test", "--engine", "interp"], &f);
    let a = all(&out);
    assert_eq!(out.status.code(), Some(1), "{}", report(&out));
    assert!(a.contains("double examples") && a.contains("double(5) = 10"), "{}", report(&out));
    assert!(a.contains("2 passed; 1 failed; 0 todo; 0 errors"), "{}", report(&out));
    assert!(!a.contains("E1501"), "{}", report(&out));
}

#[test]
fn reserved_572_a_bench_item_still_runs() {
    let t = Tree::new("bench");
    let f = t.write("bench.cm", "fn step(n: Int): Int { n + 1 }\nbench step { 100; }\n");
    let out = run(&["bench"], &f);
    let a = all(&out);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert!(a.contains("1 bench row(s)") && !a.contains("E1501"), "{}", report(&out));
}

#[test]
fn reserved_572_names_with_one_underscore_or_a_double_underscore_inside_run_on_every_engine() {
    let t = Tree::new("ordinary");
    let f = t.write("ok.cm", "fn a__b(_x: Int): Int { _x + 1 }\npub fn main() {\n    let _ = 0;\n    // __unit in a comment\n    print(a__b(1));\n    print(\"__unit\");\n}\n");
    for (engine, args) in [("interpreter", &[][..]), ("--run-mir", &["--run-mir"][..]), ("--run-c", &["--run-c"][..])] {
        let out = run(args, &f);
        assert_eq!(out.status.code(), Some(0), "{engine}: {}", report(&out));
        assert_eq!(text(&out.stdout), "2\n__unit\n", "{engine}: {}", report(&out));
    }
}
