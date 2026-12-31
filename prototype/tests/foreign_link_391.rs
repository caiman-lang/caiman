//! Lane 391 (DECISIONS 117.391; B-1047): a `[foreign.X]` manifest section's `link` is a library name or a list of library
//! names, through the binary. C2: a copy of `examples/ffi_libm/` whose manifest links `["m", "dl"]` runs under `--run-c` to
//! the example's bytes, and a list entry the host does not have fails in cc, not in the manifest reader. D3: the lock is the
//! same for the string form and the list form (a `link` entry is never hashed). Also each manifest error text, through the
//! binary. Trees are written under the git-ignored `scratch/foreign_link_391/<test>/` at the repository root.

mod common;

use common::{output_within, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().expect("the repository root").to_path_buf()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn report(o: &Output) -> String {
    format!("exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}", o.status.code(), text(&o.stdout), text(&o.stderr))
}

/// Runs the compiler in `cwd` (a run under `--run-c` writes `scratch/run_c/<pid>/` below it, so each test uses its own).
fn run(args: &[&str], cwd: &Path) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(cwd);
    output_within(&mut cmd, scaled(300), &format!("caiman-proto {}", args.join(" "))).unwrap_or_else(|e| panic!("{e}"))
}

/// An empty `scratch/foreign_link_391/<name>/` and, inside it, a package directory `pkg/` (the loader reads the sibling
/// packages of a package directory, so two fixtures never share a parent).
fn fresh(name: &str) -> (PathBuf, PathBuf) {
    let root = repo().join("scratch").join("foreign_link_391").join(name);
    let _ = std::fs::remove_dir_all(&root);
    let pkg = root.join("pkg");
    std::fs::create_dir_all(&pkg).unwrap_or_else(|e| panic!("cannot create {}: {e}", pkg.display()));
    (root, pkg)
}

fn copy_dir(from: &Path, to: &Path) {
    for e in std::fs::read_dir(from).unwrap_or_else(|e| panic!("{}: {e}", from.display())) {
        let e = e.unwrap();
        let dest = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            std::fs::create_dir_all(&dest).unwrap();
            copy_dir(&e.path(), &dest);
        } else {
            std::fs::copy(e.path(), &dest).unwrap();
        }
    }
}

/// A copy of `examples/ffi_libm/` whose `link = "m"` line says `link_line` instead.
fn libm_copy(name: &str, link_line: &str) -> (PathBuf, PathBuf) {
    let (root, pkg) = fresh(name);
    copy_dir(&repo().join("examples/ffi_libm"), &pkg);
    set_link(&pkg, link_line);
    (root, pkg)
}

fn set_link(pkg: &Path, link_line: &str) {
    let path = pkg.join("caiman.toml");
    let body = std::fs::read_to_string(&path).unwrap();
    assert!(body.contains("link = \"m\"\n"), "the example manifest changed: {body}");
    std::fs::write(&path, body.replace("link = \"m\"\n", &format!("{link_line}\n"))).unwrap();
}

fn expected() -> String {
    std::fs::read_to_string(repo().join("examples/ffi_libm/main.expected")).expect("examples/ffi_libm/main.expected")
}

/// `link = ["m", "dl"]` (two system libraries in one section) links under `--run-c` and prints the example's bytes.
#[test]
fn run_c_links_a_list_of_two_libraries() {
    let (root, _pkg) = libm_copy("run_c_list", "link = [\"m\", \"dl\"]");
    let out = run(&["--run-c", "pkg/main.cm"], &root);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert_eq!(text(&out.stdout), expected(), "{}", report(&out));
}

/// The same list over three lines.
#[test]
fn run_c_links_a_list_spread_over_three_lines() {
    let (root, _pkg) = libm_copy("run_c_multiline", "link = [\n    \"m\",\n    \"dl\",\n]");
    let out = run(&["--run-c", "pkg/main.cm"], &root);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert_eq!(text(&out.stdout), expected(), "{}", report(&out));
}

/// A list entry the host does not have is a cc (link) failure with the existing message, not a manifest error.
#[test]
fn run_c_unknown_library_in_a_list_fails_in_cc() {
    let (root, _pkg) = libm_copy("run_c_unknown", "link = [\"m\", \"caiman_no_such_lib_391\"]");
    let out = run(&["--run-c", "pkg/main.cm"], &root);
    let err = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{}", report(&out));
    assert!(err.contains("error: cc failed on"), "{}", report(&out));
    assert!(err.contains("check each `@foreign` declaration"), "{}", report(&out));
    assert!(err.contains("caiman_no_such_lib_391"), "the linker names the missing library: {}", report(&out));
    assert!(!err.contains("has a bad value") && !err.contains("caiman.toml"), "a manifest error: {}", report(&out));
}

/// Each manifest error, through the binary: exit 2, the text on stderr, the manifest path named, no program output.
#[test]
fn manifest_errors_stop_the_run_and_name_the_section_and_the_key() {
    let cases: [(&str, &str); 6] = [
        ("link = []", "`link` of `[foreign.Libm]` is an empty list: leave the key out"),
        ("link = [\"m\", \"m\"]", "`link` of `[foreign.Libm]` lists `m` twice"),
        ("link = [\"-lm\"]", "`link` of `[foreign.Libm]` must be a library name"),
        ("link = [\"m n\"]", "`link` of `[foreign.Libm]` must be a library name"),
        ("link = [1]", "`link` of `[foreign.Libm]` must be a library name or a list of library names"),
        ("link = 3", "`link` of `[foreign.Libm]` must be a library name or a list of library names"),
    ];
    for (i, (line, want)) in cases.iter().enumerate() {
        let (root, _pkg) = libm_copy(&format!("manifest_error_{i}"), line);
        let out = run(&["pkg/main.cm"], &root);
        let err = text(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{line}: {}", report(&out));
        assert!(err.contains(want) && err.contains("caiman.toml"), "{line}: wanted `{want}`\n{}", report(&out));
        assert!(out.stdout.is_empty(), "{line}: the program ran\n{}", report(&out));
    }
}

/// D3: a `link` entry is never hashed, so `--lock-write` and `--lock-check` give the same output for the string form and for
/// the list form of the same package.
#[test]
fn lock_is_the_same_for_the_string_form_and_the_list_form() {
    let (root, pkg) = fresh("lock");
    copy_dir(&repo().join("prototype/tests/packages_340/locked"), &pkg);
    let manifest = pkg.join("caiman.toml");
    let base = std::fs::read_to_string(&manifest).unwrap();
    let with_link = |line: &str| base.replace("header = \"stdint.h\"\nc_sources = [\"shim.c\", \"other.c\"]\n", &format!("{line}\nheader = \"stdint.h\"\nc_sources = [\"shim.c\", \"other.c\"]\n"));
    let pkg_s = pkg.to_str().unwrap();
    let mut seen: Vec<(String, String, String, String)> = Vec::new();
    for line in ["link = \"z\"", "link = [\"z\", \"m\"]"] {
        let body = with_link(line);
        assert!(body.contains(line), "the fixture manifest changed: {base}");
        std::fs::write(&manifest, body).unwrap();
        let _ = std::fs::remove_file(pkg.join("caiman.lock"));
        let w = run(&["--lock-write", pkg_s], &root);
        assert_eq!(w.status.code(), Some(0), "{line}: {}", report(&w));
        let lock = std::fs::read_to_string(pkg.join("caiman.lock")).unwrap();
        let c = run(&["--lock-check", pkg_s], &root);
        assert_eq!(c.status.code(), Some(0), "{line}: {}", report(&c));
        seen.push((text(&w.stdout), lock, text(&c.stdout), text(&c.stderr)));
    }
    assert_eq!(seen[0], seen[1], "the lock moved with the form of `link`");
    assert_eq!(seen[1].2.trim(), "lock: ok 5 files");
}
