//! Lane 390 (DECISIONS 117.390; docs/spec/PACKAGES.md "Which manifests a program reads"): the loader reads the manifests of
//! the packages a program loads, and of the packages those name in `depends` (the sibling and parent directories), and no
//! other.
//! C1 `bad_manifest*` (B-1183): a malformed manifest next door does not fail a program that does not depend on it.
//! C2 `same_name*` (B-996): a same-name manifest that the program does not load cannot stand in for a loaded package, and
//!    two loaded packages with one name are an error.
//! C3 `fan_in*` (B-1136): W1503 counts the packages of the program only.
//! Each test writes its tree under `scratch/loader_scan_390/<test>/` at the repository root (git-ignored), so no two tests
//! share a parent directory.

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

fn s(p: &Path) -> &str {
    p.to_str().expect("a UTF-8 path")
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().expect("the repository root").to_path_buf()
}

fn fresh_dir(name: &str) -> PathBuf {
    let dir = repo_root().join("scratch").join("loader_scan_390").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("cannot create {}: {e}", dir.display()));
    dir
}

fn write_file(path: &Path, contents: &str) {
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("create the directory");
    std::fs::write(path, contents).unwrap_or_else(|e| panic!("cannot write {}: {e}", path.display()));
}

/// The entry path as the CLI is given it: relative to the `prototype/` directory the tests run in.
fn rel(p: &Path) -> String {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let up = base.components().count() - repo_root().components().count();
    let mut out = PathBuf::new();
    for _ in 0..up {
        out.push("..");
    }
    out.join(p.strip_prefix(repo_root()).expect("inside the repository")).to_string_lossy().into_owned()
}

/// The lines of the output that start with `prefix` (after indentation: `test` indents the diagnostic under its FAIL line).
fn lines_with(o: &Output, prefix: &str) -> Vec<String> {
    let all = format!("{}\n{}", text(&o.stdout), text(&o.stderr));
    all.lines().map(str::trim_start).filter(|l| l.starts_with(prefix)).map(String::from).collect()
}

const APP: &str = "pub fn main() {\n    print(41 + 1);\n}\n";

fn app_manifest(name: &str, depends: &str) -> String {
    format!("package = \"{name}\"\nlayer = 3\n{depends}")
}

// ---------- C1: a bad manifest next door ----------

/// Builds `<dir>/app` (a package that depends on nothing), plus the files of `neighbour` when given. Returns the entry.
fn app_tree(dir: &Path, neighbours: &[(&str, &str)]) -> PathBuf {
    write_file(&dir.join("app/caiman.toml"), &app_manifest("app390", ""));
    write_file(&dir.join("app/main.cm"), APP);
    for (rel, body) in neighbours {
        write_file(&dir.join(rel), body);
    }
    dir.join("app/main.cm")
}

/// The program with the neighbours and the same program without them give one output and one exit status.
fn assert_neighbour_is_ignored(name: &str, neighbours: &[(&str, &str)]) {
    let with = app_tree(&fresh_dir(&format!("{name}/with")), neighbours);
    let without = app_tree(&fresh_dir(&format!("{name}/without")), &[]);
    for flags in [&[][..], &["--run-c"][..]] {
        let go = |entry: &Path| {
            let mut args: Vec<&str> = flags.to_vec();
            let e = rel(entry);
            args.push(&e);
            run(&args)
        };
        let (a, b) = (go(&with), go(&without));
        assert_eq!(b.status.code(), Some(0), "the clean tree must run ({flags:?}): {}", report(&b));
        assert_eq!(text(&b.stdout).trim(), "42", "{}", report(&b));
        assert_eq!(a.status.code(), b.status.code(), "exit status differs ({flags:?}):\nwith: {}\nwithout: {}", report(&a), report(&b));
        assert_eq!(text(&a.stdout), text(&b.stdout), "stdout differs ({flags:?}): {}", report(&a));
        assert_eq!(text(&a.stderr), text(&b.stderr), "stderr differs ({flags:?}): {}", report(&a));
    }
}

#[test]
fn bad_manifest_sibling_with_an_unknown_key_is_ignored() {
    assert_neighbour_is_ignored("sibling_unknown_key", &[("other/caiman.toml", "package = \"other390\"\nbogus_key = 1\n"), ("other/x.cm", "pub fn x() {}\n")]);
}

#[test]
fn bad_manifest_sibling_with_an_unterminated_list_is_ignored() {
    assert_neighbour_is_ignored("sibling_unterminated", &[("other/caiman.toml", "package = \"other390\"\ndepends = [\"a\", \n")]);
}

#[test]
fn bad_manifest_parent_that_is_malformed_is_ignored() {
    assert_neighbour_is_ignored("parent_malformed", &[("caiman.toml", "package = \n[[[\n")]);
}

#[test]
fn bad_manifest_that_a_program_depends_on_names_the_manifest() {
    let dir = fresh_dir("depended_on");
    write_file(&dir.join("app/caiman.toml"), &app_manifest("app390", "depends = [\"lib390\"]\n"));
    write_file(&dir.join("app/main.cm"), APP);
    write_file(&dir.join("lib/caiman.toml"), "package = \"lib390\"\nexposes = [\"a\", \n");
    for flags in [&[][..], &["--run-c"][..]] {
        let mut args: Vec<&str> = flags.to_vec();
        let e = rel(&dir.join("app/main.cm"));
        args.push(&e);
        let o = run(&args);
        assert_ne!(o.status.code(), Some(0), "{}", report(&o));
        let err = text(&o.stderr);
        assert!(err.contains("error[E1507]: package `app390` depends on `lib390`"), "{}", report(&o));
        let helps = lines_with(&o, "help: the manifest ");
        assert_eq!(helps.len(), 1, "one help line for the one skipped manifest: {}", report(&o));
        assert!(helps[0].contains("lib/caiman.toml was skipped: "), "{}", report(&o));
        assert!(!helps[0].contains(s(&repo_root())), "no absolute path: {}", report(&o));
    }
}

#[test]
fn bad_manifest_in_the_directory_of_a_loaded_file_is_still_fatal() {
    let dir = fresh_dir("own_dir");
    write_file(&dir.join("app/caiman.toml"), "package = \"app390\"\nbogus_key = 1\n");
    write_file(&dir.join("app/main.cm"), APP);
    let o = run(&[&rel(&dir.join("app/main.cm"))]);
    assert_ne!(o.status.code(), Some(0), "{}", report(&o));
    assert!(text(&o.stderr).contains("app/caiman.toml: "), "{}", report(&o));
    assert!(lines_with(&o, "help: the manifest ").is_empty(), "{}", report(&o));
}

// ---------- C2: one package name, two manifests ----------

/// Two copies of examples/ffi_libm under `<dir>/t/x` (declares `[foreign.Libm]`) and `<dir>/t/y` (does not).
fn libm_pair(name: &str) -> (PathBuf, PathBuf) {
    let dir = fresh_dir(name);
    let src = repo_root().join("examples/ffi_libm");
    for side in ["x", "y"] {
        for f in ["main.cm", "main.expected"] {
            write_file(&dir.join("t").join(side).join(f), &std::fs::read_to_string(src.join(f)).expect("an example file"));
        }
    }
    let m = std::fs::read_to_string(src.join("caiman.toml")).expect("the example manifest");
    write_file(&dir.join("t/x/caiman.toml"), &m);
    write_file(&dir.join("t/y/caiman.toml"), "package = \"ffi_libm\"\nlayer = 2\n");
    (dir.join("t/x/main.cm"), dir.join("t/y/main.cm"))
}

const MODES: [&[&str]; 4] = [&[], &["--run-c"], &["--emit-c"], &["test"]];

#[test]
fn same_name_sibling_cannot_stand_in_for_the_loaded_package() {
    let (x, y) = libm_pair("libm_pair");
    let expected = std::fs::read_to_string(repo_root().join("examples/ffi_libm/main.expected")).unwrap();
    let mut seen: Vec<String> = Vec::new();
    for mode in MODES {
        for abs in [false, true] {
            let path = |p: &Path| if abs { s(p).to_string() } else { rel(p) };
            let mut ok_args: Vec<String> = mode.iter().map(|m| m.to_string()).collect();
            ok_args.push(path(&x));
            let ok: Vec<&str> = ok_args.iter().map(String::as_str).collect();
            let o = run(&ok);
            assert_eq!(o.status.code(), Some(0), "the copy that declares Libm must run ({mode:?}, abs {abs}): {}", report(&o));
            assert!(lines_with(&o, "error[E1502]").is_empty(), "{}", report(&o));
            if mode.is_empty() || mode == ["--run-c"] {
                assert_eq!(text(&o.stdout), expected, "({mode:?}, abs {abs}): {}", report(&o));
            }
            let mut bad_args: Vec<String> = mode.iter().map(|m| m.to_string()).collect();
            bad_args.push(path(&y));
            let bad: Vec<&str> = bad_args.iter().map(String::as_str).collect();
            let o = run(&bad);
            assert_ne!(o.status.code(), Some(0), "the copy without [foreign.Libm] must fail ({mode:?}, abs {abs}): {}", report(&o));
            let lines = lines_with(&o, "error[E1502]");
            assert!(!lines.is_empty(), "an E1502 ({mode:?}, abs {abs}): {}", report(&o));
            for l in &lines {
                assert!(l.contains("package `ffi_libm` uses the foreign library `Libm`"), "{}", report(&o));
                assert!(!l.contains(s(&repo_root())), "no absolute path: {l}");
            }
            seen.push(lines.join("\n"));
        }
    }
    // The default run, `--run-c` and `--emit-c` print one line per foreign function; `test` prints the last of them under its
    // FAIL line. Every line of every mode is a line of the default run.
    let all: Vec<&str> = seen[0].lines().collect();
    assert_eq!(all.len(), 2, "one E1502 per foreign function: {seen:?}");
    for lines in &seen {
        assert!(lines.lines().all(|l| all.contains(&l)), "an E1502 line that the default run does not print: {lines}");
    }
}

#[test]
fn same_name_two_loaded_manifests_are_an_error_that_names_both() {
    let dir = fresh_dir("two_loaded");
    write_file(&dir.join("p1/caiman.toml"), &app_manifest("dup390", ""));
    write_file(&dir.join("p1/main.cm"), "import lib.helper;\npub fn main() {\n    print(helper_one());\n}\n");
    write_file(&dir.join("lib/caiman.toml"), "package = \"dup390\"\nlayer = 2\nexposes = [\"helper_one\"]\n");
    write_file(&dir.join("lib/helper.cm"), "pub fn helper_one(): Int {\n    1\n}\n");
    let mut seen: Vec<String> = Vec::new();
    for mode in MODES {
        let mut args: Vec<String> = mode.iter().map(|m| m.to_string()).collect();
        args.push(rel(&dir.join("p1/main.cm")));
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        let o = run(&a);
        assert_ne!(o.status.code(), Some(0), "({mode:?}) {}", report(&o));
        let lines = lines_with(&o, "error[E1502]");
        assert_eq!(lines.len(), 1, "once ({mode:?}): {}", report(&o));
        let l = &lines[0];
        assert!(l.contains("package `dup390` is declared by two manifests that this program loads"), "{l}");
        assert!(l.contains("p1/caiman.toml") && l.contains("lib/caiman.toml"), "both manifests named: {l}");
        assert!(!l.contains(s(&repo_root())), "no absolute path: {l}");
        seen.push(l.clone());
    }
    assert!(seen.windows(2).all(|w| w[0] == w[1]), "the same line in every mode: {seen:?}");
}

// ---------- C3: W1503 counts the packages of the program ----------

#[test]
fn fan_in_ignores_sibling_packages_the_program_does_not_use() {
    let dir = fresh_dir("unrelated_siblings");
    write_file(&dir.join("app/caiman.toml"), &app_manifest("app390", "depends = [\"core390\"]\n"));
    write_file(&dir.join("app/main.cm"), "import core.core;\npub fn main() {\n    print(core_one());\n}\n");
    write_file(&dir.join("core/caiman.toml"), "package = \"core390\"\nlayer = 1\nexposes = [\"core_one\"]\n");
    write_file(&dir.join("core/core.cm"), "pub fn core_one(): Int {\n    1\n}\n");
    for i in 0..10 {
        write_file(&dir.join(format!("run{i}/caiman.toml")), &app_manifest(&format!("run390_{i}"), "depends = [\"core390\"]\n"));
    }
    let o = run(&[&rel(&dir.join("app/main.cm"))]);
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
    assert_eq!(text(&o.stdout).trim(), "1", "{}", report(&o));
    assert!(!text(&o.stderr).contains("W1503"), "the ten unused siblings are not counted: {}", report(&o));
}

#[test]
fn fan_in_counts_nine_loaded_packages() {
    let dir = fresh_dir("nine_loaded");
    write_file(&dir.join("base/caiman.toml"), "package = \"base390\"\nlayer = 1\nexposes = [\"base_one\"]\n");
    write_file(&dir.join("base/base.cm"), "pub fn base_one(): Int {\n    1\n}\n");
    let mut imports = String::from("import base.base;\n");
    let mut body = String::from("pub fn main() {\n    print(base_one());\n");
    for i in 0..9 {
        write_file(&dir.join(format!("p{i}/caiman.toml")), &format!("package = \"p390_{i}\"\nlayer = 2\ndepends = [\"base390\"]\nexposes = [\"f{i}\"]\n"));
        write_file(&dir.join(format!("p{i}/m{i}.cm")), &format!("pub fn f{i}(): Int {{\n    {i}\n}}\n"));
        imports.push_str(&format!("import p{i}.m{i};\n"));
        body.push_str(&format!("    print(f{i}());\n"));
    }
    body.push_str("}\n");
    write_file(&dir.join("main.cm"), &format!("{imports}{body}"));
    let o = run(&[&rel(&dir.join("main.cm"))]);
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
    let w = lines_with(&o, "warning[W1503]");
    assert_eq!(w.len(), 1, "{}", report(&o));
    assert!(w[0].contains("`base390` is depended on by 9 packages"), "{}", w[0]);
}

#[test]
fn fan_in_follows_depends_through_unimported_siblings_and_stops_there() {
    let dir = fresh_dir("closure");
    // app -> a -> b -> c are siblings that the program never imports; d depends on app but nothing the program names does.
    write_file(&dir.join("app/caiman.toml"), &app_manifest("app390", "depends = [\"a390\"]\n"));
    write_file(&dir.join("app/main.cm"), APP);
    write_file(&dir.join("a/caiman.toml"), "package = \"a390\"\nlayer = 2\ndepends = [\"b390\"]\n");
    write_file(&dir.join("b/caiman.toml"), "package = \"b390\"\nlayer = 1\ndepends = [\"c390\"]\n");
    write_file(&dir.join("c/caiman.toml"), "package = \"c390\"\nlayer = 0\n");
    write_file(&dir.join("d/caiman.toml"), "package = \"d390\"\nlayer = 4\ndepends = [\"app390\"]\n");
    // A fan-in limit of 0 makes W1503 fire for any package that something depends on.
    write_file(&dir.join("caiman-lint.toml"), "max_pkg_fan_in = 0\n");
    let o = run(&[&rel(&dir.join("app/main.cm"))]);
    assert_eq!(o.status.code(), Some(0), "the chain resolves, no E1507: {}", report(&o));
    assert_eq!(text(&o.stdout).trim(), "42", "{}", report(&o));
    assert!(!text(&o.stderr).contains("E1507"), "{}", report(&o));
    assert!(!text(&o.stderr).contains("W1503"), "d390 is not in the world, so app390 has no dependent: {}", report(&o));
}

#[test]
fn b1341_two_unloaded_siblings_claiming_dependency_name_emit_two_manifest_e1502() {
    let dir = fresh_dir("b1341_dup_unloaded");
    write_file(&dir.join("app/caiman.toml"), &app_manifest("app1341", "depends = [\"dup1341\"]\n"));
    write_file(&dir.join("app/main.cm"), APP);
    write_file(&dir.join("sib_a/caiman.toml"), "package = \"dup1341\"\nlayer = 1\n");
    write_file(&dir.join("sib_b/caiman.toml"), "package = \"dup1341\"\nlayer = 1\n");
    let mut seen: Vec<String> = Vec::new();
    for mode in MODES {
        let mut args: Vec<String> = mode.iter().map(|m| m.to_string()).collect();
        args.push(rel(&dir.join("app/main.cm")));
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        let o = run(&a);
        assert_ne!(o.status.code(), Some(0), "({mode:?}) {}", report(&o));
        let lines = lines_with(&o, "error[E1502]");
        assert_eq!(lines.len(), 1, "once ({mode:?}): {}", report(&o));
        let l = &lines[0];
        assert!(l.contains("package `dup1341` is declared by two manifests that this program loads"), "{l}");
        assert!(l.contains("sib_a/caiman.toml") && l.contains("sib_b/caiman.toml"), "both manifests named: {l}");
        assert!(!l.contains(s(&repo_root())), "no absolute path: {l}");
        seen.push(l.clone());
    }
    assert!(seen.windows(2).all(|w| w[0] == w[1]), "the same line in every mode: {seen:?}");
}

#[test]
fn b1449_w1612_applies_only_to_package_with_warn_non_tail_self_call() {
    let non_tail_lib = "pub fn fib_lib(n: Int): Int {\n    if n < 2 { n } else { fib_lib(n - 1) + fib_lib(n - 2) }\n}\n";
    let non_tail_app = "import lib.lib;\npub fn main() {\n    print(fib_app(4) + fib_lib(4));\n}\nfn fib_app(n: Int): Int {\n    if n < 2 { n } else { fib_app(n - 1) + fib_app(n - 2) }\n}\n";

    // Direction 1: `app` enables W1612, `lib` does not -> W1612 warns only on `fib_app`, never `fib_lib`.
    let d1 = fresh_dir("b1449_app_on");
    write_file(&d1.join("app/caiman.toml"), "package = \"app1449\"\nlayer = 2\ndepends = [\"lib1449\"]\n[limits]\nwarn_non_tail_self_call = true\n");
    write_file(&d1.join("app/main.cm"), non_tail_app);
    write_file(&d1.join("lib/caiman.toml"), "package = \"lib1449\"\nlayer = 1\nexposes = [\"fib_lib\"]\n");
    write_file(&d1.join("lib/lib.cm"), non_tail_lib);
    let o1 = run(&["--emit-c", "-o", "/dev/null", &rel(&d1.join("app/main.cm"))]);
    assert_eq!(o1.status.code(), Some(0), "{}", report(&o1));
    let w1 = lines_with(&o1, "warning[W1612]");
    assert_eq!(w1.len(), 2, "only fib_app's 2 non-tail calls warn: {:?}", w1);
    assert!(w1.iter().all(|l| l.contains("`fib_app`") && !l.contains("fib_lib")), "{:?}", w1);

    // Direction 2: `lib` enables W1612, `app` does not -> W1612 warns only on `fib_lib`, never `fib_app`.
    let d2 = fresh_dir("b1449_lib_on");
    write_file(&d2.join("app/caiman.toml"), "package = \"app1449\"\nlayer = 2\ndepends = [\"lib1449\"]\n");
    write_file(&d2.join("app/main.cm"), non_tail_app);
    write_file(&d2.join("lib/caiman.toml"), "package = \"lib1449\"\nlayer = 1\nexposes = [\"fib_lib\"]\n[limits]\nwarn_non_tail_self_call = true\n");
    write_file(&d2.join("lib/lib.cm"), non_tail_lib);
    let o2 = run(&["--emit-c", "-o", "/dev/null", &rel(&d2.join("app/main.cm"))]);
    assert_eq!(o2.status.code(), Some(0), "{}", report(&o2));
    let w2 = lines_with(&o2, "warning[W1612]");
    assert_eq!(w2.len(), 2, "only fib_lib's 2 non-tail calls warn: {:?}", w2);
    assert!(w2.iter().all(|l| l.contains("fib_lib") && !l.contains("`fib_app`")), "{:?}", w2);

    // Unrelated sibling in entry's parent dir with `warn_non_tail_self_call = true` does NOT enable W1612 for `app`.
    let d3 = fresh_dir("b1449_sibling_ignored");
    write_file(&d3.join("app/caiman.toml"), "package = \"app1449\"\nlayer = 2\ndepends = [\"lib1449\"]\n");
    write_file(&d3.join("app/main.cm"), non_tail_app);
    write_file(&d3.join("lib/caiman.toml"), "package = \"lib1449\"\nlayer = 1\nexposes = [\"fib_lib\"]\n");
    write_file(&d3.join("lib/lib.cm"), non_tail_lib);
    write_file(&d3.join("sib/caiman.toml"), "package = \"sib1449\"\nlayer = 1\n[limits]\nwarn_non_tail_self_call = true\n");
    let o3 = run(&["--emit-c", "-o", "/dev/null", &rel(&d3.join("app/main.cm"))]);
    assert_eq!(o3.status.code(), Some(0), "{}", report(&o3));
    assert!(lines_with(&o3, "warning[W1612]").is_empty(), "{}", report(&o3));
}
