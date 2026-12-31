//! Package rule tests (lane 018, DECISIONS 103.4): per rule one accepted program, one rejected program, and
//! near-miss mutants of the accepted one that must be rejected with exactly the rule's code. Worlds are built in
//! memory: a manifest text per package and one source text per package.

use crate::pkg::{self, Analysis, Limits, SrcFile, World};

const LIB: &str = "pub fn helper(x: Int): Int { x }\nfn secret(x: Int): Int { x }\nstruct Cfg { n: Int }\n";

fn world(pkgs: &[(&str, &str, &str)]) -> World {
    let mut w = World::default();
    for (manifest, name, text) in pkgs {
        w.manifests.push(pkg::parse_manifest(manifest).expect("manifest"));
        w.files.push(SrcFile { path: format!("{}.cm", name), pkg: name.to_string(), text: text.to_string(), dir: None, ..Default::default() });
    }
    import_all(&mut w);
    w
}

/// Every file of an in-memory world imports every other one (qualifier = its stem, line 0), so a name of another file is
/// visible from each file, as the names were global before the imports (lane 158, B2).
pub(crate) fn import_all(w: &mut World) {
    let stems: Vec<String> = w.files.iter().map(|f| std::path::Path::new(&f.path).file_stem().unwrap_or_default().to_string_lossy().to_string()).collect();
    for i in 0..w.files.len() {
        for j in (0..w.files.len()).filter(|&j| j != i) {
            w.files[i].imports.push(pkg::Import { qual: stems[j].clone(), path: stems[j].clone(), file: j, line: 0 });
        }
    }
}

fn run(pkgs: &[(&str, &str, &str)]) -> Analysis {
    pkg::analyze(&world(pkgs), &Limits::default())
}

fn accepts(pkgs: &[(&str, &str, &str)]) {
    let a = run(pkgs);
    assert!(a.errors.is_empty(), "package check rejected: {:?}", a.errors);
}

fn rejects(pkgs: &[(&str, &str, &str)], code: &str) -> Vec<String> {
    let a = run(pkgs);
    let want = format!("error[{}]:", code);
    assert!(a.errors.iter().any(|m| m.starts_with(&want)), "wanted {}, got {:?}", code, a.errors);
    a.errors
}

const LIB_M: &str = "package = \"lib\"\nlayer = 1\nexposes = [\"helper\", \"Cfg\"]\n";
const APP_M: &str = "package = \"app\"\nlayer = 2\ndepends = [\"lib\"]\nexposes = [\"go\"]\n";
const APP_OK: &str = "pub fn go(): Int { helper(1) }\n";

// ----- E1501 non-exposed use -----

#[test]
fn ctx_1_ok_exposed_item_is_usable() {
    accepts(&[(LIB_M, "lib", LIB), (APP_M, "app", APP_OK)]);
}

#[test]
fn ctx_1_fail_non_exposed_function() {
    rejects(&[(LIB_M, "lib", LIB), (APP_M, "app", "pub fn go(): Int { secret(1) }\n")], "E1501");
}

#[test]
fn ctx_1_fail_non_exposed_type() {
    let lib = "pub fn helper(x: Int): Int { x }\nstruct Hidden { n: Int }\n";
    rejects(&[(LIB_M, "lib", lib), (APP_M, "app", "pub fn go(): Int { let h = Hidden{n: 1}; h.n }\n")], "E1501");
}

#[test]
fn ctx_1_wildcard_exposes_everything() {
    let m = "package = \"lib\"\nlayer = 1\nexposes = [\"*\"]\n";
    accepts(&[(m, "lib", LIB), (APP_M, "app", "pub fn go(): Int { secret(1) }\n")]);
}

#[test]
fn ctx_1_field_with_a_foreign_item_name_is_not_a_use() {
    accepts(&[(LIB_M, "lib", LIB), (APP_M, "app", "struct P { secret: Int }\npub fn go(): Int { let p = P{secret: 1}; p.secret }\n")]);
}

// ----- E1502 undeclared dependency -----

#[test]
fn ctx_2_fail_use_without_depends() {
    let app = "package = \"app\"\nlayer = 2\nexposes = [\"go\"]\n";
    rejects(&[(LIB_M, "lib", LIB), (app, "app", APP_OK)], "E1502");
}

#[test]
fn ctx_2_ok_no_use_no_dependency_needed() {
    let app = "package = \"app\"\nexposes = [\"go\"]\n";
    accepts(&[(LIB_M, "lib", LIB), (app, "app", "pub fn go(): Int { 1 }\n")]);
}

// ----- E1503 dependency cycle -----

#[test]
fn ctx_3_ok_chain() {
    let a = "package = \"a\"\ndepends = [\"b\"]\n";
    let b = "package = \"b\"\ndepends = [\"c\"]\n";
    let c = "package = \"c\"\n";
    accepts(&[(a, "a", "fn fa() {}\n"), (b, "b", "fn fb() {}\n"), (c, "c", "fn fc() {}\n")]);
}

#[test]
fn ctx_3_fail_two_cycle_is_printed() {
    let a = "package = \"a\"\ndepends = [\"b\"]\n";
    let b = "package = \"b\"\ndepends = [\"a\"]\n";
    let e = rejects(&[(a, "a", "fn fa() {}\n"), (b, "b", "fn fb() {}\n")], "E1503");
    assert!(e.iter().any(|m| m.contains("a -> b -> a")), "{:?}", e);
}

#[test]
fn ctx_3_fail_three_cycle_is_printed() {
    let a = "package = \"a\"\ndepends = [\"b\"]\n";
    let b = "package = \"b\"\ndepends = [\"c\"]\n";
    let c = "package = \"c\"\ndepends = [\"a\"]\n";
    let e = rejects(&[(a, "a", "fn fa() {}\n"), (b, "b", "fn fb() {}\n"), (c, "c", "fn fc() {}\n")], "E1503");
    assert!(e.iter().any(|m| m.contains("a -> b -> c -> a")), "{:?}", e);
}

#[test]
fn ctx_3_fail_self_dependency() {
    rejects(&[("package = \"a\"\ndepends = [\"a\"]\n", "a", "fn fa() {}\n")], "E1503");
}

// ----- E1504 layer violation -----

#[test]
fn ctx_4_ok_depends_on_a_lower_layer() {
    accepts(&[(LIB_M, "lib", LIB), (APP_M, "app", APP_OK)]);
}

#[test]
fn ctx_4_fail_depends_on_a_higher_layer() {
    let lib = "package = \"lib\"\nlayer = 3\nexposes = [\"helper\"]\n";
    rejects(&[(lib, "lib", LIB), (APP_M, "app", APP_OK)], "E1504");
}

#[test]
fn ctx_4_fail_depends_on_the_same_layer() {
    let lib = "package = \"lib\"\nlayer = 2\nexposes = [\"helper\"]\n";
    rejects(&[(lib, "lib", LIB), (APP_M, "app", APP_OK)], "E1504");
}

#[test]
fn ctx_4_ok_unlayered_package_is_not_checked() {
    let lib = "package = \"lib\"\nexposes = [\"helper\"]\n";
    accepts(&[(lib, "lib", LIB), (APP_M, "app", APP_OK)]);
}

// ----- E1505 foreign type in an exposed signature -----

const LIB_EX: &str = "package = \"lib\"\nlayer = 1\nexposes = [\"make\", \"Cfg\"]\n";
const LIB_T: &str = "pub fn make(): Int { 1 }\nstruct Cfg { n: Int }\n";

#[test]
fn ctx_5_ok_own_type_in_exposed_signature() {
    let app_m = "package = \"app\"\nlayer = 2\ndepends = [\"lib\"]\nexposes = [\"Wrap\", \"wrap\"]\n";
    accepts(&[(LIB_EX, "lib", LIB_T), (app_m, "app", "struct Wrap { n: Int }\npub fn wrap(n: Int): Wrap { Wrap{n: n} }\n")]);
}

#[test]
fn ctx_5_fail_foreign_type_in_exposed_return() {
    let app_m = "package = \"app\"\nlayer = 2\ndepends = [\"lib\"]\nexposes = [\"get\"]\n";
    rejects(&[(LIB_EX, "lib", LIB_T), (app_m, "app", "pub fn get(): Cfg { Cfg{n: 1} }\n")], "E1505");
}

#[test]
fn ctx_5_fail_foreign_type_nested_in_exposed_parameter() {
    let app_m = "package = \"app\"\nlayer = 2\ndepends = [\"lib\"]\nexposes = [\"put\"]\n";
    rejects(&[(LIB_EX, "lib", LIB_T), (app_m, "app", "pub fn put(c: Option[Cfg]) {}\n")], "E1505");
}

#[test]
fn ctx_5_fail_foreign_type_in_exposed_struct_field() {
    let app_m = "package = \"app\"\nlayer = 2\ndepends = [\"lib\"]\nexposes = [\"Holder\"]\n";
    rejects(&[(LIB_EX, "lib", LIB_T), (app_m, "app", "struct Holder { c: Cfg }\n")], "E1505");
}

/// Lane 158 (design 4.2): an exposed signature may name only the exposed types of its own package.
#[test]
fn ctx_5_fail_exposed_fn_names_a_non_exposed_struct_of_its_own_package() {
    let m = "package = \"lib\"\nlayer = 1\nexposes = [\"make\"]\n";
    rejects(&[(m, "lib", "pub fn make(): Hidden { Hidden { n: 1 } }\nstruct Hidden { n: Int }\n")], "E1505");
}

#[test]
fn ctx_5_ok_exposed_struct_of_its_own_package_is_exposed_too() {
    let m = "package = \"lib\"\nlayer = 1\nexposes = [\"make\", \"Hidden\"]\n";
    accepts(&[(m, "lib", "pub fn make(): Hidden { Hidden { n: 1 } }\nstruct Hidden { n: Int }\n")]);
}

#[test]
fn ctx_5_ok_foreign_type_in_a_private_signature() {
    let app_m = "package = \"app\"\nlayer = 2\ndepends = [\"lib\"]\nexposes = [\"go\"]\n";
    accepts(&[(LIB_EX, "lib", LIB_T), (app_m, "app", "fn get(): Cfg { Cfg{n: 1} }\npub fn go(): Int { get().n }\n")]);
}

#[test]
fn ctx_5_ok_shared_package_types_may_cross() {
    let app_m = "package = \"app\"\nlayer = 2\ndepends = [\"lib\"]\nshared = [\"lib\"]\nexposes = [\"get\"]\n";
    accepts(&[(LIB_EX, "lib", LIB_T), (app_m, "app", "pub fn get(): Cfg { Cfg{n: 1} }\n")]);
}

// ----- E1506 / E1507 manifest hygiene -----

#[test]
fn ctx_6_fail_exposes_an_item_that_does_not_exist() {
    rejects(&[("package = \"lib\"\nexposes = [\"nope\"]\n", "lib", LIB)], "E1506");
}

#[test]
fn ctx_7_fail_depends_on_an_unknown_package() {
    rejects(&[("package = \"lib\"\ndepends = [\"ghost\"]\n", "lib", LIB)], "E1507");
}

// ----- default package, manifest syntax -----

#[test]
fn default_package_is_unchecked() {
    let mut w = World::default();
    w.files.push(SrcFile { path: "a.cm".into(), pkg: pkg::DEFAULT_PKG.into(), text: "fn a() { b(); }\nfn b() {}\n".into(), dir: None, ..Default::default() });
    let a = pkg::analyze(&w, &Limits::default());
    assert!(a.errors.is_empty() && a.warnings.is_empty(), "{:?} {:?}", a.errors, a.warnings);
}

#[test]
fn manifest_rejects_unknown_keys_and_missing_name() {
    assert!(pkg::parse_manifest("package = \"a\"\nbogus = 1\n").is_err());
    assert!(pkg::parse_manifest("layer = 1\n").is_err());
    let m = pkg::parse_manifest("# c\npackage = \"a\" # trailing\nexposes = [\n  \"x\",\n  \"y\", # two\n]\n").unwrap();
    assert_eq!(m.exposes, vec!["x", "y"]);
}

// ----- lane 568 (B-1563, B-1564): a key written twice, a `#` inside a quoted value, an unterminated list -----

fn manifest_err(text: &str) -> String {
    pkg::parse_manifest(text).expect_err(text)
}

#[test]
fn parse_manifest_refuses_a_key_written_twice_in_one_section() {
    let cases = [
        ("package = \"a\"\npackage = \"b\"\n", "line 2: `package` appears twice"),
        ("package = \"a\"\ndepends = [\"x\"]\n# c\n\ndepends = [\"y\"]\n", "line 5: `depends` appears twice"),
        ("package = \"a\"\nstack_mb = 8\n  stack_mb   =   9  # again\n", "line 3: `stack_mb` appears twice"),
        ("package = \"a\"\n[foreign.Z]\nlink = \"z\"\nheader = \"z.h\"\nlink = [\"m\"]\n", "line 5: `link` of `[foreign.Z]` appears twice"),
        ("package = \"a\"\n[foreign.Z]\nheader = \"z.h\"\nheader = \"y.h\"\n", "line 4: `header` of `[foreign.Z]` appears twice"),
        ("package = \"a\"\n[foreign.Z]\nheader = \"z.h\"\nc_sources = [\"a.c\"]\nc_sources = [\"b.c\"]\n", "line 5: `c_sources` of `[foreign.Z]` appears twice"),
        ("package = \"a\"\n[limits]\nmax_exposed = 3\nmax_exposed = 4\n", "line 4: `limits.max_exposed` appears twice"),
        ("package = \"a\"\n[foreign.Z]\nheader = \"z.h\"\n[foreign.Z]\n", "section `[foreign.Z]` appears twice"),
    ];
    for (text, want) in cases {
        let e = manifest_err(text);
        assert!(e.contains(want), "{text:?}: wanted `{want}`, got `{e}`");
    }
}

#[test]
fn parse_manifest_accepts_one_key_name_in_two_sections() {
    let m = pkg::parse_manifest("package = \"a\"\n[foreign.A]\nlink = \"m\"\nheader = \"a.h\"\n[foreign.B]\nlink = \"z\"\nheader = \"b.h\"\n").unwrap();
    assert_eq!(m.foreign.len(), 2);
    assert_eq!((m.foreign[0].link.clone(), m.foreign[1].link.clone()), (vec!["m".to_string()], vec!["z".to_string()]));
    // a key of `[limits]` and the same name outside it are two keys
    let m = pkg::parse_manifest("package = \"a\"\nmax_exposed = 2\n[limits]\nmax_exposed = 3\n");
    assert!(!m.err().unwrap_or_default().contains("appears twice"));
}

#[test]
fn parse_manifest_keeps_a_hash_inside_a_quoted_value() {
    let m = pkg::parse_manifest("package = \"a#b\" # the name\n[foreign.Z]\nheader = \"a#b.h\"#c\nc_sources = [\"s#1.c\"]\n").unwrap();
    assert_eq!(m.name, "a#b");
    assert_eq!(m.foreign[0].header, "a#b.h");
    assert_eq!(m.foreign[0].c_sources, vec!["s#1.c"]);
    // an escaped quote does not end the string, a doubled backslash does not escape the quote after it
    let m = pkg::parse_manifest("package = \"a\\\"#b\" # c\n").unwrap();
    assert_eq!(m.name, "a\\\"#b");
    let m = pkg::parse_manifest("package = \"a\\\\\" # c\n").unwrap();
    assert_eq!(m.name, "a\\\\");
    // a list over three lines, a `#` inside a string of the middle one and a comment after the last
    let m = pkg::parse_manifest("package = \"a\"\nexposes = [\n  \"x#1\", # one\n  \"y\",\n] # done\n").unwrap();
    assert_eq!(m.exposes, vec!["x#1", "y"]);
    // `link = ["m#x"]` is a library-name error now, with the section named (not an unterminated list)
    let e = manifest_err("package = \"a\"\n[foreign.Libm]\nlink = [\"m#x\"]\nheader = \"math.h\"\n");
    assert!(e.contains("`link` of `[foreign.Libm]` must be a library name"), "{e}");
}

#[test]
fn parse_manifest_names_the_key_of_an_unterminated_list() {
    assert_eq!(manifest_err("package = \"a\"\ndepends = [\"x\"\n"), "line 2: unterminated list: no `]` closes the value of `depends`");
    let e = manifest_err("package = \"a\"\n[foreign.Libm]\nlink = [\"m\"\nheader = \"math.h\"\n");
    assert_eq!(e, "line 3: unterminated list: no `]` closes the value of `foreign.Libm.link`");
    // a `]` inside a comment does not close the list
    let e = manifest_err("package = \"a\"\nexposes = [\"x\", # ]\n");
    assert!(e.starts_with("line 2: unterminated list") && e.contains("`exposes`"), "{e}");
}

#[test]
fn parse_limits_refuses_a_key_written_twice_and_keeps_a_quoted_hash() {
    assert_eq!(pkg::parse_limits("max_exposed = 3\nmax_fn_fan_out = 4\nmax_exposed = 5\n").unwrap_err(), "line 3: `max_exposed` appears twice");
    assert_eq!(pkg::parse_limits("[limits]\nmax_exposed = 3\n# c\nmax_exposed = 4\n").unwrap_err(), "line 4: `limits.max_exposed` appears twice");
    let l = pkg::parse_limits("max_exposed = 3 # three\nmax_pkg_items = 7#seven\n").unwrap();
    assert_eq!((l.max_exposed, l.max_pkg_items), (3, 7));
    // a `#` in a quoted value is part of the value: here it reaches the value check instead of cutting the line
    let e = pkg::parse_limits("max_exposed = \"a#b\"\n").unwrap_err();
    assert!(e.contains("max_exposed"), "{e}");
    assert_eq!(pkg::parse_limits("max_exposed = [\"a\"\n").unwrap_err(), "line 1: unterminated list: no `]` closes the value of `max_exposed`");
}

/// C3 (lane 568): the stricter reader changes the verdict of no manifest or lint file in the repository: none of the files
/// below answers `appears twice`. The walk skips `.git`, `scratch` and every directory named `target`.
#[test]
fn every_tracked_manifest_parses_as_before() {
    fn walk(dir: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
            let e = e.unwrap();
            let path = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if e.file_type().unwrap().is_dir() {
                if name != ".git" && name != "scratch" && name != "target" {
                    walk(&path, files);
                }
            } else if name == "caiman.toml" || name == "caiman-lint.toml" {
                files.push(path);
            }
        }
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("the repository root");
    let mut files = Vec::new();
    walk(root, &mut files);
    for f in &files {
        let body = std::fs::read_to_string(f).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
        let answer = if f.file_name().unwrap() == "caiman-lint.toml" { pkg::parse_limits(&body).err() } else { pkg::parse_manifest(&body).err() };
        if let Some(e) = answer {
            assert!(!e.contains("appears twice"), "{}: {e}", f.display());
        }
    }
    println!("manifest files read: {}", files.len());
    assert!(files.len() >= 58, "only {} manifest files found", files.len());
}

// ----- mutation check: each near-miss of an accepted world is rejected with the rule's code -----

#[test]
fn mutants_are_killed() {
    // (code, lib manifest, app manifest, app text)
    let cases: &[(&str, &str, &str, &str)] = &[
        ("E1501", LIB_M, APP_M, "pub fn go(): Int { secret(1) }\n"),
        ("E1501", "package = \"lib\"\nlayer = 1\nexposes = [\"Cfg\"]\n", APP_M, APP_OK),
        ("E1502", LIB_M, "package = \"app\"\nlayer = 2\nexposes = [\"go\"]\n", APP_OK),
        ("E1502", LIB_M, "package = \"app\"\nlayer = 2\ndepends = []\nexposes = [\"go\"]\n", APP_OK),
        ("E1503", LIB_M, "package = \"app\"\nlayer = 2\ndepends = [\"lib\"]\nexposes = [\"go\"]\n", APP_OK), // base: no cycle; see below
        ("E1504", "package = \"lib\"\nlayer = 2\nexposes = [\"helper\"]\n", APP_M, APP_OK),
        ("E1504", "package = \"lib\"\nlayer = 9\nexposes = [\"helper\"]\n", APP_M, APP_OK),
        ("E1505", LIB_M, "package = \"app\"\nlayer = 2\ndepends = [\"lib\"]\nexposes = [\"go\"]\n", "pub fn go(c: Cfg): Int { c.n }\n"),
        ("E1505", LIB_M, "package = \"app\"\nlayer = 2\ndepends = [\"lib\"]\nexposes = [\"go\"]\n", "pub fn go(): Option[Cfg] { None }\n"),
    ];
    for (i, (code, lib_m, app_m, app)) in cases.iter().enumerate() {
        if *code == "E1503" {
            // the cycle mutant: the lib depends back on the app
            let lib_m = "package = \"lib\"\nlayer = 1\ndepends = [\"app\"]\nexposes = [\"helper\", \"Cfg\"]\n";
            let e = run(&[(lib_m, "lib", LIB), (app_m, "app", app)]).errors;
            assert!(e.iter().any(|m| m.starts_with("error[E1503]:")), "mutant {}: {:?}", i, e);
            continue;
        }
        let e = run(&[(lib_m, "lib", LIB), (app_m, "app", app)]).errors;
        let want = format!("error[{}]:", code);
        assert!(e.iter().any(|m| m.starts_with(&want)), "mutant {} ({}) survived: {:?}", i, code, e);
    }
}

// ----- lints (warnings) -----

fn many_fns(n: usize) -> String {
    (0..n).map(|i| format!("pub fn f{}(): Int {{ {} }}\n", i, i)).collect()
}

fn warns(a: &Analysis, code: &str) -> bool {
    a.warnings.iter().any(|w| w.starts_with(&format!("warning[{}]:", code)))
}

#[test]
fn lint_exposed_count_over_limit_warns_and_under_does_not() {
    let m = "package = \"big\"\nexposes = [\"*\"]\n";
    let w = world(&[(m, "big", &many_fns(12))]);
    let lim = |n| Limits { max_exposed: n, ..Limits::default() };
    assert!(warns(&pkg::analyze(&w, &lim(11)), "W1501"));
    assert!(!warns(&pkg::analyze(&w, &lim(12)), "W1501"));
    assert!(pkg::analyze(&w, &lim(11)).errors.is_empty(), "a lint is never an error");
}

#[test]
fn lint_function_fan_out() {
    let mut text = many_fns(6);
    text.push_str("fn hub(): Int { f0() + f1() + f2() + f3() + f4() + f5() }\n");
    let w = world(&[("package = \"p\"\n", "p", &text)]);
    let lim = |n| Limits { max_fn_fan_out: n, ..Limits::default() };
    assert!(warns(&pkg::analyze(&w, &lim(5)), "W1502"));
    assert!(!warns(&pkg::analyze(&w, &lim(6)), "W1502"));
}

#[test]
fn lint_package_fan_in_and_fan_out() {
    let core = "package = \"core\"\n";
    let u = |n: &str| format!("package = \"{}\"\ndepends = [\"core\"]\n", n);
    let (u1, u2, u3) = (u("u1"), u("u2"), u("u3"));
    let w = world(&[(core, "core", "fn c() {}\n"), (&u1, "u1", "fn a() {}\n"), (&u2, "u2", "fn b() {}\n"), (&u3, "u3", "fn d() {}\n")]);
    let lim = |i, o| Limits { max_pkg_fan_in: i, max_pkg_fan_out: o, ..Limits::default() };
    assert!(warns(&pkg::analyze(&w, &lim(2, 9)), "W1503"));
    assert!(!warns(&pkg::analyze(&w, &lim(3, 9)), "W1503"));
    let hub = "package = \"hub\"\ndepends = [\"u1\", \"u2\", \"u3\"]\n";
    let mut w2 = w.clone();
    w2.manifests.push(pkg::parse_manifest(hub).unwrap());
    w2.files.push(SrcFile { path: "hub.cm".into(), pkg: "hub".into(), text: "fn h() {}\n".into(), dir: None, ..Default::default() });
    assert!(warns(&pkg::analyze(&w2, &lim(9, 2)), "W1504"));
    assert!(!warns(&pkg::analyze(&w2, &lim(9, 3)), "W1504"));
}

#[test]
fn lint_package_size() {
    let w = world(&[("package = \"p\"\n", "p", &many_fns(10))]);
    assert!(warns(&pkg::analyze(&w, &Limits { max_pkg_items: 9, ..Limits::default() }), "W1505"));
    assert!(!warns(&pkg::analyze(&w, &Limits { max_pkg_items: 10, ..Limits::default() }), "W1505"));
}

#[test]
fn lint_limits_come_from_the_project_file() {
    let l = pkg::parse_limits("max_exposed = 3\n# c\nmax_fn_fan_out = 4\nmax_pkg_fan_in = 5\nmax_pkg_fan_out = 6\nmax_pkg_items = 7\n").unwrap();
    assert_eq!(l, Limits { max_exposed: 3, max_fn_fan_out: 4, max_pkg_fan_in: 5, max_pkg_fan_out: 6, max_pkg_items: 7, ..Limits::default() });
    assert!(pkg::parse_limits("max_nothing = 1\n").is_err());
    assert!(pkg::parse_limits("max_exposed = \"x\"\n").is_err());
}

// ----- real packages: std and the broker (read from disk) -----

fn repo(rel: &str) -> String {
    format!("{}/../{}", env!("CARGO_MANIFEST_DIR"), rel)
}

#[test]
fn broker_and_std_are_declared_packages_that_pass() {
    for entry in ["broker/broker_std.cm", "broker/broker.cm"] {
        let (w, lim) = pkg::load(&repo(entry)).expect("load");
        let a = pkg::analyze(&w, &lim);
        // Lane 340 (D6): std states its own budget in std/caiman.toml, so no warning is expected for it any more.
        assert!(a.errors.is_empty() && a.warnings.is_empty(), "{}: {:?} {:?}", entry, a.errors, a.warnings);
        assert!(a.pkgs["broker"].declared);
    }
    let (w, lim) = pkg::load(&repo("broker/broker_std.cm")).unwrap();
    let a = pkg::analyze(&w, &lim);
    assert!(a.pkgs["std"].declared && a.pkgs["broker"].depends == vec!["std".to_string()]);
}

#[test]
fn emit_contexts_text_and_dot_on_the_broker() {
    let (w, lim) = pkg::load(&repo("broker/broker_std.cm")).unwrap();
    let a = pkg::analyze(&w, &lim);
    let t = pkg::emit_text(&a);
    assert!(t.contains("package broker:") && t.contains("package std:") && t.contains("uses broker -> std:"), "{}", t);
    let d = pkg::emit_dot(&a);
    assert!(d.starts_with("digraph contexts {") && d.contains("\"broker\" -> \"std\""), "{}", d);
}

#[test]
fn emit_contexts_json_matches_the_text_form() {
    let (w, lim) = pkg::load(&repo("broker/broker_std.cm")).unwrap();
    let a = pkg::analyze(&w, &lim);
    let j = pkg::emit_json(&a);
    assert!(j.contains("\"schema\": \"caiman-contexts/1\""), "{}", j);
    assert!(j.contains("\"name\": \"broker\"") && j.contains("\"name\": \"std\""), "{}", j);
    assert!(j.contains("\"from\": \"broker\", \"to\": \"std\", \"declared\": true"), "{}", j);
    assert_eq!(j, pkg::emit_json(&a), "deterministic");
    assert!(!j.contains("/home/"), "files are relative: {}", j);
}

// ----- Lane 132 (B-227): a name bound by a local of the function is not a reference to an item of that name -----

const HID_M: &str = "package = \"lib\"\nlayer = 1\nexposes = [\"helper\"]\n";
const HID_LIB: &str = "pub fn helper(x: Int): Int { x }\nstruct Hidden { n: Int }\n";

#[test]
fn ref_1_ok_a_let_named_like_a_foreign_type_is_not_a_use() {
    accepts(&[(HID_M, "lib", HID_LIB), (APP_M, "app", "pub fn go(): Int { let Hidden = 3; Hidden + helper(1) }\n")]);
}

#[test]
fn ref_1_ok_a_var_named_like_a_foreign_type() {
    accepts(&[(HID_M, "lib", HID_LIB), (APP_M, "app", "pub fn go(): Int { var Hidden = 3; Hidden = Hidden + 1; Hidden }\n")]);
}

#[test]
fn ref_1_ok_a_parameter_named_like_a_foreign_type() {
    accepts(&[(HID_M, "lib", HID_LIB), (APP_M, "app", "pub fn go(Hidden: Int): Int { Hidden + helper(1) }\n")]);
}

#[test]
fn ref_1_ok_a_match_binder_named_like_a_foreign_type() {
    accepts(&[(HID_M, "lib", HID_LIB), (APP_M, "app", "pub fn go(n: Int): Int { match n { Hidden => Hidden + 1 } }\n")]);
}

#[test]
fn ref_1_fail_a_type_use_stays_a_use_next_to_a_local_of_the_same_name() {
    rejects(&[(HID_M, "lib", HID_LIB), (APP_M, "app", "pub fn go(): Int { let Hidden = 3; let h = Hidden{n: 1}; Hidden + h.n }\n")], "E1501");
}

#[test]
fn ref_1_fail_a_local_of_one_function_does_not_hide_a_use_in_another() {
    let app = "fn a(): Int { let Hidden = 3; Hidden }\npub fn go(): Int { let h = Hidden{n: 1}; h.n + a() }\n";
    rejects(&[(HID_M, "lib", HID_LIB), (APP_M, "app", app)], "E1501");
}

#[test]
fn ref_1_fail_a_call_is_a_use_even_when_a_local_has_the_name() {
    rejects(&[(LIB_M, "lib", LIB), (APP_M, "app", "pub fn go(): Int { let secret = 1; secret(secret) }\n")], "E1501");
}

/// Lane 068, finding S1-2: a name that reaches outside the tree is refused (it used to read any file of the user and quote a
/// token of it in the parse error). An import names identifiers only, so an absolute path or a `..` is a malformed import.
#[test]
fn import_of_an_absolute_or_parent_path_is_refused() {
    let dir = std::env::temp_dir().join(format!("caiman_inc_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (i, name) in ["/etc/hostname", "../../../../etc/hostname", "a/../../b"].iter().enumerate() {
        let f = dir.join(format!("t{}.cm", i));
        std::fs::write(&f, format!("import {};\npub fn main() {{}}\n", name)).unwrap();
        let err = pkg::load(f.to_str().unwrap()).err().expect("refused");
        assert!(err.contains("malformed import"), "{}", err);
    }
    let sib = dir.join("lib.cm");
    std::fs::write(&sib, "pub fn helper(x: Int): Int { x }\n").unwrap();
    let ok = dir.join("ok.cm");
    std::fs::write(&ok, "import lib;\npub fn main() {}\n").unwrap();
    assert!(pkg::load(ok.to_str().unwrap()).is_ok());
    std::fs::remove_dir_all(&dir).ok();
}

// ----- lane 180 (B-657, R-TRT-10): a sealed trait is implemented only in its own package -----

const SHP_M: &str = "package = \"shapes\"\nlayer = 1\nexposes = [\"*\"]\n";
const SHP: &str = "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nstruct Circle { r: Int }\nimpl Shape for Circle {\n    fn area(borrow self): Int { self.r }\n}\npub fn mk(): dyn Shape { Circle{r: 3} }\n";
const SHP_APP_M: &str = "package = \"app\"\nlayer = 2\ndepends = [\"shapes\"]\nexposes = [\"main\"]\n";

#[test]
fn trt_10_ok_sealed_impl_in_its_own_package() {
    accepts(&[(SHP_M, "shapes", SHP), (SHP_APP_M, "app", "pub fn main() { print(1); }\n")]);
}

#[test]
fn trt_10_fail_sealed_impl_in_another_package_is_e0608_naming_both() {
    let app = "struct Sq { s: Int }\nimpl Shape for Sq {\n    fn area(borrow self): Int { self.s }\n}\npub fn main() { print(1); }\n";
    let e = rejects(&[(SHP_M, "shapes", SHP), (SHP_APP_M, "app", app)], "E0608");
    assert!(e.iter().any(|m| m.contains("`app`") && m.contains("`shapes`")), "{:?}", e);
}

#[test]
fn trt_10_ok_foreign_sealed_dyn_with_calls_and_a_match_ending_in_wild() {
    let app = "fn kind(d: dyn Shape): Int {\n    match d {\n        Circle(c) => c.r,\n        _ => 0,\n    }\n}\npub fn main() {\n    let d = mk();\n    print(d.area());\n    print(kind(d));\n}\n";
    accepts(&[(SHP_M, "shapes", SHP), (SHP_APP_M, "app", app)]);
}

#[test]
fn trt_10_fail_foreign_sealed_dyn_match_without_wild_is_e1407() {
    let app = "fn kind(d: dyn Shape): Int {\n    match d {\n        Circle(c) => c.r,\n    }\n}\npub fn main() { print(kind(mk())); }\n";
    rejects(&[(SHP_M, "shapes", SHP), (SHP_APP_M, "app", app)], "E1407");
}

// ----- lane 180 review (2026-10-21): token-scan impls, owner by manifest directory, foreign types, E1407 arm forms -----

/// Writes `files` (relative name, text) under `dir`.
fn write_tree(dir: &std::path::Path, files: &[(&str, &str)]) {
    for (rel, text) in files {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
    }
}

// Lane 158: a module cannot split an item, so the split.cm case (an impl opened in one file and closed in another) no longer exists.

#[test]
fn trt_10_fail_second_directory_claiming_the_trait_package_name_is_e0608() {
    // Two directories both say `package = "shapes"`; the impl in the second one is not the trait's owner. Lane 390 (D2): the
    // loader refuses two loaded manifests of one name (E1502), so the second directory is named `shapes_b` on disk and renamed in
    // the loaded world; the E0608 check by directory is the defence behind the loader's.
    let dir = std::env::temp_dir().join(format!("caiman_r180_dir_{}", std::process::id()));
    let app = "import shapes.lib;\nstruct Sq { s: Int }\nimpl Shape for Sq {\n    fn area(borrow self): Int { self.s }\n}\npub fn main() { print(total(Sq{s: 4})); }\n";
    write_tree(&dir, &[
        ("shapes/caiman.toml", SHP_M),
        ("shapes/lib.cm", "sealed trait Shape {\n    fn area(borrow self): Int;\n}\npub fn total(d: dyn Shape): Int { d.area() }\n"),
        ("app/caiman.toml", &SHP_M.replace("shapes", "shapes_b")),
        ("app/main.cm", app),
    ]);
    let (mut w, lim) = pkg::load(dir.join("app/main.cm").to_str().unwrap()).expect("load");
    std::fs::remove_dir_all(&dir).ok();
    w.manifests.iter_mut().filter(|m| m.name == "shapes_b").for_each(|m| m.name = "shapes".into());
    w.files.iter_mut().filter(|f| f.pkg == "shapes_b").for_each(|f| f.pkg = "shapes".into());
    let e = pkg::analyze(&w, &lim).errors;
    let m = e.iter().find(|m| m.starts_with("error[E0608]:")).unwrap_or_else(|| panic!("{:?}", e));
    assert!(m.contains("package `shapes` at directory") && m.matches("at directory").count() == 2, "{}", m);
}

#[test]
fn b1370_trt_10_fail_second_directory_claiming_trait_package_is_e1407_in_typed_checks() {
    // Defence-in-depth counterpart for `typed_checks` (lane 447 / B-1370): when a second directory claims the trait's
    // package name (bypassing the loader's E1502 check via an in-memory rename), `typed_checks` still rejects a
    // non-wildcard `match` on `dyn Shape` with E1407 because its `Owner` (package, dir) differs.
    let dir = std::env::temp_dir().join(format!("caiman_b1370_dir_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let lib = "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nstruct Circle { r: Int }\nimpl Shape for Circle {\n    fn area(borrow self): Int { self.r }\n}\npub fn mk(): dyn Shape { let d: dyn Shape = Circle{r: 3}; d }\n";
    let app = "import shapes.lib;\nfn kind(d: dyn Shape): Int {\n    match d {\n        Circle(c) => c.r,\n    }\n}\npub fn main() { print(kind(mk())); }\n";
    write_tree(&dir, &[
        ("shapes/caiman.toml", SHP_M),
        ("shapes/lib.cm", lib),
        ("app/caiman.toml", "package = \"shapes_b\"\nlayer = 1\nexposes = [\"*\"]\n"),
        ("app/main.cm", app),
    ]);
    let (mut w, lim) = pkg::load(dir.join("app/main.cm").to_str().unwrap()).expect("load");
    std::fs::remove_dir_all(&dir).ok();
    w.manifests.iter_mut().filter(|m| m.name == "shapes_b").for_each(|m| m.name = "shapes".into());
    w.files.iter_mut().filter(|f| f.pkg == "shapes_b").for_each(|f| f.pkg = "shapes".into());
    let res = crate::loader::resolve_world(&w);
    let a = pkg::analyze_resolved(&w, &res, &lim);
    let tr_name = res.progs.iter().flatten().flat_map(|p| p.traits.iter()).find(|t| t.sealed).expect("sealed Shape trait").name.clone();
    let app_match_line = w.files[0].base + 3;
    let shapes_match_line = w.files[1].base + 1;
    // Different manifest directory (`app` vs `shapes`) claiming `shapes` -> E1407 from `typed_checks`.
    let facts = crate::types::PkgFacts { dyn_matches: vec![(app_match_line, tr_name.clone(), false)], ..Default::default() };
    let errs = pkg::typed_checks(&a.typed, &facts);
    assert!(errs.iter().any(|m| m.starts_with("error[E1407]:") && m.contains("R-TRT-10")), "{:?}", errs);
    // Same package and same directory (`shapes` matching its own sealed trait) -> allowed.
    let same_facts = crate::types::PkgFacts { dyn_matches: vec![(shapes_match_line, tr_name, false)], ..Default::default() };
    assert!(pkg::typed_checks(&a.typed, &same_facts).is_empty());
}

#[test]
fn trt_10_ok_enum_of_this_program_with_arms_named_like_a_foreign_implementor() {
    let app = "enum Kind { Circle(Int), Square(Int) }\nfn val(k: Kind): Int {\n    match k {\n        Circle(r) => r,\n        Square(s) => s,\n    }\n}\npub fn main() { let d = mk(); print(val(Kind::Circle(2)) + d.area()); }\n";
    accepts(&[(SHP_M, "shapes", SHP), (SHP_APP_M, "app", app)]);
}

#[test]
fn trt_10_fail_arm_qualified_with_the_trait_name_is_e1407() {
    let app = "fn kind(d: dyn Shape): Int {\n    match d {\n        Shape::Circle(c) => c.r,\n    }\n}\npub fn main() { print(kind(mk())); }\n";
    rejects(&[(SHP_M, "shapes", SHP), (SHP_APP_M, "app", app)], "E1407");
}

#[test]
fn trt_10_fail_match_inside_a_test_block_without_wild_is_e1407() {
    let app = "fn kind(d: dyn Shape): Int { d.area() }\ntest \"t\" {\n    let d = mk();\n    let r = match d {\n        Circle(c) => c.r,\n    };\n    check r == 3;\n}\npub fn main() { print(kind(mk())); }\n";
    rejects(&[(SHP_M, "shapes", SHP), (SHP_APP_M, "app", app)], "E1407");
}

#[test]
fn trt_10_fail_sealed_trait_implemented_for_a_type_of_another_package_is_e0608() {
    let lib_m = "package = \"lib\"\nlayer = 1\nexposes = [\"*\"]\n";
    let shp_m = "package = \"shapes\"\nlayer = 2\ndepends = [\"lib\"]\nexposes = [\"*\"]\n";
    let shp = "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nimpl Shape for Foo {\n    fn area(borrow self): Int { self.k }\n}\npub fn mk(): dyn Shape { Foo{k: 3} }\n";
    let e = rejects(&[(lib_m, "lib", "struct Foo { k: Int }\n"), (shp_m, "shapes", shp)], "E0608");
    let want = "the implementing type 'Foo' belongs to package 'lib'; a sealed trait's implementors must be types of its own package 'shapes' (R-TRT-10)";
    assert!(e.iter().any(|m| m.contains(want)), "{:?}", e);
}

// ----- lane 239 (F4): the orphan rule (R-TRT-2, E0602) -----

const TRT_M: &str = "package = \"traits\"\nlayer = 1\nexposes = [\"*\"]\n";
const TRT: &str = "trait Describe {\n    fn describe(borrow self): Int;\n}\n";
const COIN_M: &str = "package = \"coins\"\nlayer = 1\nexposes = [\"*\"]\n";
const COIN: &str = "struct Coin { v: Int }\n";

/// `accepts` for `pkgs` plus a file of the default package `main`, which has no manifest and imports every other file.
fn accepts_with_main(pkgs: &[(&str, &str, &str)], main: &str) {
    let mut w = world(pkgs);
    let imports = (0..w.files.len())
        .map(|j| {
            let stem = w.files[j].path.trim_end_matches(".cm").to_string();
            pkg::Import { qual: stem.clone(), path: stem, file: j, line: 0 }
        })
        .collect();
    w.files.push(SrcFile { path: "main.cm".into(), pkg: pkg::DEFAULT_PKG.into(), text: main.into(), imports, ..Default::default() });
    let a = pkg::analyze(&w, &Limits::default());
    assert!(a.errors.is_empty(), "package check rejected: {:?}", a.errors);
}

#[test]
fn trt_2_ok_impl_in_the_package_of_the_type() {
    let coin_m = "package = \"coins\"\nlayer = 2\ndepends = [\"traits\"]\nexposes = [\"*\"]\n";
    let coin = "struct Coin { v: Int }\nimpl Describe for Coin {\n    fn describe(borrow self): Int { self.v }\n}\n";
    accepts(&[(TRT_M, "traits", TRT), (coin_m, "coins", coin)]);
}

#[test]
fn trt_2_ok_impl_in_the_package_of_the_trait() {
    // for a type of another package, and for a builtin type as std does (`impl Eq for Int`)
    let trt_m = "package = \"traits\"\nlayer = 2\ndepends = [\"coins\"]\nexposes = [\"*\"]\n";
    let trt = format!("{}impl Describe for Coin {{\n    fn describe(borrow self): Int {{ self.v }}\n}}\nimpl Describe for Int {{\n    fn describe(borrow self): Int {{ self }}\n}}\n", TRT);
    accepts(&[(COIN_M, "coins", COIN), (trt_m, "traits", &trt)]);
}

#[test]
fn trt_2_ok_default_package_is_not_checked() {
    let main = "impl Describe for Coin {\n    fn describe(borrow self): Int { self.v }\n}\nimpl Describe for Int {\n    fn describe(borrow self): Int { self }\n}\n";
    accepts_with_main(&[(TRT_M, "traits", TRT), (COIN_M, "coins", COIN)], main);
}

#[test]
fn trt_2_fail_impl_of_a_foreign_trait_for_a_foreign_type() {
    let app_m = "package = \"app\"\nlayer = 2\ndepends = [\"traits\", \"coins\"]\nexposes = [\"main\"]\n";
    let app = "impl Describe for Coin {\n    fn describe(borrow self): Int { self.v }\n}\npub fn main() { print(1); }\n";
    let e = rejects(&[(TRT_M, "traits", TRT), (COIN_M, "coins", COIN), (app_m, "app", app)], "E0602");
    let want = "`impl Describe for Coin` in package `app` is an orphan: the trait belongs to package `traits` and the type to package `coins`";
    assert!(e.iter().any(|m| m.contains(want)), "{:?}", e);
}

#[test]
fn trt_2_fail_impl_of_a_foreign_trait_for_a_builtin_type() {
    let app_m = "package = \"app\"\nlayer = 2\ndepends = [\"traits\"]\nexposes = [\"main\"]\n";
    let app = "impl Describe for Int {\n    fn describe(borrow self): Int { self }\n}\npub fn main() { print(1); }\n";
    let e = rejects(&[(TRT_M, "traits", TRT), (app_m, "app", app)], "E0602");
    assert!(e.iter().any(|m| m.contains("in package `app` is an orphan: the trait belongs to package `traits` and the type to a builtin type")), "{:?}", e);
}

#[test]
fn trt_2_fail_error_impl_for_an_enum_of_another_package() {
    // `impl Error for X` is an impl of the builtin `Error`, so X must be a type of the impl's own package
    let net = "enum Phase { Open, Closed }\n";
    let app = "impl Error for Phase { code: \"E_P\", retryable: false, personal: false }\npub fn main() { print(1); }\n";
    let e = rejects(&[(NET_M, "net", net), (NET_APP_M, "app", app)], "E0602");
    assert!(e.iter().any(|m| m.contains("`impl Error for Phase` in package `app` is an orphan: the trait `Error` is builtin and the type belongs to package `net`")), "{:?}", e);
}

#[test]
fn trt_2_fail_error_impl_for_a_builtin_type() {
    let app_m = "package = \"app\"\nlayer = 2\nexposes = [\"main\"]\n";
    let app = "impl Error for Int { code: \"E_I\", retryable: false, personal: false }\npub fn main() { print(1); }\n";
    let e = rejects(&[(app_m, "app", app)], "E0602");
    assert!(e.iter().any(|m| m.contains("`impl Error for Int` in package `app` is an orphan: the trait `Error` is builtin and the type belongs to a builtin type")), "{:?}", e);
}

// ----- lane 239 (F4): a `match` over an error enum of another package needs a `_` (R-RES-6, E0506) -----

const NET_M: &str = "package = \"net\"\nlayer = 1\nexposes = [\"*\"]\n";
const NET: &str = "enum NetErr { Timeout, Auth }\nimpl Error for NetErr { code: \"E_NET\", retryable: true, personal: false }\n";
const NET_APP_M: &str = "package = \"app\"\nlayer = 2\ndepends = [\"net\"]\nexposes = [\"main\"]\n";
const REACT_ALL: &str = "fn react(e: NetErr): Int {\n    match e {\n        NetErr::Timeout => 1,\n        NetErr::Auth => 2,\n    }\n}\n";

#[test]
fn res_6_fail_foreign_error_enum_matched_without_wildcard() {
    // every variant is listed, so E1407 has nothing to report; the owner may still add one
    let app = format!("{}pub fn main() {{ print(1); }}\n", REACT_ALL);
    let e = rejects(&[(NET_M, "net", NET), (NET_APP_M, "app", &app)], "E0506");
    assert!(e.iter().any(|m| m.contains("on the error enum `NetErr` of package `net`: end it with `_`")), "{:?}", e);
}

#[test]
fn res_6_fail_unqualified_arms_in_a_match_nested_in_an_arm() {
    // the calculus example (`match e { Timeout => .., Auth => .. }`) inside the `Err` arm of a Result: the walk sees the inner match
    let app = "fn react(r: Result[NetErr, Int]): Int {\n    match r {\n        Ok(n) => n,\n        Err(e) => match e {\n            Timeout => 1,\n            Auth => 2,\n        },\n    }\n}\npub fn main() { print(1); }\n";
    let e = rejects(&[(NET_M, "net", NET), (NET_APP_M, "app", app)], "E0506");
    assert_eq!(e.iter().filter(|m| m.starts_with("error[E0506]:")).count(), 1, "{:?}", e);
}

#[test]
fn res_6_ok_foreign_error_enum_matched_with_wildcard() {
    let app = "fn react(e: NetErr): Int {\n    match e {\n        NetErr::Timeout => 1,\n        _ => 0,\n    }\n}\npub fn main() { print(1); }\n";
    accepts(&[(NET_M, "net", NET), (NET_APP_M, "app", app)]);
}

#[test]
fn res_6_ok_own_error_enum_matched_without_wildcard() {
    accepts(&[(NET_M, "net", &format!("{}{}", NET, REACT_ALL))]);
}

#[test]
fn res_6_ok_foreign_enum_that_is_not_an_error_enum() {
    let net = "enum Phase { Open, Closed }\n";
    let app = "fn react(p: Phase): Int {\n    match p {\n        Phase::Open => 1,\n        Phase::Closed => 2,\n    }\n}\npub fn main() { print(1); }\n";
    accepts(&[(NET_M, "net", net), (NET_APP_M, "app", app)]);
}

#[test]
fn res_6_ok_unqualified_arms_that_two_enums_share_are_not_guessed() {
    // an own enum has the same variant names as the foreign error enum: the arms do not tell which one is matched
    let app = "enum Kind { Timeout, Auth }\nfn react(k: Kind): Int {\n    match k {\n        Timeout => 1,\n        Auth => 2,\n    }\n}\npub fn main() { print(1); }\n";
    accepts(&[(NET_M, "net", NET), (NET_APP_M, "app", app)]);
}

#[test]
fn res_6_ok_default_package_is_not_checked() {
    let main = format!("{}pub fn main() {{ print(react(NetErr::Auth)); }}\n", REACT_ALL);
    accepts_with_main(&[(NET_M, "net", NET)], &main);
}

#[test]
fn res_6_ok_local_sealed_dyn_arms_that_share_names_with_a_foreign_error_enum() {
    // the arms are the structs of this package (type arms of a `dyn` match), not the variants of the error enum of `net`
    let app = "sealed trait Ev {\n    fn n(borrow self): Int;\n}\nstruct Timeout { s: Int }\nstruct Auth { u: Int }\nimpl Ev for Timeout {\n    fn n(borrow self): Int { self.s }\n}\nimpl Ev for Auth {\n    fn n(borrow self): Int { self.u }\n}\nfn kind(d: dyn Ev): Int {\n    match d {\n        Timeout(t) => t.s,\n        Auth(a) => a.u,\n    }\n}\npub fn main() { let d: dyn Ev = Timeout{s: 4}; print(kind(d)); }\n";
    accepts(&[(NET_M, "net", NET), (NET_APP_M, "app", app)]);
}

// ----- lane 221: [foreign.X] sections and the trust rule (DECISIONS 116.183 D4, D7) -----

const ZIP_FOREIGN_M: &str = "package = \"zip\"\nlayer = 2\n[foreign.Zlib]\nlink = \"z\"\nheader = \"zlib.h\"\n";
const ZLIB_DECL: &str = "@foreign(lib: Zlib, reason: \"r\")\nfn crc32_z(crc: UInt64, buf: borrow Bytes): UInt64 with Foreign[Zlib];\n";

#[test]
fn ctx_2_ok_foreign_library_declared_in_own_manifest() {
    accepts(&[(ZIP_FOREIGN_M, "zip", ZLIB_DECL)]);
}

#[test]
fn ctx_2_fail_foreign_library_not_in_manifest() {
    let text = "@foreign(lib: Libm, reason: \"r\")\nfn cos_z(x: Float): Float with Foreign[Libm];\n";
    let e = rejects(&[(ZIP_FOREIGN_M, "zip", text)], "E1502");
    assert!(e.iter().any(|m| m.contains("Libm")), "{:?}", e);
}

#[test]
fn ctx_2_fail_foreign_library_declared_by_another_package() {
    let app_m = "package = \"app\"\nlayer = 2\n";
    let e = rejects(&[(ZIP_FOREIGN_M, "zip", "pub fn z(): Int { 1 }\n"), (app_m, "app", ZLIB_DECL)], "E1502");
    assert!(e.iter().any(|m| m.contains("package `app` uses the foreign library `Zlib`")), "{:?}", e);
}

#[test]
fn ctx_2_fail_foreign_in_default_package() {
    let w = World {
        manifests: Vec::new(),
        files: vec![SrcFile { path: "main.cm".into(), pkg: pkg::DEFAULT_PKG.into(), text: ZLIB_DECL.into(), dir: None, ..Default::default() }],
    };
    let a = pkg::analyze(&w, &Limits::default());
    assert!(a.errors.iter().any(|m| m.starts_with("error[E1502]:") && m.contains("default package")), "{:?}", a.errors);
}

#[test]
fn b1000_with_foreign_effect_requires_declared_foreign_section_in_own_or_dep_manifest() {
    let shim_m = "package = \"shim\"\nlayer = 1\nexposes = [\"*\"]\n[foreign.Shim]\nheader = \"stdlib.h\"\n";
    let shim_src = "@foreign(lib: Shim, reason: \"r\")\npub fn f(): Int with Foreign[Shim];\n";

    // Missing section on plain fn -> E1502.
    let e = rejects(&[(shim_m, "shim", "fn bad(): Int with Foreign[Nope] { 1 }\n")], "E1502");
    assert!(e.iter().any(|m| m.contains("Foreign[Nope]")), "{:?}", e);

    // Wrong case on plain fn (`shim` vs `[foreign.Shim]`) -> E1502.
    let e = rejects(&[(shim_m, "shim", "fn bad(): Int with Foreign[shim] { 1 }\n")], "E1502");
    assert!(e.iter().any(|m| m.contains("Foreign[shim]")), "{:?}", e);

    // Missing section on trait method -> E1502.
    let e = rejects(&[(shim_m, "shim", "trait Tr { fn go(borrow self): Int with Foreign[Nope]; }\n")], "E1502");
    assert!(e.iter().any(|m| m.contains("Foreign[Nope]")), "{:?}", e);

    // Wrong case on trait method -> E1502.
    let e = rejects(&[(shim_m, "shim", "trait Tr { fn go(borrow self): Int with Foreign[shim]; }\n")], "E1502");
    assert!(e.iter().any(|m| m.contains("Foreign[shim]")), "{:?}", e);

    // Valid `[foreign.Shim]` in own package (plain fn + trait method) -> accepted.
    accepts(&[(shim_m, "shim", "trait Tr { fn go(borrow self): Int with Foreign[Shim]; }\npub fn ok(): Int with Foreign[Shim] { 1 }\n")]);

    // Valid `[foreign.Shim]` inherited via `depends` -> accepted; undeclared `Foreign[Nope]` in caller -> E1502.
    let app_m = "package = \"app\"\nlayer = 2\ndepends = [\"shim\"]\nexposes = [\"main\"]\n";
    accepts(&[(shim_m, "shim", shim_src), (app_m, "app", "pub fn main() with Foreign[Shim] { print(f()); }\n")]);
    let e = rejects(&[(shim_m, "shim", shim_src), (app_m, "app", "pub fn main() with Foreign[Nope] { }\n")], "E1502");
    assert!(e.iter().any(|m| m.contains("Foreign[Nope]")), "{:?}", e);
}

#[test]
fn b1449_fn_def_pkg_scopes_w1612_per_package() {
    let mut prog = crate::parser::parse(
        "fn a(n: Int): Int { if n < 2 { n } else { a(n - 1) + a(n - 2) } }\n\
         fn b(n: Int): Int { if n < 2 { n } else { b(n - 1) + b(n - 2) } }\n\
         pub fn main() { print(a(3) + b(3)); }\n",
    )
    .expect("parse");
    prog.fns[0].pkg = "pkg_a".into();
    prog.fns[1].pkg = "pkg_b".into();
    prog.fns[2].pkg = "pkg_b".into();
    let mut pkgs = std::collections::HashSet::new();
    pkgs.insert("pkg_a".to_string());
    let w = crate::tailcall::warnings_for_pkgs(&prog, false, &pkgs);
    assert_eq!(w.len(), 2, "{:?}", w);
    assert!(w.iter().all(|m| m.starts_with("warning[W1612]: `a`")), "{:?}", w);
}

#[test]
fn foreign_section_is_read() {
    let m = pkg::parse_manifest("package = \"zip\"\n[foreign.Zlib]\nlink = \"z\"\nheader = \"zlib.h\"\nc_sources = [\"shim.c\"]\n").unwrap();
    let want = pkg::ForeignLib { name: "Zlib".into(), link: vec!["z".into()], header: "zlib.h".into(), c_sources: vec!["shim.c".into()] };
    assert_eq!(m.foreign, vec![want]);
}

#[test]
fn foreign_header_alone_is_enough() {
    let m = pkg::parse_manifest("package = \"zip\"\n[foreign.Zlib]\nheader = \"zlib.h\"\n").unwrap();
    assert_eq!(m.foreign.len(), 1);
    assert!(m.foreign[0].link.is_empty() && m.foreign[0].c_sources.is_empty(), "{:?}", m.foreign);
}

#[test]
fn foreign_section_without_header_is_rejected() {
    let e = pkg::parse_manifest("package = \"zip\"\n[foreign.Zlib]\nlink = \"z\"\n").unwrap_err();
    assert!(e.contains("[foreign.Zlib]") && e.contains("header"), "{}", e);
}

#[test]
fn foreign_empty_section_is_rejected() {
    let e = pkg::parse_manifest("package = \"zip\"\n[foreign.Zlib]\n").unwrap_err();
    assert!(e.contains("[foreign.Zlib]") && e.contains("header"), "{}", e);
}

#[test]
fn foreign_unknown_key_is_rejected() {
    let e = pkg::parse_manifest("package = \"zip\"\n[foreign.Zlib]\nheader = \"zlib.h\"\nversion = \"1\"\n").unwrap_err();
    assert!(e.contains("unknown key `version` in `[foreign.Zlib]`"), "{}", e);
}

#[test]
fn foreign_known_key_with_a_bad_value_is_rejected() {
    let e = pkg::parse_manifest("package = \"zip\"\n[foreign.Zlib]\nheader = 3\n").unwrap_err();
    assert!(e.contains("`header` of `[foreign.Zlib]` has a bad value"), "{}", e);
}

#[test]
fn foreign_header_with_bad_characters_is_rejected() {
    let e = pkg::parse_manifest("package = \"zip\"\n[foreign.Zlib]\nheader = \"<zlib.h>\"\n").unwrap_err();
    assert!(e.contains("`header` of `[foreign.Zlib]` must be a header path"), "{}", e);
}

#[test]
fn foreign_c_sources_outside_the_package_are_rejected() {
    let e = pkg::parse_manifest("package = \"zip\"\n[foreign.Zlib]\nheader = \"zlib.h\"\nc_sources = [\"../x.c\"]\n").unwrap_err();
    assert!(e.contains("`c_sources` of `[foreign.Zlib]` lists `../x.c`"), "{}", e);
}

#[test]
fn foreign_link_starting_with_dash_is_rejected() {
    let e = pkg::parse_manifest("package = \"zip\"\n[foreign.Zlib]\nheader = \"zlib.h\"\nlink = \"-lz\"\n").unwrap_err();
    assert!(e.contains("`link` of `[foreign.Zlib]` must be a library name"), "{}", e);
}

// ----- lane 391 (B-1047): `link` is a library name or a list of library names -----

/// The `link` entries of the first foreign section, in written order (the one place a test reads the field's type).
fn links(m: &pkg::Manifest) -> Vec<String> {
    m.foreign[0].link.clone()
}

fn link_manifest(link: &str) -> String {
    format!("package = \"zip\"\n[foreign.Zlib]\nheader = \"zlib.h\"\nlink = {}\n", link)
}

#[test]
fn foreign_link_string_is_one_entry() {
    let m = pkg::parse_manifest(&link_manifest("\"z\"")).unwrap();
    assert_eq!(links(&m), vec!["z".to_string()]);
}

#[test]
fn foreign_link_list_is_read_in_written_order() {
    let m = pkg::parse_manifest(&link_manifest("[\"ssl\", \"crypto\"]")).unwrap();
    assert_eq!(links(&m), vec!["ssl".to_string(), "crypto".to_string()]);
}

#[test]
fn foreign_link_list_over_three_lines_reads_the_same() {
    let m = pkg::parse_manifest(&link_manifest("[\n    \"ssl\",\n    \"crypto\",\n]")).unwrap();
    assert_eq!(links(&m), vec!["ssl".to_string(), "crypto".to_string()]);
}

#[test]
fn foreign_section_without_link_has_no_link() {
    let m = pkg::parse_manifest("package = \"zip\"\n[foreign.Zlib]\nheader = \"zlib.h\"\n").unwrap();
    assert!(links(&m).is_empty(), "{:?}", m.foreign);
}

#[test]
fn foreign_link_bad_forms_are_errors_that_name_the_section_and_the_key() {
    let cases: [(&str, &str); 7] = [
        ("[]", "`link` of `[foreign.Zlib]` is an empty list: leave the key out"),
        ("[\"a\", \"b\", \"a\"]", "`link` of `[foreign.Zlib]` lists `a` twice"),
        ("[\"-lfoo\"]", "`link` of `[foreign.Zlib]` must be a library name"),
        ("[\"a b\"]", "`link` of `[foreign.Zlib]` must be a library name"),
        ("[\"z\", \"\"]", "`link` of `[foreign.Zlib]` must be a library name"),
        ("[1]", "`link` of `[foreign.Zlib]` must be a library name or a list of library names"),
        ("3", "`link` of `[foreign.Zlib]` must be a library name or a list of library names"),
    ];
    for (value, want) in cases {
        let e = pkg::parse_manifest(&link_manifest(value)).unwrap_err();
        assert!(e.contains(want), "link = {}: wanted `{}`, got `{}`", value, want, e);
    }
}

/// The std/tls manifest as lane 335 wrote it: libcrypto in a section of its own, because one section took one link name.
const TLS_TWO_SECTIONS: &str = "package = \"tls\"\nlayer = 2\n[foreign.Tls]\nlink = \"ssl\"\nheader = \"openssl/ssl.h\"\nc_sources = [\"cm_tls.c\"]\n[foreign.TlsCore]\nlink = \"crypto\"\nheader = \"openssl/err.h\"\n";

/// B-1135: std/tls is one section now, and the cc library arguments of a program that imports it are the ones of the two-section
/// manifest, element by element and in the same order (the linker sees libcrypto after its user, libssl).
#[test]
fn std_tls_manifest_is_one_section_with_the_same_cc_arguments() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let now = pkg::parse_manifest(&std::fs::read_to_string(root.join("std/tls/caiman.toml")).unwrap()).unwrap();
    let old = pkg::parse_manifest(TLS_TWO_SECTIONS).unwrap();
    assert_eq!(now.foreign.len(), 1, "{:?}", now.foreign);
    assert_eq!(old.foreign.len(), 2, "{:?}", old.foreign);
    assert_eq!(pkg::link_args(&now.foreign), pkg::link_args(&old.foreign));
    assert_eq!(pkg::link_args(&now.foreign), vec!["cm_tls.c", "-lssl", "-lcrypto", "-lm"]);
}

#[test]
fn foreign_link_repeat_across_two_sections_is_allowed_and_not_repeated_in_the_cc_line() {
    let m = pkg::parse_manifest("package = \"zip\"\n[foreign.A]\nheader = \"a.h\"\nlink = [\"ssl\", \"crypto\"]\n[foreign.B]\nheader = \"b.h\"\nlink = \"crypto\"\n").unwrap();
    assert_eq!(pkg::link_args(&m.foreign), vec!["-lssl", "-lcrypto", "-lm"]);
}

#[test]
fn foreign_section_twice_is_rejected() {
    let e = pkg::parse_manifest("package = \"zip\"\n[foreign.Zlib]\nheader = \"zlib.h\"\n[foreign.Zlib]\nheader = \"zlib.h\"\n").unwrap_err();
    assert!(e.contains("section `[foreign.Zlib]` appears twice"), "{}", e);
}

#[test]
fn foreign_section_with_bad_name_is_rejected() {
    for bad in ["[foreign.a.b]", "[foreign.]", "[foreign]", "[foreign.1x]"] {
        let text = format!("package = \"zip\"\n{}\nheader = \"zlib.h\"\n", bad);
        let e = pkg::parse_manifest(&text).unwrap_err();
        assert!(e.contains("bad section"), "{}: {}", bad, e);
    }
}

#[test]
fn foreign_section_is_not_a_lint_key() {
    let e = pkg::parse_limits("[foreign.Zlib]\nheader = \"zlib.h\"\n").unwrap_err();
    assert!(e.contains("unknown lint key `foreign.Zlib`"), "{}", e);
}

#[test]
fn foreign_libs_resolve_c_sources_against_the_manifest_dir() {
    let mut w = World::default();
    w.manifests.push(pkg::parse_manifest("package = \"zip\"\n[foreign.Zlib]\nheader = \"zlib.h\"\nc_sources = [\"shim.c\"]\n").unwrap());
    w.manifests.push(pkg::parse_manifest("package = \"idle\"\n[foreign.Other]\nheader = \"o.h\"\n").unwrap());
    w.files.push(SrcFile { path: "zip.cm".into(), pkg: "zip".into(), text: "pub fn z(): Int { 1 }\n".into(), dir: Some("/tmp/ffi_pkg".to_string()), ..Default::default() });
    let libs = pkg::foreign_libs(&w);
    assert_eq!(libs.len(), 1, "{:?}", libs);
    assert_eq!(libs[0].c_sources, vec!["/tmp/ffi_pkg/shim.c"]);
    // an in-memory world has no directory: the entries stay as written
    w.files[0].dir = None;
    assert_eq!(pkg::foreign_libs(&w)[0].c_sources, vec!["shim.c"]);
}

// ----- one prefix on a package error (B-743) -----

/// The line a command prints for a package error that already starts with `error[` (E1501) or that the size lint made
/// (E1606) carries that prefix once, never `error: error[`; a plain message gets `error: `.
#[test]
fn package_errors_print_one_error_prefix() {
    let e1501 = rejects(&[(LIB_M, "lib", LIB), (APP_M, "app", "pub fn go(): Int { secret(1) }\n")], "E1501").join("\n");
    let e1606 = "error[E1606]: unknown rule `fn-too-long` in `// allow:` at line 1 of main.cm".to_string();
    for msg in [e1501, e1606] {
        let line = crate::loader::fatal_line(&msg);
        assert_eq!(line, msg);
        assert!(!line.contains("error: error["), "{}", line);
    }
    assert_eq!(crate::loader::fatal_line("cannot read x.cm"), "error: cannot read x.cm");
}

// ----- Lane 340 (D6): `max_exposed` under `[limits]` is the W1501 limit of one package -----

fn items_world(manifest: &str, n: usize) -> World {
    let src: String = (0..n).map(|i| format!("pub fn f{}(): Int {{ {} }}\n", i, i)).collect();
    world(&[(manifest, "big", &src)])
}

#[test]
fn max_exposed_under_limits_replaces_the_project_limit() {
    let m = "package = \"big\"\nlayer = 2\nexposes = [\"*\"]\n[limits]\nmax_exposed = 7\n";
    assert_eq!(pkg::parse_manifest(m).unwrap().max_exposed, Some(7));
    let warn = pkg::analyze(&items_world(m, 8), &Limits::default());
    assert!(warn.warnings.iter().any(|w| w == "warning[W1501]: package `big` exposes 8 items (limit 7)"), "{:?}", warn.warnings);
    let quiet = pkg::analyze(&items_world(m, 7), &Limits::default());
    assert!(!quiet.warnings.iter().any(|w| w.contains("W1501")), "{:?}", quiet.warnings);
}

#[test]
fn without_max_exposed_the_project_limit_applies() {
    let m = "package = \"big\"\nlayer = 2\nexposes = [\"*\"]\n";
    assert_eq!(pkg::parse_manifest(m).unwrap().max_exposed, None);
    let lim = Limits { max_exposed: 5, ..Limits::default() };
    let a = pkg::analyze(&items_world(m, 6), &lim);
    assert!(a.warnings.iter().any(|w| w == "warning[W1501]: package `big` exposes 6 items (limit 5)"), "{:?}", a.warnings);
}

#[test]
fn a_bad_max_exposed_is_a_manifest_error_naming_the_key() {
    for bad in ["max_exposed = 0", "max_exposed = -1", "max_exposed = \"x\"", "max_exposed = true"] {
        let m = format!("package = \"big\"\n[limits]\n{}\n", bad);
        let e = pkg::parse_manifest(&m).unwrap_err();
        assert!(e.contains("max_exposed") && e.contains("positive whole number"), "{}: {}", bad, e);
    }
    let e = pkg::parse_manifest("package = \"big\"\n[limits]\nmax_exposd = 7\n").unwrap_err();
    assert!(e.contains("max_exposd"), "{}", e);
    let e = pkg::parse_manifest("package = \"big\"\nmax_exposed = 7\n").unwrap_err();
    assert!(e.contains("max_exposed"), "a top-level key is not accepted: {}", e);
}

// ----- Lane 340 (D2): the lock parser and the check, on files in a scratch directory -----

#[test]
fn lock_parse_accepts_the_d1_format_and_refuses_each_malformed_form() {
    let h = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    let ok = format!("# caiman-lock 1\n{h}  a.c\n{h}  vendor/b c.h\n");
    let entries = pkg::lock_parse(ok.as_bytes()).expect("a valid lock");
    assert_eq!(entries, vec![(h.to_string(), "a.c".to_string()), (h.to_string(), "vendor/b c.h".to_string())]);
    assert_eq!(pkg::lock_parse(b"# caiman-lock 1\n").unwrap(), vec![]);
    let bad: Vec<(&str, String)> = vec![
        ("empty", String::new()),
        ("bom", format!("\u{feff}{ok}")),
        ("crlf", ok.replace('\n', "\r\n")),
        ("no final newline", ok.trim_end().to_string()),
        ("wrong header", ok.replace("lock 1", "lock 2")),
        ("no header", format!("{h}  a.c\n")),
        ("uppercase", ok.replace(h, &h.to_uppercase())),
        ("short hash", ok.replacen(h, &h[..63], 1)),
        ("one space", ok.replacen("  a.c", " a.c", 1)),
        ("three spaces", ok.replacen("  a.c", "   a.c", 1)),
        ("tab", ok.replacen("  a.c", "\ta.c", 1)),
        ("dot dot", ok.replacen("a.c", "x/../a.c", 1)),
        ("absolute", ok.replacen("a.c", "/a.c", 1)),
        ("dot component", ok.replacen("a.c", "./a.c", 1)),
        ("empty component", ok.replacen("vendor/b", "vendor//b", 1)),
        ("backslash", ok.replacen("a.c", "a\\c", 1)),
        ("empty path", ok.replacen("  a.c", "  ", 1)),
        ("duplicate", format!("{ok}{h}  vendor/b c.h\n")),
        ("unsorted", format!("# caiman-lock 1\n{h}  b.c\n{h}  a.c\n")),
        ("multibyte across the hash", format!("# caiman-lock 1\n{}é  a.c\n", &h[..63])),
        ("blank line", format!("# caiman-lock 1\n\n{h}  a.c\n")),
    ];
    for (label, text) in bad {
        assert!(pkg::lock_parse(text.as_bytes()).is_err(), "{label} must be refused");
    }
    assert!(pkg::lock_parse(&[0xff, 0xfe]).is_err(), "non-UTF-8 is refused");
}

/// Lane 392 (D4, B-1180): a reason reads after "is malformed: ", so a whole-file reason starts `the file ` and a line reason
/// starts `line N`; none starts with `it`.
#[test]
fn lock_parse_reasons_read_after_is_malformed() {
    let h = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    let ok = format!("# caiman-lock 1\n{h}  a.c\n");
    let whole: Vec<(&str, Vec<u8>)> = vec![
        ("not utf-8", vec![0xff, 0xfe]),
        ("empty", Vec::new()),
        ("bom", format!("\u{feff}{ok}").into_bytes()),
        ("crlf", ok.replace('\n', "\r\n").into_bytes()),
        ("no final newline", ok.trim_end().as_bytes().to_vec()),
    ];
    for (label, bytes) in whole {
        let why = pkg::lock_parse(&bytes).unwrap_err();
        assert!(why.starts_with("the file "), "{label}: {why}");
    }
    let lines: Vec<(&str, String)> = vec![
        ("header", ok.replace("lock 1", "lock 2")),
        ("hash", ok.replacen(h, &h[..63], 1)),
        ("spaces", ok.replacen("  a.c", " a.c", 1)),
        ("path", ok.replacen("a.c", "/a.c", 1)),
        ("dot dot", ok.replacen("a.c", "x/../a.c", 1)),
        ("duplicate", format!("{ok}{h}  a.c\n")),
        ("unsorted", format!("# caiman-lock 1\n{h}  b.c\n{h}  a.c\n")),
    ];
    for (label, text) in lines {
        let why = pkg::lock_parse(text.as_bytes()).unwrap_err();
        assert!(why.starts_with("line "), "{label}: {why}");
    }
}

/// Lane 392 (D3, B-1181): the directory a lock message shows is relative to the repository root.
#[test]
fn lock_shown_dir_is_relative_to_the_repository_root() {
    let file = |path: &str, shown: &str| SrcFile { path: path.to_string(), shown: shown.to_string(), ..Default::default() };
    let f = file("/work/repo/pk/libs/a/a.cm", "pk/libs/a/a.cm");
    assert_eq!(pkg::lock_shown_dir("/work/repo/pk/libs/a", &f), "pk/libs/a");
    // The same text from another checkout.
    let g = file("/elsewhere/clone/pk/libs/a/a.cm", "pk/libs/a/a.cm");
    assert_eq!(pkg::lock_shown_dir("/elsewhere/clone/pk/libs/a", &g), "pk/libs/a");
    // A package at the repository root.
    assert_eq!(pkg::lock_shown_dir("/work/repo", &file("/work/repo/a.cm", "a.cm")), ".");
    // A file outside the root is shown by its absolute path: the directory is left as it is.
    assert_eq!(pkg::lock_shown_dir("/other/x", &file("/other/x/a.cm", "/other/x/a.cm")), "/other/x");
    // A suffix that does not fit, an empty `shown`, a directory outside the root.
    assert_eq!(pkg::lock_shown_dir("/work/repo/pk", &file("/work/repo/pk/a.cm", "zz/a.cm")), "/work/repo/pk");
    assert_eq!(pkg::lock_shown_dir("/work/repo/pk", &file("/work/repo/pk/a.cm", "")), "/work/repo/pk");
    assert_eq!(pkg::lock_shown_dir("/elsewhere/pk", &f), "/elsewhere/pk");
    // A directory that only shares the text of the root is not below it.
    assert_eq!(pkg::lock_shown_dir("/work/repo2/pk", &f), "/work/repo2/pk");
}

// ----- Lane 447 (DECISIONS 117.447): the package boundary gaps of lane 158 and lane 180 -----

/// B-867: E1505 reads the method signatures of an exposed trait and the function type of an exposed registry.
mod lane_447 {
    use super::*;

    const HID_M: &str = "package = \"lib\"\nlayer = 1\nexposes = [\"Tr\"]\n";
    const HELPER_M: &str = "package = \"lib\"\nlayer = 1\nexposes = [\"helper\"]\n";
    const APP_TR_M: &str = "package = \"app\"\nlayer = 2\ndepends = [\"lib\"]\nexposes = [\"Tr2\"]\n";

    #[test]
    fn ctx_5_fail_exposed_trait_method_result_names_a_hidden_type_of_its_own_package() {
        let lib = "struct Hidden { n: Int }\ntrait Tr { fn mk(borrow self): Hidden; }\n";
        let e = rejects(&[(HID_M, "lib", lib)], "E1505");
        assert!(e.iter().any(|m| m.contains("`Tr`") && m.contains("`Hidden`") && m.contains("does not expose")), "{:?}", e);
    }

    #[test]
    fn ctx_5_fail_exposed_trait_method_parameter_names_a_hidden_type_of_its_own_package() {
        let lib = "struct Hidden { n: Int }\ntrait Tr { fn put(borrow self, h: Hidden): Int; }\n";
        rejects(&[(HID_M, "lib", lib)], "E1505");
    }

    #[test]
    fn ctx_5_fail_exposed_trait_method_names_a_type_of_another_package_not_shared() {
        let e = rejects(&[(LIB_EX, "lib", LIB_T), (APP_TR_M, "app", "trait Tr2 { fn get(borrow self): Cfg; }\n")], "E1505");
        assert!(e.iter().any(|m| m.contains("`Tr2`") && m.contains("`Cfg`") && m.contains("package `lib`")), "{:?}", e);
    }

    #[test]
    fn ctx_5_ok_exposed_trait_method_names_a_type_of_a_shared_package() {
        let app_m = "package = \"app\"\nlayer = 2\ndepends = [\"lib\"]\nshared = [\"lib\"]\nexposes = [\"Tr2\"]\n";
        accepts(&[(LIB_EX, "lib", LIB_T), (app_m, "app", "trait Tr2 { fn get(borrow self): Cfg; }\n")]);
    }

    #[test]
    fn ctx_5_fail_exposed_registry_function_type_names_a_hidden_type() {
        let m = "package = \"lib\"\nlayer = 1\nexposes = [\"R\"]\n";
        let lib = "struct Req { n: Int }\nfn h(r: borrow Req): Int { r.n }\nregistry R: Registry[Int, fn(borrow Req): Int] { 1 => h };\n";
        let e = rejects(&[(m, "lib", lib)], "E1505");
        assert!(e.iter().any(|m| m.contains("`R`") && m.contains("`Req`")), "{:?}", e);
    }

    #[test]
    fn ctx_5_fail_exposed_registry_result_names_a_type_of_another_package_not_shared() {
        let app_m = "package = \"app\"\nlayer = 2\ndepends = [\"lib\"]\nexposes = [\"R\"]\n";
        let app = "fn h(n: Int): Cfg { Cfg{n: n} }\nregistry R: Registry[Int, fn(Int): Cfg] { 1 => h };\n";
        rejects(&[(LIB_EX, "lib", LIB_T), (app_m, "app", app)], "E1505");
    }

    #[test]
    fn ctx_5_ok_trait_and_registry_that_are_not_exposed_may_name_hidden_types() {
        let m = "package = \"lib\"\nlayer = 1\nexposes = [\"go\"]\n";
        let lib = "struct Hidden { n: Int }\ntrait Tr { fn mk(borrow self): Hidden; }\nfn h(r: borrow Hidden): Int { r.n }\n\
                   registry R: Registry[Int, fn(borrow Hidden): Int] { 1 => h };\npub fn go(): Int { 1 }\n";
        accepts(&[(m, "lib", lib)]);
    }

    #[test]
    fn ctx_5_ok_exposed_trait_with_self_its_own_name_and_exposed_types() {
        let m = "package = \"lib\"\nlayer = 1\nexposes = [\"Tr\", \"Out\"]\n";
        let lib = "struct Out { n: Int }\ntrait Tr { fn out(borrow self): Out; fn same(borrow self): Tr; fn id(borrow self, k: Int): Int; }\n";
        accepts(&[(m, "lib", lib)]);
    }

    #[test]
    fn ctx_5_ok_wildcard_exposes_trait_and_registry_with_their_types() {
        let m = "package = \"lib\"\nlayer = 1\nexposes = [\"*\"]\n";
        let lib = "struct Req { n: Int }\ntrait Tr { fn mk(borrow self): Req; }\nfn h(r: borrow Req): Int { r.n }\n\
                   registry R: Registry[Int, fn(borrow Req): Int] { 1 => h };\n";
        accepts(&[(m, "lib", lib)]);
    }

    // ----- B-869 (D2): the default package is unchecked as a USER of packages; decided, not built -----

    /// An in-memory world with the packages `pkgs` and one manifest-less file `main.cm` that imports every one of them.
    fn with_main(pkgs: &[(&str, &str, &str)], main_text: &str) -> Analysis {
        let mut w = World::default();
        for (manifest, name, text) in pkgs {
            w.manifests.push(pkg::parse_manifest(manifest).expect("manifest"));
            w.files.push(SrcFile { path: format!("{}.cm", name), pkg: name.to_string(), text: text.to_string(), dir: None, ..Default::default() });
        }
        w.files.push(SrcFile { path: "main.cm".into(), pkg: pkg::DEFAULT_PKG.into(), text: main_text.into(), dir: None, ..Default::default() });
        import_all(&mut w);
        pkg::analyze(&w, &Limits::default())
    }

    #[test]
    fn main_unchecked_user_calls_a_function_its_package_does_not_expose() {
        let a = with_main(&[(HELPER_M, "lib", LIB)], "pub fn go(): Int { secret(1) }\n");
        assert!(a.errors.is_empty(), "{:?}", a.errors);
    }

    #[test]
    fn main_unchecked_user_names_a_type_that_is_not_exposed() {
        let lib = "pub fn helper(x: Int): Int { x }\nstruct Hidden { n: Int }\n";
        let a = with_main(&[(HELPER_M, "lib", lib)], "pub fn go(): Int { let h = Hidden{n: 1}; h.n }\n");
        assert!(a.errors.is_empty(), "{:?}", a.errors);
    }

    #[test]
    fn main_unchecked_user_calls_a_method_through_a_trait_that_is_not_exposed() {
        let lib = "trait Show { fn show(borrow self): Int; }\nstruct Sq { n: Int }\nimpl Show for Sq { fn show(borrow self): Int { self.n } }\n\
                   pub fn mk(n: Int): Sq { Sq { n: n } }\n";
        let m = "package = \"lib\"\nlayer = 1\nexposes = [\"mk\", \"Sq\"]\n";
        let a = with_main(&[(m, "lib", lib)], "pub fn go(): Int { let x = mk(1); x.show() }\n");
        assert!(a.errors.is_empty(), "{:?}", a.errors);
    }

    #[test]
    fn main_unchecked_user_names_a_trait_that_is_not_exposed_as_a_bound() {
        let lib = "trait Show { fn show(borrow self): Int; }\npub fn helper(x: Int): Int { x }\n";
        let a = with_main(&[(HELPER_M, "lib", lib)], "fn f[T: Show](t: borrow T): Int { t.show() }\n");
        assert!(a.errors.is_empty(), "{:?}", a.errors);
    }
}

// ----- lane 460 (B-926): E0602 says the type is not visible in the file when it is not imported or misspelled -----

/// A world of in-memory packages with the imports written out: each entry is (manifest, file stem, text, indexes of the
/// files it imports). Unlike `world`, a file does not see the files it does not import.
fn world460(pkgs: &[(&str, &str, &str, &[usize])]) -> World {
    let mut w = World::default();
    for (manifest, name, text, _) in pkgs {
        w.manifests.push(pkg::parse_manifest(manifest).expect("manifest"));
        w.files.push(SrcFile { path: format!("{}.cm", name), pkg: name.to_string(), text: text.to_string(), dir: None, ..Default::default() });
    }
    for (i, (_, _, _, imports)) in pkgs.iter().enumerate() {
        for &j in imports.iter() {
            let stem = pkgs[j].1.to_string();
            w.files[i].imports.push(pkg::Import { qual: stem.clone(), path: stem, file: j, line: 0 });
        }
    }
    w
}

const APP460_M: &str = "package = \"app\"\nlayer = 2\ndepends = [\"traits\", \"coins\"]\nexposes = [\"main\"]\n";

/// The E0602 messages of `pkgs` (none is a failure).
fn orphan460(pkgs: &[(&str, &str, &str, &[usize])]) -> Vec<String> {
    let a = pkg::analyze(&world460(pkgs), &Limits::default());
    let e: Vec<String> = a.errors.iter().filter(|m| m.starts_with("error[E0602]:")).cloned().collect();
    assert!(!e.is_empty(), "wanted E0602, got {:?}", a.errors);
    e
}

fn impl_of460(body: &str) -> String {
    format!("{}pub fn main() {{ print(1); }}\n", body)
}

#[test]
fn msg460_b926_trait_impl_for_a_type_that_is_not_imported_says_so() {
    // app imports `traits` (file 0) and not `coins` (file 1): `Coin` is not visible in app.cm
    let app = impl_of460("impl Describe for Coin {\n    fn describe(borrow self): Int { 1 }\n}\n");
    let e = orphan460(&[(TRT_M, "traits", TRT, &[]), (COIN_M, "coins", COIN, &[]), (APP460_M, "app", &app, &[0])]);
    assert_eq!(e.len(), 1, "{:?}", e);
    assert!(e[0].contains("`impl Describe for Coin` in package `app` is an orphan: the trait belongs to package `traits`"), "{:?}", e);
    assert!(e[0].contains("the type `Coin` is not visible in this file (not imported here, or misspelled)"), "{:?}", e);
    assert!(e[0].contains("import the module that defines `Coin`, or check the spelling"), "{:?}", e);
    assert!(!e[0].contains("a builtin type"), "{:?}", e);
}

#[test]
fn msg460_b926_trait_impl_for_a_misspelled_type_says_so() {
    let app = impl_of460("impl Describe for Coinn {\n    fn describe(borrow self): Int { 1 }\n}\n");
    let e = orphan460(&[(TRT_M, "traits", TRT, &[]), (COIN_M, "coins", COIN, &[]), (APP460_M, "app", &app, &[0, 1])]);
    assert_eq!(e.len(), 1, "{:?}", e);
    assert!(e[0].contains("the type `Coinn` is not visible in this file (not imported here, or misspelled)"), "{:?}", e);
    assert!(e[0].contains("import the module that defines `Coinn`, or check the spelling"), "{:?}", e);
    assert!(!e[0].contains("a builtin type"), "{:?}", e);
}

#[test]
fn msg460_b926_error_impl_for_a_type_that_is_not_imported_or_misspelled_says_so() {
    let net = "enum Phase { Open, Closed }\n";
    let app_m = "package = \"app\"\nlayer = 2\ndepends = [\"net\"]\nexposes = [\"main\"]\n";
    let body = |ty: &str| impl_of460(&format!("impl Error for {} {{ code: \"E_P\", retryable: false, personal: false }}\n", ty));
    // not imported
    let app = body("Phase");
    let e = orphan460(&[(NET_M, "net", net, &[]), (app_m, "app", &app, &[])]);
    assert_eq!(e.len(), 1, "{:?}", e);
    assert!(e[0].contains("`impl Error for Phase` in package `app` is an orphan: the trait `Error` is builtin and the type `Phase` is not visible in this file (not imported here, or misspelled)"), "{:?}", e);
    assert!(e[0].contains("import the module that defines `Phase`, or check the spelling"), "{:?}", e);
    assert!(!e[0].contains("a builtin type"), "{:?}", e);
    // misspelled
    let app = body("Phaze");
    let e = orphan460(&[(NET_M, "net", net, &[]), (app_m, "app", &app, &[0])]);
    assert!(e[0].contains("the type `Phaze` is not visible in this file (not imported here, or misspelled)"), "{:?}", e);
    assert!(!e[0].contains("a builtin type"), "{:?}", e);
}

#[test]
fn msg460_b926_builtin_types_keep_a_builtin_type_in_both_loops() {
    let app_m = "package = \"app\"\nlayer = 2\ndepends = [\"traits\"]\nexposes = [\"main\"]\n";
    for ty in ["Int", "Str", "Bytes"] {
        let app = impl_of460(&format!("impl Describe for {} {{\n    fn describe(borrow self): Int {{ 1 }}\n}}\n", ty));
        let e = orphan460(&[(TRT_M, "traits", TRT, &[]), (app_m, "app", &app, &[0])]);
        assert!(e[0].contains(&format!("`impl Describe for {}` in package `app` is an orphan: the trait belongs to package `traits` and the type to a builtin type", ty)), "{:?}", e);
        assert!(!e[0].contains("not visible in this file"), "{:?}", e);
    }
    let app_m = "package = \"app\"\nlayer = 2\nexposes = [\"main\"]\n";
    for ty in ["Int", "Str", "Bytes"] {
        let app = impl_of460(&format!("impl Error for {} {{ code: \"E_I\", retryable: false, personal: false }}\n", ty));
        let e = orphan460(&[(app_m, "app", &app, &[])]);
        assert!(e[0].contains(&format!("`impl Error for {}` in package `app` is an orphan: the trait `Error` is builtin and the type belongs to a builtin type", ty)), "{:?}", e);
        assert!(!e[0].contains("not visible in this file"), "{:?}", e);
    }
}

#[test]
fn msg460_b926_a_type_that_is_imported_still_reports_its_package() {
    let app = impl_of460("impl Describe for Coin {\n    fn describe(borrow self): Int { 1 }\n}\n");
    let e = orphan460(&[(TRT_M, "traits", TRT, &[]), (COIN_M, "coins", COIN, &[]), (APP460_M, "app", &app, &[0, 1])]);
    assert!(e[0].contains("the trait belongs to package `traits` and the type to package `coins`"), "{:?}", e);
    assert!(!e[0].contains("not visible in this file"), "{:?}", e);
}

// ----- lane 351 (DECISIONS 117.351 D1 c): the restricted intrinsics, one list; in-memory worlds keep the package-name test -----

/// A world of one std file `path` (package std) and one default-package file that calls nothing restricted.
fn cls_351_world(pkg_name: &str, path: &str, text: &str) -> World {
    let mut w = World::default();
    w.manifests.push(pkg::parse_manifest(&format!("package = \"{pkg_name}\"\nlayer = 1\nexposes = [\"*\"]\n")).expect("manifest"));
    w.files.push(SrcFile { path: path.to_string(), pkg: pkg_name.to_string(), text: text.to_string(), dir: None, ..Default::default() });
    w
}

const CLS_351_BODY: &str = "fn peek(c: borrow Classified[Int]): Int {\n    __cls_unwrap(c)\n}\nfn post(ch: Channel[Int]): Int with Suspend {\n    match __cls_audit_send(ch, 1) {\n        Ok(u) => 1,\n        Err(e) => 0,\n    }\n}\n";

#[test]
fn cls_351_restricted_intrinsics_in_std_classified_cm_are_accepted() {
    let a = pkg::analyze(&cls_351_world("std", "/x/std/classified.cm", CLS_351_BODY), &Limits::default());
    assert!(a.errors.iter().all(|e| !e.contains("only available inside package std")), "{:?}", a.errors);
}

#[test]
fn cls_351_restricted_intrinsics_in_another_std_file_are_e1501() {
    let a = pkg::analyze(&cls_351_world("std", "/x/std/other.cm", CLS_351_BODY), &Limits::default());
    for name in pkg::RESTRICTED_INTRINSICS {
        let want = format!("error[E1501]: {name} is only available inside package std; use cls_reveal_str or cls_reveal_int");
        assert!(a.errors.iter().any(|e| e.starts_with(&want)), "wanted {want}: {:?}", a.errors);
    }
}

#[test]
fn cls_351_restricted_intrinsics_in_a_classified_cm_of_another_package_are_e1501() {
    let a = pkg::analyze(&cls_351_world("bank", "/x/bank/classified.cm", CLS_351_BODY), &Limits::default());
    assert_eq!(a.errors.iter().filter(|e| e.starts_with("error[E1501]") && e.contains("only available inside package std")).count(), 2, "{:?}", a.errors);
}

#[test]
fn cls_351_the_list_holds_the_raw_unwrap_and_the_audit_send() {
    assert_eq!(pkg::RESTRICTED_INTRINSICS, &["__cls_unwrap", "__cls_audit_send"]);
}

// ----- Lane 539 (R-VIS-6, DECISIONS 117.539): `opaque` and `aggregates` in a manifest -----

fn vis_m(key: &str, exposes: &str) -> String {
    format!("package = \"bank\"\nlayer = 1\n{key}exposes = [{exposes}]\n")
}

const VIS_APP_M: &str = "package = \"app\"\nlayer = 2\ndepends = [\"bank\"]\nexposes = [\"go\"]\n";

fn vis_run(manifest: &str, bank: &str) -> Vec<String> {
    run(&[(manifest, "bank", bank), (VIS_APP_M, "app", "pub fn go(): Int { 1 }\n")]).errors
}

fn vis_has(errs: &[String], code: &str, part: &str) -> bool {
    errs.iter().any(|e| e.starts_with(&format!("error[{code}]:")) && e.contains(part))
}

#[test]
fn vis_6_fail_aggregate_holds_an_aggregate_directly() {
    let errs = vis_run(&vis_m("aggregates = [\"Account\", \"Customer\"]\n", "\"Account\""), "struct Customer { cid: Int }\nstruct Account { holder: Customer }\n");
    assert!(vis_has(&errs, "E0706", "aggregate `Account` holds aggregate `Customer` by value through field `holder` at line 2 of bank.cm"), "{errs:?}");
}

#[test]
fn vis_6_fail_aggregate_holds_an_aggregate_through_a_plain_struct() {
    let src = "struct Customer { cid: Int }\nstruct Holder { c: Customer }\nstruct Account { h: Holder }\n";
    let errs = vis_run(&vis_m("aggregates = [\"Account\", \"Customer\"]\n", "\"Account\""), src);
    assert!(vis_has(&errs, "E0706", "aggregate `Account` holds aggregate `Customer` by value through field `h`"), "{errs:?}");
}

#[test]
fn vis_6_fail_aggregate_holds_an_aggregate_through_an_enum_payload() {
    let src = "struct Customer { cid: Int }\nenum Link { One(Customer), Nothing }\nstruct Account { l: Link }\n";
    let errs = vis_run(&vis_m("aggregates = [\"Account\", \"Customer\"]\n", "\"Account\""), src);
    assert!(vis_has(&errs, "E0706", "aggregate `Account` holds aggregate `Customer` by value through field `l`"), "{errs:?}");
}

#[test]
fn vis_6_fail_aggregate_holds_an_aggregate_through_an_option() {
    let src = "struct Customer { cid: Int }\nstruct Account { c: Option[Customer] }\n";
    let errs = vis_run(&vis_m("aggregates = [\"Account\", \"Customer\"]\n", "\"Account\""), src);
    assert!(vis_has(&errs, "E0706", "aggregate `Account` holds aggregate `Customer` by value through field `c`"), "{errs:?}");
}

#[test]
fn vis_6_fail_aggregate_holds_an_aggregate_through_a_vec() {
    let src = "struct Customer { cid: Int }\nstruct Account { c: Vec[Customer] }\n";
    let errs = vis_run(&vis_m("aggregates = [\"Account\", \"Customer\"]\n", "\"Account\""), src);
    assert!(vis_has(&errs, "E0706", "aggregate `Account` holds aggregate `Customer` by value through field `c`"), "{errs:?}");
}

const VIS_CUST_M: &str = "package = \"cust\"\nlayer = 1\naggregates = [\"Customer\"]\nexposes = [\"Customer\", \"Holder\"]\n";

#[test]
fn vis_6_fail_aggregate_holds_an_aggregate_of_another_package() {
    let m = "package = \"bank\"\nlayer = 2\ndepends = [\"cust\"]\naggregates = [\"Account\"]\nexposes = [\"Account\"]\nshared = [\"cust\"]\n";
    let cust = "struct Customer { cid: Int }\n";
    let errs = rejects(&[(VIS_CUST_M, "cust", cust), (m, "bank", "struct Account { c: Customer }\n")], "E0706");
    assert!(vis_has(&errs, "E0706", "aggregate `Account` holds aggregate `Customer` by value through field `c`"), "{errs:?}");
}

#[test]
fn vis_6_fail_aggregate_reaches_an_aggregate_through_a_struct_of_another_package() {
    let m = "package = \"bank\"\nlayer = 2\ndepends = [\"cust\"]\naggregates = [\"Account\"]\nexposes = [\"Account\"]\nshared = [\"cust\"]\n";
    let cust = "struct Customer { cid: Int }\nstruct Holder { c: Customer }\n";
    let errs = rejects(&[(VIS_CUST_M, "cust", cust), (m, "bank", "struct Account { h: Holder }\n")], "E0706");
    assert!(vis_has(&errs, "E0706", "aggregate `Account` holds aggregate `Customer` by value through field `h`"), "{errs:?}");
}

#[test]
fn vis_6_fail_an_opaque_name_the_package_does_not_define_is_e1506() {
    let errs = vis_run(&vis_m("opaque = [\"Nope\"]\n", "\"Account\""), "struct Account { id: Int }\n");
    assert!(vis_has(&errs, "E1506", "package `bank` lists `Nope` in `opaque`, which is not a struct or enum it defines"), "{errs:?}");
}

#[test]
fn vis_6_fail_a_function_name_in_opaque_is_e1506() {
    let errs = vis_run(&vis_m("opaque = [\"make\"]\n", "\"make\""), "pub fn make(): Int { 1 }\n");
    assert!(vis_has(&errs, "E1506", "lists `make` in `opaque`"), "{errs:?}");
}

#[test]
fn vis_6_fail_a_trait_name_in_opaque_is_e1506() {
    let errs = vis_run(&vis_m("opaque = [\"Show\"]\n", "\"Show\""), "trait Show { fn show(borrow self): Int; }\n");
    assert!(vis_has(&errs, "E1506", "lists `Show` in `opaque`"), "{errs:?}");
}

#[test]
fn vis_6_fail_an_undefined_name_in_aggregates_is_e1506() {
    let errs = vis_run(&vis_m("aggregates = [\"Nope\"]\n", "\"Account\""), "struct Account { id: Int }\n");
    assert!(vis_has(&errs, "E1506", "lists `Nope` in `aggregates`"), "{errs:?}");
}

#[test]
fn vis_6_fail_a_value_that_is_not_a_list_is_a_manifest_error() {
    let e = pkg::parse_manifest("package = \"bank\"\nopaque = \"Account\"\n").expect_err("a string is not a list");
    assert!(e.contains("`opaque`") && e.contains("list"), "{e}");
    let e = pkg::parse_manifest("package = \"bank\"\naggregates = 3\n").expect_err("a number is not a list");
    assert!(e.contains("`aggregates`") && e.contains("list"), "{e}");
}

#[test]
fn vis_6_ok_an_int_id() {
    let errs = vis_run(&vis_m("aggregates = [\"Account\"]\n", "\"Account\""), "struct Account { id: Int, balance: Int }\n");
    assert!(errs.is_empty(), "{errs:?}");
}

#[test]
fn vis_6_ok_an_id_struct() {
    let errs = vis_run(&vis_m("aggregates = [\"Account\"]\n", "\"Account\", \"CustomerId\""), "struct CustomerId { raw: Int }\nstruct Account { id: CustomerId, balance: Int }\n");
    assert!(errs.is_empty(), "{errs:?}");
}

#[test]
fn vis_6_ok_a_type_that_holds_itself() {
    let errs = vis_run(&vis_m("aggregates = [\"Account\"]\n", "\"Account\""), "struct Account { id: Int, next: Option[Account] }\n");
    assert!(errs.is_empty(), "{errs:?}");
}

#[test]
fn vis_6_ok_a_plain_struct_may_hold_two_aggregates() {
    let src = "struct Customer { cid: Int }\nstruct Account { id: Int }\nstruct Pair { a: Account, c: Customer }\n";
    let errs = vis_run(&vis_m("aggregates = [\"Account\", \"Customer\"]\n", "\"Account\", \"Customer\", \"Pair\""), src);
    assert!(errs.is_empty(), "{errs:?}");
}

#[test]
fn vis_6_ok_an_aggregate_may_hold_a_non_aggregate_opaque_type() {
    let src = "struct Money { cents: Int }\nstruct Account { id: Int, m: Money }\n";
    let errs = vis_run(&vis_m("opaque = [\"Money\"]\naggregates = [\"Account\"]\n", "\"Account\""), src);
    assert!(errs.is_empty(), "{errs:?}");
}

#[test]
fn vis_6_ok_a_listed_name_absent_from_exposes_is_usable_and_nameable() {
    // D4: a listed name is an exposed name for E1501 (app names it) and E1505 (bank's exposed `open` returns it).
    let bank = "struct Account { id: Int }\npub fn open(id: Int): Account { Account { id: id } }\n";
    let app = "pub fn go(): Int { let a: Account = open(1); 1 }\n";
    let m = vis_m("opaque = [\"Account\"]\n", "\"open\"");
    let errs = run(&[(&m, "bank", bank), (VIS_APP_M, "app", app)]).errors;
    assert!(errs.is_empty(), "{errs:?}");
}

#[test]
fn vis_6_ok_a_name_in_both_lists_and_in_exposes_is_one_name() {
    let src = "struct Account { id: Int }\n";
    let errs = vis_run(&vis_m("opaque = [\"Account\"]\naggregates = [\"Account\"]\n", "\"Account\", \"*\""), src);
    assert!(errs.is_empty(), "{errs:?}");
}

// ----- lane 572 (DECISIONS 117.572, 535x FINDING 1): a name that starts with two underscores is reserved -----

/// A world of one file `path` of package `pkg_name` (the default package has no manifest).
fn reserved_572_world(pkg_name: &str, path: &str, text: &str) -> World {
    let mut w = World::default();
    if pkg_name != pkg::DEFAULT_PKG {
        w.manifests.push(pkg::parse_manifest(&format!("package = \"{pkg_name}\"\nlayer = 1\nexposes = [\"*\"]\n")).expect("manifest"));
    }
    w.files.push(SrcFile { path: path.to_string(), pkg: pkg_name.to_string(), text: text.to_string(), dir: None, ..Default::default() });
    w
}

fn reserved_572_errors(pkg_name: &str, path: &str, text: &str) -> Vec<String> {
    pkg::analyze(&reserved_572_world(pkg_name, path, text), &Limits::default()).errors
}

/// D1's text for `name` at `line` of `path`.
fn reserved_572_msg(name: &str, line: usize, path: &str) -> String {
    format!("error[E1501]: `{name}` is reserved for the code the compiler writes: a source file may not use a name that starts with `__` at line {line} of {path}")
}

/// The six ways a file can write a name: a call, a function name, a `let`, a parameter, a field and a type name.
fn reserved_572_forms(name: &str) -> Vec<(&'static str, String)> {
    vec![
        ("call", format!("pub fn main() {{\n    {name}(1);\n}}\n")),
        ("function", format!("fn {name}(): Int {{ 1 }}\n")),
        ("let", format!("pub fn main() {{\n    let {name} = 1;\n}}\n")),
        ("parameter", format!("fn f({name}: Int): Int {{ 1 }}\n")),
        ("field", format!("struct S {{ {name}: Int }}\n")),
        ("type", format!("struct {name} {{ x: Int }}\n")),
    ]
}

const RESERVED_572_NAMES: [&str; 6] = ["__unit", "__bench", "__unit_1", "__f", "__key", "__x"];

/// Every name in every form is one E1501 line with D1's text, on the line of the token.
fn reserved_572_every_form_is_refused(pkg_name: &str, path: &str) {
    for name in RESERVED_572_NAMES {
        for (form, src) in reserved_572_forms(name) {
            let e = reserved_572_errors(pkg_name, path, &src);
            let want = reserved_572_msg(name, if form == "call" || form == "let" { 2 } else { 1 }, path);
            assert_eq!(e.iter().filter(|l| **l == want).count(), 1, "{pkg_name} {path} {name} as a {form}: wanted `{want}`: {e:?}");
            assert!(e.iter().all(|l| !l.contains("only available inside package std")), "{pkg_name} {name} {form}: {e:?}");
        }
    }
}

#[test]
fn reserved_572_a_double_underscore_name_in_the_default_package_is_e1501() {
    reserved_572_every_form_is_refused(pkg::DEFAULT_PKG, "main.cm");
}

#[test]
fn reserved_572_a_double_underscore_name_in_a_named_package_is_e1501() {
    reserved_572_every_form_is_refused("bank", "/x/bank/main.cm");
}

#[test]
fn reserved_572_a_double_underscore_name_in_a_std_file_other_than_classified_cm_is_e1501() {
    reserved_572_every_form_is_refused("std", "/x/std/other.cm");
}

#[test]
fn reserved_572_a_double_underscore_name_in_std_classified_cm_is_e1501() {
    reserved_572_every_form_is_refused("std", "/x/std/classified.cm");
}

#[test]
fn reserved_572_a_classified_cm_of_another_package_gets_the_reserved_text_too() {
    reserved_572_every_form_is_refused("bank", "/x/bank/classified.cm");
}

#[test]
fn reserved_572_std_classified_cm_keeps_its_two_names_and_loses_every_other() {
    let body = format!("{CLS_351_BODY}fn forged(): Int {{ __unit(\"todo\", \"x\", \"todo\", 2) }}\n");
    let e = reserved_572_errors("std", "/x/std/classified.cm", &body);
    assert_eq!(e, vec![reserved_572_msg("__unit", 10, "/x/std/classified.cm")], "{e:?}");
    let ok = reserved_572_errors("std", "/x/std/classified.cm", CLS_351_BODY);
    assert!(ok.is_empty(), "{ok:?}");
}

#[test]
fn reserved_572_the_two_classified_names_keep_their_own_text_outside_classified_cm() {
    for (pkg_name, path) in [(pkg::DEFAULT_PKG, "main.cm"), ("bank", "/x/bank/main.cm"), ("std", "/x/std/other.cm")] {
        let e = reserved_572_errors(pkg_name, path, CLS_351_BODY);
        for name in pkg::RESTRICTED_INTRINSICS {
            let want = format!("error[E1501]: {name} is only available inside package std; use cls_reveal_str or cls_reveal_int");
            assert_eq!(e.iter().filter(|l| l.starts_with(&want)).count(), 1, "{path}: wanted {want}: {e:?}");
        }
        assert!(e.iter().all(|l| !l.contains("is reserved for the code the compiler writes")), "{path}: {e:?}");
    }
}

#[test]
fn reserved_572_a_file_with_a_classified_name_and_a_reserved_name_reports_each_with_its_own_text() {
    let src = "fn a(c: borrow Classified[Int]): Int { __cls_unwrap(c) }\nfn b(): Int { __f }\n";
    let e = reserved_572_errors(pkg::DEFAULT_PKG, "main.cm", src);
    assert_eq!(e.len(), 2, "{e:?}");
    assert!(e[0].starts_with("error[E1501]: __cls_unwrap is only available inside package std"), "{e:?}");
    assert_eq!(e[1], reserved_572_msg("__f", 2, "main.cm"), "{e:?}");
}

#[test]
fn reserved_572_one_line_per_token_on_the_line_of_the_token() {
    let src = "fn a(): Int { __x }\nfn b(): Int {\n    __x + __x\n}\n";
    let e = reserved_572_errors(pkg::DEFAULT_PKG, "main.cm", src);
    assert_eq!(e, vec![reserved_572_msg("__x", 1, "main.cm"), reserved_572_msg("__x", 3, "main.cm"), reserved_572_msg("__x", 3, "main.cm")], "{e:?}");
}

#[test]
fn reserved_572_a_bare_double_underscore_and_a_triple_underscore_name_are_reserved() {
    for name in ["__", "___", "___x", "__1", "__Unit"] {
        let e = reserved_572_errors(pkg::DEFAULT_PKG, "main.cm", &format!("fn f(): Int {{ {name} }}\n"));
        assert!(e.contains(&reserved_572_msg(name, 1, "main.cm")), "{name}: {e:?}");
    }
}

#[test]
fn reserved_572_names_with_one_underscore_or_a_double_underscore_inside_are_ordinary() {
    for name in ["_", "_x", "x_", "_a_b", "a__b", "x__", "a___b", "Unit__1"] {
        for (form, src) in reserved_572_forms(name) {
            let e = reserved_572_errors(pkg::DEFAULT_PKG, "main.cm", &src);
            assert!(e.iter().all(|l| !l.starts_with("error[E1501]")), "{name} as a {form}: {e:?}");
        }
    }
}

#[test]
fn reserved_572_a_string_a_comment_and_a_doc_comment_do_not_count() {
    let src = "// __unit in a comment\n/// __bench in a doc comment, __unit_1 too\npub fn main() {\n    print(\"__unit(1) __f __cls_unwrap\");\n    // __key\n    let s = \"__x\";\n}\n";
    let e = reserved_572_errors(pkg::DEFAULT_PKG, "main.cm", src);
    assert!(e.iter().all(|l| !l.starts_with("error[E1501]")), "{e:?}");
}

#[test]
fn reserved_572_the_list_of_restricted_intrinsics_is_not_widened() {
    assert_eq!(pkg::RESTRICTED_INTRINSICS, &["__cls_unwrap", "__cls_audit_send"]);
}

// ----- B-1345: an exposed generic function with a bound on a private trait is E1505 -----

#[test]
fn b1345_fail_exposed_generic_with_private_trait_bound_is_e1505() {
    let lib_m = "package = \"lib\"\nlayer = 1\nexposes = [\"mk\", \"Sq\", \"use_it\"]\n";
    let lib_src = "trait Show { fn show(borrow self): Int; }\nstruct Sq { n: Int }\nimpl Show for Sq { fn show(borrow self): Int { self.n } }\npub fn mk(n: Int): Sq { Sq { n: n } }\npub fn use_it[T: Show](t: borrow T): Int { t.show() }\n";
    let app_m = "package = \"app\"\nlayer = 2\ndepends = [\"lib\"]\nexposes = [\"main\"]\n";
    let app_src = "pub fn main() { let x = mk(5); print(use_it(x)); }\n";
    let e = rejects(&[(lib_m, "lib", lib_src), (app_m, "app", app_src)], "E1505");
    assert!(e.iter().any(|m| m.contains("`use_it`") && m.contains("`Show`") && m.contains("does not expose")), "{:?}", e);
}

#[test]
fn b1345_fail_exposed_generic_with_private_trait_in_multi_bound_or_second_param_is_e1505() {
    let m = "package = \"lib\"\nlayer = 1\nexposes = [\"Pub\", \"go\", \"pair\"]\n";
    let src = "trait Pub { fn p(borrow self): Int; }\ntrait Priv { fn q(borrow self): Int; }\npub fn go[T: Pub + Priv](x: borrow T): Int { x.p() + x.q() }\nfn pair[A, B: Priv](a: A, b: borrow B): Int { b.q() }\n";
    let e = rejects(&[(m, "lib", src)], "E1505");
    assert!(e.iter().any(|m| m.contains("`go`") && m.contains("`Priv`")), "{:?}", e);
    assert!(e.iter().any(|m| m.contains("`pair`") && m.contains("`Priv`")), "{:?}", e);
}

#[test]
fn b1345_ok_exposed_trait_wildcard_and_private_generic_stay_accepted() {
    // Bound trait is exposed: accepted.
    let m_pub = "package = \"lib\"\nlayer = 1\nexposes = [\"Show\", \"mk\", \"Sq\", \"use_it\"]\n";
    let lib_src = "trait Show { fn show(borrow self): Int; }\nstruct Sq { n: Int }\nimpl Show for Sq { fn show(borrow self): Int { self.n } }\npub fn mk(n: Int): Sq { Sq { n: n } }\npub fn use_it[T: Show](t: borrow T): Int { t.show() }\n";
    let app_m = "package = \"app\"\nlayer = 2\ndepends = [\"lib\"]\nexposes = [\"main\"]\n";
    let app_src = "pub fn main() { let x = mk(5); print(use_it(x)); }\n";
    accepts(&[(m_pub, "lib", lib_src), (app_m, "app", app_src)]);

    // Exposed via wildcard: accepted.
    let m_star = "package = \"lib\"\nlayer = 1\nexposes = [\"*\"]\n";
    accepts(&[(m_star, "lib", lib_src), (app_m, "app", app_src)]);

    // Generic itself is NOT exposed: private trait bound is allowed.
    let m_priv_fn = "package = \"lib\"\nlayer = 1\nexposes = [\"mk\", \"Sq\"]\n";
    accepts(&[(m_priv_fn, "lib", lib_src), (app_m, "app", "pub fn main() { let x = mk(5); print(x.n); }\n")]);

    // Exposed generic using another package's exposed trait (without requiring `shared`): accepted.
    let app_exp_m = "package = \"app\"\nlayer = 2\ndepends = [\"lib\"]\nexposes = [\"wrap\"]\n";
    let app_exp_src = "pub fn wrap[T: Show](t: borrow T): Int { t.show() }\n";
    accepts(&[(m_pub, "lib", lib_src), (app_exp_m, "app", app_exp_src)]);
}

#[test]
fn b1589_symlink_e1502_hints_do_not_suggest_lock_write_and_spaces_are_quoted() {
    let base = std::env::temp_dir().join(format!("caiman_b1589_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);

    // 1. Symlink under vendor/, symlinked c_sources dir, and symlinked caiman.lock never suggest `--lock-write`.
    let sym_pkg = base.join("sym_pkg");
    std::fs::create_dir_all(sym_pkg.join("vendor")).unwrap();
    std::fs::create_dir_all(sym_pkg.join("real")).unwrap();
    std::fs::write(sym_pkg.join("real/shim.c"), "int f(void) { return 1; }\n").unwrap();
    std::fs::write(
        sym_pkg.join("caiman.toml"),
        "package = \"sympkg\"\nlayer = 1\n[foreign.Shim]\nheader = \"stdint.h\"\nc_sources = [\"csrc/shim.c\"]\n",
    )
    .unwrap();
    std::fs::write(sym_pkg.join("main.cm"), "pub fn main() {}\n").unwrap();
    std::os::unix::fs::symlink("real", sym_pkg.join("csrc")).unwrap();

    let (w, lim) = pkg::load(sym_pkg.join("main.cm").to_str().unwrap()).unwrap();
    let errs = pkg::analyze(&w, &lim).errors;
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].starts_with("error[E1502]:"), "{errs:?}");
    assert!(errs[0].contains("remove") || errs[0].contains("replace"), "{errs:?}");
    assert!(!errs[0].contains("--lock-write"), "symlink hint must not suggest --lock-write: {errs:?}");

    // Replace csrc symlink with real dir, put symlink under vendor/.
    std::fs::remove_file(sym_pkg.join("csrc")).unwrap();
    std::fs::create_dir_all(sym_pkg.join("csrc")).unwrap();
    std::fs::write(sym_pkg.join("csrc/shim.c"), "int f(void) { return 1; }\n").unwrap();
    std::os::unix::fs::symlink("../real/shim.c", sym_pkg.join("vendor/link.c")).unwrap();
    let errs = pkg::analyze(&w, &lim).errors;
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].contains("remove") || errs[0].contains("replace"), "{errs:?}");
    assert!(!errs[0].contains("--lock-write"), "vendor symlink hint must not suggest --lock-write: {errs:?}");

    // Replace vendor symlink with regular file, make caiman.lock a symlink.
    std::fs::remove_file(sym_pkg.join("vendor/link.c")).unwrap();
    std::fs::write(sym_pkg.join("vendor/ok.c"), "int g(void) { return 2; }\n").unwrap();
    std::os::unix::fs::symlink("caiman.toml", sym_pkg.join("caiman.lock")).unwrap();
    let errs = pkg::analyze(&w, &lim).errors;
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].contains("symbolic link") && (errs[0].contains("remove") || errs[0].contains("replace")), "{errs:?}");
    assert!(!errs[0].contains("--lock-write"), "symlink lock hint must not suggest --lock-write: {errs:?}");

    // 2. Non-symlink E1502 hints quote directory paths containing spaces.
    let space_pkg = base.join("dir with spaces");
    std::fs::create_dir_all(space_pkg.join("vendor")).unwrap();
    std::fs::write(space_pkg.join("caiman.toml"), "package = \"spkg\"\nlayer = 1\n").unwrap();
    std::fs::write(space_pkg.join("vendor/lib.c"), "int x = 1;\n").unwrap();

    let dir_str = space_pkg.to_str().unwrap();
    let errs = pkg::lock_check_dir(dir_str).expect_err("missing lock must fail");
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].contains(&format!("--lock-write '{}'", dir_str)), "unquoted space path: {errs:?}");

    // Malformed lock also quotes space path.
    std::fs::write(space_pkg.join("caiman.lock"), "bad\n").unwrap();
    let errs = pkg::lock_check_dir(dir_str).expect_err("malformed lock must fail");
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].contains(&format!("--lock-write '{}'", dir_str)), "unquoted space path: {errs:?}");

    // Write valid lock, then modify vendored file -> `fix` hint quotes space path.
    pkg::lock_write(dir_str).expect("lock_write succeeds");
    std::fs::write(space_pkg.join("vendor/lib.c"), "int x = 2;\n").unwrap();
    let errs = pkg::lock_check_dir(dir_str).expect_err("changed file must fail");
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].contains(&format!("--lock-write '{}'", dir_str)), "unquoted space path: {errs:?}");

    // Plain path without spaces stays unquoted.
    let plain_pkg = base.join("plain_dir");
    std::fs::create_dir_all(plain_pkg.join("vendor")).unwrap();
    std::fs::write(plain_pkg.join("caiman.toml"), "package = \"ppkg\"\nlayer = 1\n").unwrap();
    std::fs::write(plain_pkg.join("vendor/lib.c"), "int x = 1;\n").unwrap();
    let plain_str = plain_pkg.to_str().unwrap();
    let errs = pkg::lock_check_dir(plain_str).expect_err("missing lock must fail");
    assert!(errs[0].contains(&format!("--lock-write {} ", plain_str)), "plain path should stay unquoted: {errs:?}");

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn b1184_vendor_case_variant_symlinked_parent_and_include_outside_vendor_are_e1502() {
    let base = std::env::temp_dir().join(format!("caiman_b1184_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);

    // 1. A c_sources file reached through a symlinked parent directory (unlisted) is refused with E1502.
    let sym_pkg = base.join("sym_parent");
    std::fs::create_dir_all(sym_pkg.join("real/nested")).unwrap();
    std::fs::write(sym_pkg.join("real/nested/shim.c"), "int f(void) { return 1; }\n").unwrap();
    std::fs::write(
        sym_pkg.join("caiman.toml"),
        "package = \"symp\"\nlayer = 1\n[foreign.Shim]\nheader = \"stdint.h\"\nc_sources = [\"linkdir/nested/shim.c\"]\n",
    )
    .unwrap();
    std::fs::write(sym_pkg.join("main.cm"), "pub fn main() {}\n").unwrap();
    std::os::unix::fs::symlink("real", sym_pkg.join("linkdir")).unwrap();
    let (w, lim) = pkg::load(sym_pkg.join("main.cm").to_str().unwrap()).unwrap();
    let errs = pkg::analyze(&w, &lim).errors;
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].starts_with("error[E1502]:") && errs[0].contains("symbolic link"), "{errs:?}");

    // 2. A case-variant `Vendor/` directory is refused with E1502 consistently (case-sensitive & case-insensitive FS).
    let case_pkg = base.join("case_vendor");
    std::fs::create_dir_all(case_pkg.join("Vendor")).unwrap();
    std::fs::write(case_pkg.join("caiman.toml"), "package = \"casev\"\nlayer = 1\n").unwrap();
    std::fs::write(case_pkg.join("Vendor/lib.c"), "int x = 1;\n").unwrap();
    std::fs::write(case_pkg.join("main.cm"), "pub fn main() {}\n").unwrap();
    let (w, lim) = pkg::load(case_pkg.join("main.cm").to_str().unwrap()).unwrap();
    let errs = pkg::analyze(&w, &lim).errors;
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].starts_with("error[E1502]:") && errs[0].contains("Vendor") && errs[0].contains("vendor"), "{errs:?}");
    assert!(pkg::lock_write(case_pkg.to_str().unwrap()).is_err(), "lock_write also refuses Vendor/");

    // 3. Quoted `#include` outside `vendor/` (local outside vendor, `../` escape, or `/abs`) is refused with E1502.
    for (tag, inc_line) in [
        ("local_outside", "#include \"outside.h\"\nint f(void) { return 1; }\n"),
        ("parent_escape", "#include \"../outside.h\"\nint f(void) { return 1; }\n"),
        ("abs_path", "#include \"/tmp/outside.h\"\nint f(void) { return 1; }\n"),
    ] {
        let inc_pkg = base.join(format!("inc_{tag}"));
        std::fs::create_dir_all(&inc_pkg).unwrap();
        std::fs::write(
            inc_pkg.join("caiman.toml"),
            "package = \"incp\"\nlayer = 1\n[foreign.Shim]\nheader = \"stdint.h\"\nc_sources = [\"shim.c\"]\n",
        )
        .unwrap();
        std::fs::write(inc_pkg.join("outside.h"), "#define X 1\n").unwrap();
        std::fs::write(inc_pkg.join("shim.c"), inc_line).unwrap();
        std::fs::write(inc_pkg.join("main.cm"), "pub fn main() {}\n").unwrap();
        let (w, lim) = pkg::load(inc_pkg.join("main.cm").to_str().unwrap()).unwrap();
        let errs = pkg::analyze(&w, &lim).errors;
        assert_eq!(errs.len(), 1, "{tag}: {errs:?}");
        assert!(errs[0].starts_with("error[E1502]:") && errs[0].contains("vendor/"), "{tag}: {errs:?}");
    }

    // Also `#include "../outside.h"` from inside `vendor/` is refused with E1502, while `#include "lib.h"` inside `vendor/` works.
    let v_escape = base.join("vendor_escape");
    std::fs::create_dir_all(v_escape.join("vendor")).unwrap();
    std::fs::write(v_escape.join("caiman.toml"), "package = \"vesc\"\nlayer = 1\n").unwrap();
    std::fs::write(v_escape.join("outside.h"), "#define X 1\n").unwrap();
    std::fs::write(v_escape.join("vendor/lib.c"), "#include \"../outside.h\"\nint x = 1;\n").unwrap();
    std::fs::write(v_escape.join("main.cm"), "pub fn main() {}\n").unwrap();
    pkg::lock_write(v_escape.to_str().unwrap()).ok(); // if lock_write succeeds or fails, check analyze:
    let (w, lim) = pkg::load(v_escape.join("main.cm").to_str().unwrap()).unwrap();
    let errs = pkg::analyze(&w, &lim).errors;
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].starts_with("error[E1502]:") && errs[0].contains("vendor/"), "{errs:?}");

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn b1905_package_main_opaque_type_blocked_outside_manifest_dir() {
    let dir = std::env::temp_dir().join(format!("caiman_b1905_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let secret = "struct Secret { n: Int }\npub fn make(): Secret { Secret { n: 1 } }\n";
    let outside = "import main.secret;\nfn probe(): Int { let s = Secret { n: 2 }; s.n }\npub fn main() { print(probe()); }\n";
    write_tree(&dir, &[
        ("main/caiman.toml", "package = \"main\"\nlayer = 1\nexposes = [\"*\"]\nopaque = [\"Secret\"]\n"),
        ("main/secret.cm", secret),
        ("outside.cm", outside),
    ]);
    let entry = dir.join("outside.cm").to_str().unwrap().to_string();
    let (w, lim) = pkg::load(&entry).expect("load");
    let res = crate::loader::resolve_world(&w);
    let a = pkg::analyze_resolved(&w, &res, &lim);
    assert!(a.errors.is_empty(), "pkg analyze errors: {:?}", a.errors);
    let mut facts = crate::types::PkgFacts::default();
    let secret_ty = res.progs.iter().flatten().flat_map(|p| p.structs.iter()).find(|s| s.name == "Secret").expect("Secret struct").name.clone();
    // `outside.cm` is in default package (`main`, dir = None), while `Secret` belongs to (`main`, Some(.../main)).
    let outside_line = w.files[0].base + 2;
    facts.type_uses.push((outside_line, secret_ty.clone(), "a literal", String::new()));
    let errs = pkg::typed_checks(&a.typed, &facts);
    assert!(errs.iter().any(|e| e.starts_with("error[E0706]:") && e.contains("`Secret` is opaque outside package `main`")), "{errs:?}");
    // Same owner (`main`, Some(.../main)) inside `main/secret.cm` is allowed.
    let inside_line = w.files[1].base + 2;
    let same_facts = crate::types::PkgFacts { type_uses: vec![(inside_line, secret_ty, "a literal", String::new())], ..Default::default() };
    assert!(pkg::typed_checks(&a.typed, &same_facts).is_empty());
    // Also verify the full front-end pipeline catches probe f7 end-to-end.
    let loaded = crate::loader::load_program(&entry).expect("load_program");
    let errs_e2e = crate::front_end_loaded(loaded.prog, &loaded.typed).unwrap_err();
    assert!(errs_e2e.iter().any(|e| e.starts_with("error[E0706]:") && e.contains("`Secret` is opaque")), "{errs_e2e:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn b1255_classified_fields_unknown_or_misspelled_is_e1506_and_unloaded_struct_field_ok() {
    let base = std::env::temp_dir().join(format!("caiman_b1255_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    // 1. Misspelled field `pna` in `classified_fields` emits E1506 naming the package, field, and key.
    let bad = base.join("bad");
    write_tree(&bad, &[
        ("caiman.toml", "package = \"app\"\nlayer = 1\nclassified_fields = [\"pan\", \"pna\"]\n"),
        ("main.cm", "struct Wire { pan: Classified[Str], amount: Int }\npub fn main() {}\n"),
    ]);
    let (w, lim) = pkg::load(bad.join("main.cm").to_str().unwrap()).unwrap();
    let errs = pkg::analyze(&w, &lim).errors;
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].starts_with("error[E1506]:") && errs[0].contains("`pna`") && errs[0].contains("classified_fields"), "{errs:?}");

    // 2. A field defined on a struct in an unloaded `.cm` file in the same package directory is recognized.
    let ok = base.join("unloaded_ok");
    write_tree(&ok, &[
        ("caiman.toml", "package = \"app\"\nlayer = 1\nclassified_fields = [\"pan\", \"ssn\"]\n"),
        ("main.cm", "struct Wire { pan: Classified[Str] }\npub fn main() {}\n"),
        ("extra.cm", "struct Profile { ssn: Classified[Str] }\n"),
    ]);
    let (w, lim) = pkg::load(ok.join("main.cm").to_str().unwrap()).unwrap();
    let errs = pkg::analyze(&w, &lim).errors;
    assert!(errs.is_empty(), "{errs:?}");
    let _ = std::fs::remove_dir_all(&base);
}
