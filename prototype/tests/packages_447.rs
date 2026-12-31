//! Lane 447 (DECISIONS 117.447): the package rules that need the types, through the binary on package trees.
//! C3 `typed_*`: a method call through a trait the package does not expose is E1501 (B-868), and a `match` on a `dyn` of a
//! sealed trait of another package without a last `_` is E1407 whether or not the arm names showed it (B-774).
//! C2 `main_unchecked_user_*`: the default package is unchecked as a user (B-869, decided, not built).
//! Generated trees go to `scratch/packages_447/` at the repository root (git-ignored) and are removed by each test.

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

fn write_file(path: &Path, contents: &str) {
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("create the directory");
    std::fs::write(path, contents).unwrap_or_else(|e| panic!("cannot write {}: {e}", path.display()));
}

/// A tree `scratch/packages_447/<name>/{lib,app}`: package `lib` exposing `exposes` and defining `lib_src`, and the entry
/// `app/main.cm` (`import lib.lib;` then `app_src`) with the manifest `app_toml`, or none for the default package.
fn tree(name: &str, exposes: &str, lib_src: &str, app_src: &str, app_toml: Option<&str>) -> (PathBuf, String) {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().expect("the repository root").join("scratch").join("packages_447").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    write_file(&dir.join("lib/caiman.toml"), &format!("package = \"lib\"\nlayer = 1\nexposes = [{exposes}]\n"));
    write_file(&dir.join("lib/lib.cm"), lib_src);
    if let Some(t) = app_toml {
        write_file(&dir.join("app/caiman.toml"), t);
    }
    let entry = dir.join("app/main.cm");
    write_file(&entry, &format!("import lib.lib;\n{app_src}\n"));
    let path = entry.to_str().expect("a UTF-8 path").to_string();
    (dir, path)
}

const APP_TOML: &str = "package = \"app\"\nlayer = 2\ndepends = [\"lib\"]\nexposes = [\"main\"]\n";

const SHOW_LIB: &str = "trait Show { fn show(borrow self): Int; }\nstruct Sq { n: Int }\nimpl Show for Sq { fn show(borrow self): Int { self.n } }\n\
                        pub fn mk(n: Int): Sq { Sq { n: n } }\n";
const SHOW_MAIN: &str = "pub fn main() { let x = mk(1); print(x.show()); }";

const SHAPE_LIB: &str = "sealed trait Shape { fn area(borrow self): Int; }\nstruct Sq { n: Int }\nstruct Ci { r: Int }\n\
                         impl Shape for Sq { fn area(borrow self): Int { self.n } }\nimpl Shape for Ci { fn area(borrow self): Int { self.r } }\n\
                         pub fn mk(n: Int): dyn Shape { Sq { n: n } }\n";
const SHAPE_EXPOSES: &str = "\"Shape\", \"Sq\", \"Ci\", \"mk\"";

/// The tree is removed once its result is read.
fn check(dir: &Path, path: &str) -> Output {
    let o = run(&[path]);
    let _ = std::fs::remove_dir_all(dir);
    o
}

#[test]
fn typed_call_through_a_hidden_trait_is_e1501_naming_the_trait_and_both_packages() {
    let (dir, path) = tree("hidden_call", "\"mk\", \"Sq\"", SHOW_LIB, SHOW_MAIN, Some(APP_TOML));
    let o = check(&dir, &path);
    let err = text(&o.stderr);
    assert!(err.contains("error[E1501]: `Show` is not exposed by package `lib` (used from package `app`) at line 2 of "), "{}", report(&o));
    assert!(err.contains("main.cm"), "{}", report(&o));
    assert_ne!(o.status.code(), Some(0), "{}", report(&o));
}

#[test]
fn typed_call_through_an_exposed_trait_is_accepted() {
    let (dir, path) = tree("exposed_call", "\"mk\", \"Sq\", \"Show\"", SHOW_LIB, SHOW_MAIN, Some(APP_TOML));
    let o = check(&dir, &path);
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
    assert_eq!(text(&o.stdout), "1\n");
}

#[test]
fn typed_call_through_a_trait_of_the_callers_own_package_is_accepted() {
    // The impl is the caller's own, for the caller's own type; the lib package is only imported.
    let app = "trait Own { fn own(borrow self): Int; }\nstruct Mine { n: Int }\nimpl Own for Mine { fn own(borrow self): Int { self.n + lib_one() } }\n\
               pub fn main() { let x = Mine { n: 4 }; print(x.own()); }";
    let (dir, path) = tree("own_trait_call", "\"lib_one\"", "pub fn lib_one(): Int { 1 }\n", app, Some(APP_TOML));
    let o = check(&dir, &path);
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
    assert_eq!(text(&o.stdout), "5\n");
}

#[test]
fn typed_a_type_error_in_the_same_file_is_reported_and_not_the_hidden_trait() {
    let main = "pub fn main() { let x = mk(1); print(x.show()); let y: Int = true; }";
    let (dir, path) = tree("order", "\"mk\", \"Sq\"", SHOW_LIB, main, Some(APP_TOML));
    let o = check(&dir, &path);
    let err = text(&o.stderr);
    assert!(err.contains("error[E1401]: type mismatch"), "{}", report(&o));
    assert!(!err.contains("E1501"), "the type error comes first, as before the lane: {}", report(&o));
}

#[test]
fn typed_match_on_a_foreign_sealed_dyn_with_arms_named_like_a_local_enum_is_e1407() {
    // The syntactic pass skips a `match` whose arm names are the variants of an enum of the program; the scrutinee type is a `dyn`.
    let main = "enum Pick { Sq(Int), Ci(Int) }\npub fn main() { let d = mk(1); match d { Sq(s) => print(s.n), Ci(c) => print(c.r) } }";
    let (dir, path) = tree("mixed_arms", SHAPE_EXPOSES, SHAPE_LIB, main, Some(APP_TOML));
    let o = check(&dir, &path);
    assert!(text(&o.stderr).contains("error[E1407]: non-exhaustive `match` on a `dyn` of a sealed trait of another package"), "{}", report(&o));
    assert!(text(&o.stderr).contains("at line 3 of "), "{}", report(&o));
}

#[test]
fn typed_match_on_a_sealed_dyn_of_another_directory_that_claims_the_package_name_is_refused_by_the_loader_e1502() {
    // Lane 180 made the owner of a sealed trait its package AND its manifest directory: `app` declares `package = "lib"` too.
    // Train T35: lane 390 (D2, B-996) now refuses two loaded manifests with one package name in the loader (E1502), before the typed
    // pass can reach the E1407 this test asserted when it was written (lane 447); the program is refused, and no match is checked.
    let main = "enum Pick { Sq(Int), Ci(Int) }\npub fn main() { let d = mk(1); match d { Sq(s) => print(s.n), Ci(c) => print(c.r) } }";
    let app_toml = "package = \"lib\"\nlayer = 2\nexposes = [\"main\"]\n";
    let (dir, path) = tree("same_name_other_dir", SHAPE_EXPOSES, SHAPE_LIB, main, Some(app_toml));
    let o = check(&dir, &path);
    let err = text(&o.stderr);
    assert!(err.contains("error[E1502]: package `lib` is declared by two manifests that this program loads"), "{}", report(&o));
    assert!(!err.contains("E1407"), "{}", report(&o));
}

#[test]
fn typed_call_through_a_trait_of_a_package_not_in_depends_is_e1502() {
    // `app` depends on `mid` only; `mid` hands out a `lib` value, and `app` calls a method of lib's trait on it.
    let main = "import mid.mid;\npub fn main() { let x = get(); print(x.show()); }";
    let app_toml = "package = \"app\"\nlayer = 3\ndepends = [\"mid\"]\nexposes = [\"main\"]\n";
    let (dir, path) = tree("not_in_depends", "\"mk\", \"Sq\", \"Show\"", SHOW_LIB, "", Some(app_toml));
    write_file(&dir.join("app/main.cm"), main); // no `import lib.lib;`: app does not import lib
    write_file(&dir.join("mid/caiman.toml"), "package = \"mid\"\nlayer = 2\ndepends = [\"lib\"]\nshared = [\"lib\"]\nexposes = [\"get\"]\n");
    write_file(&dir.join("mid/mid.cm"), "import lib.lib;\npub fn get(): Sq { mk(3) }\n");
    let o = check(&dir, &path);
    let err = text(&o.stderr);
    assert!(err.contains("error[E1502]: package `app` uses `Show` from package `lib`, which is not in its `depends` at line 2 of "), "{}", report(&o));
    assert!(!err.contains("E1501"), "{}", report(&o));
}

#[test]
fn typed_match_listing_every_implementor_without_a_wild_is_e1407() {
    let main = "pub fn main() { let d = mk(1); match d { Sq(s) => print(s.n), Ci(c) => print(c.r) } }";
    let (dir, path) = tree("every_implementor", SHAPE_EXPOSES, SHAPE_LIB, main, Some(APP_TOML));
    let o = check(&dir, &path);
    assert!(text(&o.stderr).contains("error[E1407]: non-exhaustive `match` on a `dyn` of a sealed trait of another package"), "{}", report(&o));
}

#[test]
fn typed_match_on_a_foreign_sealed_dyn_with_a_last_wild_is_accepted() {
    let main = "enum Pick { Sq(Int), Ci(Int) }\npub fn main() { let d = mk(1); match d { Sq(s) => print(s.n), Ci(c) => print(c.r), _ => print(0) } }";
    let (dir, path) = tree("mixed_arms_wild", SHAPE_EXPOSES, SHAPE_LIB, main, Some(APP_TOML));
    let o = check(&dir, &path);
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
}

#[test]
fn typed_match_on_a_local_enum_is_accepted() {
    let main = "enum Pick { Sq(Int), Ci(Int) }\npub fn main() { let p = Pick::Sq(1); match p { Sq(s) => print(s), Ci(c) => print(c) } }";
    let (dir, path) = tree("local_enum", SHAPE_EXPOSES, SHAPE_LIB, main, Some(APP_TOML));
    let o = check(&dir, &path);
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
    assert_eq!(text(&o.stdout), "1\n");
}

#[test]
fn main_unchecked_user_calls_a_method_through_a_hidden_trait_from_a_manifest_less_file() {
    // A second declared package (`extra`) is loaded, so the typed pass runs; it still skips the file of the default package.
    let main = "import extra.extra;\npub fn main() { let x = mk(1); print(x.show() + extra_one()); }";
    let (dir, path) = tree("main_hidden_call", "\"mk\", \"Sq\"", SHOW_LIB, main, None);
    write_file(&dir.join("extra/caiman.toml"), "package = \"extra\"\nlayer = 1\nexposes = [\"extra_one\"]\n");
    write_file(&dir.join("extra/extra.cm"), "pub fn extra_one(): Int { 1 }\n");
    let o = check(&dir, &path);
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
    assert_eq!(text(&o.stdout), "2\n");
}

#[test]
fn main_unchecked_user_matches_a_foreign_sealed_dyn_without_a_last_wild() {
    let main = "enum Pick { Sq(Int), Ci(Int) }\npub fn main() { let d = mk(1); match d { Sq(s) => print(s.n), Ci(c) => print(c.r) } }";
    let (dir, path) = tree("main_mixed_arms", SHAPE_EXPOSES, SHAPE_LIB, main, None);
    let o = check(&dir, &path);
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
}

#[test]
fn main_unchecked_user_calls_a_function_that_its_package_does_not_expose() {
    let (dir, path) = tree("main_hidden_fn", "\"mk\"", "fn secret(): Int { 7 }\npub fn mk(): Int { 1 }\n", "pub fn main() { print(secret()); }", None);
    let o = check(&dir, &path);
    assert_eq!(o.status.code(), Some(0), "{}", report(&o));
    assert_eq!(text(&o.stdout), "7\n");
}

#[test]
fn b1344_syntactic_and_typed_e1501_match_exit_code_and_message_format() {
    let (syn_dir, syn_path) = tree(
        "b1344_syn",
        "\"mk\"",
        "fn secret(): Int { 7 }\npub fn mk(): Int { 1 }\n",
        "pub fn main() { print(secret()); }",
        Some(APP_TOML),
    );
    let (typ_dir, typ_path) = tree("b1344_typ", "\"mk\", \"Sq\"", SHOW_LIB, SHOW_MAIN, Some(APP_TOML));

    for mode in [vec![], vec!["--run-c"], vec!["--run-mir"], vec!["--audit"], vec!["--diagnostics=json"]] {
        let mut syn_args = mode.clone();
        syn_args.push(&syn_path);
        let mut typ_args = mode.clone();
        typ_args.push(&typ_path);
        let syn_o = run(&syn_args);
        let typ_o = run(&typ_args);
        assert_eq!(syn_o.status.code(), Some(1), "syntactic E1501 {:?}: {}", mode, report(&syn_o));
        assert_eq!(typ_o.status.code(), Some(1), "typed E1501 {:?}: {}", mode, report(&typ_o));
        assert_eq!(syn_o.status.code(), typ_o.status.code(), "mode={:?}", mode);
        let syn_err = text(&syn_o.stderr);
        let typ_err = text(&typ_o.stderr);
        if mode == ["--diagnostics=json"] {
            assert!(syn_err.contains("\"code\": \"E1501\"") && syn_err.contains("\"file\": \"scratch/packages_447/b1344_syn/app/main.cm\""), "syn={syn_err}");
            assert!(typ_err.contains("\"code\": \"E1501\"") && typ_err.contains("\"file\": \"scratch/packages_447/b1344_typ/app/main.cm\""), "typ={typ_err}");
        } else {
            let syn_line = syn_err.lines().find(|l| l.starts_with("error[E1501]:")).unwrap_or("");
            let typ_line = typ_err.lines().find(|l| l.starts_with("error[E1501]:")).unwrap_or("");
            assert_eq!(
                syn_line,
                "error[E1501]: `secret` is not exposed by package `lib` (used from package `app`) at line 2 of scratch/packages_447/b1344_syn/app/main.cm",
                "mode={mode:?} syn={syn_err}"
            );
            assert_eq!(
                typ_line,
                "error[E1501]: `Show` is not exposed by package `lib` (used from package `app`) at line 2 of scratch/packages_447/b1344_typ/app/main.cm",
                "mode={mode:?} typ={typ_err}"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&syn_dir);
    let _ = std::fs::remove_dir_all(&typ_dir);
}
