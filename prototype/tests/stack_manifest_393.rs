//! Lane 393 (B-478, DECISIONS 117.393 D5): the C stack budget is a number in the manifest of the entry package
//! (`stack_mb = N`, MiB), the environment variable `CAIMAN_STACK_MB` stays the override, and the default stays 128.
//! Each case writes its package into `scratch/stack_manifest_393/<case>/` at run time (git-ignored; no `.cm` file joins the
//! tree, DECISIONS 117.54), emits the C, compiles it with gcc -O2 and runs it where the case needs to.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const MSG: &str = "manifest key `stack_mb` must be a whole number of MiB from 1 to 1048576";

fn case_dir(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("scratch").join("stack_manifest_393").join(name);
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).expect("case dir");
    d
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
    fs::write(path, text).expect("write");
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn report(o: &Output) -> String {
    format!("exit {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}", o.status.code(), text(&o.stdout), text(&o.stderr))
}

const DEEP_APP: &str = "fn sum(n: Int): Int { if n == 0 { 0 } else { n + sum(n - 1) } }\npub fn main() { print(\"sum\", sum(1000000)); }\n";

/// A one-package program: `app/caiman.toml` with `extra` lines, and `app/main.cm` with a 1,000,000-deep recursion.
fn single(name: &str, extra: &str) -> PathBuf {
    let d = case_dir(name);
    write(&d.join("app/caiman.toml"), &format!("package = \"app\"\nlayer = 1\nexposes = [\"main\"]\n{}\n", extra));
    write(&d.join("app/main.cm"), DEEP_APP);
    d.join("app/main.cm")
}

fn emit(entry: &Path) -> (Output, PathBuf) {
    let c = entry.with_extension("c");
    let _ = fs::remove_file(&c);
    let o = Command::new(BIN).arg("--emit-c").arg(entry).arg("-o").arg(&c).output().expect("emit");
    (o, c)
}

/// Emits, compiles and returns the binary.
fn build(entry: &Path) -> (PathBuf, String) {
    let (o, c) = emit(entry);
    assert!(o.status.success(), "emit failed: {}", report(&o));
    let ctext = fs::read_to_string(&c).expect("emitted C");
    let exe = entry.with_extension("bin");
    let g = Command::new("gcc").args(["-O2", "-o"]).arg(&exe).arg(&c).arg("-lm").output().expect("gcc");
    assert!(g.status.success(), "gcc failed: {}", report(&g));
    (exe, ctext)
}

fn run(exe: &Path, env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(exe);
    cmd.env_remove("CAIMAN_STACK_MB");
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.output().expect("run")
}

/// The `#define RT_STACK_MB_DEFAULT` lines of an emitted C file, in order, each with its byte offset.
fn defines(c: &str) -> Vec<(usize, String)> {
    c.match_indices("#define RT_STACK_MB_DEFAULT").map(|(i, _)| (i, c[i..].lines().next().unwrap_or("").to_string())).collect()
}

#[test]
fn no_key_emits_no_define_and_a_million_deep_recursion_returns() {
    let entry = single("no_key", "");
    let (exe, c) = build(&entry);
    // The runtime's own guarded default is the only define.
    let d = defines(&c);
    assert_eq!(d.len(), 1, "defines: {:?}", d);
    assert_eq!(d[0].1, "#define RT_STACK_MB_DEFAULT 128");
    let r = run(&exe, &[]);
    assert!(r.status.success(), "{}", report(&r));
    assert!(text(&r.stdout).contains("sum 500000500000"), "{}", report(&r));
}

#[test]
fn stack_mb_two_defines_the_budget_and_the_recursion_stops_with_the_error() {
    let entry = single("two", "stack_mb = 2");
    let (exe, c) = build(&entry);
    let d = defines(&c);
    assert_eq!(d.first().map(|x| x.1.as_str()), Some("#define RT_STACK_MB_DEFAULT 2"), "defines: {:?}", d);
    // It comes ahead of the runtime's own guarded one.
    let guard = c.find("#ifndef RT_STACK_MB_DEFAULT").expect("the runtime guards its default");
    assert!(d[0].0 < guard, "the manifest define must precede the guard");
    let r = run(&exe, &[]);
    assert_eq!(r.status.code(), Some(1), "{}", report(&r));
    assert!(text(&r.stderr).contains("recursion too deep in"), "{}", report(&r));
}

#[test]
fn the_environment_variable_wins_over_the_manifest() {
    let entry = single("env_wins", "stack_mb = 2");
    let (exe, _c) = build(&entry);
    let r = run(&exe, &[("CAIMAN_STACK_MB", "512")]);
    assert!(r.status.success(), "{}", report(&r));
    assert!(text(&r.stdout).contains("sum 500000500000"), "{}", report(&r));
}

#[test]
fn a_dependency_package_key_is_ignored() {
    let d = case_dir("dep_ignored");
    write(&d.join("app/caiman.toml"), "package = \"app\"\nlayer = 2\ndepends = [\"dep\"]\nexposes = [\"main\"]\nshared = [\"dep\"]\n");
    write(&d.join("app/main.cm"), "import dep.dep;\n\npub fn main() { print(\"sum\", deep(1000000)); }\n");
    write(&d.join("dep/caiman.toml"), "package = \"dep\"\nlayer = 1\nexposes = [\"deep\"]\nstack_mb = 2\n");
    write(&d.join("dep/dep.cm"), "pub fn deep(n: Int): Int { if n == 0 { 0 } else { n + deep(n - 1) } }\n");
    let (exe, c) = build(&d.join("app/main.cm"));
    assert_eq!(defines(&c).len(), 1, "only the runtime's own define: {:?}", defines(&c));
    let r = run(&exe, &[]);
    assert!(r.status.success(), "{}", report(&r));
    assert!(text(&r.stdout).contains("sum 500000500000"), "{}", report(&r));
}

#[test]
fn bad_values_are_exit_2_with_the_message_and_emit_nothing() {
    for (i, bad) in ["0", "-3", "1048577", "\"128MiB\"", "2.5"].iter().enumerate() {
        let entry = single(&format!("bad_{}", i), &format!("stack_mb = {}", bad));
        let (o, c) = emit(&entry);
        assert_eq!(o.status.code(), Some(2), "value {}: {}", bad, report(&o));
        assert!(text(&o.stderr).contains(MSG), "value {}: {}", bad, report(&o));
        assert!(!c.exists(), "value {}: nothing may be emitted", bad);
    }
}

#[test]
fn the_edges_of_the_range_are_accepted() {
    for ok in ["1", "1048576"] {
        let entry = single(&format!("edge_{}", ok), &format!("stack_mb = {}", ok));
        let (o, c) = emit(&entry);
        assert!(o.status.success(), "value {}: {}", ok, report(&o));
        let ctext = fs::read_to_string(&c).expect("emitted C");
        assert_eq!(defines(&ctext).first().map(|x| x.1.clone()), Some(format!("#define RT_STACK_MB_DEFAULT {}", ok)));
    }
}

#[test]
fn the_split_emit_carries_the_define_and_the_asan_runtime_text() {
    // `--emit-c-split` turns each plain `static` line of the runtime into a global (cgen split_runtime): a runtime line it cannot
    // read (a `static` function that is not `inline`) panics, whatever the program. The manifest define must reach rt.h too.
    let entry = single("split", "stack_mb = 2");
    let out = entry.parent().expect("dir").join("split_out");
    let o = Command::new(BIN).arg("--emit-c-split").arg(&entry).arg("--out-dir").arg(&out).arg("--chunk-fns").arg("4").output().expect("split emit");
    assert!(o.status.success(), "{}", report(&o));
    let rt = fs::read_to_string(out.join("rt.h")).expect("rt.h");
    let d = defines(&rt);
    assert_eq!(d.first().map(|x| x.1.as_str()), Some("#define RT_STACK_MB_DEFAULT 2"), "defines: {:?}", d);
}
