//! Lane 563 (B-1339, DECISIONS 117.563 D3): `caiman-proto --advise` on a named file that no manifest package owns writes one
//! NOTE line per such file on stderr. Stdout (the hint lines and the summary line) and the exit status are those of the
//! mode before the lane: every case below also compares stdout and the exit status with a base binary when the environment
//! variable `CAIMAN_563_BASE_BIN` names one (the lane's check C3 runs the tests that way).
//!
//! The programs are strings written under a per-test directory of the git-ignored `scratch/` (DECISIONS 117.54: no new
//! `.cm` file joins the corpus).

use std::path::PathBuf;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

/// A program with no hint of any rule: one small function and a `main`.
const CLEAN: &str = "fn twice(n: Int): Int { n * 2 }\npub fn main() { print(twice(2)); }\n";

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").canonicalize().unwrap()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).to_string()
}

/// Runs `bin` from the repository root, so the paths the run shows are those given.
fn run_with(bin: &str, args: &[&str]) -> Output {
    Command::new(bin).args(args).current_dir(root()).env_remove("CAIMAN_TRACE").output().expect("run caiman-proto")
}

/// Runs the binary under test and, when `CAIMAN_563_BASE_BIN` is set, the base binary on the same arguments: stdout and
/// the exit status must be byte-equal (the note is stderr only).
fn run(args: &[&str]) -> Output {
    let o = run_with(BIN, args);
    if let Ok(base) = std::env::var("CAIMAN_563_BASE_BIN") {
        let b = run_with(&base, args);
        assert_eq!(text(&o.stdout), text(&b.stdout), "stdout differs from the base binary for {:?}", args);
        assert_eq!(o.status.code(), b.status.code(), "exit status differs from the base binary for {:?}", args);
    }
    o
}

/// A fresh directory `scratch/source_tools_563/<test>` and the paths (as given to the binary) of `files` written in it.
fn tree(test: &str, files: &[(&str, &str)]) -> Vec<String> {
    let d = root().join("scratch/source_tools_563").join(test);
    let _ = std::fs::remove_dir_all(&d);
    let mut shown = Vec::new();
    for (rel, src) in files {
        let p = d.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, src).unwrap();
        shown.push(format!("scratch/source_tools_563/{}/{}", test, rel));
    }
    shown
}

fn note(path: &str) -> String {
    format!("advise: NOTE {} is in no manifest package, so no hint is checked for it (use --all to include it)\n", path)
}

/// The summary line of a run: its first two counters are the files and the lines.
fn summary(out: &str) -> String {
    out.lines().rev().find(|l| l.starts_with("advise: ") && l.contains(" files, ")).unwrap_or_else(|| panic!("no summary line in:\n{}", out)).to_string()
}

const ZERO: &str = "advise: 0 files, 0 lines, 0 hints (manual_try 0, state_never_built 0, state_wildcard 0, type_code 0), 0 allowed, 0 silent, 0 skipped";

#[test]
fn a_loose_file_gets_one_note_on_stderr_and_stdout_is_unchanged() {
    let p = tree("loose", &[("a.cm", CLEAN)]);
    let o = run(&["--advise", &p[0]]);
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(text(&o.stdout), format!("{}\n", ZERO), "stdout is the old summary line");
    assert_eq!(text(&o.stderr), note(&p[0]), "one NOTE line, the path as given");
}

#[test]
fn a_file_under_a_manifest_package_gets_no_note() {
    let p = tree("pkg", &[("caiman.toml", "package = \"p563\"\nlayer = 1\ndepends = []\nexposes = [\"main\"]\n"), ("m.cm", CLEAN)]);
    let o = run(&["--advise", &p[1]]);
    assert_eq!(o.status.code(), Some(0));
    let out = text(&o.stdout);
    assert!(summary(&out).starts_with("advise: 1 files, "), "the file is looked at: {}", out);
    assert_eq!(text(&o.stderr), "", "no note for a file that is in scope");
}

#[test]
fn a_loose_file_with_all_gets_no_note() {
    let p = tree("all", &[("a.cm", CLEAN)]);
    let o = run(&["--advise", "--all", &p[0]]);
    assert_eq!(o.status.code(), Some(0));
    assert!(summary(&text(&o.stdout)).starts_with("advise: 1 files, "), "{}", text(&o.stdout));
    assert_eq!(text(&o.stderr), "", "--all widens the scope, so there is nothing to say");
}

#[test]
fn a_path_that_does_not_load_gets_no_note_and_is_counted_as_skipped() {
    let p = tree("noload", &[("missing_import.cm", "import nothing.here;\npub fn main() { print(1); }\n"), ("broken.cm", "fn ( {\n")]);
    let gone = "scratch/source_tools_563/noload/does_not_exist.cm";
    // an import that resolves to nothing and a path that is no file: the loader refuses both, `skipped` counts them, no note
    let o = run(&["--advise", &p[0], gone]);
    assert_eq!(o.status.code(), Some(0));
    let out = text(&o.stdout);
    assert_eq!(summary(&out), "advise: 0 files, 0 lines, 0 hints (manual_try 0, state_never_built 0, state_wildcard 0, type_code 0), 0 allowed, 0 silent, 2 skipped", "{}", out);
    assert_eq!(text(&o.stderr), "", "a path the loader refuses is already counted as skipped");
    // a file with a syntax error does load (the parser sees it later), so it is a loose file like any other: one note
    let b = run(&["--advise", &p[1]]);
    assert_eq!(text(&b.stderr), note(&p[1]));
}

#[test]
fn two_loose_paths_give_two_notes_in_argument_order_and_the_manifest_one_none() {
    let p = tree(
        "order",
        &[("z_last.cm", CLEAN), ("a_first.cm", CLEAN), ("pk/caiman.toml", "package = \"p563b\"\nlayer = 1\ndepends = []\nexposes = [\"main\"]\n"), ("pk/m.cm", CLEAN)],
    );
    // the order of the arguments, not the sorted order of the names
    let o = run(&["--advise", &p[0], &p[3], &p[1]]);
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(text(&o.stderr), format!("{}{}", note(&p[0]), note(&p[1])), "{}", text(&o.stderr));
    assert!(summary(&text(&o.stdout)).starts_with("advise: 1 files, "), "{}", text(&o.stdout));
    // the same path twice is two named paths, so two notes
    let twice = run(&["--advise", &p[1], &p[1]]);
    assert_eq!(text(&twice.stderr), format!("{}{}", note(&p[1]), note(&p[1])));
}
