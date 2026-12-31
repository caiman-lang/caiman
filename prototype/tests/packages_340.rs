//! Lane 340 (DECISIONS 117.340; docs/design/PACKAGES_V1_DESIGN.md): the v1 package story, through the binary.
//! C1 `lock_write*`: `caiman-proto --lock-write` and `--lock-check` on `tests/packages_340/locked/`.
//! C2 `lock_check*`: the hash lock is checked on every path (interpreter, `--run-c`, `--emit-c`, `test`, `bench`).
//! C3 `pathdep*`: a dependency is a directory (`tests/packages_340/pathdep/`) and its four failure codes.
//! C4 `budget*`: `max_exposed` under `[limits]`, std silent at its budget, the nested package that depends on std.
//! Generated trees go to `scratch/packages_340/` at the repository root (git-ignored).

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

/// Standard output then standard error.
fn both(o: &Output) -> String {
    format!("{}{}", text(&o.stdout), text(&o.stderr))
}

fn report(o: &Output) -> String {
    format!("exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}", o.status.code(), text(&o.stdout), text(&o.stderr))
}

fn s(p: &Path) -> &str {
    p.to_str().expect("a UTF-8 path")
}

fn crate_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn repo_root() -> PathBuf {
    crate_root().parent().expect("the repository root").to_path_buf()
}

fn fresh_dir(name: &str) -> PathBuf {
    let dir = repo_root().join("scratch").join("packages_340").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("cannot create {}: {e}", dir.display()));
    dir
}

/// A fresh package directory `scratch/packages_340/<name>/pkg`: the loader knows every sibling package of a package directory
/// (the other children of its parent), so two fixtures never share a parent.
fn fresh_pkg(name: &str) -> PathBuf {
    let dir = fresh_dir(name).join("pkg");
    std::fs::create_dir_all(&dir).expect("create the package directory");
    dir
}

fn write_file(path: &Path, contents: &str) {
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("create the directory");
    std::fs::write(path, contents).unwrap_or_else(|e| panic!("cannot write {}: {e}", path.display()));
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

fn copy_tree(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).expect("create the directory");
    for e in std::fs::read_dir(src).expect("read the directory") {
        let e = e.expect("an entry");
        let (from, to) = (e.path(), dst.join(e.file_name()));
        if from.is_dir() {
            copy_tree(&from, &to);
        } else {
            std::fs::copy(&from, &to).expect("copy a file");
        }
    }
}

fn fixture(rel: &str) -> PathBuf {
    crate_root().join("tests").join("packages_340").join(rel)
}

fn sha256sum_of(path: &Path) -> String {
    let o = Command::new("sha256sum").arg(path).output().expect("sha256sum is installed");
    text(&o.stdout).split_whitespace().next().expect("a hash").to_string()
}

// ---------- C1: the lock file ----------

const H_OTHER: &str = "8ea6d5add5e8399def5ec680828df6764db962e224fb8a7041a60fe01350ced9";
const H_SHIM: &str = "48f8ad8dc32919ed381f4ec56b5745daaf5909dbe80be1b092f313f659fcdfa4";
const H_LIB_C: &str = "f6a9584374786978ff5c90c5a17bad53362f51c20450d37379548424cd2b0601";
const H_LIB_H: &str = "eed64cfb30d7bf8f187823c80187ffc478506b0ccfaa099714d62cbeea52bce4";
const H_INNER: &str = "2416812098a1849578da91a718720df7c6bacd3daa297ab622c9a107acc773f0";

/// The lock `--lock-write` writes for the fixture package (D1): the header, then the five files sorted bytewise.
fn expected_lock() -> String {
    format!(
        "# caiman-lock 1\n{H_OTHER}  other.c\n{H_SHIM}  shim.c\n{H_LIB_C}  vendor/lib.c\n{H_LIB_H}  vendor/lib.h\n{H_INNER}  vendor/sub/inner.h\n"
    )
}

/// A copy of `tests/packages_340/locked/` whose program is `<name>.cm` (so each test has its own C artifacts).
fn locked_copy(name: &str) -> PathBuf {
    let dir = fresh_pkg(name);
    copy_tree(&fixture("locked"), &dir);
    // The fixture commits its lock (B-1179); the tests that start from this copy start without one.
    let _ = std::fs::remove_file(dir.join("caiman.lock"));
    std::fs::rename(dir.join("lock340.cm"), dir.join(format!("{name}.cm"))).expect("rename the program");
    dir
}

fn locked_with_lock(name: &str) -> PathBuf {
    let dir = locked_copy(name);
    let o = run(&["--lock-write", s(&dir)]);
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
    dir
}

#[test]
fn lock_write_writes_the_d1_format_and_sha256sum_verifies_it() {
    let dir = locked_copy("lock_write_ok");
    let o = run(&["--lock-write", s(&dir)]);
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
    let lock = read(&dir.join("caiman.lock"));
    assert_eq!(lock, expected_lock());
    assert!(text(&o.stdout).contains("vendor/sub/inner.h"), "the lines written are printed: {}", report(&o));
    // The independent check: sha256sum -c in the package directory, no Caiman at hand.
    let c = Command::new("sha256sum").arg("-c").arg("caiman.lock").current_dir(&dir).output().expect("sha256sum");
    let so = text(&c.stdout);
    eprintln!("sha256sum -c caiman.lock:\n{so}{}", text(&c.stderr));
    assert!(c.status.success(), "sha256sum -c failed: {so}{}", text(&c.stderr));
    assert_eq!(so.lines().filter(|l| l.ends_with(": OK")).count(), 5, "{so}");
    // A second write gives the same bytes; the check prints the count.
    let o2 = run(&["--lock-write", s(&dir)]);
    assert_eq!(o2.status.code(), Some(0), "{}", report(&o2));
    assert_eq!(read(&dir.join("caiman.lock")), lock);
    let chk = run(&["--lock-check", s(&dir)]);
    assert_eq!(chk.status.code(), Some(0), "{}", report(&chk));
    assert_eq!(text(&chk.stdout).trim(), "lock: ok 5 files", "{}", report(&chk));
}

fn no_lock_written(dir: &Path) {
    let names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert!(!names.iter().any(|n| n.starts_with("caiman.lock")), "a lock or a temporary file was left: {names:?}");
}

#[test]
fn lock_write_refuses_a_directory_without_a_manifest() {
    let dir = fresh_dir("lock_write_no_manifest");
    write_file(&dir.join("x.c"), "int x;\n");
    let o = run(&["--lock-write", s(&dir)]);
    assert_ne!(o.status.code(), Some(0), "{}", report(&o));
    assert!(both(&o).contains("caiman.toml"), "{}", report(&o));
    no_lock_written(&dir);
}

#[test]
fn lock_write_refuses_a_symlink_under_vendor() {
    let dir = locked_copy("lock_write_symlink");
    std::os::unix::fs::symlink("lib.h", dir.join("vendor/link.h")).expect("symlink");
    let o = run(&["--lock-write", s(&dir)]);
    assert_ne!(o.status.code(), Some(0), "{}", report(&o));
    assert!(both(&o).contains("vendor/link.h") && both(&o).contains("symbolic link"), "{}", report(&o));
    no_lock_written(&dir);
}

#[test]
fn lock_write_refuses_a_missing_c_source() {
    let dir = locked_copy("lock_write_missing_source");
    std::fs::remove_file(dir.join("other.c")).unwrap();
    let o = run(&["--lock-write", s(&dir)]);
    assert_ne!(o.status.code(), Some(0), "{}", report(&o));
    assert!(both(&o).contains("other.c"), "{}", report(&o));
    no_lock_written(&dir);
}

#[test]
fn lock_write_refuses_a_file_over_268435456_bytes() {
    let dir = locked_copy("lock_write_oversize");
    let big = std::fs::File::create(dir.join("vendor/big.bin")).unwrap();
    big.set_len(268_435_457).unwrap(); // sparse: no disk is used
    let o = run(&["--lock-write", s(&dir)]);
    assert_ne!(o.status.code(), Some(0), "{}", report(&o));
    assert!(both(&o).contains("vendor/big.bin") && both(&o).contains("268435456"), "{}", report(&o));
    no_lock_written(&dir);
    std::fs::remove_file(dir.join("vendor/big.bin")).unwrap();
}

// ---------- C2: the check on every path ----------

fn path_args(dir: &Path, name: &str) -> Vec<(&'static str, Vec<String>)> {
    let prog = s(&dir.join(format!("{name}.cm"))).to_string();
    vec![
        ("interpreter", vec![prog.clone()]),
        ("--run-c", vec!["--run-c".into(), prog.clone()]),
        ("--emit-c", vec!["--emit-c".into(), prog.clone()]),
        ("test", vec!["test".into(), prog.clone()]),
        ("bench", vec!["bench".into(), prog]),
    ]
}

fn run_vec(args: &[String]) -> Output {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run(&refs)
}

#[test]
fn lock_check_passes_on_every_path_for_the_locked_package() {
    let dir = locked_with_lock("lock_check_ok");
    for (label, args) in path_args(&dir, "lock_check_ok") {
        let o = run_vec(&args);
        eprintln!("[{label}] exit {:?}", o.status.code());
        assert_eq!(o.status.code(), Some(0), "[{label}] {}", report(&o));
        assert!(!both(&o).contains("E1502"), "[{label}] {}", report(&o));
        match label {
            "interpreter" | "--run-c" => assert_eq!(text(&o.stdout).trim(), "16", "[{label}] {}", report(&o)),
            "--emit-c" => assert!(text(&o.stdout).contains("cm_twice"), "[{label}] {}", report(&o)),
            "test" => assert!(text(&o.stdout).contains("test result: ok"), "[{label}] {}", report(&o)),
            _ => assert!(text(&o.stdout).contains("1 bench row(s)"), "[{label}] {}", report(&o)),
        }
    }
}

/// Every path ends in exactly one `error[E1502]` that contains each needle, and `--lock-check` fails the same way.
fn assert_every_path_fails(dir: &Path, name: &str, needles: &[&str]) {
    let mut all = path_args(dir, name);
    all.push(("--lock-check", vec!["--lock-check".into(), s(dir).to_string()]));
    for (label, args) in all {
        let o = run_vec(&args);
        let out = both(&o);
        assert_ne!(o.status.code(), Some(0), "[{label}] {}", report(&o));
        assert_eq!(out.matches("error[E1502]").count(), 1, "[{label}] once, not doubled: {}", report(&o));
        for n in needles {
            assert!(out.contains(n), "[{label}] missing `{n}`: {}", report(&o));
        }
        eprintln!("[{label}] {}", out.lines().find(|l| l.contains("E1502")).unwrap_or(""));
    }
}

#[test]
fn lock_check_one_byte_of_a_vendored_file_changed() {
    let dir = locked_with_lock("lock_check_changed");
    let f = dir.join("vendor/lib.c");
    let mut b = std::fs::read(&f).unwrap();
    b.push(b' ');
    std::fs::write(&f, &b).unwrap();
    let found = sha256sum_of(&f);
    assert_every_path_fails(&dir, "lock_check_changed", &["vendpkg", "vendor/lib.c", H_LIB_C, &found, "--lock-write"]);
}

#[test]
fn lock_check_a_vendored_file_added_after_the_lock() {
    let dir = locked_with_lock("lock_check_added");
    write_file(&dir.join("vendor/new.h"), "#define NEW 1\n");
    let found = sha256sum_of(&dir.join("vendor/new.h"));
    assert_every_path_fails(&dir, "lock_check_added", &["vendpkg", "vendor/new.h", "not listed", &found, "--lock-write"]);
}

#[test]
fn lock_check_a_vendored_file_deleted() {
    let dir = locked_with_lock("lock_check_deleted");
    std::fs::remove_file(dir.join("vendor/sub/inner.h")).unwrap();
    assert_every_path_fails(&dir, "lock_check_deleted", &["vendpkg", "vendor/sub/inner.h", H_INNER, "no longer exists", "--lock-write"]);
}

#[test]
fn lock_check_a_listed_c_source_outside_vendor_changed() {
    let dir = locked_with_lock("lock_check_shim");
    let f = dir.join("shim.c");
    let mut b = std::fs::read(&f).unwrap();
    b.extend_from_slice(b"/* edit */\n");
    std::fs::write(&f, &b).unwrap();
    let found = sha256sum_of(&f);
    assert_every_path_fails(&dir, "lock_check_shim", &["vendpkg", "shim.c", H_SHIM, &found, "--lock-write"]);
}

#[test]
fn lock_check_no_lock_with_a_vendor_file_present() {
    let dir = locked_copy("lock_check_no_lock");
    assert_every_path_fails(&dir, "lock_check_no_lock", &["vendpkg", "caiman.lock", "vendor/", "--lock-write"]);
}

#[test]
fn lock_check_an_entry_for_a_file_that_is_no_source_and_not_under_vendor() {
    let dir = locked_with_lock("lock_check_stale");
    write_file(&dir.join("notes.txt"), "notes\n");
    let h = sha256sum_of(&dir.join("notes.txt"));
    let lock = read(&dir.join("caiman.lock")).replacen('\n', &format!("\n{h}  notes.txt\n"), 1);
    std::fs::write(dir.join("caiman.lock"), lock).unwrap();
    assert_every_path_fails(&dir, "lock_check_stale", &["vendpkg", "notes.txt", "neither", "--lock-write"]);
}

/// The 12 malformed locks of the corpus: each is `(label, mutation of the valid lock text)`.
fn malformed_corpus() -> Vec<(&'static str, Box<dyn Fn(&str) -> String>)> {
    let first_hash = || H_OTHER.to_string();
    vec![
        ("wrong first line", Box::new(|l: &str| l.replacen("# caiman-lock 1", "# caiman-lock 2", 1))),
        ("uppercase hex", Box::new(move |l: &str| l.replacen(&first_hash(), &first_hash().to_uppercase(), 1))),
        ("63 hex digits", Box::new(move |l: &str| l.replacen(&first_hash(), &first_hash()[..63], 1))),
        ("one space", Box::new(|l: &str| l.replacen("  other.c", " other.c", 1))),
        ("dot dot in a path", Box::new(|l: &str| l.replacen("  other.c", "  vendor/../other.c", 1))),
        ("absolute path", Box::new(|l: &str| l.replacen("  other.c", "  /etc/other.c", 1))),
        ("duplicate", Box::new(|l: &str| format!("{l}{H_INNER}  vendor/sub/inner.h\n"))),
        (
            "unsorted",
            Box::new(|l: &str| {
                let mut lines: Vec<&str> = l.lines().collect();
                lines.swap(1, 2);
                lines.join("\n") + "\n"
            }),
        ),
        ("CRLF", Box::new(|l: &str| l.replace('\n', "\r\n"))),
        ("no final newline", Box::new(|l: &str| l.trim_end_matches('\n').to_string())),
        ("byte order mark", Box::new(|l: &str| format!("\u{feff}{l}"))),
        ("empty file", Box::new(|_: &str| String::new())),
    ]
}

#[test]
fn lock_check_the_twelve_malformed_locks() {
    let corpus = malformed_corpus();
    assert_eq!(corpus.len(), 12);
    for (i, (label, mutate)) in corpus.iter().enumerate() {
        let name = format!("lock_check_bad_{i:02}");
        let dir = locked_with_lock(&name);
        let valid = read(&dir.join("caiman.lock"));
        let bad = mutate(&valid);
        assert_ne!(bad, valid, "{label}: the mutation changed nothing");
        std::fs::write(dir.join("caiman.lock"), bad).unwrap();
        eprintln!("== malformed lock: {label}");
        assert_every_path_fails(&dir, &name, &["vendpkg", "caiman.lock", "--lock-write"]);
    }
}

#[test]
fn lock_check_repaired_by_lock_write_passes_again() {
    let dir = locked_with_lock("lock_check_repair");
    write_file(&dir.join("vendor/new.h"), "#define NEW 1\n");
    assert_eq!(run(&["--lock-check", s(&dir)]).status.code(), Some(1));
    assert_eq!(run(&["--lock-write", s(&dir)]).status.code(), Some(0));
    let o = run(&["--lock-check", s(&dir)]);
    assert_eq!(text(&o.stdout).trim(), "lock: ok 6 files", "{}", report(&o));
    for (label, args) in path_args(&dir, "lock_check_repair") {
        let o = run_vec(&args);
        assert_eq!(o.status.code(), Some(0), "[{label}] {}", report(&o));
    }
}

/// Validation 340 (validator finding): two sibling directories whose manifests carry one package name were checked twice.
#[test]
fn lock_check_two_sibling_manifests_with_one_name_report_each_failure_once() {
    let a = locked_with_lock("lock_check_same_name");
    let parent = a.parent().unwrap().to_path_buf();
    let b = parent.join("pkg2");
    copy_tree(&a, &b);
    std::fs::rename(b.join("lock_check_same_name.cm"), b.join("lock_check_same_name2.cm")).unwrap();
    let f = b.join("vendor/lib.c");
    let mut bytes = std::fs::read(&f).unwrap();
    bytes.push(b' ');
    std::fs::write(&f, &bytes).unwrap();
    let o = run(&[s(&b.join("lock_check_same_name2.cm"))]);
    assert_ne!(o.status.code(), Some(0), "{}", report(&o));
    assert_eq!(both(&o).matches("error[E1502]").count(), 1, "once, not doubled: {}", report(&o));
}

#[test]
fn lock_check_a_package_without_vendor_needs_no_lock() {
    // Probe p04: an own shim outside vendor/ is unlocked, so a changed byte changes the output and nothing complains.
    let dir = fresh_pkg("lock_check_no_vendor");
    write_file(&dir.join("caiman.toml"), "package = \"vend\"\nlayer = 2\n[foreign.Shim]\nheader = \"stdint.h\"\nc_sources = [\"shim.c\"]\n");
    write_file(&dir.join("shim.c"), "#include <stdint.h>\nint64_t cm_add_one(int64_t x) { return x + 1; }\n");
    write_file(
        &dir.join("novendor340.cm"),
        "@foreign(lib: Shim, reason: \"pure; reads only its argument\", symbol: \"cm_add_one\")\nfn add_one(x: Int): Int with Foreign[Shim];\npub fn main() with Foreign[Shim] {\n    print(add_one(7));\n}\n",
    );
    let o = run(&["--run-c", s(&dir.join("novendor340.cm"))]);
    assert_eq!(text(&o.stdout).trim(), "8", "{}", report(&o));
    write_file(&dir.join("shim.c"), "#include <stdint.h>\nint64_t cm_add_one(int64_t x) { return x + 2; }\n");
    let o = run(&["--run-c", s(&dir.join("novendor340.cm"))]);
    assert_eq!(text(&o.stdout).trim(), "9", "{}", report(&o));
    assert!(!both(&o).contains("E1502"), "{}", report(&o));
}

// ---------- C3: a dependency is a directory ----------

const PATHDEP_FILES: [&str; 4] = ["app/caiman.toml", "app/main.cm", "libs/geom/caiman.toml", "libs/geom/geom.cm"];

fn pathdep_copy(name: &str) -> PathBuf {
    let dir = fresh_dir(name);
    copy_tree(&fixture("pathdep"), &dir);
    dir
}

#[test]
fn pathdep_the_tree_prints_25_on_the_interpreter_and_in_c() {
    let dir = pathdep_copy("pathdep_ok");
    let main = dir.join("app/main.cm");
    let o = run(&[s(&main)]);
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
    assert_eq!(text(&o.stdout).trim(), "25", "{}", report(&o));
    let c = run(&["--run-c", s(&main)]);
    assert_eq!(text(&c.stdout).trim(), "25", "{}", report(&c));
}

fn pathdep_variant(name: &str, edit: impl Fn(&Path)) -> String {
    let dir = pathdep_copy(name);
    edit(&dir);
    let o = run(&[s(&dir.join("app/main.cm"))]);
    assert_ne!(o.status.code(), Some(0), "{}", report(&o));
    let out = both(&o);
    eprintln!("[{name}] {}", out.lines().next().unwrap_or(""));
    out
}

#[test]
fn pathdep_a_missing_depends_is_e1502() {
    let out = pathdep_variant("pathdep_e1502", |d| {
        let m = read(&d.join("app/caiman.toml")).replace("depends = [\"geom\"]\n", "");
        std::fs::write(d.join("app/caiman.toml"), m).unwrap();
    });
    assert!(out.contains("error[E1502]: package `app` uses `geom_area` from package `geom`, which is not in its `depends`"), "{out}");
}

#[test]
fn pathdep_an_unknown_name_is_e1507() {
    let out = pathdep_variant("pathdep_e1507", |d| {
        let m = read(&d.join("app/caiman.toml")).replace("depends = [\"geom\"]", "depends = [\"geom\", \"nosuch\"]");
        std::fs::write(d.join("app/caiman.toml"), m).unwrap();
    });
    assert!(out.contains("error[E1507]") && out.contains("nosuch"), "{out}");
}

#[test]
fn pathdep_equal_layers_are_e1504() {
    let out = pathdep_variant("pathdep_e1504", |d| {
        let m = read(&d.join("libs/geom/caiman.toml")).replace("layer = 2", "layer = 3");
        std::fs::write(d.join("libs/geom/caiman.toml"), m).unwrap();
    });
    assert!(out.contains("error[E1504]"), "{out}");
}

#[test]
fn pathdep_a_cycle_between_two_packages_is_e1503() {
    let out = pathdep_variant("pathdep_e1503", |d| {
        let m = read(&d.join("libs/geom/caiman.toml")) + "depends = [\"app\"]\n";
        std::fs::write(d.join("libs/geom/caiman.toml"), m).unwrap();
    });
    assert!(out.contains("error[E1503]"), "{out}");
}

#[test]
fn pathdep_the_spec_section_quotes_every_file_of_the_tree() {
    let spec = read(&repo_root().join("docs/spec/PACKAGES.md"));
    let at = spec.find("## A dependency is a directory").expect("docs/spec/PACKAGES.md has the section `## A dependency is a directory`");
    let rest = &spec[at + 5..];
    let section = &rest[..rest.find("\n## ").unwrap_or(rest.len())];
    for f in PATHDEP_FILES {
        let body = read(&fixture("pathdep").join(f));
        assert!(section.contains(body.trim_end()), "the section does not quote {f} verbatim");
    }
    for needle in ["25", "E1502", "E1507", "E1504", "E1503"] {
        assert!(section.contains(needle), "the section does not mention {needle}");
    }
}

// ---------- C4: the std budget, the loader fix ----------

fn contexts_exposed(file: &Path, pkg: &str) -> usize {
    let o = run(&["--emit-contexts", s(file)]);
    let t = text(&o.stdout);
    let line = t.lines().find(|l| l.starts_with(&format!("package {pkg}:"))).unwrap_or_else(|| panic!("no package {pkg}: {}", report(&o)));
    let at = line.find(" items, ").expect("items") + " items, ".len();
    line[at..].split_whitespace().next().unwrap().parse().expect("the exposed count")
}

#[test]
fn budget_std_io_and_num_print_nothing_on_stderr() {
    let dir = fresh_dir("budget_std");
    let main = dir.join("std_io_num.cm");
    write_file(&main, "import std.io;\nimport std.num;\npub fn main() {\n    print(num_exp(0.0));\n}\n");
    let n = contexts_exposed(&main, "std");
    assert!(n > 200, "package std exposes {n} items in this closure: the case needs more than the project limit of 200");
    let o = run(&[s(&main)]);
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
    assert_eq!(text(&o.stdout).trim(), "1.0", "{}", report(&o));
    assert_eq!(text(&o.stderr), "", "no W1501 for std ({n} items): {}", report(&o));
}

/// A package `big` in a fresh directory with `n` exposed items (n - 1 functions and `main`), the manifest as given.
fn counted_package(name: &str, n: usize, manifest_extra: &str) -> PathBuf {
    let dir = fresh_pkg(name);
    write_file(&dir.join("caiman.toml"), &format!("package = \"big\"\nlayer = 2\nexposes = [\"*\"]\n{manifest_extra}"));
    let mut src = String::from("pub fn main() {\n    print(1);\n}\n");
    for i in 0..n - 1 {
        src.push_str(&format!("pub fn item{i}(): Int {{\n    {i}\n}}\n"));
    }
    write_file(&dir.join("big.cm"), &src);
    dir
}

#[test]
fn budget_a_user_package_over_the_project_limit_still_warns() {
    let dir = counted_package("budget_201", 201, "");
    assert_eq!(contexts_exposed(&dir.join("big.cm"), "big"), 201);
    let o = run(&[s(&dir.join("big.cm"))]);
    assert!(text(&o.stderr).contains("warning[W1501]: package `big` exposes 201 items (limit 200)"), "{}", report(&o));
}

#[test]
fn budget_max_exposed_under_limits_is_the_package_limit() {
    let warn = counted_package("budget_seven_warns", 8, "[limits]\nmax_exposed = 7\n");
    let o = run(&[s(&warn.join("big.cm"))]);
    assert!(text(&o.stderr).contains("warning[W1501]: package `big` exposes 8 items (limit 7)"), "{}", report(&o));
    let quiet = counted_package("budget_seven_quiet", 7, "[limits]\nmax_exposed = 7\n");
    let o = run(&[s(&quiet.join("big.cm"))]);
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
    assert!(!text(&o.stderr).contains("W1501"), "{}", report(&o));
    // A package above the project limit is quiet when its own budget is higher.
    let high = counted_package("budget_high", 201, "[limits]\nmax_exposed = 1000\n");
    let o = run(&[s(&high.join("big.cm"))]);
    assert!(!text(&o.stderr).contains("W1501"), "{}", report(&o));
}

#[test]
fn budget_bad_max_exposed_values_are_manifest_errors_naming_the_key() {
    for (label, line, key) in [
        ("zero", "max_exposed = 0", "max_exposed"),
        ("negative", "max_exposed = -1", "max_exposed"),
        ("a string", "max_exposed = \"x\"", "max_exposed"),
        ("misspelled", "max_exposd = 7", "max_exposd"),
    ] {
        let dir = counted_package(&format!("budget_bad_{}", label.replace(' ', "_")), 3, &format!("[limits]\n{line}\n"));
        let o = run(&[s(&dir.join("big.cm"))]);
        assert_ne!(o.status.code(), Some(0), "{label}: {}", report(&o));
        assert!(both(&o).contains(key), "{label}: {}", report(&o));
        assert!(both(&o).contains("caiman.toml"), "{label}: {}", report(&o));
        if label != "misspelled" {
            assert!(both(&o).contains("positive whole number"), "{label}: {}", report(&o));
        }
        eprintln!("[{label}] {}", both(&o).lines().next().unwrap_or(""));
    }
}

/// A scratch tree `std/` (the real manifest) with a nested package `std/h2` that depends on `std` and imports no flat std file.
fn nested_std_tree(name: &str, depends: &str) -> PathBuf {
    let dir = fresh_dir(name);
    std::fs::copy(repo_root().join("std/caiman.toml"), {
        std::fs::create_dir_all(dir.join("std/h2")).unwrap();
        dir.join("std/caiman.toml")
    })
    .expect("copy std/caiman.toml");
    write_file(&dir.join("std/h2/caiman.toml"), &format!("package = \"h2\"\nlayer = 3\ndepends = {depends}\nexposes = [\"h2_one\"]\n"));
    write_file(&dir.join("std/h2/h2.cm"), "pub fn h2_one(): Int {\n    1\n}\n");
    write_file(&dir.join("main.cm"), "import std.h2.h2;\npub fn main() {\n    print(h2_one());\n}\n");
    dir
}

/// Lane 351 (DECISIONS 117.351 D1): a std import resolves only under the toolchain's std root, so the scratch `std/` is made the
/// root of the run with `CAIMAN_STD_ROOT` (otherwise its manifest is a claim of the name std, E1501).
fn run_with_std_root(args: &[&str], root: &Path) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(env!("CARGO_MANIFEST_DIR")).env("CAIMAN_STD_ROOT", root);
    output_within(&mut cmd, scaled(300), &format!("caiman-proto {}", args.join(" "))).unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn budget_a_nested_package_that_depends_on_std_needs_no_flat_std_import() {
    let dir = nested_std_tree("budget_nested_std", "[\"std\"]");
    let o = run_with_std_root(&[s(&dir.join("main.cm"))], &dir.join("std"));
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
    assert_eq!(text(&o.stdout).trim(), "1", "{}", report(&o));
    assert_eq!(text(&o.stderr), "", "{}", report(&o));
}

#[test]
fn budget_an_unknown_dependency_is_still_e1507() {
    let dir = nested_std_tree("budget_nested_unknown", "[\"nosuchpkg\"]");
    let o = run_with_std_root(&[s(&dir.join("main.cm"))], &dir.join("std"));
    assert_ne!(o.status.code(), Some(0), "{}", report(&o));
    assert!(both(&o).contains("error[E1507]") && both(&o).contains("nosuchpkg"), "{}", report(&o));
}

// ---------- lane 392 (DECISIONS 117.392): links on every c_sources path, the committed fixture lock, the lock messages ----------

const LINK_SHIM_C: &str = "#include <stdint.h>\nint64_t cm_add_one(int64_t x) { return x + 1; }\n";

/// The program of the link tests: one library `Shim`, a stand-in body that gives what `shim.c` gives, so every path prints 8.
const LINK_PROGRAM: &str = "@foreign(lib: Shim, reason: \"pure; reads only its argument\", symbol: \"cm_add_one\")\nfn add_one(x: Int): Int with Foreign[Shim] {\n    x + 1\n}\n\nfn main() with Foreign[Shim] {\n    print(add_one(7));\n}\n\ntest \"add_one\" {\n    check add_one(7) == 8;\n}\n\nbench add_one {\n    (7) => 8;\n}\n";

/// A package `linkpkg` with no `vendor/`, whose only library lists `c_sources` (a TOML array body), the real C file at
/// `real/shim.c` and the program `<name>.cm`. The links are made by the test.
fn link_pkg(name: &str, c_sources: &str) -> PathBuf {
    let dir = fresh_pkg(name);
    write_file(&dir.join("caiman.toml"), &format!("package = \"linkpkg\"\nlayer = 2\n[foreign.Shim]\nheader = \"stdint.h\"\nc_sources = [{c_sources}]\n"));
    write_file(&dir.join("real/shim.c"), LINK_SHIM_C);
    write_file(&dir.join(format!("{name}.cm")), LINK_PROGRAM);
    dir
}

/// The lock a package with nothing to pin has: the header and no entry (valid, and it lists no `c_sources` file).
fn write_empty_lock(dir: &Path) {
    write_file(&dir.join("caiman.lock"), "# caiman-lock 1\n");
}

/// The fixture package with a valid lock and a second library `Extra` whose `c_sources` is `rel` (the program does not use it).
fn locked_with_extra(name: &str, rel: &str) -> PathBuf {
    let dir = locked_with_lock(name);
    let manifest = dir.join("caiman.toml");
    write_file(&manifest, &format!("{}[foreign.Extra]\nheader = \"stdint.h\"\nc_sources = [\"{rel}\"]\n", read(&manifest)));
    write_file(&dir.join("real/extra.c"), "#include <stdint.h>\nint64_t cm_extra(int64_t x) { return x; }\n");
    dir
}

const LINK_NEEDLES: [&str; 2] = ["symbolic link", "the lock refuses it"];

fn needles_with<'a>(pkg: &'a str, path: &'a str) -> Vec<&'a str> {
    let mut v = vec![pkg, path];
    v.extend(LINK_NEEDLES);
    v
}

#[test]
fn c_source_link_dir_without_vendor_and_without_a_lock() {
    let dir = link_pkg("c_source_link_dir_plain", "\"csrc/shim.c\"");
    std::os::unix::fs::symlink("real", dir.join("csrc")).expect("symlink");
    assert_every_path_fails(&dir, "c_source_link_dir_plain", &needles_with("linkpkg", "csrc/shim.c"));
}

#[test]
fn c_source_link_dir_with_a_lock_that_does_not_list_it() {
    let dir = link_pkg("c_source_link_dir_lock", "\"csrc/shim.c\"");
    std::os::unix::fs::symlink("real", dir.join("csrc")).expect("symlink");
    write_empty_lock(&dir);
    assert_every_path_fails(&dir, "c_source_link_dir_lock", &needles_with("linkpkg", "csrc/shim.c"));
}

#[test]
fn c_source_link_file_without_a_lock() {
    let dir = link_pkg("c_source_link_file_plain", "\"csrc/shim.c\"");
    std::fs::create_dir_all(dir.join("csrc")).unwrap();
    std::os::unix::fs::symlink("../real/shim.c", dir.join("csrc/shim.c")).expect("symlink");
    assert_every_path_fails(&dir, "c_source_link_file_plain", &needles_with("linkpkg", "csrc/shim.c"));
}

#[test]
fn c_source_link_file_with_a_lock_that_does_not_list_it() {
    let dir = link_pkg("c_source_link_file_lock", "\"csrc/shim.c\"");
    std::fs::create_dir_all(dir.join("csrc")).unwrap();
    std::os::unix::fs::symlink("../real/shim.c", dir.join("csrc/shim.c")).expect("symlink");
    write_empty_lock(&dir);
    assert_every_path_fails(&dir, "c_source_link_file_lock", &needles_with("linkpkg", "csrc/shim.c"));
}

#[test]
fn c_source_link_dir_in_a_package_with_vendor_files_and_a_valid_lock() {
    let dir = locked_with_extra("c_source_link_vendor_dir", "linked/extra.c");
    std::os::unix::fs::symlink("real", dir.join("linked")).expect("symlink");
    assert_every_path_fails(&dir, "c_source_link_vendor_dir", &needles_with("vendpkg", "linked/extra.c"));
}

#[test]
fn c_source_link_file_in_a_package_with_vendor_files_and_a_valid_lock() {
    let dir = locked_with_extra("c_source_link_vendor_file", "extra.c");
    std::os::unix::fs::symlink("real/extra.c", dir.join("extra.c")).expect("symlink");
    assert_every_path_fails(&dir, "c_source_link_vendor_file", &needles_with("vendpkg", "extra.c"));
}

#[test]
fn c_source_link_to_a_missing_target_is_refused_as_a_link() {
    let dir = link_pkg("c_source_link_dangling", "\"gone.c\"");
    std::os::unix::fs::symlink("nowhere.c", dir.join("gone.c")).expect("symlink");
    assert_every_path_fails(&dir, "c_source_link_dangling", &needles_with("linkpkg", "gone.c"));
}

#[test]
fn c_source_link_in_the_middle_of_a_path_spelled_with_dots_and_doubled_slashes() {
    let dir = link_pkg("c_source_link_middle", "\"./csrc//sub/shim.c\"");
    std::fs::create_dir_all(dir.join("csrc")).unwrap();
    std::os::unix::fs::symlink("../real", dir.join("csrc/sub")).expect("symlink");
    assert_every_path_fails(&dir, "c_source_link_middle", &needles_with("linkpkg", "csrc/sub/shim.c"));
}

#[test]
fn c_source_link_lock_write_writes_nothing() {
    let dir = link_pkg("c_source_link_write", "\"csrc/shim.c\"");
    std::os::unix::fs::symlink("real", dir.join("csrc")).expect("symlink");
    let o = run(&["--lock-write", s(&dir)]);
    assert_ne!(o.status.code(), Some(0), "{}", report(&o));
    assert!(both(&o).contains("csrc/shim.c") && both(&o).contains("symbolic link"), "{}", report(&o));
    no_lock_written(&dir);
}

#[test]
fn c_source_link_a_regular_unlisted_file_outside_vendor_is_accepted() {
    // No lock at all (the pin of `lock_check_a_package_without_vendor_needs_no_lock`).
    let dir = link_pkg("c_source_link_regular_plain", "\"real/shim.c\"");
    let o = run(&["--lock-check", s(&dir)]);
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
    assert_eq!(text(&o.stdout).trim(), "lock: ok 0 files", "{}", report(&o));
    // A valid lock that does not list the file.
    write_empty_lock(&dir);
    for (label, args) in path_args(&dir, "c_source_link_regular_plain") {
        let o = run_vec(&args);
        assert_eq!(o.status.code(), Some(0), "[{label}] {}", report(&o));
        assert!(!both(&o).contains("E1502"), "[{label}] {}", report(&o));
    }
    // The package with vendor files: a regular own file the lock does not list.
    let dir = locked_with_extra("c_source_link_regular_vendor", "real/extra.c");
    let o = run(&["--lock-check", s(&dir)]);
    assert_eq!(text(&o.stdout).trim(), "lock: ok 5 files", "{}", report(&o));
    for (label, args) in path_args(&dir, "c_source_link_regular_vendor") {
        let o = run_vec(&args);
        assert_eq!(o.status.code(), Some(0), "[{label}] {}", report(&o));
        assert!(!both(&o).contains("E1502"), "[{label}] {}", report(&o));
    }
}

fn run_in(cwd: &Path, args: &[String]) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(cwd);
    output_within(&mut cmd, scaled(300), &format!("caiman-proto {} (in {})", args.join(" "), cwd.display())).unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn fixture_lock_is_committed_and_the_fixture_loads_in_place() {
    let committed = fixture("locked").join("caiman.lock");
    assert!(committed.exists(), "{} is not committed", committed.display());
    assert_eq!(read(&committed), expected_lock());
    let o = run(&["--lock-check", s(&fixture("locked"))]);
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
    assert_eq!(text(&o.stdout).trim(), "lock: ok 5 files", "{}", report(&o));
    let o = run_in(&repo_root(), &["test".to_string(), "prototype/tests/packages_340/locked/lock340.cm".to_string()]);
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
    assert!(text(&o.stdout).contains("test result: ok"), "{}", report(&o));
}

#[test]
fn fixture_lock_a_copy_with_the_committed_lock_runs_on_every_path() {
    let dir = fresh_pkg("fixture_lock_copy");
    copy_tree(&fixture("locked"), &dir);
    std::fs::rename(dir.join("lock340.cm"), dir.join("fixture_lock_copy.cm")).unwrap();
    for (label, args) in path_args(&dir, "fixture_lock_copy") {
        let o = run_vec(&args);
        assert_eq!(o.status.code(), Some(0), "[{label}] {}", report(&o));
        if label == "interpreter" || label == "--run-c" {
            assert_eq!(text(&o.stdout).trim(), "16", "[{label}] {}", report(&o));
        }
    }
}

#[test]
fn fixture_lock_a_locked_copy_starts_without_a_lock() {
    let dir = locked_copy("fixture_lock_start");
    assert!(!dir.join("caiman.lock").exists(), "locked_copy must start from the state before the lock was committed");
    assert!(dir.join("vendor/lib.c").exists());
}

fn e1502_lines(o: &Output) -> Vec<String> {
    both(o).lines().filter(|l| l.contains("error[E1502]")).map(str::to_string).collect()
}

#[test]
fn lock_message_a_malformed_lock_reads_correctly() {
    let corpus = malformed_corpus();
    for (i, (label, mutate)) in corpus.iter().enumerate() {
        let name = format!("lock_message_bad_{i:02}");
        let dir = locked_with_lock(&name);
        let bad = mutate(&read(&dir.join("caiman.lock")));
        std::fs::write(dir.join("caiman.lock"), bad).unwrap();
        let whole_file = matches!(*label, "CRLF" | "no final newline" | "byte order mark" | "empty file");
        let want = if whole_file { "is malformed: the file " } else { "is malformed: line " };
        let prog = s(&dir.join(format!("{name}.cm"))).to_string();
        for args in [vec!["--lock-check".to_string(), s(&dir).to_string()], vec![prog]] {
            let o = run_vec(&args);
            let lines = e1502_lines(&o);
            assert_eq!(lines.len(), 1, "{label}: {}", report(&o));
            assert!(lines[0].contains(want), "{label}: wanted `{want}`: {}", lines[0]);
            assert!(!lines[0].contains("is malformed: it"), "{label}: {}", lines[0]);
            assert!(lines[0].contains("; fix it or run caiman-proto --lock-write "), "{label}: {}", lines[0]);
        }
    }
}

/// The E1502 line of the five load paths, from two working directories, with the program given as a relative and as an
/// absolute path: one text, the package directory relative to the repository root, no absolute path and no `..`.
fn assert_message_same_everywhere(name: &str, dir: &Path, must_contain: &[String]) {
    let rel = format!("scratch/packages_340/{name}/pkg");
    let abs_prog = s(&dir.join(format!("{name}.cm"))).to_string();
    let rel_prog = format!("{rel}/{name}.cm");
    let root = repo_root();
    let abs_root = s(&root).to_string();
    for (label, prefix) in [("interpreter", vec![]), ("--run-c", vec!["--run-c"]), ("--emit-c", vec!["--emit-c"]), ("test", vec!["test"]), ("bench", vec!["bench"])] {
        let mut seen: Vec<(String, String)> = Vec::new();
        for (cwd, prog, how) in [
            (root.clone(), rel_prog.clone(), "relative path from the repository root"),
            (root.clone(), abs_prog.clone(), "absolute path from the repository root"),
            (crate_root(), format!("../{rel_prog}"), "relative path from prototype/"),
            (crate_root(), abs_prog.clone(), "absolute path from prototype/"),
        ] {
            let mut args: Vec<String> = prefix.iter().map(|p| p.to_string()).collect();
            args.push(prog);
            let o = run_in(&cwd, &args);
            assert_ne!(o.status.code(), Some(0), "[{label}] {how}: {}", report(&o));
            let lines = e1502_lines(&o);
            assert_eq!(lines.len(), 1, "[{label}] {how}: {}", report(&o));
            seen.push((how.to_string(), lines[0].clone()));
        }
        for (how, line) in &seen {
            assert_eq!(line, &seen[0].1, "[{label}] {how} differs from {}", seen[0].0);
            assert!(!line.contains(&abs_root), "[{label}] {how}: the checkout's absolute path is in {line}");
            assert!(!line.contains("../"), "[{label}] {how}: the starting directory is in {line}");
            for m in must_contain {
                assert!(line.contains(m.as_str()), "[{label}] {how}: missing `{m}` in {line}");
            }
        }
    }
}

#[test]
fn lock_message_one_changed_vendored_file_is_the_same_from_any_directory() {
    let name = "lock_message_changed";
    let dir = locked_with_lock(name);
    let f = dir.join("vendor/lib.c");
    let mut b = std::fs::read(&f).unwrap();
    b.push(b' ');
    std::fs::write(&f, &b).unwrap();
    let rel = format!("scratch/packages_340/{name}/pkg");
    assert_message_same_everywhere(name, &dir, &[format!("{rel}/caiman.lock does not match `vendor/lib.c`"), format!("run caiman-proto --lock-write {rel} and review the diff")]);
}

#[test]
fn lock_message_a_missing_lock_is_the_same_from_any_directory() {
    let name = "lock_message_missing";
    let dir = locked_copy(name);
    let rel = format!("scratch/packages_340/{name}/pkg");
    assert_message_same_everywhere(name, &dir, &[format!("there is no {rel}/caiman.lock: run caiman-proto --lock-write {rel} and commit the lock")]);
}

#[test]
fn lock_message_a_malformed_lock_is_the_same_from_any_directory() {
    let name = "lock_message_malformed";
    let dir = locked_with_lock(name);
    let bad = read(&dir.join("caiman.lock")).replacen("# caiman-lock 1", "# caiman-lock 2", 1);
    std::fs::write(dir.join("caiman.lock"), bad).unwrap();
    let rel = format!("scratch/packages_340/{name}/pkg");
    assert_message_same_everywhere(name, &dir, &[format!("{rel}/caiman.lock is malformed: line 1 must be exactly"), format!("fix it or run caiman-proto --lock-write {rel}")]);
}

#[test]
fn lock_message_lock_check_prints_the_directory_as_typed() {
    let name = "lock_message_typed";
    let dir = locked_with_lock(name);
    std::fs::remove_file(dir.join("vendor/sub/inner.h")).unwrap();
    let rel = format!("../scratch/packages_340/{name}/pkg");
    for typed in [rel.clone(), s(&dir).to_string()] {
        let o = run(&["--lock-check", &typed]);
        let lines = e1502_lines(&o);
        assert_eq!(lines.len(), 1, "{}", report(&o));
        assert!(lines[0].contains(&format!("{typed}/caiman.lock")), "typed as `{typed}`: {}", lines[0]);
        assert!(lines[0].contains(&format!("--lock-write {typed} and review the diff")), "typed as `{typed}`: {}", lines[0]);
    }
}
