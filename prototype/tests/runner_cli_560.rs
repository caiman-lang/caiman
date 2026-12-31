//! Lane 560 (B-1520, B-1775, B-1911, B-1404; DECISIONS 117.560): three faults of the test runner and the command line.
//! `path_*`: `caiman-proto test` refuses a mistyped file or directory argument (a word whose path part ends `.cm` or `/`, with
//! or without a `:line` or `:line:index` suffix, that does not exist) with `error: no such path: <word>`, the usage on stderr and
//! exit 2; every other word keeps its meaning (an existing path, or a name glob).
//! `caret_*`: a caret line (`//   ^ E1501`) under a `// expect: compile` header is checked against the line a package
//! diagnostic carries (`at line N of <path>`: the file's own line).
//! `stack_*`: `test` and `bench` build the C of a unit with the entry package's manifest `stack_mb`, as `--emit-c` does.
//! Each test writes its own tree into `scratch/runner_cli_560/<test name>/` at the repository root (git-ignored, removed and
//! recreated by the test; no two tests share a path, B-1849). No `.cm` file joins the corpus (DECISIONS 117.54).

mod common;

use common::{output_within, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

/// A fresh directory for one test.
fn case_dir(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().expect("the repository root").join("scratch").join("runner_cli_560").join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("create the case directory");
    d
}

fn write_file(path: &Path, contents: &str) {
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("create the directory");
    std::fs::write(path, contents).unwrap_or_else(|e| panic!("cannot write {}: {e}", path.display()));
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn report(o: &Output) -> String {
    format!("exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}", o.status.code(), text(&o.stdout), text(&o.stderr))
}

/// `caiman-proto ARGS` with `dir` as the working directory.
fn run_in(dir: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(dir);
    output_within(&mut cmd, scaled(300), &format!("caiman-proto {}", args.join(" "))).unwrap_or_else(|e| panic!("{e}"))
}

// ---------------------------------------------------------------------------------------------------------------
// C1: a mistyped path is a usage error.

/// One file with one test on line 2, and a directory `sub/` with another file.
fn path_tree(name: &str) -> PathBuf {
    let d = case_dir(name);
    write_file(&d.join("ok.cm"), "fn sum(n: Int): Int { n }\ntest \"sum one\" { check sum(1) == 1; }\n");
    write_file(&d.join("sub/inner.cm"), "fn two(): Int { 2 }\ntest \"two is two\" { check two() == 2; }\n");
    d
}

/// The word is refused: exit 2, stdout empty, stderr starts with `error: no such path: <word>` and then the usage.
fn refused(name: &str, word: &str) {
    let d = path_tree(name);
    let o = run_in(&d, &["test", "--engine", "interp", word]);
    let err = text(&o.stderr);
    assert_eq!(o.status.code(), Some(2), "{}", report(&o));
    assert_eq!(err.lines().next(), Some(format!("error: no such path: {word}").as_str()), "{}", report(&o));
    assert!(err.contains("usage: caiman-proto test"), "the usage follows the error\n{}", report(&o));
    assert!(o.stdout.is_empty(), "nothing is run\n{}", report(&o));
}

#[test]
fn path_missing_file_is_refused() {
    refused("path_missing_file_is_refused", "nonexist.cm");
}

#[test]
fn path_missing_dot_slash_file_is_refused() {
    refused("path_missing_dot_slash_file_is_refused", "./nonexist.cm");
}

#[test]
fn path_missing_directory_is_refused() {
    refused("path_missing_directory_is_refused", "nonexistdir/");
}

#[test]
fn path_missing_file_with_line_is_refused() {
    refused("path_missing_file_with_line_is_refused", "sub/nonexist.cm:12");
}

#[test]
fn path_missing_file_with_line_and_index_is_refused() {
    refused("path_missing_file_with_line_and_index_is_refused", "sub/nonexist.cm:12:1");
}

#[test]
fn path_missing_file_after_an_existing_one_is_refused_before_anything_runs() {
    let d = path_tree("path_missing_file_after_an_existing_one_is_refused_before_anything_runs");
    let o = run_in(&d, &["test", "--engine", "interp", "ok.cm", "typo.cm"]);
    assert_eq!(o.status.code(), Some(2), "{}", report(&o));
    assert_eq!(text(&o.stderr).lines().next(), Some("error: no such path: typo.cm"), "{}", report(&o));
    assert!(o.stdout.is_empty(), "{}", report(&o));
}

#[test]
fn path_existing_file_runs() {
    let d = path_tree("path_existing_file_runs");
    let o = run_in(&d, &["test", "--engine", "interp", "ok.cm"]);
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
    assert!(text(&o.stdout).contains("1 passed; 0 failed"), "{}", report(&o));
}

#[test]
fn path_existing_directory_runs() {
    let d = path_tree("path_existing_directory_runs");
    for word in ["sub/", "sub"] {
        let o = run_in(&d, &["test", "--engine", "interp", word]);
        assert_eq!(o.status.code(), Some(0), "{word}: {}", report(&o));
        assert!(text(&o.stdout).contains("1 passed; 0 failed"), "{word}: {}", report(&o));
    }
}

#[test]
fn path_existing_file_with_a_line_runs_the_unit_on_that_line() {
    let d = path_tree("path_existing_file_with_a_line_runs_the_unit_on_that_line");
    let o = run_in(&d, &["test", "--engine", "interp", "ok.cm:2"]);
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
    assert!(text(&o.stdout).contains("1 passed; 0 failed"), "{}", report(&o));
}

#[test]
fn path_a_word_that_is_neither_stays_a_name_glob() {
    let d = path_tree("path_a_word_that_is_neither_stays_a_name_glob");
    // `sum*` selects the test "sum one"; `parse` and `a b` select nothing and end ok with 0 units.
    let o = run_in(&d, &["test", "--engine", "interp", "sum*"]);
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
    assert!(text(&o.stdout).contains("1 passed; 0 failed"), "{}", report(&o));
    for word in ["parse", "a b", "json*"] {
        let o = run_in(&d, &["test", "--engine", "interp", word]);
        assert_eq!(o.status.code(), Some(0), "{word}: {}", report(&o));
        assert!(text(&o.stdout).contains("0 units"), "{word}: {}", report(&o));
        assert!(o.stderr.is_empty(), "{word}: {}", report(&o));
    }
}

// ---------------------------------------------------------------------------------------------------------------
// C2: a caret under a package diagnostic.

/// `lib` hides the trait `Show` (exposes `mk` and `Sq` only); `app` calls `show` on a `Sq`, which is E1501 at the line of the call.
fn caret_tree(name: &str, entry_src: &str) -> PathBuf {
    let d = case_dir(name);
    write_file(&d.join("lib/caiman.toml"), "package = \"lib\"\nlayer = 1\nexposes = [\"mk\", \"Sq\"]\n");
    write_file(
        &d.join("lib/lib.cm"),
        "trait Show { fn show(borrow self): Int; }\nstruct Sq { n: Int }\nimpl Show for Sq { fn show(borrow self): Int { self.n } }\npub fn mk(n: Int): Sq { Sq { n: n } }\n",
    );
    write_file(&d.join("app/caiman.toml"), "package = \"app\"\nlayer = 2\ndepends = [\"lib\"]\nexposes = [\"main\"]\n");
    write_file(&d.join("app/main.cm"), entry_src);
    d
}

const CALL: &str = "pub fn main() { let x = mk(1); let n = x.show(); print(n); }";

#[test]
fn caret_under_the_violating_line_of_a_package_diagnostic_passes() {
    let d = caret_tree("caret_under_the_violating_line_of_a_package_diagnostic_passes", &format!("// expect: compile E1501\nimport lib.lib;\n{CALL}\n//   ^ E1501\n"));
    let o = run_in(&d, &["test", "app/main.cm"]);
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
    assert!(text(&o.stdout).contains("1 passed; 0 failed"), "{}", report(&o));
}

#[test]
fn caret_one_line_off_a_package_diagnostic_fails() {
    // The violation is on line 4; the caret stands under line 2 (the import).
    let d = caret_tree("caret_one_line_off_a_package_diagnostic_fails", &format!("// expect: compile E1501\nimport lib.lib;\n//   ^ E1501\n{CALL}\n"));
    let o = run_in(&d, &["test", "app/main.cm"]);
    assert_eq!(o.status.code(), Some(1), "{}", report(&o));
    let out = text(&o.stdout);
    assert!(out.contains("caret at line 2 expected E1501"), "{}", report(&o));
    assert!(out.contains("0 passed; 1 failed"), "{}", report(&o));
}

#[test]
fn caret_with_the_wrong_code_under_a_package_diagnostic_fails() {
    let d = caret_tree("caret_with_the_wrong_code_under_a_package_diagnostic_fails", &format!("// expect: compile E1501\nimport lib.lib;\n{CALL}\n//   ^ E1502\n"));
    let o = run_in(&d, &["test", "app/main.cm"]);
    assert_eq!(o.status.code(), Some(1), "{}", report(&o));
    assert!(text(&o.stdout).contains("caret at line 3 expected E1502"), "{}", report(&o));
}

#[test]
fn caret_text_after_the_code_is_still_matched_against_a_package_diagnostic() {
    let d = caret_tree("caret_text_after_the_code_is_still_matched_against_a_package_diagnostic", &format!("// expect: compile E1501\nimport lib.lib;\n{CALL}\n//   ^ E1501 `Show` is not exposed\n"));
    let o = run_in(&d, &["test", "app/main.cm"]);
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
    let d = caret_tree("caret_text_after_the_code_is_still_matched_against_a_package_diagnostic", &format!("// expect: compile E1501\nimport lib.lib;\n{CALL}\n//   ^ E1501 no such words\n"));
    let o = run_in(&d, &["test", "app/main.cm"]);
    assert_eq!(o.status.code(), Some(1), "{}", report(&o));
}

#[test]
fn caret_does_not_match_a_diagnostic_of_an_imported_file_with_the_same_name_and_line() {
    // The violation is on line 5 of app/sub/main.cm; the caret stands under line 5 of the checked app/main.cm, where nothing is
    // wrong. The two files share a file name and a line number, not a path.
    let d = caret_tree("caret_does_not_match_a_diagnostic_of_an_imported_file_with_the_same_name_and_line", "// expect: compile E1501\nimport app.sub.main;\n\n\npub fn main() { print(viol()); }\n//   ^ E1501\n");
    write_file(&d.join("app/sub/main.cm"), "import lib.lib;\n\n\n\npub fn viol(): Int { let x = mk(1); let n = x.show(); n }\n");
    let o = run_in(&d, &["test", "app/main.cm"]);
    assert_eq!(o.status.code(), Some(1), "{}", report(&o));
    assert!(text(&o.stdout).contains("caret at line 5 expected E1501"), "{}", report(&o));
}

// ---------------------------------------------------------------------------------------------------------------
// C3: the manifest `stack_mb` reaches the C of `test` and `bench`.

/// A recursion 300,000 deep: it fits the default 128 MiB budget at gcc -O0 and cannot fit 2 MiB. (A million deep does not fit
/// 128 MiB at -O0, which `test --engine c` builds with.)
const DEEP_FN: &str = "fn sum(n: Int): Int { if n == 0 { 0 } else { n + sum(n - 1) } }\n";
const DEEP_TEST: &str = "test \"deep\" { check sum(300000) == 45000150000; }\n";
const DEEP_BENCH: &str = "pub fn main() { print(sum(3)); }\nbench sum { 300000 => 45000150000; }\n";

/// A package `dir/<pkg>/` with an optional `stack_mb` line and one file.
fn stack_pkg(dir: &Path, pkg: &str, stack_mb: Option<u32>, body: &str) -> PathBuf {
    let key = stack_mb.map_or(String::new(), |n| format!("stack_mb = {n}\n"));
    write_file(&dir.join(pkg).join("caiman.toml"), &format!("package = \"{pkg}\"\nlayer = 1\nexposes = [\"main\"]\n{key}"));
    let file = dir.join(pkg).join("main.cm");
    write_file(&file, &format!("{DEEP_FN}{body}"));
    file
}

#[test]
fn stack_manifest_budget_stops_a_deep_test_unit_in_c() {
    let d = case_dir("stack_manifest_budget_stops_a_deep_test_unit_in_c");
    stack_pkg(&d, "app", Some(2), &format!("pub fn main() {{ print(sum(3)); }}\n{DEEP_TEST}"));
    let o = run_in(&d, &["test", "--engine", "c", "app/main.cm"]);
    assert_eq!(o.status.code(), Some(1), "{}", report(&o));
    let out = text(&o.stdout);
    assert!(out.contains("recursion too deep in"), "{}", report(&o));
    assert!(out.contains("0 passed; 1 failed"), "{}", report(&o));
}

#[test]
fn stack_without_a_key_the_same_deep_test_unit_passes_in_c() {
    let d = case_dir("stack_without_a_key_the_same_deep_test_unit_passes_in_c");
    stack_pkg(&d, "app", None, &format!("pub fn main() {{ print(sum(3)); }}\n{DEEP_TEST}"));
    let o = run_in(&d, &["test", "--engine", "c", "app/main.cm"]);
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
    assert!(text(&o.stdout).contains("1 passed; 0 failed"), "{}", report(&o));
}

/// Two packages in one directory: each file is built with the budget of its own package, whichever loads last.
fn two_packages(name: &str, first_key: Option<u32>, second_key: Option<u32>) -> Output {
    let d = case_dir(name);
    stack_pkg(&d, "pa", first_key, &format!("pub fn main() {{ print(sum(3)); }}\n{DEEP_TEST}"));
    stack_pkg(&d, "pb", second_key, &format!("pub fn main() {{ print(sum(3)); }}\n{DEEP_TEST}"));
    run_in(&d, &["test", "--engine", "c", "."])
}

#[test]
fn stack_two_packages_the_first_with_a_key_each_get_their_own_budget() {
    let o = two_packages("stack_two_packages_the_first_with_a_key_each_get_their_own_budget", Some(2), None);
    let out = text(&o.stdout);
    assert_eq!(o.status.code(), Some(1), "{}", report(&o));
    assert!(out.contains("1 passed; 1 failed"), "{}", report(&o));
    assert!(out.contains("FAIL pa/main.cm"), "the keyed package fails\n{}", report(&o));
    assert!(out.contains("recursion too deep in"), "{}", report(&o));
}

#[test]
fn stack_two_packages_the_second_with_a_key_each_get_their_own_budget() {
    let o = two_packages("stack_two_packages_the_second_with_a_key_each_get_their_own_budget", None, Some(2));
    let out = text(&o.stdout);
    assert_eq!(o.status.code(), Some(1), "{}", report(&o));
    assert!(out.contains("1 passed; 1 failed"), "{}", report(&o));
    assert!(out.contains("FAIL pb/main.cm"), "the keyed package fails\n{}", report(&o));
}

#[test]
fn stack_bench_check_only_builds_the_manifest_budget() {
    let d = case_dir("stack_bench_check_only_builds_the_manifest_budget");
    stack_pkg(&d, "app", Some(2), DEEP_BENCH);
    let o = run_in(&d, &["bench", "--check-only", "app/main.cm"]);
    // The deep row's check stops in the C (2 MiB) and the row fails; with no key it is `checked, not timed` (the next test).
    assert_eq!(o.status.code(), Some(1), "{}", report(&o));
    assert!(text(&o.stdout).contains("FAIL app/main.cm:3 sum  `=> want` did not hold"), "{}", report(&o));
}

#[test]
fn stack_bench_without_a_key_checks_the_same_row() {
    let d = case_dir("stack_bench_without_a_key_checks_the_same_row");
    stack_pkg(&d, "app", None, DEEP_BENCH);
    let o = run_in(&d, &["bench", "--check-only", "app/main.cm"]);
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
    assert!(text(&o.stdout).contains("checked, not timed"), "{}", report(&o));
}

#[test]
fn stack_bench_emit_unit_c_carries_the_define() {
    let d = case_dir("stack_bench_emit_unit_c_carries_the_define");
    // A shallow row: the unit is built and written whatever the budget is.
    stack_pkg(&d, "app", Some(2), "pub fn main() { print(sum(3)); }\nbench sum { 3 => 6; }\n");
    let units = d.join("units");
    let o = run_in(&d, &["bench", "--emit-unit", units.to_str().expect("a UTF-8 path"), "app/main.cm"]);
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
    let c = std::fs::read_to_string(units.join("main.c")).unwrap_or_else(|e| panic!("no main.c in {}: {e}\n{}", units.display(), report(&o)));
    let first = c.match_indices("#define RT_STACK_MB_DEFAULT").next().map(|(i, _)| c[i..].lines().next().unwrap_or("").to_string());
    assert_eq!(first.as_deref(), Some("#define RT_STACK_MB_DEFAULT 2"), "the C of the unit carries the manifest budget");
}
