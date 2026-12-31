//! Lane 499 (DECISIONS 117.499, B-1343): the typed package pass (E1501, E1502, E1407; lane 447, `pkg::typed_checks`) runs for
//! `test`, `bench`, `doc`, `--audit`, `--emit-mir` and `--run-mir` as it does for the plain run.
//! C1 `refuses_*`: each of the six commands refuses a hidden-trait call (E1501), a call through a package that is not in `depends`
//! (E1502) and a sealed-trait `match` without `_` (E1407) with the plain run's text. `place_*`: the path and line are the plain
//! run's for a helper function and for a second file of the package.
//! C2 `accepts_*`: the programs the rules accept print what they print today.
//! Generated trees go to `scratch/packages_499/<test name>/` at the repository root (git-ignored) and are removed by each test.

mod common;

use common::{output_within, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn run(args: &[&str]) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(env!("CARGO_MANIFEST_DIR"));
    output_within(&mut cmd, scaled(300), &format!("caiman-proto {}", args.join(" "))).unwrap_or_else(|e| panic!("{e}"))
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn report(o: &Output) -> String {
    format!("exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}", o.status.code(), text(&o.stdout), text(&o.stderr))
}

/// B-1824: `test` and `bench` format front-end diagnostics with the plain run's printer (dropping `(R-...)` rule tags),
/// so their output matches the plain run directly without stripping tags in the test.

fn write_file(path: &Path, contents: &str) {
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("create the directory");
    std::fs::write(path, contents).unwrap_or_else(|e| panic!("cannot write {}: {e}", path.display()));
}

/// The six commands of the lane.
#[derive(Clone, Copy)]
enum Cmd {
    Test,
    Bench,
    Doc,
    Audit,
    EmitMir,
    RunMir,
}

impl Cmd {
    /// The command line for the entry file. `bench` runs `--check-only` when the program is accepted (nothing is timed).
    fn args(self, path: &str, accepted: bool) -> Vec<String> {
        let p = path.to_string();
        match self {
            Cmd::Test => vec!["test".into(), p],
            Cmd::Bench if accepted => vec!["bench".into(), p, "--check-only".into()],
            Cmd::Bench => vec!["bench".into(), p],
            Cmd::Doc => vec!["doc".into(), p],
            Cmd::Audit => vec!["--audit".into(), p],
            Cmd::EmitMir => vec!["--emit-mir".into(), p],
            Cmd::RunMir => vec!["--run-mir".into(), p],
        }
    }

    fn go(self, path: &str, accepted: bool) -> Output {
        let args = self.args(path, accepted);
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        run(&refs)
    }
}

const APP_TOML: &str = "package = \"app\"\nlayer = 2\ndepends = [\"lib\"]\nexposes = [\"main\"]\n";
const MID_APP_TOML: &str = "package = \"app\"\nlayer = 3\ndepends = [\"mid\"]\nexposes = [\"main\"]\n";

const SHOW_LIB: &str = "trait Show { fn show(borrow self): Int; }\nstruct Sq { n: Int }\nimpl Show for Sq { fn show(borrow self): Int { self.n } }\n\
                        pub fn mk(n: Int): Sq { Sq { n: n } }\n";
const SHAPE_LIB: &str = "sealed trait Shape { fn area(borrow self): Int; }\nstruct Sq { n: Int }\nstruct Ci { r: Int }\n\
                         impl Shape for Sq { fn area(borrow self): Int { self.n } }\nimpl Shape for Ci { fn area(borrow self): Int { self.r } }\n\
                         pub fn mk(n: Int): dyn Shape { Sq { n: n } }\n";
const SHAPE_EXPOSES: &str = "\"Shape\", \"Sq\", \"Ci\", \"mk\"";
const MID_TOML: &str = "package = \"mid\"\nlayer = 2\ndepends = [\"lib\"]\nshared = [\"lib\"]\nexposes = [\"get\"]\n";
const MID_SRC: &str = "import lib.lib;\npub fn get(): Sq { mk(3) }\n";

/// One package tree: the library `lib`, the entry package `app` (with or without a manifest), and `mid` for E1502.
struct Rule {
    exposes: &'static str,
    lib_src: &'static str,
    app_toml: Option<&'static str>,
    /// The first line of the entry file.
    import: &'static str,
    /// Statements that bind `n: Int`.
    viol: &'static str,
    /// Items of the entry file, after the line that holds the violation.
    items: &'static str,
    with_mid: bool,
}

const E1501: Rule = Rule { exposes: "\"mk\", \"Sq\"", lib_src: SHOW_LIB, app_toml: Some(APP_TOML), import: "import lib.lib;", viol: "let x = mk(1); let n = x.show();", items: "", with_mid: false };
const E1502: Rule = Rule { exposes: "\"mk\", \"Sq\", \"Show\"", lib_src: SHOW_LIB, app_toml: Some(MID_APP_TOML), import: "import mid.mid;", viol: "let x = get(); let n = x.show();", items: "", with_mid: true };
const E1407: Rule = Rule {
    exposes: SHAPE_EXPOSES,
    lib_src: SHAPE_LIB,
    app_toml: Some(APP_TOML),
    import: "import lib.lib;",
    viol: "let d = mk(1); let n = match d { Sq(s) => s.n, Ci(c) => c.r };",
    // The loader's syntactic pass (exit 2) skips a `match` whose arm names are variants of an enum of the program, so only the
    // typed pass sees this one, as in packages_447 (`...arms_named_like_a_local_enum_is_e1407`).
    items: "enum Pick { Sq(Int), Ci(Int) }",
    with_mid: false,
};
/// The accepted forms of the same trees.
const EXPOSED: Rule = Rule { exposes: "\"mk\", \"Sq\", \"Show\"", ..E1501 };
const OWN: Rule = Rule {
    items: "trait Own { fn own(borrow self): Int; }\nstruct Box1 { n: Int }\nimpl Own for Box1 { fn own(borrow self): Int { self.n } }",
    viol: "let x = Box1 { n: 1 }; let n = x.own();",
    ..E1501
};
const DEFAULT_PKG: Rule = Rule { app_toml: None, ..E1501 };
const WILD: Rule = Rule { viol: "let d = mk(1); let n = match d { Sq(s) => s.n, Ci(c) => c.r, _ => 0 };", ..E1407 };

/// A tree directory that is removed when the test ends, whether or not it passed.
struct Tree(PathBuf);

impl std::ops::Deref for Tree {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf {
        &self.0
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The directory `scratch/packages_499/<name>` with the library, `mid` when the rule needs it, and the manifest of `app`.
fn base_tree(name: &str, r: &Rule) -> Tree {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().expect("the repository root").join("scratch").join("packages_499").join(name);
    write_file(&dir.join("lib/caiman.toml"), &format!("package = \"lib\"\nlayer = 1\nexposes = [{}]\n", r.exposes));
    write_file(&dir.join("lib/lib.cm"), r.lib_src);
    if r.with_mid {
        write_file(&dir.join("mid/caiman.toml"), MID_TOML);
        write_file(&dir.join("mid/mid.cm"), MID_SRC);
    }
    if let Some(t) = r.app_toml {
        write_file(&dir.join("app/caiman.toml"), t);
    }
    Tree(dir)
}

/// The entry file of `cmd`: line 1 is the import, and the violation is on line 3 (a `test` block, a `bench` row, or `main`).
fn source(cmd: Cmd, r: &Rule) -> String {
    let v = r.viol;
    match cmd {
        Cmd::Test => format!("{}\npub fn main() {{ print(1); }}\ntest \"hidden\" {{ {v} check n > 0; }}\n{}\n", r.import, r.items),
        Cmd::Bench => format!("{}\npub fn main() {{ print(1); }} fn id(n: Int): Int {{ n }}\nbench id {{ {{ {v} n }}; }}\n{}\n", r.import, r.items),
        _ => reference(r),
    }
}

/// The plain run's program with the violation on line 3, in `main`.
fn reference(r: &Rule) -> String {
    format!("{}\n// pad\npub fn main() {{ {} print(n); }}\n{}\n", r.import, r.viol, r.items)
}

/// The first `error[...]` line of the plain run, which must refuse the program with `code`.
fn plain_error(entry: &str, code: &str) -> String {
    let o = run(&[entry]);
    assert_eq!(o.status.code(), Some(1), "the plain run refuses the reference program: {}", report(&o));
    let line = text(&o.stderr).lines().find(|l| l.starts_with("error[")).unwrap_or("").to_string();
    assert!(line.starts_with(&format!("error[{code}]")), "the plain run says {code}: {}", report(&o));
    line
}

/// A rule violation in a `test` block, a `bench` row or `main` is refused by `cmd` with the plain run's text.
fn refuses(name: &str, cmd: Cmd, r: &Rule, code: &str) {
    let dir = base_tree(name, r);
    let entry = dir.join("app/main.cm");
    let path = entry.to_str().expect("a UTF-8 path").to_string();
    write_file(&entry, &reference(r));
    let want = plain_error(&path, code);
    write_file(&entry, &source(cmd, r));
    let o = cmd.go(&path, false);
    let all = format!("{}{}", text(&o.stdout), text(&o.stderr));
    assert_eq!(o.status.code(), Some(1), "the command refuses like the plain run: {}", report(&o));
    assert!(!all.contains("(R-"), "no internal rule tag in diagnostic output: {}", report(&o));
    assert!(all.contains(&want), "the plain run's line `{want}` is in the output: {}", report(&o));
}

macro_rules! refuses {
    ($name:ident, $cmd:expr, $rule:expr, $code:expr) => {
        #[test]
        fn $name() {
            refuses(stringify!($name), $cmd, &$rule, $code);
        }
    };
}

/// The violation is only in the written `main` (line 3); the `test` block or the `bench` row is valid. `test` and `bench` replace `main`
/// by their dispatcher, so the program's own `main` is checked on the file's own program.
fn refuses_main_only(name: &str, cmd: Cmd, r: &Rule, code: &str) {
    let dir = base_tree(name, r);
    let entry = dir.join("app/main.cm");
    let path = entry.to_str().expect("a UTF-8 path").to_string();
    write_file(&entry, &reference(r));
    let want = plain_error(&path, code);
    let tail = match cmd {
        Cmd::Test => "test \"valid\" { check 1 == 1; }",
        _ => "fn id(n: Int): Int { n }\nbench id { 1; }",
    };
    write_file(&entry, &format!("{}\n// pad\npub fn main() {{ {} print(n); }}\n{tail}\n{}\n", r.import, r.viol, r.items));
    let o = cmd.go(&path, false);
    let all = format!("{}{}", text(&o.stdout), text(&o.stderr));
    assert_eq!(o.status.code(), Some(1), "the command refuses like the plain run: {}", report(&o));
    assert!(!all.contains("(R-"), "no internal rule tag in diagnostic output: {}", report(&o));
    assert!(all.contains(&want), "the plain run's line `{want}` is in the output: {}", report(&o));
}

macro_rules! refuses_main_only {
    ($name:ident, $cmd:expr, $rule:expr, $code:expr) => {
        #[test]
        fn $name() {
            refuses_main_only(stringify!($name), $cmd, &$rule, $code);
        }
    };
}

refuses_main_only!(refuses_main_only_test_e1501, Cmd::Test, E1501, "E1501");
refuses_main_only!(refuses_main_only_test_e1502, Cmd::Test, E1502, "E1502");
refuses_main_only!(refuses_main_only_test_e1407, Cmd::Test, E1407, "E1407");
refuses_main_only!(refuses_main_only_bench_e1501, Cmd::Bench, E1501, "E1501");
refuses_main_only!(refuses_main_only_bench_e1502, Cmd::Bench, E1502, "E1502");
refuses_main_only!(refuses_main_only_bench_e1407, Cmd::Bench, E1407, "E1407");

refuses!(refuses_test_e1501, Cmd::Test, E1501, "E1501");
refuses!(refuses_test_e1502, Cmd::Test, E1502, "E1502");
refuses!(refuses_test_e1407, Cmd::Test, E1407, "E1407");
refuses!(refuses_bench_e1501, Cmd::Bench, E1501, "E1501");
refuses!(refuses_bench_e1502, Cmd::Bench, E1502, "E1502");
refuses!(refuses_bench_e1407, Cmd::Bench, E1407, "E1407");
refuses!(refuses_doc_e1501, Cmd::Doc, E1501, "E1501");
refuses!(refuses_doc_e1502, Cmd::Doc, E1502, "E1502");
refuses!(refuses_doc_e1407, Cmd::Doc, E1407, "E1407");
refuses!(refuses_audit_e1501, Cmd::Audit, E1501, "E1501");
refuses!(refuses_audit_e1502, Cmd::Audit, E1502, "E1502");
refuses!(refuses_audit_e1407, Cmd::Audit, E1407, "E1407");
refuses!(refuses_emit_mir_e1501, Cmd::EmitMir, E1501, "E1501");
refuses!(refuses_emit_mir_e1502, Cmd::EmitMir, E1502, "E1502");
refuses!(refuses_emit_mir_e1407, Cmd::EmitMir, E1407, "E1407");
refuses!(refuses_run_mir_e1501, Cmd::RunMir, E1501, "E1501");
refuses!(refuses_run_mir_e1502, Cmd::RunMir, E1502, "E1502");
refuses!(refuses_run_mir_e1407, Cmd::RunMir, E1407, "E1407");

/// The accepted program of `r` is accepted by `cmd` and prints what it printed before: the plain run prints `1`, and the
/// command's output carries its usual marker (`--run-mir` prints the plain run's output).
fn accepts(name: &str, cmd: Cmd, r: &Rule) {
    let dir = base_tree(name, r);
    let entry = dir.join("app/main.cm");
    let path = entry.to_str().expect("a UTF-8 path").to_string();
    write_file(&entry, &reference(r));
    let plain = run(&[&path]);
    write_file(&entry, &source(cmd, r));
    let o = cmd.go(&path, true);
    assert_eq!(plain.status.code(), Some(0), "the plain run accepts the reference program: {}", report(&plain));
    assert_eq!(text(&plain.stdout), "1\n", "{}", report(&plain));
    assert_eq!(o.status.code(), Some(0), "the command accepts what the plain run accepts: {}", report(&o));
    let out = text(&o.stdout);
    let marker = match cmd {
        Cmd::Test => "1 passed; 0 failed",
        Cmd::Bench => "(checked, not timed)",
        Cmd::Doc => "pub fn main()",
        Cmd::Audit => "main pub=",
        Cmd::EmitMir => "fn main",
        Cmd::RunMir => "",
    };
    assert!(out.contains(marker), "`{marker}` is in the output: {}", report(&o));
    if let Cmd::RunMir = cmd {
        assert_eq!(out, text(&plain.stdout), "--run-mir prints the plain run's output: {}", report(&o));
    }
    assert!(!(text(&o.stderr).contains("error[E15") || text(&o.stderr).contains("error[E1407")), "{}", report(&o));
}

macro_rules! accepts {
    ($name:ident, $cmd:expr, $rule:expr) => {
        #[test]
        fn $name() {
            accepts(stringify!($name), $cmd, &$rule);
        }
    };
}

// the call through an exposed trait
accepts!(accepts_exposed_trait_test, Cmd::Test, EXPOSED);
accepts!(accepts_exposed_trait_bench, Cmd::Bench, EXPOSED);
accepts!(accepts_exposed_trait_doc, Cmd::Doc, EXPOSED);
accepts!(accepts_exposed_trait_audit, Cmd::Audit, EXPOSED);
accepts!(accepts_exposed_trait_emit_mir, Cmd::EmitMir, EXPOSED);
accepts!(accepts_exposed_trait_run_mir, Cmd::RunMir, EXPOSED);
// the call through a trait of the package's own code
accepts!(accepts_own_trait_test, Cmd::Test, OWN);
accepts!(accepts_own_trait_bench, Cmd::Bench, OWN);
accepts!(accepts_own_trait_doc, Cmd::Doc, OWN);
accepts!(accepts_own_trait_audit, Cmd::Audit, OWN);
accepts!(accepts_own_trait_emit_mir, Cmd::EmitMir, OWN);
accepts!(accepts_own_trait_run_mir, Cmd::RunMir, OWN);
// the default package is unchecked as a user (B-869, decided): a hidden-trait call from a manifest-less file is accepted
accepts!(accepts_default_package_test, Cmd::Test, DEFAULT_PKG);
accepts!(accepts_default_package_bench, Cmd::Bench, DEFAULT_PKG);
accepts!(accepts_default_package_doc, Cmd::Doc, DEFAULT_PKG);
accepts!(accepts_default_package_audit, Cmd::Audit, DEFAULT_PKG);
accepts!(accepts_default_package_emit_mir, Cmd::EmitMir, DEFAULT_PKG);
accepts!(accepts_default_package_run_mir, Cmd::RunMir, DEFAULT_PKG);
// a `match` on a sealed `dyn` of another package that ends with `_`
accepts!(accepts_sealed_match_with_wild_test, Cmd::Test, WILD);
accepts!(accepts_sealed_match_with_wild_bench, Cmd::Bench, WILD);
accepts!(accepts_sealed_match_with_wild_doc, Cmd::Doc, WILD);
accepts!(accepts_sealed_match_with_wild_audit, Cmd::Audit, WILD);
accepts!(accepts_sealed_match_with_wild_emit_mir, Cmd::EmitMir, WILD);
accepts!(accepts_sealed_match_with_wild_run_mir, Cmd::RunMir, WILD);

// ---------- where the error is reported ----------

/// The violation is in a helper function on line 3 of the entry file; a `test` block or a `bench` row calls it from line 4 or 5.
fn place_helper(name: &str, cmd: Cmd) {
    let r = &E1501;
    let dir = base_tree(name, r);
    let entry = dir.join("app/main.cm");
    let path = entry.to_str().expect("a UTF-8 path").to_string();
    let helper = format!("fn helper(): Int {{ {} n }}", r.viol);
    write_file(&entry, &format!("{}\n// pad\n{helper}\npub fn main() {{ print(helper()); }}\n", r.import));
    let want = plain_error(&path, "E1501");
    let tail = match cmd {
        Cmd::Test => "test \"t\" { check helper() > 0; }",
        _ => "fn run1(n: Int): Int { n + helper() }\nbench run1 { 1; }",
    };
    write_file(&entry, &format!("{}\npub fn main() {{ print(1); }}\n{helper}\n{tail}\n", r.import));
    let o = cmd.go(&path, false);
    let all = format!("{}{}", text(&o.stdout), text(&o.stderr));
    assert!(want.contains("at line 3 of "), "{want}");
    assert_eq!(o.status.code(), Some(1), "{}", report(&o));
    assert!(!all.contains("(R-"), "no internal rule tag in diagnostic output: {}", report(&o));
    assert!(all.contains(&want), "the plain run's line `{want}` is in the output: {}", report(&o));
}

/// The violation is in `app/util.cm` (line 3), which the entry file imports; the message names that file and line.
fn place_second_file(name: &str, cmd: Cmd, r: &Rule, code: &str) {
    let dir = base_tree(name, r);
    let entry = dir.join("app/main.cm");
    let path = entry.to_str().expect("a UTF-8 path").to_string();
    write_file(&dir.join("app/util.cm"), &format!("{}\n// pad\npub fn f(): Int {{ {} n }}\n{}\n", r.import, r.viol, r.items));
    write_file(&entry, "import util;\n// pad\npub fn main() { print(f()); }\n");
    let want = plain_error(&path, code);
    let main = match cmd {
        Cmd::Test => "import util;\npub fn main() { print(1); }\ntest \"t\" { check f() > 0; }\n",
        Cmd::Bench => "import util;\npub fn main() { print(1); } fn id(n: Int): Int { n + f() }\nbench id { 1; }\n",
        _ => "import util;\n// pad\npub fn main() { print(f()); }\n",
    };
    write_file(&entry, main);
    let o = cmd.go(&path, false);
    let all = format!("{}{}", text(&o.stdout), text(&o.stderr));
    assert!(want.contains("at line 3 of ") && want.contains("util.cm"), "{want}");
    assert_eq!(o.status.code(), Some(1), "{}", report(&o));
    assert!(!all.contains("(R-"), "no internal rule tag in diagnostic output: {}", report(&o));
    assert!(all.contains(&want), "the plain run's line `{want}` is in the output: {}", report(&o));
}

#[test]
fn place_helper_in_the_same_file_test() {
    place_helper("place_helper_in_the_same_file_test", Cmd::Test);
}

#[test]
fn place_helper_in_the_same_file_bench() {
    place_helper("place_helper_in_the_same_file_bench", Cmd::Bench);
}

#[test]
fn place_second_file_test() {
    place_second_file("place_second_file_test", Cmd::Test, &E1501, "E1501");
}

#[test]
fn place_second_file_bench() {
    place_second_file("place_second_file_bench", Cmd::Bench, &E1501, "E1501");
}

#[test]
fn place_second_file_doc() {
    place_second_file("place_second_file_doc", Cmd::Doc, &E1501, "E1501");
}

#[test]
fn place_second_file_audit() {
    place_second_file("place_second_file_audit", Cmd::Audit, &E1501, "E1501");
}

#[test]
fn place_second_file_emit_mir() {
    place_second_file("place_second_file_emit_mir", Cmd::EmitMir, &E1501, "E1501");
}

#[test]
fn place_second_file_run_mir() {
    place_second_file("place_second_file_run_mir", Cmd::RunMir, &E1501, "E1501");
}

#[test]
fn place_second_file_sealed_match_test() {
    place_second_file("place_second_file_sealed_match_test", Cmd::Test, &E1407, "E1407");
}

/// A rule broken in `main` (line 3) and again in a helper (line 4): the plain run reports once per (package, trait), at line 3, and so do
/// `test` and `bench` (the written `main` is checked before the built program).
fn place_main_before_helper(name: &str, cmd: Cmd) {
    let r = &E1501;
    let dir = base_tree(name, r);
    let entry = dir.join("app/main.cm");
    let path = entry.to_str().expect("a UTF-8 path").to_string();
    let main = format!("pub fn main() {{ {} print(n); }}", r.viol);
    let helper = format!("fn h(): Int {{ {} n }}", r.viol);
    write_file(&entry, &format!("{}\n// pad\n{main}\n{helper}\n", r.import));
    let want = plain_error(&path, "E1501");
    let tail = match cmd {
        Cmd::Test => "test \"t\" { check h() > 0; }",
        _ => "fn run1(n: Int): Int { n + h() }\nbench run1 { 1; }",
    };
    write_file(&entry, &format!("{}\n// pad\n{main}\n{helper}\n{tail}\n", r.import));
    let o = cmd.go(&path, false);
    let all = format!("{}{}", text(&o.stdout), text(&o.stderr));
    assert!(want.contains("at line 3 of "), "{want}");
    assert_eq!(o.status.code(), Some(1), "{}", report(&o));
    assert!(!all.contains("(R-"), "no internal rule tag in diagnostic output: {}", report(&o));
    assert!(all.contains(&want), "the plain run's line `{want}` is in the output: {}", report(&o));
}

#[test]
fn place_main_before_helper_test() {
    place_main_before_helper("place_main_before_helper_test", Cmd::Test);
}

#[test]
fn place_main_before_helper_bench() {
    place_main_before_helper("place_main_before_helper_bench", Cmd::Bench);
}

/// A warning of an accepted program is printed once by the plain run, and once by `test` and `bench` (the check of the written `main`
/// does not print it a second time). `import std.data;` makes the typed pass active in a default-package file (std has a manifest).
fn accepts_warning_once(name: &str, cmd: Cmd) {
    let r = &DEFAULT_PKG;
    let dir = base_tree(name, r);
    let entry = dir.join("app/main.cm");
    let path = entry.to_str().expect("a UTF-8 path").to_string();
    let f = "import std.data;\nfn f(n: Int, acc: Int): Int {\n    let k = acc + 1;\n    if n == 0 { k } else { f(n - 1, k) }\n}\npub fn main() { print(f(3, 0)); }\n";
    write_file(&entry, f);
    let plain = run(&[&path]);
    let tail = match cmd {
        Cmd::Test => "test \"t\" { check f(3, 0) == 4; }\n",
        _ => "bench f { (3, 0); }\n",
    };
    write_file(&entry, &format!("{f}{tail}"));
    let o = cmd.go(&path, true);
    let count = |o: &Output| format!("{}{}", text(&o.stdout), text(&o.stderr)).matches("warning[W1610]").count();
    assert_eq!(plain.status.code(), Some(0), "{}", report(&plain));
    assert_eq!(count(&plain), 1, "the plain run prints the warning once: {}", report(&plain));
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
    assert_eq!(count(&o), 1, "the command prints it once, as before the lane: {}", report(&o));
}

#[test]
fn accepts_warning_once_test() {
    accepts_warning_once("accepts_warning_once_test", Cmd::Test);
}

#[test]
fn accepts_warning_once_bench() {
    accepts_warning_once("accepts_warning_once_bench", Cmd::Bench);
}

/// A `main` with an error that is not one of the three rules is not the typed pass's business: `test` ignores the written `main`, as it did.
#[test]
fn accepts_main_with_a_type_error_test() {
    let r = &E1501;
    let dir = base_tree("accepts_main_with_a_type_error_test", r);
    let entry = dir.join("app/main.cm");
    write_file(&entry, &format!("{}\npub fn main() {{ let y: Int = true; print(y); }}\ntest \"valid\" {{ check 1 == 1; }}\n", r.import));
    let o = Cmd::Test.go(entry.to_str().expect("a UTF-8 path"), true);
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
    assert!(text(&o.stdout).contains("1 passed; 0 failed"), "{}", report(&o));
}

/// B-1861 (DECISIONS 117.499): a plain non-exhaustive match (R-MAT-2, code E1407) in `main` is not a typed package rule;
/// `test` and `bench` ignore it in `main` just like any other non-package error of `main`, both in a declared package
/// and in a default-package file that imports `std.data`.
#[test]
fn accepts_main_with_plain_non_exhaustive_match_b1861() {
    let r = &E1501;
    let dir = base_tree("accepts_main_with_plain_non_exhaustive_match_b1861", r);
    let main_src = "pub fn main() {\n    let n = 3;\n    match n { 0 => print(0), 1 => print(1) }\n}\n";
    for (sub, import) in [("app", r.import), ("nopkg", "import std.data;")] {
        let entry = dir.join(sub).join("main.cm");
        let path = entry.to_str().expect("a UTF-8 path");
        write_file(&entry, &format!("{import}\n{main_src}"));
        let plain = run(&[path]);
        assert_eq!(plain.status.code(), Some(1), "plain run refuses R-MAT-2: {}", report(&plain));
        assert!(text(&plain.stderr).contains("error[E1407]"), "{}", report(&plain));

        write_file(&entry, &format!("{import}\n{main_src}test \"valid\" {{ check 1 + 1 == 2; }}\n"));
        let ot = Cmd::Test.go(path, true);
        assert_eq!(ot.status.code(), Some(0), "{sub} test: {}", report(&ot));
        assert!(text(&ot.stdout).contains("1 passed; 0 failed"), "{sub} test: {}", report(&ot));

        write_file(&entry, &format!("{import}\n{main_src}fn id(x: Int): Int {{ x }}\nbench id {{ 1; }}\n"));
        let ob = Cmd::Bench.go(path, true);
        assert_eq!(ob.status.code(), Some(0), "{sub} bench: {}", report(&ob));
        assert!(text(&ob.stdout).contains("(checked, not timed)"), "{sub} bench: {}", report(&ob));
    }
}

/// B-1861: a plain non-exhaustive match (R-MAT-2, code E1407) inside a `test` block or `bench` row itself is still refused.
#[test]
fn refuses_test_or_bench_with_plain_non_exhaustive_match_b1861() {
    let dir = base_tree("refuses_test_or_bench_with_plain_non_exhaustive_match_b1861", &DEFAULT_PKG);
    let t_entry = dir.join("nopkg/t.cm");
    write_file(&t_entry, "import std.data;\npub fn main() { print(1); }\ntest \"bad\" { let n = 3; match n { 0 => print(0), 1 => print(1) } }\n");
    let ot = Cmd::Test.go(t_entry.to_str().expect("a UTF-8 path"), false);
    let ot_all = format!("{}{}", text(&ot.stdout), text(&ot.stderr));
    assert_eq!(ot.status.code(), Some(1), "{}", report(&ot));
    assert!(ot_all.contains("error[E1407]"), "{}", report(&ot));
    assert!(!ot_all.contains("(R-"), "no rule tag in test output: {}", report(&ot));

    let b_entry = dir.join("nopkg/b.cm");
    write_file(&b_entry, "import std.data;\npub fn main() { print(1); }\nfn bad(n: Int): Int { match n { 0 => 0, 1 => 1 } }\nbench bad { 3; }\n");
    let ob = Cmd::Bench.go(b_entry.to_str().expect("a UTF-8 path"), false);
    let ob_all = format!("{}{}", text(&ob.stdout), text(&ob.stderr));
    assert_eq!(ob.status.code(), Some(1), "{}", report(&ob));
    assert!(ob_all.contains("error[E1407]"), "{}", report(&ob));
    assert!(!ob_all.contains("(R-"), "no rule tag in bench output: {}", report(&ob));
}

/// A compile-fail file (`// expect: compile E1501`) in a package tree passes: `test` runs the typed pass on it.
#[test]
fn refuses_compile_fail_file_expecting_e1501_test() {
    let r = &E1501;
    let dir = base_tree("refuses_compile_fail_file_expecting_e1501_test", r);
    let entry = dir.join("app/main.cm");
    write_file(&entry, &format!("// expect: compile E1501\n{}\npub fn main() {{ {} print(n); }}\n", r.import, r.viol));
    let o = Cmd::Test.go(entry.to_str().expect("a UTF-8 path"), true);
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
    assert!(text(&o.stdout).contains("1 passed; 0 failed"), "{}", report(&o));
}
