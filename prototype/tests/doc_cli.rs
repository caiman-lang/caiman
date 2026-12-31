//! Lane 175 (B-508): `caiman-proto doc <file>` lists the exposed functions of the file's package with their `///` doc
//! comment lines and their `examples` rows, adds the H1607 hint for a long examples block, and reports the front end's
//! own codes (exit 1) for a file that does not pass.
//!
//! Lane 433 adds four fixes: the examples of the `<name>_test.cm` sibling (B-929), the sibling files of a package that the
//! entry does not import (B-930), the H1607 hint printed once (B-941) and, in `lint_size_tests.rs`, the baseline (B-940).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn doc(file: &Path) -> Output {
    // run from the file's directory so the shown paths do not depend on the checkout
    Command::new(BIN)
        .arg("doc")
        .arg(file.file_name().unwrap())
        .current_dir(file.parent().unwrap())
        .output()
        .expect("runs")
}

fn fixture(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/doc_fixture")
        .join(rel)
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("caiman_doc_{}_{}", std::process::id(), name));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn examples_of(rows: usize) -> String {
    let body: String = (0..rows)
        .map(|i| format!("    {} => {};\n", i, i))
        .collect();
    format!("fn f(x: Int): Int = x;\n\nexamples f {{\n{}}}\n", body)
}

#[test]
fn doc_golden_lists_the_exposed_functions_with_doc_lines_and_examples() {
    let out = doc(&fixture("geom/geom.cm"));
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let got = String::from_utf8(out.stdout).unwrap();
    let want = std::fs::read_to_string(fixture("geom.golden")).unwrap();
    assert_eq!(
        got, want,
        "stdout differs from tests/doc_fixture/geom.golden"
    );
    for line in [
        "pub fn area(w: Int, h: Int): Int",
        "/// Area of a rectangle, in cells.",
        "(2, 3) => 6;",
        "(0, 5) => 0;",
        "pub fn scale(len: Int, k: Int): Int",
    ] {
        assert!(got.contains(line), "missing `{}` in\n{}", line, got);
    }
    assert!(
        !got.contains("clamp"),
        "a function the manifest does not expose is not printed:\n{}",
        got
    );
}

#[test]
fn doc_hint_fires_past_max_examples_lines_and_not_at_it() {
    let dir = scratch("hint");
    // the block counts its header and closing brace: 18 rows = 20 lines is at the limit, 19 rows = 21 lines is past it
    std::fs::write(dir.join("at.cm"), examples_of(18)).unwrap();
    std::fs::write(dir.join("past.cm"), examples_of(19)).unwrap();
    let at = doc(&dir.join("at.cm"));
    assert_eq!(at.status.code(), Some(0));
    assert!(
        !String::from_utf8_lossy(&at.stdout).contains("H1607"),
        "{}",
        String::from_utf8_lossy(&at.stdout)
    );
    let past = doc(&dir.join("past.cm"));
    assert_eq!(past.status.code(), Some(0), "the hint is never an error");
    let text = String::from_utf8(past.stdout).unwrap();
    let hint = text
        .lines()
        .find(|l| l.contains("hint[H1607]"))
        .unwrap_or_else(|| panic!("no hint in\n{}", text));
    assert!(
        hint.contains("<name>_test.cm") && hint.contains("`f`"),
        "{}",
        hint
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn doc_reports_the_front_end_codes_and_exits_1() {
    let dir = scratch("fail");
    std::fs::write(
        dir.join("bad.cm"),
        "/// Doc.\nfn f(x: Int): Int {\n    let y: Int = true;\n    x\n}\n",
    )
    .unwrap();
    let out = doc(&dir.join("bad.cm"));
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("E1401"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stdout.is_empty(),
        "nothing is documented for a file that fails the front end"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn doc_of_a_default_package_file_prints_every_top_level_function() {
    let dir = scratch("default");
    std::fs::write(dir.join("m.cm"), "/// One.\nfn one(): Int = 1;\n\nfn two(): Int {\n    2\n}\n\nfn main() {\n    print(one() + two());\n}\n").unwrap();
    let out = doc(&dir.join("m.cm"));
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(
        text,
        "package main\n\nfn one(): Int\n    /// One.\n\nfn two(): Int\n\nfn main()\n"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn doc_needs_exactly_one_file() {
    let out = Command::new(BIN).arg("doc").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("usage: caiman-proto doc"));
}

// ----- lane 433 (DECISIONS 117.433) -----

/// A package directory with a manifest and the given files.
fn package(name: &str, exposes: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = scratch(name);
    std::fs::write(
        dir.join("caiman.toml"),
        format!("package = \"shape\"\nexposes = [{}]\n", exposes),
    )
    .unwrap();
    for (n, t) in files {
        std::fs::write(dir.join(n), t).unwrap();
    }
    dir
}

const AREA: &str = "pub fn area(w: Int, h: Int): Int = w * h;\n\nexamples area {\n    (1, 1) => 1;\n}\n";

fn text(out: &[u8]) -> String {
    String::from_utf8_lossy(out).into_owned()
}

#[test]
fn doc_reads_the_examples_of_the_test_sibling() {
    // B-929: the rows of `shape_test.cm` appear under the function, after the rows of `shape.cm`, with no H1607 line
    // even for a block past the limit (the hint sends the user to the test file, which has its own length rule)
    let long: String = (0..19).map(|i| format!("    ({}, 1) => {};\n", i, i)).collect();
    let dir = package(
        "sibling",
        "\"area\"",
        &[
            ("shape.cm", AREA),
            ("shape_test.cm", &format!("examples area {{\n{}}}\n", long)),
        ],
    );
    let out = doc(&dir.join("shape.cm"));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let got = text(&out.stdout);
    let first = got.find("(1, 1) => 1;").expect("rows of shape.cm");
    let second = got.find("(0, 1) => 0;").expect("rows of shape_test.cm");
    let last = got.find("(18, 1) => 18;").expect("last row of shape_test.cm");
    assert!(first < second && second < last, "{}", got);
    assert_eq!(got.matches("    examples:\n").count(), 2, "{}", got);
    assert!(!got.contains("H1607"), "no hint for a block of the test file:\n{}", got);
    assert!(!text(&out.stderr).contains("H1607"), "{}", text(&out.stderr));

    // a test file that cannot be lexed: one warning on stderr, the doc goes on, exit 0
    std::fs::write(dir.join("shape_test.cm"), "examples area {\n    \"unterminated\n").unwrap();
    let out = doc(&dir.join("shape.cm"));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let err = text(&out.stderr);
    assert!(
        err.lines()
            .any(|l| l.starts_with("warning: cannot read examples from ") && l.contains("shape_test.cm")),
        "{}",
        err
    );
    assert_eq!(
        text(&out.stdout),
        "package shape\n\npub fn area(w: Int, h: Int): Int\n    examples:\n        (1, 1) => 1;\n"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn doc_of_a_test_entry_shows_its_blocks_under_the_functions_it_imports() {
    // D1: the entry is `shape_test.cm`; the file it imports is documented, with the blocks of the entry under `area`
    let dir = package(
        "testentry",
        "\"area\"",
        &[
            ("shape.cm", AREA),
            ("shape_test.cm", "import shape;\n\nexamples area {\n    (2, 3) => 6;\n}\n"),
        ],
    );
    let out = doc(&dir.join("shape_test.cm"));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        "package shape\n\npub fn area(w: Int, h: Int): Int\n    examples:\n        (1, 1) => 1;\n    examples:\n        (2, 3) => 6;\n"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn doc_documents_the_sibling_files_the_entry_does_not_import() {
    // B-930: `shape.cm` does not import `edge.cm`, but the manifest exposes a function that `edge.cm` defines
    let dir = package(
        "siblings",
        "\"area\", \"perimeter\"",
        &[
            ("shape.cm", AREA),
            ("edge.cm", "/// Around the rectangle.\npub fn perimeter(w: Int, h: Int): Int = 2 * (w + h);\n"),
            ("edge_test.cm", "examples perimeter {\n    (1, 1) => 4;\n}\n"),
            ("notes.cm", "this is not a program"),
        ],
    );
    let out = doc(&dir.join("shape.cm"));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        "package shape\n\npub fn area(w: Int, h: Int): Int\n    examples:\n        (1, 1) => 1;\n\npub fn perimeter(w: Int, h: Int): Int\n    /// Around the rectangle.\n    examples:\n        (1, 1) => 4;\n"
    );
    let err = text(&out.stderr);
    assert!(
        err.lines().any(|l| l.starts_with("note: the files next to shape.cm were read without the front end: ")
            && l.contains("edge.cm")),
        "{}",
        err
    );
    assert!(
        err.lines().any(|l| l.contains("notes.cm") && l.contains("ignored")),
        "a sibling that does not parse is listed as ignored:\n{}",
        err
    );
    assert!(!err.contains("error["), "{}", err);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn doc_keeps_e1506_for_an_item_no_file_defines() {
    // B-930: `ghost` is defined in no file of the directory, so today's E1506 line and exit code stay
    let dir = package(
        "ghost",
        "\"area\", \"perimeter\", \"ghost\"",
        &[
            ("shape.cm", AREA),
            ("edge.cm", "pub fn perimeter(w: Int, h: Int): Int = 2 * (w + h);\n"),
        ],
    );
    let out = doc(&dir.join("shape.cm"));
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let err = text(&out.stderr);
    assert!(
        err.contains("error[E1506]: package `shape` exposes `ghost`, which it does not define"),
        "{}",
        err
    );
    assert!(out.stdout.is_empty(), "{}", text(&out.stdout));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn doc_prints_the_h1607_hint_once() {
    // B-941: a package with a manifest got the hint on stderr (the compile) and on stdout (the doc)
    let rows: String = (0..19).map(|i| format!("    {} => {};\n", i, i)).collect();
    let src = format!("pub fn f(x: Int): Int = x;\n\nfn main() {{\n}}\n\nexamples f {{\n{}}}\n", rows);
    let dir = package("once", "\"f\"", &[("shape.cm", &src)]);
    let out = doc(&dir.join("shape.cm"));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout).matches("hint[H1607]").count(), 1, "{}", text(&out.stdout));
    assert_eq!(text(&out.stderr).matches("hint[H1607]").count(), 0, "{}", text(&out.stderr));
    // another command still prints it once on stderr
    let emit = Command::new(BIN)
        .args(["--emit-c", "shape.cm"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert_eq!(text(&emit.stderr).matches("hint[H1607]").count(), 1, "{}", text(&emit.stderr));
    let _ = std::fs::remove_dir_all(dir);
}
