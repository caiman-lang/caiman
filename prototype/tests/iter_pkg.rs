//! ref: `import std.iter` must compile and run.
//!
//! `std/iter.cm` joined the repository in the sync commit aeefce43f and no gate test ever compiled it: a std package
//! is parsed only when a program imports it, and no test imported `std.iter`, so a parse error at its line 44
//! (`init: own S`, an `own` mode written inside a parameter type, which the `Param` production of GRAMMAR.ebnf does
//! not have) reached main while the iterator stage methods kept working without the import.
//!
//! `std_iter_import_runs_a_fused_pipeline` pins this package; `no_std_package_has_a_parse_error` is the general guard
//! that would have caught it: every `std/**/*.cm` package must parse through the loader. The sweep asserts the parse
//! stage only; a package that is imported on its own may still stop at a later lint or manifest check, which is not
//! this test's subject.

mod common;

use common::{output_within, private_dir, scaled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn report(out: &Output) -> String {
    format!(
        "status {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    )
}

/// Writes `src` as `name.cm` in `dir` and runs it with the interpreter, with the repository's `std` as the std root.
fn run(dir: &Path, name: &str, src: &str) -> Output {
    let p = dir.join(format!("{name}.cm"));
    fs::write(&p, src).expect("write the program");
    let root = repo();
    let mut cmd = Command::new(BIN);
    cmd.arg(&p)
        .current_dir(&root)
        .env("CAIMAN_STD_ROOT", root.join("std"));
    output_within(&mut cmd, scaled(120), &format!("caiman-proto {name}")).unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn std_iter_import_runs_a_fused_pipeline() {
    let dir = private_dir(&repo().join("scratch/iter_pkg"), "pipeline");
    // 1..11 doubled is 2, 4, .. 20; the multiples of 3 are 6, 12 and 18.
    let src = "import std.iter;\n\
pub fn main() {\n\
    let total = (1..11).map(x => x * 2).filter(x => x % 3 == 0).sum();\n\
    print(total);\n\
}\n";
    let out = run(&dir, "fused", src);
    assert_eq!(out.status.code(), Some(0), "`import std.iter` must compile and run:\n{}", report(&out));
    assert_eq!(text(&out.stdout), "36\n", "the fused pipeline prints the sum:\n{}", report(&out));
}

fn cm_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            cm_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "cm") {
            out.push(p);
        }
    }
}

#[test]
fn no_std_package_has_a_parse_error() {
    let root = repo();
    let std_root = root.join("std");
    let dir = private_dir(&root.join("scratch/iter_pkg"), "sweep");
    let mut files = Vec::new();
    cm_files(&std_root, &mut files);
    files.sort();
    assert!(files.len() >= 200, "the std corpus is walked: {} files", files.len());
    let mut bad: Vec<String> = Vec::new();
    for f in &files {
        let rel = f.strip_prefix(&std_root).expect("a file under std");
        let module = rel
            .with_extension("")
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(".");
        let out = run(&dir, "sweep", &format!("import std.{module};\npub fn main() {{}}\n"));
        let all = format!("{}{}", text(&out.stdout), text(&out.stderr));
        if all.contains("parse error") {
            bad.push(format!("std.{module}: {}", all.lines().next().unwrap_or("")));
        }
    }
    assert!(
        bad.is_empty(),
        "std packages that do not parse ({}):\n  {}",
        bad.len(),
        bad.join("\n  ")
    );
}
