//! Tests of the loader and the import resolver (lane 158, piece B2; docs/design/VISIBILITY_IMPORT_DESIGN.md sections 4.1,
//! 4.2 and 5). Each test writes its files to a fresh directory under the temp dir, loads the entry with
//! `loader::load_program`, and checks the diagnostics (as the user sees them, through `show_lines`) or the printed lines.

use crate::loader::{self, LoadError};
use std::path::{Path, PathBuf};

/// A fresh directory for one test, with `files` (relative name, text) written under it.
fn tree(test: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("caiman_l158_{}_{}", test, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for (rel, text) in files {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
    }
    dir
}

/// The shown path `loader` computes for `target` when loading `entry`: relative to the nearest `.git` ancestor of `entry`,
/// else relative to `entry`'s directory (falling back to the canonical path when outside it).
fn expected_shown_path(entry: &Path, target: &Path) -> String {
    let canon_entry = std::fs::canonicalize(entry).unwrap_or_else(|_| entry.to_path_buf());
    let canon_target = std::fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
    let mut root = canon_entry.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut dir = canon_entry.parent();
    while let Some(d) = dir {
        if d.join(".git").exists() {
            root = d.to_path_buf();
            break;
        }
        dir = d.parent();
    }
    canon_target.strip_prefix(&root).unwrap_or(&canon_target).to_string_lossy().replace('\\', "/")
}

/// The diagnostics joined, as the user reads them (`show_lines` applied to each).
fn shown(d: &[String]) -> String {
    d.iter().map(|x| loader::show_lines(x)).collect::<Vec<_>>().join("\n")
}

/// Loads `entry` and runs it: the printed lines, or the problem (files, package rules, diagnostics or a run error).
fn run(entry: &Path) -> Result<Vec<String>, String> {
    let loaded = loader::load_program(entry.to_str().unwrap()).map_err(|e| match e {
        LoadError::Fatal(m) => m,
        LoadError::Diags(d) => shown(&d),
    })?;
    let (prog, _) = crate::front_end_prog(loaded.prog).map_err(|d| shown(&d))?;
    let out = crate::interp::run_args(&prog, Vec::new());
    if let Some(e) = out.error {
        return Err(e);
    }
    Ok(out.trace.iter().filter_map(|l| crate::printed_text(l)).map(String::from).collect())
}

/// Two modules that define `open`: `acct.acct` (x + 10) and `geo.geo` (x + 20).
const CLASH: &[(&str, &str)] = &[("acct/acct.cm", "pub fn open(x: Int): Int { x + 10 }\n"), ("geo/geo.cm", "pub fn open(x: Int): Int { x + 20 }\n")];

#[test]
fn imports_are_not_transitive() {
    let dir = tree(
        "transitive",
        &[
            ("a.cm", "import b;\npub fn main() { print(cee()); }\n"),
            ("b.cm", "import c;\npub fn bee(): Int { 2 }\n"),
            ("c.cm", "pub fn cee(): Int { 3 }\n"),
        ],
    );
    let err = run(&dir.join("a.cm")).expect_err("cee is not visible in a.cm");
    assert!(err.contains("error[E1402]"), "{}", err);
    assert!(err.contains("`cee` is defined in module `c`, which this file does not import"), "{}", err);
    assert!(err.contains("add `import c;` before the first item"), "{}", err);
}

#[test]
fn a_bare_name_two_modules_define_is_e1402_with_the_fixes() {
    let mut files = CLASH.to_vec();
    files.push(("main.cm", "import acct.acct;\nimport geo.geo;\npub fn main() { print(open(1)); }\n"));
    let dir = tree("clash", &files);
    let err = run(&dir.join("main.cm")).expect_err("open is ambiguous");
    for want in ["error[E1402]", "`acct.acct`", "`geo.geo`", "`acct.open`", "`geo.open`"] {
        assert!(err.contains(want), "wanted {} in {}", want, err);
    }
    assert!(!err.contains('$'), "an internal name is shown: {}", err);
}

#[test]
fn the_qualified_form_names_the_module_item() {
    let mut files = CLASH.to_vec();
    files.push(("main.cm", "import acct.acct;\nimport geo.geo;\npub fn main() { print(acct.open(1)); print(geo.open(2)); }\n"));
    let dir = tree("qualified", &files);
    assert_eq!(run(&dir.join("main.cm")), Ok(vec!["11".to_string(), "22".to_string()]));
}

#[test]
fn a_local_named_like_a_module_hides_it() {
    let mut files = CLASH.to_vec();
    files.push(("main.cm", "import acct.acct;\npub fn main() { let acct = 5; print(acct.open(1)); }\n"));
    let dir = tree("hidden", &files);
    let err = run(&dir.join("main.cm")).expect_err("the local is an Int, not the module");
    assert!(!err.contains("defines no"), "the module form was taken: {}", err);
}

#[test]
fn an_own_item_and_an_imported_one_of_the_same_name() {
    let mut files = vec![("acct/acct.cm", "pub fn open(x: Int): Int { x + 10 }\n")];
    files.push(("bare.cm", "import acct.acct;\nfn open(x: Int): Int { x + 1 }\npub fn main() { print(open(1)); }\n"));
    files.push(("own.cm", "import acct.acct;\nfn open(x: Int): Int { x + 1 }\npub fn main() { print(own.open(1)); }\n"));
    let dir = tree("own", &files);
    let err = run(&dir.join("bare.cm")).expect_err("open is ambiguous in bare.cm");
    assert!(err.contains("`bare.open`") && err.contains("`acct.open`"), "{}", err);
    assert_eq!(run(&dir.join("own.cm")), Ok(vec!["2".to_string()]));
}

#[test]
fn an_error_names_its_line_in_the_entry_and_its_file_when_imported() {
    let std_data = include_str!("../../std/data.cm");
    let dir = tree(
        "lines",
        &[
            ("std/data.cm", std_data),
            ("main.cm", "import std.data;\nfn main() {\n    let x: Int = \"s\";\n}\n"),
            ("h.cm", "// helper\npub fn bad(): Int {\n    \"s\"\n}\n"),
            ("uses_h.cm", "import h;\npub fn main() { print(bad()); }\n"),
        ],
    );
    let err = run(&dir.join("main.cm")).expect_err("the let is a type error");
    assert!(err.contains("E1401") && err.contains("at line 3"), "{}", err);
    assert!(!err.contains("at line 3 of "), "an entry line names no file: {:?}", err);
    let entry = dir.join("uses_h.cm");
    let want_h = expected_shown_path(&entry, &dir.join("h.cm"));
    let err = run(&entry).expect_err("h.cm is a type error");
    assert!(err.contains(&format!("at line 3 of {want_h}")), "expected {want_h} in {err}");

    // Also pin the git-checkout case explicitly even when TMPDIR is outside a checkout.
    let git_dir = tree(
        "lines_git",
        &[
            (".git/HEAD", "ref: refs/heads/main\n"),
            ("sub/h.cm", "// helper\npub fn bad(): Int {\n    \"s\"\n}\n"),
            ("sub/uses_h.cm", "import h;\npub fn main() { print(bad()); }\n"),
        ],
    );
    let git_err = run(&git_dir.join("sub/uses_h.cm")).expect_err("h.cm under .git is a type error");
    assert!(git_err.contains("at line 3 of sub/h.cm"), "{}", git_err);
}

#[test]
fn two_imports_that_end_in_one_name_are_e1402_at_the_second() {
    let dir = tree("twoquals", &[("acct/x.cm", "pub fn a(): Int { 1 }\n"), ("geo/x.cm", "pub fn g(): Int { 2 }\n"), ("main.cm", "import acct.x;\nimport geo.x;\npub fn main() {}\n")]);
    let err = run(&dir.join("main.cm")).expect_err("the qualifier x is taken twice");
    assert!(err.contains("error[E1402]: two imports of this file end in `x`: `acct.x` and `geo.x`"), "{}", err);
    assert!(err.contains("at line 2"), "the second import line: {}", err);
}

#[test]
fn an_import_after_an_item_or_a_malformed_import_is_fatal() {
    let dir = tree("placement", &[("late.cm", "pub fn main() {}\nimport b;\n"), ("bad.cm", "import a/b;\npub fn main() {}\n"), ("b.cm", "pub fn b() {}\n")]);
    match loader::load_program(dir.join("late.cm").to_str().unwrap()) {
        Err(LoadError::Fatal(m)) => assert!(m.contains("`import` must come before the first item"), "{}", m),
        _ => panic!("an import after an item is fatal"),
    }
    match loader::load_program(dir.join("bad.cm").to_str().unwrap()) {
        Err(LoadError::Fatal(m)) => assert!(m.contains("malformed import"), "{}", m),
        _ => panic!("a malformed import is fatal"),
    }
}

#[test]
fn two_packages_may_define_the_same_name() {
    let dir = tree(
        "packages",
        &[
            ("p1/caiman.toml", "package = \"p1\"\nexposes = [\"open\"]\n"),
            ("p1/p1.cm", "pub fn open(x: Int): Int { x + 10 }\n"),
            ("p2/caiman.toml", "package = \"p2\"\nexposes = [\"open\"]\n"),
            ("p2/p2.cm", "pub fn open(x: Int): Int { x + 20 }\n"),
            ("app/caiman.toml", "package = \"app\"\ndepends = [\"p1\", \"p2\"]\n"),
            ("app/main.cm", "import p1.p1;\nimport p2.p2;\npub fn main() { print(p1.open(1)); print(p2.open(2)); }\n"),
        ],
    );
    let entry = dir.join("app/main.cm");
    assert_eq!(run(&entry), Ok(vec!["11".to_string(), "22".to_string()]));
    let loaded = loader::load_program(entry.to_str().unwrap()).ok().expect("loads");
    let (prog, _) = crate::front_end_prog(loaded.prog).ok().expect("checks");
    assert!(crate::cgen::emit(&prog).is_ok(), "the C backend takes the two names");
}

/// A file of a package that does not parse is reported as its parse error, not as the package rules' view of it (its
/// items missing, E1506): `pub struct` names the fix.
#[test]
fn a_parse_error_in_a_package_file_comes_before_the_package_rules() {
    let dir = tree(
        "parse_first",
        &[
            ("shapes/caiman.toml", "package = \"shapes\"\nexposes = [\"Shape\", \"area\"]\n"),
            ("shapes/shapes.cm", "pub enum Shape { Sq(Int) }\npub fn area(s: Shape): Int { match s { Sq(n) => n * n } }\n"),
            ("app/caiman.toml", "package = \"app\"\ndepends = [\"shapes\"]\n"),
            ("app/main.cm", "import shapes.shapes;\npub fn main() { print(area(Shape::Sq(3))); }\n"),
        ],
    );
    let err = run(&dir.join("app/main.cm")).err().expect("rejected");
    assert!(err.contains("parse error") && err.contains("exposes") && !err.contains("E1506"), "{}", err);
}

#[test]
fn a_non_exposed_item_used_through_an_import_is_e1501() {
    let dir = tree(
        "e1501",
        &[
            ("lib/caiman.toml", "package = \"lib\"\nexposes = [\"helper\"]\n"),
            ("lib/lib.cm", "pub fn helper(x: Int): Int { x }\nfn secret(x: Int): Int { x }\n"),
            ("app/caiman.toml", "package = \"app\"\ndepends = [\"lib\"]\n"),
            ("app/main.cm", "import lib.lib;\npub fn main() { print(lib.secret(1)); }\n"),
        ],
    );
    match loader::load_program(dir.join("app/main.cm").to_str().unwrap()) {
        Err(LoadError::Fatal(m)) => assert!(m.contains("error[E1501]: `secret` is not exposed by package `lib`"), "{}", m),
        _ => panic!("a non-exposed item is E1501"),
    }
}

#[test]
fn an_import_of_a_package_not_in_depends_is_e1502() {
    let dir = tree(
        "e1502",
        &[
            ("lib/caiman.toml", "package = \"lib\"\nexposes = [\"helper\"]\n"),
            ("lib/lib.cm", "pub fn helper(x: Int): Int { x }\n"),
            ("app/caiman.toml", "package = \"app\"\n"),
            ("app/main.cm", "import lib.lib;\npub fn main() {}\n"),
        ],
    );
    match loader::load_program(dir.join("app/main.cm").to_str().unwrap()) {
        Err(LoadError::Fatal(m)) => assert!(m.contains("error[E1502]: package `app` imports `lib.lib` from package `lib`, which is not in its `depends`"), "{}", m),
        _ => panic!("an import outside depends is E1502"),
    }
}

#[test]
fn a_registry_named_like_its_file_is_still_a_registry_call() {
    let dir = tree(
        "dispatch",
        &[(
            "dispatch.cm",
            "registry dispatch: Registry[Int, fn(Int): Int] { 1 => double };\nfn double(x: Int): Int { x * 2 }\npub fn main() {\n    match dispatch.call(1, 5) {\n        Some(v) => print(v),\n        None => print(0),\n    }\n}\n",
        )],
    );
    assert_eq!(run(&dir.join("dispatch.cm")), Ok(vec!["10".to_string()]));
}

#[test]
fn a_trait_method_dispatches_on_a_type_renamed_in_two_modules() {
    let dir = tree(
        "renamed",
        &[
            ("show.cm", "trait Show {\n    fn show(borrow self): Int;\n}\n"),
            ("acct.cm", "import show;\nstruct Cfg { n: Int }\nimpl Show for Cfg {\n    fn show(borrow self): Int { self.n + 100 }\n}\npub fn make(): Cfg { Cfg { n: 1 } }\n"),
            ("geo.cm", "import show;\nstruct Cfg { n: Int }\nimpl Show for Cfg {\n    fn show(borrow self): Int { self.n + 200 }\n}\npub fn make(): Cfg { Cfg { n: 2 } }\n"),
            ("main.cm", "import show;\nimport acct;\nimport geo;\npub fn main() {\n    let a = acct.make();\n    let b = geo.make();\n    print(a.show());\n    print(b.show());\n}\n"),
        ],
    );
    assert_eq!(run(&dir.join("main.cm")), Ok(vec!["101".to_string(), "202".to_string()]));
}

#[test]
fn an_internal_name_is_shown_by_its_display_name() {
    loader::set_names(vec![("acct$open".to_string(), "acct.open".to_string()), ("xacct$open".to_string(), "xacct.open".to_string())]);
    assert_eq!(loader::show_lines("error: `xacct$open` and `acct$open`"), "error: `xacct.open` and `acct.open`");
    loader::set_names(Vec::new());
    assert_eq!(loader::show_lines("error: `acct$open`"), "error: `acct$open`");
}

/// Lane 158 review R1 (probe p1): a use before the inner `let N` of its block is the static `N` of `acct`, not the local.
#[test]
fn r1_p1_use_before_an_inner_let_of_the_same_name_is_the_item() {
    let dir = tree(
        "r1_p1",
        &[
            ("acct.cm", "static N: Int = 2;\npub fn get(): Int {\n    let a = N;\n    if true { let N = 7; print(N); }\n    a\n}\n"),
            ("main.cm", "import acct;\nstatic N: Int = 1;\nfn main() { print(main.N); print(acct.get()); }\n"),
        ],
    );
    assert_eq!(run(&dir.join("main.cm")), Ok(vec!["1".to_string(), "7".to_string(), "2".to_string()]));
}

/// Lane 158 review R1 (probe p2): the use before the inner `let SECRET` is `lib`'s item, which `lib` does not expose.
#[test]
fn r1_p2_use_before_an_inner_let_of_a_non_exposed_item_is_e1501() {
    let dir = tree(
        "r1_p2",
        &[
            ("lib/caiman.toml", "package = \"lib\"\nexposes = [\"pubf\"]\n"),
            ("lib/lib.cm", "static SECRET: Int = 42;\nfn hidden(): Int { 5 }\npub fn pubf(): Int { 1 }\n"),
            ("app/caiman.toml", "package = \"app\"\ndepends = [\"lib\"]\n"),
            ("app/main.cm", "import lib.lib;\nfn main() {\n    print(SECRET);\n    if true { let SECRET = 3; print(SECRET); }\n}\n"),
        ],
    );
    let err = run(&dir.join("app/main.cm")).expect_err("SECRET is not exposed by lib");
    assert!(err.contains("error[E1501]: `SECRET` is not exposed by package `lib`"), "{}", err);
}

/// Lane 158 review R1 (probe p2b): `a` reads `K` before its inner `let K`; `a` does not import `b`, which defines `K`, so
/// the read is E1402 (imports are not transitive).
#[test]
fn r1_p2b_use_before_an_inner_let_is_checked_for_visibility() {
    let dir = tree(
        "r1_p2b",
        &[
            ("a.cm", "pub fn f(): Int { let x = K; if true { let K = 0; print(K); } x }\n"),
            ("b.cm", "static K: Int = 9;\n"),
            ("main.cm", "import a;\nimport b;\nfn main() { print(a.f()); }\n"),
        ],
    );
    let err = run(&dir.join("main.cm")).expect_err("K is not visible in a.cm");
    assert!(err.contains("error[E1402]: `K` is defined in module `b`, which this file does not import"), "{}", err);
}

/// Lane 158 review R1 (probe p8, the shape the review describes): a qualifier before a block's local of its name is the
/// module, and the block's local is the struct inside the block.
#[test]
fn r1_p8_qualifier_before_a_block_local_of_its_name_is_the_module() {
    let dir = tree(
        "r1_p8",
        &[
            ("a.cm", "pub fn f(): Int { 1 }\npub fn x(): Int { 2 }\n"),
            ("main.cm", "import a;\nstruct S { f: Int, x: Int }\nfn main() {\n    print(a.f());\n    if true { let a = S { f: 5, x: 6 }; print(a.x); }\n}\n"),
        ],
    );
    assert_eq!(run(&dir.join("main.cm")), Ok(vec!["1".to_string(), "6".to_string()]));
}

/// Lane 158 review R2 (probe p15): the type arms of a sealed trait, `Sq(s)` and `Shape::Sq(s)`, rename their struct where
/// it clashes (`b` defines `Sq` too). The enum variant `Sq` of `c` is no clash for `a`, which does not see `c`.
#[test]
fn r2_p15_type_arms_of_a_sealed_trait_rename_their_struct() {
    let shapes = "sealed trait Shape { fn area(borrow self): Int; }\nstruct Sq { side: Int }\nstruct Ci { r: Int }\n\
                  impl Shape for Sq { fn area(borrow self): Int { self.side } }\nimpl Shape for Ci { fn area(borrow self): Int { self.r } }\n\
                  fn mk(i: Int): dyn Shape { if i == 0 { Sq { side: 4 } } else { Ci { r: 9 } } }\n";
    let bare = format!("{}pub fn kind(i: Int): Int {{ match mk(i) {{ Sq(s) => 100 + s.side, Ci(c) => 200 + c.r }} }}\n", shapes);
    let qualified = format!("{}pub fn kind(i: Int): Int {{ match mk(i) {{ Shape::Sq(s) => 100 + s.side, Shape::Ci(c) => 200 + c.r }} }}\n", shapes);
    let dir = tree(
        "r2_p15",
        &[
            ("a.cm", bare.as_str()),
            ("a2.cm", qualified.as_str()),
            ("b.cm", "struct Sq { w: Int }\npub fn bw(): Int { let s = Sq { w: 1 }; s.w }\n"),
            ("c.cm", "enum K { Sq(Int), No }\npub fn kk(): Int { match K::Sq(3) { K::Sq(n) => n, K::No => 0 } }\n"),
            ("main.cm", "import a;\nimport b;\nimport c;\nfn main() { print(a.kind(0)); print(a.kind(1)); print(b.bw()); print(c.kk()); }\n"),
            ("m3.cm", "import a2;\nimport b;\nfn main() { print(a2.kind(0)); print(a2.kind(1)); print(b.bw()); }\n"),
        ],
    );
    assert_eq!(run(&dir.join("main.cm")), Ok(vec!["104".to_string(), "209".to_string(), "1".to_string(), "3".to_string()]));
    assert_eq!(run(&dir.join("m3.cm")), Ok(vec!["104".to_string(), "209".to_string(), "1".to_string()]));
}

/// Lane 158 review R3 (probe p10, with `sealed trait Shape` in both packages as the review describes): each package's
/// sealed trait is its own, so an impl of it for its own struct is no E0608.
#[test]
fn r3_p10_two_packages_each_with_a_sealed_trait_of_the_same_name() {
    let dir = tree(
        "r3_p10",
        &[
            ("geo/caiman.toml", "package = \"geo\"\nexposes = [\"*\"]\n"),
            ("geo/geo.cm", "sealed trait Shape { fn area(borrow self): Int; }\nstruct Circle { r: Int }\nimpl Shape for Circle { fn area(borrow self): Int { self.r * 3 } }\npub fn g(): Int { let c = Circle { r: 2 }; c.area() }\n"),
            ("art/caiman.toml", "package = \"art\"\nexposes = [\"*\"]\n"),
            ("art/art.cm", "sealed trait Shape { fn area(borrow self): Int; }\nstruct Brush { w: Int }\nimpl Shape for Brush { fn area(borrow self): Int { self.w } }\npub fn h(): Int { let b = Brush { w: 5 }; b.area() }\n"),
            ("main.cm", "import geo.geo;\nimport art.art;\nfn main() { print(g()); print(h()); }\n"),
        ],
    );
    assert_eq!(run(&dir.join("main.cm")), Ok(vec!["6".to_string(), "5".to_string()]));
}

/// Lane 158 review R4 (probe p7): `a` defines `bytes_len`, which `c` does not import and calls as the builtin: `c` gets
/// the builtin (4), not E1402. A file that does see `a` still calls `a`'s definition (999).
#[test]
fn r4_p7_a_module_defining_a_builtins_name_leaves_the_builtin_to_a_module_that_does_not_see_it() {
    let dir = tree(
        "r4_p7",
        &[
            ("a.cm", "pub fn bytes_len(x: Bytes): Int { 999 }\npub fn f(): Int { 1 }\n"),
            ("c.cm", "pub fn g(): Int { bytes_len(bytes_new(4)) }\n"),
            ("main.cm", "import a;\nimport c;\nfn main() { print(c.g()); print(a.f()); }\n"),
            ("shadow.cm", "import a;\nfn main() { print(bytes_len(bytes_new(4))); }\n"),
        ],
    );
    assert_eq!(run(&dir.join("main.cm")), Ok(vec!["4".to_string(), "1".to_string()]));
    assert_eq!(run(&dir.join("shadow.cm")), Ok(vec!["999".to_string()]));
}

/// Both type names remain available even when the bare name is ambiguous.
#[test]
fn r5_p4_a_type_clash_suggests_both_qualified_forms() {
    let dir = tree(
        "r5_p4",
        &[
            ("a/a.cm", "struct P { x: Int }\npub fn mk(n: Int): P { P { x: n } }\n"),
            ("b/b.cm", "struct P { x: Int }\npub fn mk2(n: Int): P { P { x: n } }\n"),
            ("main.cm", "import a.a;\nimport b.b;\nfn f(p: P): Int { p.x }\npub fn main() { print(f(a.mk(1))); }\n"),
        ],
    );
    let err = run(&dir.join("main.cm")).expect_err("P is defined by two modules");
    assert!(err.contains("error[E1402]") && err.contains("help: write `a.P` or `b.P`"), "{}", err);
    std::fs::write(dir.join("main.cm"), "import a.a;\nimport b.b;\nfn f(p: a.P, q: b.P): Int { p.x + q.x }\npub fn main() { print(f(a.mk(1), b.mk2(2))); }\n").unwrap();
    assert_eq!(run(&dir.join("main.cm")), Ok(vec!["3".to_string()]));
}

// ---------- lane 390: which manifests a program reads ----------

#[test]
fn world_holds_the_loaded_manifest_and_the_closure_of_its_depends_only() {
    let dir = tree(
        "l390_closure",
        &[
            ("app/caiman.toml", "package = \"app\"\nlayer = 3\ndepends = [\"a\"]\n"),
            ("app/main.cm", "pub fn main() {\n    print(1);\n}\n"),
            ("a/caiman.toml", "package = \"a\"\nlayer = 2\ndepends = [\"b\"]\n"),
            ("b/caiman.toml", "package = \"b\"\nlayer = 1\n"),
            ("d/caiman.toml", "package = \"d\"\nlayer = 4\ndepends = [\"app\"]\n"),
            ("bad/caiman.toml", "package = \"x\"\nnope = 1\n"),
        ],
    );
    let (world, _) = loader::load_world(dir.join("app/main.cm").to_str().unwrap()).expect("a bad manifest next door does not fail the load");
    let names: Vec<&str> = world.manifests.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["app", "a", "b"], "the loaded package, then its depends, transitively; d and bad are not in the world");
}

#[test]
fn two_loaded_manifests_with_one_name_are_one_error() {
    let dir = tree(
        "l390_dup",
        &[
            ("p/caiman.toml", "package = \"dup\"\nlayer = 2\n"),
            ("p/main.cm", "import q.m;\npub fn main() {\n    print(1);\n}\n"),
            ("q/caiman.toml", "package = \"dup\"\nlayer = 2\n"),
            ("q/m.cm", "pub fn m() {}\n"),
        ],
    );
    let entry = dir.join("p/main.cm");
    let err = loader::load_world(entry.to_str().unwrap()).err().expect("two manifests named dup");
    assert!(err.starts_with("error[E1502]: package `dup` is declared by two manifests that this program loads: "), "{}", err);
    let p_shown = expected_shown_path(&entry, &dir.join("p/caiman.toml"));
    let q_shown = expected_shown_path(&entry, &dir.join("q/caiman.toml"));
    assert!(err.contains(&format!(": {p_shown} and {q_shown};")), "expected `{p_shown} and {q_shown}` in {err}");
}

/// Lane 919 (B-2191): the names of `if x is not p { .. } else { .. }` are bound in the `else` block only, so `kk` after the `if`
/// is module `b`'s static, which `a` does not import (E1402). The resolver took it for a local and the program read the static.
#[test]
fn lane919_is_not_binder_of_an_if_with_else_is_no_local_after_the_if() {
    for (tag, then) in [("fall", "print(0);"), ("ret", "return 0;")] {
        let a = format!("pub fn f(r: Option[Int]): Int {{ if r is not Some(kk) {{ {} }} else {{ print(kk); }} kk }}\n", then);
        let dir = tree(&format!("l919_else_{}", tag), &[("a.cm", a.as_str()), ("b.cm", "static kk: Int = 9;\n"), ("main.cm", "import a;\nimport b;\nfn main() { print(a.f(Some(4))); }\n")]);
        let err = run(&dir.join("main.cm")).expect_err("kk after the if is b's static, not visible in a.cm");
        assert!(err.contains("error[E1402]: `kk` is defined in module `b`, which this file does not import"), "{}", err);
    }
}

/// Lane 919 (B-2191) control: with no `else` and a block that diverges, the name after the statement `if` is the binder.
#[test]
fn lane919_is_not_binder_of_a_statement_if_with_no_else_stays_a_local() {
    let dir = tree(
        "l919_noelse",
        &[
            ("a.cm", "pub fn f(r: Option[Int]): Int { if r is not Some(kk) { return 0; } kk }\n"),
            ("b.cm", "static kk: Int = 9;\n"),
            ("main.cm", "import a;\nimport b;\nfn main() { print(a.f(Some(4))); }\n"),
        ],
    );
    assert_eq!(run(&dir.join("main.cm")).expect("the binder is a local"), vec!["4".to_string()]);
}

#[test]
fn fatal_line_matches_structured_code_prefix_and_keeps_error_prefix_for_filename() {
    assert_eq!(loader::fatal_line("error[E1501]: `secret` is not exposed"), "error[E1501]: `secret` is not exposed");
    assert_eq!(loader::fatal_line("error[E1606]: unknown rule"), "error[E1606]: unknown rule");
    assert_eq!(loader::fatal_line("error[E1].cm: import nosuch not found"), "error: error[E1].cm: import nosuch not found");
    assert_eq!(loader::fatal_line("error[]: empty"), "error: error[]: empty");
    assert_eq!(loader::fatal_line("error[a/b]: slash"), "error: error[a/b]: slash");
    assert_eq!(loader::fatal_line("cannot read x.cm"), "error: cannot read x.cm");

    let dir = tree("fatal_error_bracket_file", &[("error[E1].cm", "import nosuch;\npub fn main() {}\n")]);
    let entry = dir.join("error[E1].cm");
    match loader::load_program(entry.to_str().unwrap()) {
        Err(LoadError::Fatal(msg)) => {
            let line = loader::fatal_line(&msg);
            assert!(line.starts_with("error: ") && line.contains("error[E1].cm: import nosuch not found"), "{}", line);
        }
        other => panic!("expected Fatal load error, got {:?}", other.err()),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn b866_two_and_three_same_stem_modules_have_distinguishable_display_names() {
    let dir2 = tree(
        "b866_two",
        &[
            (".git/HEAD", "ref: refs/heads/main\n"),
            ("a/util.cm", "struct State { x: Int }\npub fn open(x: Int): Int { x + 1 }\n"),
            ("a/mida.cm", "import util;\npub fn bad_a(): Int {\n    let s = State { x: 1 };\n    let n: Int = s;\n    open()\n}\n"),
            ("b/util.cm", "struct State { y: Str }\npub fn open(x: Int): Int { x + 2 }\n"),
            ("b/midb.cm", "import util;\npub fn bad_b(): Int {\n    let s = State { y: \"hi\" };\n    let n: Int = s;\n    open()\n}\n"),
            ("main.cm", "import a.mida;\nimport b.midb;\npub fn main() { print(bad_a() + bad_b()); }\n"),
        ],
    );
    let err2 = run(&dir2.join("main.cm")).expect_err("expected type and arity errors");
    for want in ["a.util.State", "b.util.State", "a.util.open", "b.util.open"] {
        assert!(err2.contains(want), "expected `{}` in:\n{}", want, err2);
    }
    assert!(!err2.contains('$'), "internal `$` leaked into diagnostic:\n{}", err2);
    let _ = std::fs::remove_dir_all(&dir2);

    let dir3 = tree(
        "b866_three",
        &[
            (".git/HEAD", "ref: refs/heads/main\n"),
            ("a/util.cm", "pub fn open(x: Int): Int { x + 1 }\n"),
            ("a/mida.cm", "import util;\npub fn bad_a(): Int { open() }\n"),
            ("b/util.cm", "pub fn open(x: Int): Int { x + 2 }\n"),
            ("b/midb.cm", "import util;\npub fn bad_b(): Int { open() }\n"),
            ("c/a/util.cm", "pub fn open(x: Int): Int { x + 3 }\n"),
            ("c/midc.cm", "import a.util;\npub fn bad_c(): Int { open() }\n"),
            ("main.cm", "import a.mida;\nimport b.midb;\nimport c.midc;\npub fn main() { print(bad_a() + bad_b() + bad_c()); }\n"),
        ],
    );
    let err3 = run(&dir3.join("main.cm")).expect_err("expected arity errors");
    for want in ["a.util.open", "b.util.open", "c.a.util.open"] {
        assert!(err3.contains(want), "expected `{}` in:\n{}", want, err3);
    }
    assert!(!err3.contains('$'), "internal `$` leaked into diagnostic:\n{}", err3);
    let _ = std::fs::remove_dir_all(&dir3);
}

#[test]
fn b866_entry_and_sub_module_sharing_stem_disambiguates_display_name() {
    let dir = tree(
        "b866_entry_sub",
        &[
            (".git/HEAD", "ref: refs/heads/main\n"),
            ("sub/util.cm", "pub fn open(x: Int): Int { x + 1 }\n"),
            ("mid.cm", "import sub.util;\npub fn bad_sub(): Int { open() }\n"),
            ("util.cm", "import mid;\npub fn open(x: Int): Int { x + 2 }\npub fn main() { print(bad_sub() + open(1)); }\n"),
        ],
    );
    let err = run(&dir.join("util.cm")).expect_err("expected arity error on sub.util.open");
    assert!(err.contains("sub.util.open"), "expected `sub.util.open` in:\n{}", err);
    assert!(!err.contains('$'), "internal `$` leaked into diagnostic:\n{}", err);
    let _ = std::fs::remove_dir_all(&dir);
}
