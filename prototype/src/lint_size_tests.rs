//! Tests of the size and complexity guards (lane 047, docs/spec/SIZE_LINTS.md). The counting rules are pinned with exact
//! values, and every limit is tested at the limit (passes) and one past it (fires), so a comparison mutated from
//! `>` to `>=` or the other way fails a test. Worlds are built in memory like in pkg_tests.rs.

use crate::lint_size::{self, Baseline, Level, Rule, SizeLimits, Val};
use crate::pkg::{self, Analysis, Limits, SrcFile, World};

const M: &str = "package = \"p\"\n";

fn world(manifest: &str, files: &[(&str, &str)]) -> World {
    let mut w = World::default();
    w.manifests.push(pkg::parse_manifest(manifest).expect("manifest"));
    for (name, text) in files {
        w.files.push(SrcFile { path: name.to_string(), pkg: "p".to_string(), text: text.to_string(), dir: None, ..Default::default() });
    }
    crate::pkg_tests::import_all(&mut w);
    w
}

fn run_with(manifest: &str, files: &[(&str, &str)], limits: &Limits) -> Analysis {
    pkg::analyze(&world(manifest, files), limits)
}

fn run(src: &str) -> Analysis {
    run_with(M, &[("p.cm", src)], &Limits::default())
}

fn limits_with(f: impl Fn(&mut SizeLimits)) -> Limits {
    let mut l = Limits::default();
    f(&mut l.size);
    l
}

fn count(a: &Analysis, code: &str) -> usize {
    a.warnings.iter().chain(a.errors.iter()).filter(|m| m.contains(&format!("[{}]", code)) || m.contains(&format!("[W{}]", code))).count()
}

fn fires(a: &Analysis, kind: &str, code: &str) -> bool {
    a.warnings.iter().chain(a.errors.iter()).any(|m| m.starts_with(&format!("{}[{}{}]", if kind == "E" { "error" } else if kind == "H" { "hint" } else { "warning" }, kind, code)))
}

/// A function of exactly `n` code lines (n >= 3).
fn fn_lines(name: &str, n: usize) -> String {
    let mut s = format!("fn {}(): Int {{\n", name);
    for _ in 0..n - 2 - 1 {
        s.push_str("    let a = 1;\n");
    }
    s.push_str("    1\n}\n");
    s
}

fn metrics(src: &str) -> lint_size::FileMetrics {
    lint_size::measure("p.cm", "p", src).expect("lexes")
}

// ----- metric 1: logical lines of a function -----

#[test]
fn fn_lines_counts_code_lines_only() {
    let src = "// header\n\n/// doc line\n/// doc line 2\nfn f(): Int {\n    // inside\n\n    let a = 1; // trailing\n    a\n}\n";
    assert_eq!(metrics(src).fns[0].lines, 4); // `fn`, `let`, `a`, `}`
}

#[test]
fn fn_lines_limit_is_inclusive() {
    assert_eq!(metrics(&fn_lines("f", 60)).fns[0].lines, 60);
    assert_eq!(count(&run(&fn_lines("f", 60)), "1601"), 0);
    let a = run(&fn_lines("f", 61));
    assert!(fires(&a, "W", "1601"), "{:?}", a.warnings);
    let w = &a.warnings[0];
    assert!(w.contains("61 lines of code (limit 60)") && w.contains("split it into smaller functions"), "{}", w);
}

#[test]
fn pub_fn_and_expression_body_are_measured() {
    let m = metrics("pub fn f(x: Int): Int = x + 1;\nfn g(x: Int): Int {\n  x\n}\n");
    assert_eq!(m.fns.len(), 2);
    assert_eq!(m.fns[0].name, "f");
    assert_eq!(m.fns[0].lines, 1);
    assert_eq!(m.fns[1].lines, 3);
}

// ----- metric 2: nesting depth -----

fn nested(depth: usize) -> String {
    let mut s = String::from("fn f(x: Int): Int {\n");
    for _ in 0..depth {
        s.push_str("if x > 0 {\n");
    }
    s.push_str("x\n");
    for _ in 0..depth {
        s.push_str("} else { 0 }\n");
    }
    s.push_str("}\n");
    s
}

#[test]
fn nesting_counts_if_match_for_while() {
    assert_eq!(metrics("fn f(x: Int): Int {\n x\n}\n").fns[0].nesting, 0);
    assert_eq!(metrics(&nested(1)).fns[0].nesting, 1);
    assert_eq!(metrics(&nested(3)).fns[0].nesting, 3);
    let m = metrics("fn f(x: Int): Int {\n while x > 0 {\n  for i in 0..x {\n   match i {\n    0 => { x }\n    _ => { 1 }\n   }\n  }\n }\n 0\n}\n");
    assert_eq!(m.fns[0].nesting, 3);
    // a struct literal or a plain block is not a nesting level
    assert_eq!(metrics("fn f(): Int {\n let p = P { a: 1 };\n p.a\n}\n").fns[0].nesting, 0);
}

#[test]
fn nesting_limit_is_inclusive() {
    assert_eq!(count(&run(&nested(4)), "1602"), 0);
    let a = run(&nested(5));
    assert!(fires(&a, "W", "1602"), "{:?}", a.warnings);
    assert!(a.warnings.iter().any(|w| w.contains("5 levels of nesting (limit 4)")));
}

// ----- metric 3: parameter count -----

fn with_params(n: usize) -> String {
    let ps: Vec<String> = (0..n).map(|i| format!("a{}: Int", i)).collect();
    format!("fn f({}): Int {{\n 1\n}}\n", ps.join(", "))
}

#[test]
fn params_are_counted_and_generics_do_not_split() {
    assert_eq!(metrics(&with_params(0)).fns[0].params, 0);
    assert_eq!(metrics(&with_params(1)).fns[0].params, 1);
    assert_eq!(metrics(&with_params(6)).fns[0].params, 6);
    assert_eq!(metrics("fn f(m: Map[Str, Int], n: Int): Int {\n 1\n}\n").fns[0].params, 2);
    assert_eq!(metrics("fn f(a: Int, b: Int,): Int {\n 1\n}\n").fns[0].params, 2, "a trailing comma adds no parameter");
}

#[test]
fn params_limit_is_inclusive() {
    assert_eq!(count(&run(&with_params(6)), "1603"), 0);
    let a = run(&with_params(7));
    assert!(fires(&a, "W", "1603"), "{:?}", a.warnings);
    assert!(a.warnings[0].contains("7 parameters (limit 6)") && a.warnings[0].contains("group related parameters"));
}

// ----- metric 4: cognitive complexity -----

fn cog(body: &str) -> usize {
    metrics(&format!("fn f(x: Int, y: Int): Int {{\n{}\n}}\n", body)).fns[0].cognitive
}

#[test]
fn cognitive_rules_pinned() {
    assert_eq!(cog("x"), 0);
    assert_eq!(cog("if x > 0 { 1 } else { 2 }"), 2, "if +1, else +1");
    assert_eq!(cog("if x > 0 { 1 } else if y > 0 { 2 } else { 3 }"), 3, "if, else if, else: +1 each");
    assert_eq!(cog("if x > 0 { if y > 0 { 1 } else { 2 } } else { 3 }"), 5, "if +1; nested if +2; two elses +1 each");
    assert_eq!(cog("while x > 0 { if y > 0 { 1 } else { 0 }; }"), 4, "while +1; nested if +2; else +1");
    assert_eq!(cog("match x { 0 => { 1 } _ => { 2 } }"), 1, "a match is +1, not per arm");
    assert_eq!(cog("for i in 0..x { match i { 0 => { 1 } _ => { 2 } } }"), 3, "for +1; nested match +2");
    assert_eq!(cog("if x > 0 && y > 0 && x < 9 { 1 } else { 0 }"), 3, "if, one && sequence, else");
    assert_eq!(cog("if x > 0 && y > 0 || x < 9 { 1 } else { 0 }"), 4, "if, && then || are two sequences, else");
    assert_eq!(metrics("fn f(x: Int): Int {\n f(x - 1)\n}\n").fns[0].cognitive, 1, "recursion +1");
    assert_eq!(metrics("fn f(x: Int): Int {\n f(x - 1) + f(x - 2)\n}\n").fns[0].cognitive, 1, "recursion counts once");
}

#[test]
fn cognitive_limit_is_inclusive() {
    // 15 = a chain of if / else if (1 + 14 else-ifs), 16 = one more
    let chain = |n: usize| {
        let mut s = String::from("if x == 0 { 0 }");
        for i in 1..n {
            s.push_str(&format!(" else if x == {} {{ {} }}", i, i));
        }
        s
    };
    let src = |n: usize| format!("fn f(x: Int, y: Int): Int {{\n{}\n}}\n", chain(n));
    assert_eq!(cog(&chain(15)), 15);
    // lane 175 (B-616): the rule is off by default, so 16 passes silently; `max_cognitive_level = "warn"` turns it on
    let on = limits_with(|s| {
        s.apply("max_cognitive_level", &Val::Str("warn".into())).unwrap();
    });
    assert_eq!(count(&run_with(M, &[("p.cm", &src(15))], &on), "1604"), 0, "at the limit: no diagnostic");
    let a = run_with(M, &[("p.cm", &src(16))], &on);
    assert!(fires(&a, "W", "1604"), "{:?}", a.warnings);
    assert!(a.warnings[0].contains("16 cognitive complexity (limit 15)"));

    // lane 239: the deny level reports E1604 (R-SIZE-4)
    let l = limits_with(|s| {
        s.apply("max_cognitive_level", &Val::Str("deny".into())).unwrap();
    });
    let a = run_with(M, &[("p.cm", &src(16))], &l);
    assert!(fires(&a, "E", "1604"), "{:?}", a.errors);
}

#[test]
fn cognitive_is_off_by_default_and_on_under_strict() {
    // lane 175 (B-616, DECISIONS 103.74 item 3): a fixed example whose cognitive complexity is 17 (if + 16 else-ifs)
    let mut chain = String::from("if x == 0 { 0 }");
    for i in 1..17 {
        chain.push_str(&format!(" else if x == {} {{ {} }}", i, i));
    }
    assert_eq!(cog(&chain), 17);
    let src = format!("fn f(x: Int, y: Int): Int {{\n{}\n}}\n", chain);
    let a = run(&src);
    assert_eq!(count(&a, "1604"), 0, "default level: {:?} {:?}", a.warnings, a.errors);
    assert!(a.errors.is_empty());
    // the other size rules keep their default level (warn)
    let a = run(&fn_lines("long", 70));
    assert!(fires(&a, "W", "1601"), "{:?}", a.warnings);
    // `level = "warn"` for the package turns every rule on, cognitive included
    let a = run_with("package = \"p\"\nlevel = \"warn\"\n", &[("p.cm", &src)], &Limits::default());
    assert!(fires(&a, "W", "1604"), "{:?}", a.warnings);
    // strict denies it (E1604)
    let a = run_with("package = \"p\"\nstrict = true\n", &[("p.cm", &src)], &Limits::default());
    assert!(fires(&a, "E", "1604"), "{:?}", a.errors);
    assert!(a.errors[0].contains("17 cognitive complexity (limit 15)"));
    // an allow limit stays off under the forced deny of release and CI builds
    lint_size::set_force_deny(true);
    let a = run(&src);
    lint_size::set_force_deny(false);
    assert_eq!(count(&a, "1604"), 0, "{:?} {:?}", a.warnings, a.errors);
    // `--lint-report` still measures it at the default level (calibration)
    let (w, l) = (world(M, &[("p.cm", &src)]), Limits::default());
    let files = pkg::measure_world(&w, true);
    let vs = lint_size::violations(&files, &|p| pkg::size_limits_of(&w, &l, p).for_report());
    assert!(vs.iter().any(|v| v.rule == Rule::TooComplex && v.item == "f" && v.value == 17), "{:?}", vs);
}

// ----- metric 5: file lines, and what is not counted -----

fn code_file(n: usize) -> String {
    // n code lines in one-line functions
    (0..n).map(|i| format!("fn f{}(): Int = {};\n", i, i)).collect()
}

#[test]
fn file_limit_is_inclusive_and_comments_do_not_count() {
    let mut src = String::from("// a comment\n\n/// doc\n");
    src.push_str(&code_file(500));
    src.push_str("\n// trailing comment\n");
    assert_eq!(metrics(&src).lines, 500);
    assert_eq!(count(&run(&src), "1605"), 0);
    let a = run(&code_file(501));
    assert!(fires(&a, "W", "1605"), "{:?}", a.warnings);
    // `fn f(): Int = e;` is a function since lane 044, so other warnings (exposed items) may come first: search by text
    assert!(a.warnings.iter().any(|w| w.contains("501 lines of code (limit 500)") && w.contains("split the file by topic")), "{:?}", a.warnings);
}

fn examples_block(rows: usize) -> String {
    let mut s = String::from("examples f {\n");
    for i in 0..rows {
        s.push_str(&format!("    {} => {};\n", i, i));
    }
    s.push_str("}\n");
    s
}

#[test]
fn examples_and_test_blocks_are_not_counted_toward_the_file_cap() {
    // 300 code lines plus 40 example rows pass a 300-line cap (DECISIONS 103.35)
    let mut src = code_file(300);
    src.push_str(&examples_block(40));
    src.push_str("test \"t\" {\n    check 1 == 1;\n    check 2 == 2;\n}\n");
    let m = metrics(&src);
    assert_eq!(m.lines, 300);
    let l = limits_with(|s| {
        s.apply("max_file_lines", &Val::Int(300)).unwrap();
        s.apply("max_examples_lines", &Val::Int(100)).unwrap();
    });
    let a = run_with(M, &[("p.cm", &src)], &l);
    assert_eq!(count(&a, "1605"), 0, "{:?}", a.warnings);
    // one more code line fires
    let a = run_with(M, &[("p.cm", &format!("{}fn extra(): Int = 1;\n", src))], &l);
    assert!(fires(&a, "W", "1605"), "{:?}", a.warnings);
}

#[test]
fn examples_hint_fires_past_its_threshold_and_is_never_an_error() {
    let src = format!("fn f(x: Int): Int = x;\n{}", examples_block(19));
    assert_eq!(count(&run(&src), "1607"), 0); // 19 rows + 2 braces/header lines = 21 > 20? see below
    let at = |rows: usize| format!("fn f(x: Int): Int = x;\nexamples f {{\n{}}}\n", (0..rows).map(|i| format!("{} => {};\n", i, i)).collect::<String>());
    // the block counts its header and closing brace: 18 rows = 20 lines passes, 19 rows = 21 lines hints
    assert_eq!(count(&run(&at(18)), "1607"), 0);
    let a = run(&at(19));
    assert!(fires(&a, "H", "1607"), "{:?}", a.warnings);
    assert!(a.warnings.iter().any(|w| w.contains("<name>_test.cm")));
    // never an error: not under strict, not under forced deny
    let strict = limits_with(|s| {
        s.apply("strict", &Val::Bool(true)).unwrap();
    });
    let a = run_with(M, &[("p.cm", &at(30))], &strict);
    assert!(a.errors.is_empty(), "{:?}", a.errors);
    assert!(fires(&a, "H", "1607"));
    // even an explicit deny stays a hint
    let deny = limits_with(|s| {
        s.apply("max_examples_lines_level", &Val::Str("deny".into())).unwrap();
    });
    let a = run_with(M, &[("p.cm", &at(30))], &deny);
    assert!(a.errors.is_empty() && fires(&a, "H", "1607"), "{:?}", a);
    // and it can be switched off
    let off = limits_with(|s| {
        s.apply("max_examples_lines_level", &Val::Str("allow".into())).unwrap();
    });
    assert_eq!(count(&run_with(M, &[("p.cm", &at(30))], &off), "1607"), 0);
}

#[test]
fn test_file_has_its_own_count_and_level() {
    let src = code_file(600); // over the file cap 500, under the test cap 1000
    let l = Limits::default();
    let a = run_with(M, &[("p.cm", &src)], &l);
    assert!(fires(&a, "W", "1605"));
    let a = run_with(M, &[("p_test.cm", &src)], &l);
    assert_eq!(count(&a, "1605"), 0, "{:?}", a.warnings);
    let a = run_with(M, &[("p_test.cm", &code_file(1001))], &l);
    assert!(fires(&a, "W", "1605") && a.warnings.iter().any(|w| w.contains("test file")), "{:?}", a.warnings);
    // its own level: deny the test files only
    let d = limits_with(|s| {
        s.apply("max_test_file_lines_level", &Val::Str("deny".into())).unwrap();
    });
    let a = run_with(M, &[("p_test.cm", &code_file(1001))], &d);
    assert!(fires(&a, "E", "1605"), "{:?}", a.errors);
    let a = run_with(M, &[("p.cm", &code_file(501))], &d);
    assert!(a.errors.is_empty() && fires(&a, "W", "1605"));
}

#[test]
fn generated_files_are_not_counted() {
    let src = format!("// @generated by a tool\n{}", code_file(900));
    assert_eq!(metrics(&src).lines, 0);
    assert_eq!(count(&run(&src), "1605"), 0);
}

// ----- levels, strict, forced deny, per-package configuration -----

#[test]
fn levels_allow_warn_deny() {
    let src = fn_lines("f", 70);
    for (lvl, warn, err) in [("allow", false, false), ("warn", true, false), ("deny", false, true)] {
        let l = limits_with(|s| {
            s.apply("max_fn_lines_level", &Val::Str(lvl.into())).unwrap();
        });
        let a = run_with(M, &[("p.cm", &src)], &l);
        assert_eq!(fires(&a, "W", "1601"), warn, "{} {:?}", lvl, a.warnings);
        assert_eq!(fires(&a, "E", "1601"), err, "{} {:?}", lvl, a.errors);
    }
}

#[test]
fn strict_denies_every_size_limit_of_the_package() {
    let src = format!("{}{}{}", fn_lines("long", 70), nested(5), with_params(7));
    let a = run_with("package = \"p\"\nstrict = true\n", &[("p.cm", &src)], &Limits::default());
    for c in ["1601", "1602", "1603"] {
        assert!(fires(&a, "E", c), "{} {:?}", c, a.errors);
    }
    assert!(a.warnings.iter().all(|w| !w.contains("[W16")), "{:?}", a.warnings);
    // another package without strict stays at warn
    let a = run(&src);
    assert!(a.errors.is_empty());
}

#[test]
fn manifest_limits_override_the_project_per_package() {
    let src = fn_lines("f", 70);
    let m = "package = \"p\"\n[limits]\nmax_fn_lines = 80\n";
    assert_eq!(count(&run_with(m, &[("p.cm", &src)], &Limits::default()), "1601"), 0);
    let m = "package = \"p\"\n[limits]\nmax_fn_lines = 69\nmax_fn_lines_level = \"deny\"\n";
    assert!(fires(&run_with(m, &[("p.cm", &src)], &Limits::default()), "E", "1601"));
    // the project file sets the default, the manifest wins
    let l = pkg::parse_limits("[limits]\nmax_fn_lines = 10\n").unwrap();
    assert!(fires(&run_with(M, &[("p.cm", &src)], &l), "W", "1601"));
    assert_eq!(count(&run_with("package = \"p\"\n[limits]\nmax_fn_lines = 80\n", &[("p.cm", &src)], &l), "1601"), 0);
    // flat keys keep working in the project file
    assert_eq!(pkg::parse_limits("max_exposed = 7\nmax_nesting = 3\n").unwrap().max_exposed, 7);
}

#[test]
fn bad_configuration_is_rejected() {
    assert!(pkg::parse_manifest("package = \"p\"\n[limits]\nmax_fn_lines = \"x\"\n").is_err());
    assert!(pkg::parse_manifest("package = \"p\"\n[limits]\nmax_fn_lines_level = \"loud\"\n").is_err());
    assert!(pkg::parse_manifest("package = \"p\"\n[limits]\nmax_nothing = 3\n").is_err());
    assert!(pkg::parse_manifest("package = \"p\"\n[other]\nx = 3\n").is_err());
    assert!(pkg::parse_limits("[limits]\nmax_params = -1\n").is_err());
}

#[test]
fn the_default_package_is_never_linted() {
    let mut w = World::default();
    w.files.push(SrcFile { path: "m.cm".into(), pkg: pkg::DEFAULT_PKG.into(), text: fn_lines("f", 200), dir: None, ..Default::default() });
    let a = pkg::analyze(&w, &Limits::default());
    assert!(a.warnings.is_empty() && a.errors.is_empty());
}

#[test]
fn forced_deny_makes_release_and_ci_builds_strict() {
    let src = fn_lines("f", 70);
    lint_size::set_force_deny(true);
    let a = run(&src);
    let hint = run(&format!("fn g(x: Int): Int = x;\n{}", examples_block(30)));
    let allowed = run_with(M, &[("p.cm", &src)], &limits_with(|s| {
        s.apply("max_fn_lines_level", &Val::Str("allow".into())).unwrap();
    }));
    lint_size::set_force_deny(false);
    assert!(fires(&a, "E", "1601"), "{:?}", a.errors);
    assert!(hint.errors.is_empty(), "the examples hint is never an error: {:?}", hint.errors);
    assert!(allowed.errors.is_empty(), "an explicit allow stays off");
    assert!(run(&src).errors.is_empty());
}

// ----- the exception form -----

#[test]
fn allow_directive_with_reason_suppresses_one_function() {
    let src = format!("// allow: too_long reason=\"one table, split would hide it\"\n{}{}", fn_lines("f", 70), fn_lines("g", 70));
    let a = run(&src);
    assert_eq!(count(&a, "1601"), 1, "{:?}", a.warnings);
    assert!(a.warnings[0].contains("function `g`"));
    let m = metrics(&src);
    assert_eq!(m.directives.len(), 1);
    assert_eq!(m.directives[0].reason, "one table, split would hide it");
    // the directive can sit above doc comments
    let src = format!("// allow: too_long reason=\"r\"\n/// doc\npub {}", fn_lines("f", 70));
    assert_eq!(count(&run(&src), "1601"), 0);
    // it allows only its own rule
    let src = format!("// allow: too_deep reason=\"r\"\n{}", fn_lines("f", 70));
    assert_eq!(count(&run(&src), "1601"), 1);
}

#[test]
fn allow_directive_also_beats_deny() {
    let src = format!("// allow: too_long reason=\"r\"\n{}", fn_lines("f", 70));
    let a = run_with("package = \"p\"\nstrict = true\n", &[("p.cm", &src)], &Limits::default());
    assert!(a.errors.is_empty(), "{:?}", a.errors);
}

#[test]
fn allow_directive_without_reason_is_an_error() {
    for bad in ["// allow: too_long\n", "// allow: too_long reason=\"\"\n", "// allow: too_long reason=\"  \"\n", "// allow: too_long because\n"] {
        let a = run(&format!("{}{}", bad, fn_lines("f", 70)));
        assert!(fires(&a, "E", "1606"), "{:?}", a);
        assert!(a.warnings.iter().any(|w| w.contains("[W1601]")), "a bad directive allows nothing");
    }
    let a = run(&format!("// allow: too_huge reason=\"x\"\n{}", fn_lines("f", 3)));
    assert!(fires(&a, "E", "1606") && a.errors[0].contains("unknown rule `too_huge`"));
}

#[test]
fn allow_directive_that_attaches_to_nothing_is_reported() {
    let a = run(&format!("// allow: too_long reason=\"r\"\nlet_x\n\n{}", fn_lines("f", 70)));
    assert!(fires(&a, "W", "1609") || a.errors.len() + a.warnings.len() > 0);
    let src = format!("// allow: too_long reason=\"r\"\n\n{}", fn_lines("f", 70)); // a blank line breaks the attachment
    let a = run(&src);
    assert!(a.warnings.iter().any(|w| w.starts_with("warning[W1609]")), "{:?}", a.warnings);
    assert!(a.warnings.iter().any(|w| w.starts_with("warning[W1601]")));
}

#[test]
fn file_rule_directive_applies_to_the_file() {
    let src = format!("// allow: file_too_long reason=\"generated tables\"\n{}", code_file(501));
    assert_eq!(count(&run(&src), "1605"), 0);
}

#[test]
fn report_lists_counts_top_offenders_and_exceptions() {
    let src = format!("// allow: too_long reason=\"table\"\n{}{}", fn_lines("f", 80), fn_lines("g", 70));
    let w = world(M, &[("p.cm", &src)]);
    let files = pkg::measure_world(&w, false);
    let vs = lint_size::violations(&files, &|_| SizeLimits::default());
    let r = lint_size::report(&files, &vs, None);
    assert!(r.contains("package p: 1 files, 2 functions"), "{}", r);
    assert!(r.contains("too_long") && r.contains("top: too_long g=70"), "{}", r);
    assert!(r.contains("allowed: too_long f") && r.contains("reason: table"), "{}", r);
    let d = lint_size::distribution(&files);
    assert!(d.contains("fn lines") && d.contains("p90") && d.contains("passing all four"), "{}", d);
}

// ----- the baseline ratchet -----

fn base(entries: &[(&str, usize)]) -> Baseline {
    Baseline { dir: String::new(), entries: entries.iter().map(|(k, v)| (k.to_string(), *v)).collect() }
}

fn deny_limits(b: Option<Baseline>) -> Limits {
    let mut l = limits_with(|s| {
        s.apply("strict", &Val::Bool(true)).unwrap();
    });
    l.baseline = b;
    l
}

#[test]
fn baseline_new_violation_fails_old_one_passes() {
    let src = format!("{}{}", fn_lines("old", 70), fn_lines("fresh", 70));
    let b = base(&[("too_long:p.cm:old", 70)]);
    let a = run_with(M, &[("p.cm", &src)], &deny_limits(Some(b)));
    assert_eq!(a.errors.len(), 1, "{:?}", a.errors);
    assert!(a.errors[0].contains("function `fresh`"));
    // without the baseline both fail
    assert_eq!(run_with(M, &[("p.cm", &src)], &deny_limits(None)).errors.len(), 2);
}

#[test]
fn baseline_tolerates_no_growth() {
    let b = base(&[("too_long:p.cm:old", 70)]);
    assert!(run_with(M, &[("p.cm", &fn_lines("old", 70))], &deny_limits(Some(b.clone()))).errors.is_empty());
    assert!(run_with(M, &[("p.cm", &fn_lines("old", 65))], &deny_limits(Some(b.clone()))).errors.is_empty());
    let a = run_with(M, &[("p.cm", &fn_lines("old", 71))], &deny_limits(Some(b)));
    assert_eq!(a.errors.len(), 1, "growth past the recorded value is an error: {:?}", a.errors);
}

#[test]
fn baseline_fixed_entry_is_reported_and_update_shrinks_it() {
    let b = base(&[("too_long:p.cm:old", 70), ("too_long:p.cm:gone", 90)]);
    let a = run_with(M, &[("p.cm", &fn_lines("old", 62))], &deny_limits(Some(b.clone())));
    assert!(a.errors.is_empty());
    assert!(a.warnings.iter().any(|w| w.contains("[W1608]") && w.contains("gone")), "{:?}", a.warnings);
    assert!(a.warnings.iter().any(|w| w.contains("[W1608]") && w.contains("improved from 70 to 62")), "{:?}", a.warnings);
    // update: gone is removed, old drops to 62
    let w = world(M, &[("p.cm", &fn_lines("old", 62))]);
    let files = pkg::measure_world(&w, false);
    let vs = lint_size::violations(&files, &|_| SizeLimits::default());
    let next = lint_size::shrink_baseline(&b, &vs, &|_| false).expect("shrinks");
    assert_eq!(next.entries.len(), 1);
    assert_eq!(next.entries["too_long:p.cm:old"], 62);
    // fully fixed: the entry disappears
    let w = world(M, &[("p.cm", &fn_lines("old", 40))]);
    let files = pkg::measure_world(&w, false);
    let vs = lint_size::violations(&files, &|_| SizeLimits::default());
    assert!(lint_size::shrink_baseline(&b, &vs, &|_| false).unwrap().entries.is_empty());
}

#[test]
fn baseline_update_refuses_growth_and_new_violations() {
    let b = base(&[("too_long:p.cm:old", 70)]);
    for src in [fn_lines("old", 75), format!("{}{}", fn_lines("old", 70), fn_lines("fresh", 61))] {
        let w = world(M, &[("p.cm", &src)]);
        let files = pkg::measure_world(&w, false);
        let vs = lint_size::violations(&files, &|_| SizeLimits::default());
        let err = lint_size::shrink_baseline(&b, &vs, &|_| false).unwrap_err();
        assert_eq!(err.len(), 1, "{:?}", err);
    }
}

// Lane 433 (B-940, D4): a baseline entry of a rule that is off for its package is neither reported nor dropped.

/// `f` has cognitive complexity 3 (if, else if, else), below the limit of 15.
const F3: &str = "fn f(x: Int, y: Int): Int {\n    if x > 0 { 1 } else if y > 0 { 2 } else { 3 }\n}\n";

#[test]
fn baseline_entry_of_a_rule_that_is_off_is_not_reported_fixed() {
    assert_eq!(metrics(F3).fns[0].cognitive, 3);
    let b = base(&[("too_complex:p.cm:f", 20), ("too_complex:gone.cm:g", 20), ("too_long:gone.cm:h", 90)]);
    let mut l = Limits::default();
    l.baseline = Some(b.clone());
    let a = run_with(M, &[("p.cm", F3)], &l);
    let fixed = |a: &Analysis, key: &str| a.warnings.iter().any(|w| w.contains("[W1608]") && w.contains(key));
    assert!(!fixed(&a, "too_complex:p.cm:f"), "the cognitive rule is off by default: {:?}", a.warnings);
    assert!(fixed(&a, "too_complex:gone.cm:g"), "a deleted file entry is stale and reported W1608 (B-1632): {:?}", a.warnings);
    assert!(fixed(&a, "too_long:gone.cm:h"), "an entry of a rule that is on is still reported: {:?}", a.warnings);
    // the rule on (warn, limit 2): the old behaviour, the entry improved from 20 to 3
    let on = "package = \"p\"\n[limits]\nmax_cognitive_level = \"warn\"\nmax_cognitive = 2\n";
    let a = run_with(on, &[("p.cm", F3)], &l);
    assert!(a.warnings.iter().any(|w| w.contains("[W1608]") && w.contains("improved from 20 to 3")), "{:?}", a.warnings);
}

#[test]
fn baseline_update_keeps_the_entry_of_a_rule_that_is_off() {
    let b = base(&[("too_complex:p.cm:f", 20), ("too_long:p.cm:old", 70), ("too_long:p.cm:gone", 90)]);
    let src = format!("{}{}", F3, fn_lines("old", 62));
    let w = world(M, &[("p.cm", &src)]);
    let files = pkg::measure_world(&w, false);
    let vs = lint_size::violations(&files, &|_| SizeLimits::default());
    let off = |k: &str| lint_size::entry_rule_off(&b, k, &files, &|_| SizeLimits::default());
    let next = lint_size::shrink_baseline(&b, &vs, &off).expect("shrinks");
    assert_eq!(next.entries["too_complex:p.cm:f"], 20, "the entry of the rule that is off stays as it was: {:?}", next.entries);
    assert_eq!(next.entries["too_long:p.cm:old"], 62);
    assert!(!next.entries.contains_key("too_long:p.cm:gone"), "a fixed entry of a rule that is on is still removed");
    assert_eq!(next.entries.len(), 2);
}

#[test]
fn baseline_init_records_only_rules_that_are_on() {
    let mut chain = String::from("if x == 0 { 0 }");
    for i in 1..17 {
        chain.push_str(&format!(" else if x == {} {{ {} }}", i, i));
    }
    let src = format!("fn f(x: Int, y: Int): Int {{\n{}\n}}\n{}", chain, fn_lines("long", 70));
    let w = world(M, &[("p.cm", &src)]);
    let files = pkg::measure_world(&w, false);
    let vs = lint_size::violations(&files, &|_| SizeLimits::default());
    let b = lint_size::initial_baseline("", &vs);
    assert_eq!(b.entries.keys().map(String::as_str).collect::<Vec<_>>(), ["too_long:p.cm:long"], "default level: no cognitive entry");
    let vs = lint_size::violations(&files, &|_| {
        let mut l = SizeLimits::default();
        l.apply("max_cognitive_level", &Val::Str("warn".into())).unwrap();
        l
    });
    let b = lint_size::initial_baseline("", &vs);
    assert_eq!(b.entries["too_complex:p.cm:f"], 17, "at level warn the cognitive entry is written: {:?}", b.entries);
    assert_eq!(b.entries.len(), 2);
}

#[test]
fn baseline_file_round_trips() {
    let b = base(&[("too_long:std/json.cm:parse", 74), ("file_too_long:std/data.cm:*", 866)]);
    let again = Baseline::parse("", &b.render()).unwrap();
    assert_eq!(again.entries, b.entries);
    assert!(Baseline::parse("", "\"k\" = x\n").is_err());
}

#[test]
fn rule_names_and_codes_are_stable() {
    let names: Vec<&str> = lint_size::RULES.iter().map(|r| r.name()).collect();
    assert_eq!(names, ["too_long", "too_deep", "too_many_params", "too_complex", "file_too_long", "test_file_too_long", "examples_long"]);
    assert_eq!(Rule::TooLong.code(), "1601");
    assert_eq!(Level::Deny > Level::Warn, true);
}

// ----- the real packages -----

fn repo(rel: &str) -> String {
    format!("{}/../{}", env!("CARGO_MANIFEST_DIR"), rel)
}

#[test]
fn std_and_broker_pass_at_the_defaults_with_reasoned_exceptions() {
    for entry in ["broker/broker.cm", "broker/broker_std.cm", "std/json.cm"] {
        let (w, l) = pkg::load(&repo(entry)).expect("load");
        let a = pkg::analyze(&w, &l);
        let mine: Vec<&String> = a.warnings.iter().chain(a.errors.iter()).filter(|m| m.contains("[W16") || m.contains("[E16") || m.contains("[H16")).collect();
        assert!(mine.is_empty(), "{}: {:?}", entry, mine);
    }
}

#[test]
fn a_seeded_long_function_in_std_fails_under_deny() {
    let (w, mut l) = pkg::load(&repo("broker/broker_std.cm")).expect("load");
    let mut w = w;
    let std_file = w.files.iter_mut().find(|f| f.pkg == "std").expect("a std file");
    std_file.text.push_str(&fn_lines("seeded_long_function", 90));
    assert!(pkg::analyze(&w, &l).errors.iter().all(|e| !e.contains("seeded_long_function")), "warn by default");
    l.size.apply("max_fn_lines_level", &Val::Str("deny".into())).unwrap();
    let a = pkg::analyze(&w, &l);
    assert!(a.errors.iter().any(|e| e.starts_with("error[E1601]") && e.contains("seeded_long_function")), "{:?}", a.errors);
}

#[test]
fn allow_directive_inside_multiline_string_literal_is_ignored() {
    let src = concat!(
        "fn f(): Str {\n",
        "    let s = \"line 1 \\\"\n",
        "// allow: too_long\n",
        "    // allow: unknown_rule reason=\"ignored\"\n",
        "line 4\";\n",
        "    s\n",
        "}\n",
    );
    let m = metrics(src);
    assert!(m.bad_directives.is_empty(), "{:?}", m.bad_directives);
    assert!(m.directives.is_empty(), "{:?}", m.directives);
    assert!(m.orphan_directives.is_empty(), "{:?}", m.orphan_directives);
    let a = run(src);
    assert!(a.errors.is_empty(), "{:?}", a.errors);
    assert!(a.warnings.is_empty(), "{:?}", a.warnings);
    assert!(lint_size::directive_errors([("m.cm", src)].into_iter()).is_empty());

    // After a string closed by an escaped backslash + quote, a real comment directive still fires E1606.
    let real_bad = format!(
        "fn g(): Str {{\n    let s = \"ok \\\\\";\n    s\n}}\n// allow: too_long\n{}",
        fn_lines("h", 3)
    );
    let a = run(&real_bad);
    assert!(fires(&a, "E", "1606"), "{:?}", a.errors);
    assert_eq!(lint_size::directive_errors([("m.cm", real_bad.as_str())].into_iter()).len(), 1);
}

#[test]
fn allow_directive_with_extra_or_missing_whitespace_reports_e1606() {
    for bad in [
        "//  allow: too_long reason=\"r\"\n",
        "//allow: too_long reason=\"r\"\n",
        "//\tallow: too_long reason=\"r\"\n",
        "// allow : too_long reason=\"r\"\n",
        "//  allow: too_long\n",
    ] {
        let src = format!("{}{}", bad, fn_lines("f", 70));
        let a = run(&src);
        assert!(fires(&a, "E", "1606"), "for {:?}: {:?}", bad, a);
        assert!(a.warnings.iter().any(|w| w.contains("[W1601]")), "for {:?}: malformed directive must allow nothing: {:?}", bad, a.warnings);
        assert_eq!(lint_size::directive_errors([("m.cm", src.as_str())].into_iter()).len(), 1, "for {:?}", bad);
    }

    // Doc comments mentioning `allow:` are not directives; valid `// allow:` still works.
    let ok = format!("/// allow: docs example\n// allow: too_long reason=\"r\"\n{}", fn_lines("f", 70));
    let a = run(&ok);
    assert!(a.errors.is_empty(), "{:?}", a.errors);
    assert_eq!(count(&a, "1601"), 0, "{:?}", a.warnings);
}

#[test]
fn baseline_init_without_manifest_does_not_write_to_repo_root_and_second_init_names_existing_path() {
    let root = std::env::temp_dir().join(format!("caiman_b1517_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(root.join("caiman-lint.toml"), "max_fn_lines = 60\n").unwrap();
    let plain = sub.join("plain.cm");
    std::fs::write(&plain, fn_lines("f", 70)).unwrap();

    let args = |mode: &str, p: &std::path::Path| vec![mode.to_string(), p.to_string_lossy().into_owned()];
    let err = crate::lint_cli::run_baseline(&args("init", &plain)).expect_err("manifest-less file must refuse");
    assert!(err.contains("caiman.toml"), "{}", err);
    assert!(!root.join(lint_size::BASELINE_FILE).exists(), "must never write baseline into repo/lint root");
    assert!(!sub.join(lint_size::BASELINE_FILE).exists(), "must not write beside manifest-less file");

    // A manifest-less entry file that imports a manifested package (`lib.m`) must still refuse and not touch the root baseline.
    let lib_dir = sub.join("lib");
    std::fs::create_dir_all(&lib_dir).unwrap();
    std::fs::write(lib_dir.join("caiman.toml"), "package = \"lib\"\nexposes = [\"helper\"]\n").unwrap();
    std::fs::write(lib_dir.join("m.cm"), "pub fn helper(): Int { 1 }\n").unwrap();
    let imp_plain = sub.join("imp_plain.cm");
    std::fs::write(&imp_plain, format!("import lib.m;\n{}", fn_lines("f", 70))).unwrap();
    let imp_err = crate::lint_cli::run_baseline(&args("init", &imp_plain)).expect_err("manifest-less importer must refuse");
    assert!(imp_err.contains("caiman.toml"), "{}", imp_err);
    assert!(!root.join(lint_size::BASELINE_FILE).exists(), "must never write baseline into repo/lint root when importing a manifested package");

    // A package with a manifest writes a baseline on first init and emits a diagnostic naming it on second init.
    let pkg_dir = root.join("pkg");
    std::fs::create_dir_all(&pkg_dir).unwrap();
    std::fs::write(pkg_dir.join("caiman.toml"), "package = \"p\"\n").unwrap();
    let pkg_cm = pkg_dir.join("p.cm");
    std::fs::write(&pkg_cm, fn_lines("f", 70)).unwrap();

    let first = crate::lint_cli::run_baseline(&args("init", &pkg_cm)).expect("first init succeeds");
    assert!(first.contains("1 entries"), "{}", first);
    let second = crate::lint_cli::run_baseline(&args("init", &pkg_cm)).expect_err("second init refuses");
    assert!(second.contains(lint_size::BASELINE_FILE) && second.contains("exists"), "{}", second);
    // `update` on a manifest-less file also refuses cleanly without touching the root baseline.
    let upd_err = crate::lint_cli::run_baseline(&args("update", &plain)).expect_err("manifest-less update must refuse");
    assert!(upd_err.contains("caiman.toml"), "{}", upd_err);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn baseline_deleted_file_entry_of_off_by_default_rule_is_reported_and_dropped() {
    let b = base(&[("too_complex:p.cm:f", 20), ("too_complex:gone.cm:g", 20)]);
    let mut l = Limits::default();
    l.baseline = Some(b.clone());

    // Default limits: existing `p.cm` stays silent (`too_complex` is off), deleted `gone.cm` reports W1608.
    let a = run_with(M, &[("p.cm", F3)], &l);
    assert!(!a.warnings.iter().any(|w| w.contains("[W1608]") && w.contains("too_complex:p.cm:f")), "{:?}", a.warnings);
    assert!(a.warnings.iter().any(|w| w.contains("[W1608]") && w.contains("too_complex:gone.cm:g")), "{:?}", a.warnings);

    // `strict = true` package: deleted `gone.cm` also reports W1608 and is dropped by update.
    let strict_m = "package = \"p\"\nstrict = true\n";
    let a_strict = run_with(strict_m, &[("p.cm", F3)], &l);
    assert!(a_strict.warnings.iter().any(|w| w.contains("[W1608]") && w.contains("too_complex:gone.cm:g")), "{:?}", a_strict.warnings);

    let w = world(M, &[("p.cm", F3)]);
    let files = pkg::measure_world(&w, false);
    let vs = lint_size::violations(&files, &|_| SizeLimits::default());
    let off = |k: &str| lint_size::entry_rule_off(&b, k, &files, &|_| SizeLimits::default());
    let next = lint_size::shrink_baseline(&b, &vs, &off).expect("shrinks");
    assert_eq!(next.entries.get("too_complex:p.cm:f").copied(), Some(20), "existing file's off-rule entry stays: {:?}", next.entries);
    assert!(!next.entries.contains_key("too_complex:gone.cm:g"), "deleted file's entry must be dropped: {:?}", next.entries);
}
