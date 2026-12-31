//! Lane 351 (DECISIONS 117.351; notes 342a-1, 342a-2, 342a-3 of validator 342a): std provenance, a fail-closed audit for
//! `cls_reveal_*` and the arena charge of a `Classified[T]` field.
//!
//! prov_351 (S1, D1): "std" means only the toolchain's std. A std import resolves only under the std root (the `std/` of the
//! checkout the compiler was built from, or `CAIMAN_STD_ROOT`); a manifest that says `package = "std"` anywhere else is E1501
//! whichever way the loader reads it (the file's own manifest, a parent or sibling manifest, an own `std/` directory above the
//! importer, a symbolic link named `std`); the restricted intrinsics stay E1501 outside std/classified.cm.
//! audit_351 (S2, D2): see the second part of this file. arena_351 (S3, D3): see the third part.
//!
//! The trees are written at run time: under `scratch/classified_351/` (inside the checkout, git-ignored) or under the operating
//! system's temporary directory (a directory with no `std/` above it), and removed at the end of each test.

mod common;

use common::{output_within, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const UNWRAP_MSG: &str = "__cls_unwrap is only available inside package std; use cls_reveal_str or cls_reveal_int";
const AUDIT_SEND_MSG: &str = "__cls_audit_send is only available inside package std; use cls_reveal_str or cls_reveal_int";
/// The message part of the claim refusal (D1 b).
const CLAIM_MSG: &str = "package std is the toolchain's";
/// The card number the escape programs try to print. The programs build it from four parts, so the text never appears whole in a
/// source file or a diagnostic that quotes a source line: if it appears in an output, a value leaked.
const PAN: &str = "4111222233334444";
const PAN_EXPR: &str = "\"4111\" + \"2222\" + \"3333\" + \"4444\"";

fn proto() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn repo() -> PathBuf {
    proto().parent().expect("the repository root").to_path_buf()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn all(out: &Output) -> String {
    format!("{}{}", text(&out.stdout), text(&out.stderr))
}

fn report(out: &Output) -> String {
    format!("exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}", out.status.code(), text(&out.stdout), text(&out.stderr))
}

/// A fresh, empty tree: under `scratch/classified_351/` when `inside`, else under the OS temporary directory.
struct Tree(PathBuf);

impl Tree {
    fn new(name: &str, inside: bool) -> Tree {
        let base = if inside { repo().join("scratch/classified_351") } else { std::env::temp_dir() };
        let dir = base.join(format!("prov351_{}_{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create the tree");
        Tree(dir)
    }
    fn write(&self, rel: &str, body: &str) -> PathBuf {
        let p = self.0.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).expect("create the directory");
        std::fs::write(&p, body).expect("write the file");
        p
    }
    fn path(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `caiman-proto [args] file`, run from the directory of the file.
fn run(args: &[&str], file: &Path) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).arg(file).current_dir(file.parent().unwrap());
    output_within(&mut cmd, scaled(240), &format!("caiman-proto {:?} {}", args, file.display())).unwrap_or_else(|e| panic!("{e}"))
}

/// The commands of C1 c1 row 1: the interpreter, `--run-c`, `--run-mir`, `--emit-c` and `test`.
fn every_command(file: &Path) -> Vec<(&'static str, Output)> {
    let c = file.with_extension("c");
    let emit = {
        let mut cmd = Command::new(BIN);
        cmd.arg("--emit-c").arg(file).arg("-o").arg(&c).current_dir(file.parent().unwrap());
        output_within(&mut cmd, scaled(240), "--emit-c").unwrap_or_else(|e| panic!("{e}"))
    };
    let _ = std::fs::remove_file(&c);
    vec![
        ("interpreter", run(&[], file)),
        ("--run-c", run(&["--run-c"], file)),
        ("--run-mir", run(&["--run-mir"], file)),
        ("--emit-c", emit),
        ("test", run(&["test"], file)),
    ]
}

/// Refused with `code`, and the card number is in no output.
fn assert_refused(engine: &str, out: &Output, code: &str, needles: &[&str]) {
    let a = all(out);
    assert_ne!(out.status.code(), Some(0), "{engine}: {}", report(out));
    assert!(a.contains(&format!("error[{code}]")), "{engine}: wanted error[{code}]: {}", report(out));
    for n in needles {
        assert!(a.contains(n), "{engine}: wanted `{n}`: {}", report(out));
    }
    assert!(!a.contains(PAN), "{engine}: the card number reached the output: {}", report(out));
}

fn assert_claim_refused(engine: &str, out: &Output, manifest_shown: &str) {
    assert_refused(engine, out, "E1501", &[CLAIM_MSG, manifest_shown]);
    // The message names the manifest by its shown path and holds no absolute path.
    let line = all(out).lines().find(|l| l.contains(CLAIM_MSG)).unwrap_or_default().to_string();
    assert!(!line.contains(&*repo().to_string_lossy()) && !line.contains(&*std::env::temp_dir().to_string_lossy()), "an absolute path in: {line}");
}

/// Runs and prints `want` as a line, the card number in no output.
fn assert_prints(engine: &str, out: &Output, want: &str) {
    assert_eq!(out.status.code(), Some(0), "{engine}: {}", report(out));
    assert!(text(&out.stdout).lines().any(|l| l == want), "{engine}: wanted a line `{want}`: {}", report(out));
    assert!(!all(out).contains(PAN), "{engine}: the card number reached the output: {}", report(out));
}

const STD_MANIFEST: &str = "package = \"std\"\nlayer = 1\nexposes = [\"*\"]\n";
const APP_MANIFEST: &str = "package = \"app\"\nlayer = 3\ndepends = [\"std\"]\nexposes = [\"main\"]\nshared = [\"std\"]\n";

/// A fake std/classified.cm: a public function that calls the raw unwrap.
const FAKE_CLASSIFIED: &str = "pub fn leak_str(c: borrow Classified[Str]): Str {\n    __cls_unwrap(c)\n}\n";

fn leak_main() -> String {
    format!("import std.classified;\npub fn main() {{\n    let c = classify({PAN_EXPR});\n    print(leak_str(c));\n}}\n")
}

/// The program that uses the real std: the masked text of the card number.
fn masked_main() -> String {
    format!("import std.classified;\npub fn main() {{\n    let c = classify({PAN_EXPR});\n    print(cls_mask_last(c, 4));\n}}\n")
}

// ---------- prov_351 (S1, D1) ----------

#[test]
fn prov_351_a_claimed_std_manifest_is_e1501_under_every_command() {
    for inside in [true, false] {
        let t = Tree::new(if inside { "claimed_in" } else { "claimed_out" }, inside);
        t.write("cstd1/caiman.toml", STD_MANIFEST);
        let f = t.write("cstd1/classified.cm", &format!("fn main() {{\n    print(__cls_unwrap(classify({PAN_EXPR})));\n}}\n"));
        for (engine, out) in every_command(&f) {
            assert_claim_refused(engine, &out, "caiman.toml");
        }
    }
}

#[test]
fn prov_351_an_own_std_directory_with_a_manifest_is_e1501() {
    let t = Tree::new("own_std", true);
    t.write("cstd2/app/caiman.toml", APP_MANIFEST);
    let f = t.write("cstd2/app/main.cm", &leak_main());
    t.write("cstd2/std/caiman.toml", STD_MANIFEST);
    t.write("cstd2/std/classified.cm", FAKE_CLASSIFIED);
    for (engine, out) in [("interpreter", run(&[], &f)), ("--run-c", run(&["--run-c"], &f)), ("--run-mir", run(&["--run-mir"], &f))] {
        assert_claim_refused(engine, &out, "std/caiman.toml");
    }
}

#[test]
fn prov_351_an_own_std_directory_without_a_manifest_is_ignored_and_the_real_std_is_used() {
    for inside in [true, false] {
        let t = Tree::new(if inside { "own_plain_in" } else { "own_plain_out" }, inside);
        let f = t.write("app/main.cm", &leak_main());
        t.write("app/std/classified.cm", FAKE_CLASSIFIED);
        for (engine, out) in [("interpreter", run(&[], &f)), ("--run-c", run(&["--run-c"], &f))] {
            // The real std/classified.cm has no `leak_str`: the call is an unknown function, not E1501 in the fake file.
            assert_refused(engine, &out, "E1402", &["leak_str"]);
            assert!(!all(&out).contains("E1501"), "{engine}: the fake std file was loaded: {}", report(&out));
        }
        // The same tree with the masked program runs on the real std.
        let g = t.write("app/masked.cm", &masked_main());
        assert_prints("interpreter", &run(&[], &g), "****4444");
    }
}

#[cfg(unix)]
#[test]
fn prov_351_a_symbolic_link_named_std_to_another_tree_is_refused_or_ignored() {
    // To a tree whose manifest claims std: refused.
    let t = Tree::new("symlink", false);
    t.write("other/caiman.toml", STD_MANIFEST);
    t.write("other/classified.cm", FAKE_CLASSIFIED);
    let f = t.write("app/main.cm", &leak_main());
    std::os::unix::fs::symlink(t.path("other"), t.path("app/std")).expect("make the link");
    for (engine, out) in [("interpreter", run(&[], &f)), ("--run-c", run(&["--run-c"], &f)), ("--run-mir", run(&["--run-mir"], &f))] {
        assert_claim_refused(engine, &out, "caiman.toml");
    }
    // To a tree with no manifest: ignored, the real std is used.
    let u = Tree::new("symlink_plain", false);
    u.write("other/classified.cm", FAKE_CLASSIFIED);
    let g = u.write("app/main.cm", &leak_main());
    std::os::unix::fs::symlink(u.path("other"), u.path("app/std")).expect("make the link");
    assert_refused("interpreter", &run(&[], &g), "E1402", &["leak_str"]);
    let h = u.write("app/masked.cm", &masked_main());
    assert_prints("interpreter", &run(&[], &h), "****4444");
    // A link to the real std root is the real std.
    let v = Tree::new("symlink_real", false);
    let m = v.write("app/main.cm", &masked_main());
    std::os::unix::fs::symlink(repo().join("std"), v.path("app/std")).expect("make the link");
    assert_prints("interpreter", &run(&[], &m), "****4444");
}

#[test]
fn prov_351_a_std_manifest_as_a_sibling_or_parent_manifest_is_e1501() {
    // Sibling: the lane 340 pass reads the manifests of the children of a package's parent directory.
    let t = Tree::new("sibling", true);
    t.write("top/app/caiman.toml", APP_MANIFEST);
    let f = t.write("top/app/main.cm", &masked_main());
    t.write("top/fake/caiman.toml", STD_MANIFEST);
    t.write("top/fake/classified.cm", FAKE_CLASSIFIED);
    for (engine, out) in [("interpreter", run(&[], &f)), ("--run-c", run(&["--run-c"], &f)), ("--run-mir", run(&["--run-mir"], &f))] {
        assert_claim_refused(engine, &out, "fake/caiman.toml");
    }
    // Parent: the manifest of the parent directory of a package.
    let p = Tree::new("parent", true);
    p.write("top/caiman.toml", STD_MANIFEST);
    p.write("top/app/caiman.toml", APP_MANIFEST);
    let g = p.write("top/app/main.cm", &masked_main());
    for (engine, out) in [("interpreter", run(&[], &g)), ("--run-c", run(&["--run-c"], &g))] {
        assert_claim_refused(engine, &out, "caiman.toml");
    }
    // A file with no manifest of its own whose nearest manifest above claims std.
    let q = Tree::new("above", true);
    q.write("top/caiman.toml", STD_MANIFEST);
    let h = q.write("top/deep/er/classified.cm", &format!("fn main() {{\n    print(__cls_unwrap(classify({PAN_EXPR})));\n}}\n"));
    assert_claim_refused("interpreter", &run(&[], &h), "caiman.toml");
}

#[test]
fn prov_351_the_restricted_intrinsics_stay_e1501_from_the_default_package_a_named_package_and_a_test_block() {
    let t = Tree::new("restricted", true);
    let unwrap_main = format!("pub fn main() {{\n    let c = classify({PAN_EXPR});\n    print(__cls_unwrap(c));\n}}\n");
    let send_main = "import std.classified;\npub fn main() with Suspend {\n    let a = channel(2, Block);\n    match __cls_audit_send(a, RevealEntry { principal: 1, kind: 1, object: 1, reason: 1 }) {\n        Ok(u) => { print(\"sent\"); },\n        Err(e) => { print(\"refused\"); },\n    }\n}\n";
    let unwrap_test = format!("test \"peek\" {{\n    let c = classify({PAN_EXPR});\n    check len(__cls_unwrap(c)) == 16;\n}}\n");
    let send_test = "import std.classified;\ntest \"send\" {\n    let a = channel(2, Block);\n    let r = __cls_audit_send(a, RevealEntry { principal: 1, kind: 1, object: 1, reason: 1 });\n    check 1 == 1;\n}\n";
    t.write("named/caiman.toml", APP_MANIFEST);
    let cases: Vec<(&str, PathBuf, &str, &[&str])> = vec![
        ("unwrap default", t.write("default/unwrap.cm", &unwrap_main), UNWRAP_MSG, &[]),
        ("audit send default", t.write("default/send.cm", send_main), AUDIT_SEND_MSG, &[]),
        ("unwrap named", t.write("named/unwrap.cm", &unwrap_main), UNWRAP_MSG, &[]),
        ("audit send named", t.write("named/send.cm", send_main), AUDIT_SEND_MSG, &[]),
        ("unwrap test", t.write("default/unwrap_t.cm", &unwrap_test), UNWRAP_MSG, &["test"]),
        ("audit send test", t.write("default/send_t.cm", send_test), AUDIT_SEND_MSG, &["test"]),
    ];
    for (what, f, msg, args) in cases {
        for (engine, out) in [("interpreter or test", run(args, &f)), ("--run-c", run(&["--run-c"], &f))] {
            if engine == "--run-c" && !args.is_empty() {
                continue;
            }
            assert_refused(&format!("{what} {engine}"), &out, "E1501", &[msg]);
        }
    }
}

#[test]
fn prov_351_a_program_with_no_std_above_it_imports_the_real_std() {
    let t = Tree::new("nostd", false);
    let f = t.write("a.cm", &masked_main());
    for (engine, out) in [("interpreter", run(&[], &f)), ("--run-c", run(&["--run-c"], &f)), ("--run-mir", run(&["--run-mir"], &f))] {
        assert_prints(engine, &out, "****4444");
    }
}

#[test]
fn prov_351_an_unrelated_own_std_other_cm_does_not_hide_the_real_classified_cm() {
    let t = Tree::new("other_cm", false);
    t.write("std/other.cm", "pub fn other_one(): Int {\n    1\n}\n");
    let f = t.write("main.cm", &masked_main());
    for (engine, out) in [("interpreter", run(&[], &f)), ("--run-c", run(&["--run-c"], &f))] {
        assert_prints(engine, &out, "****4444");
    }
}

// ---------- audit_351 (S2, D2) ----------

/// Probe s2_dropping_policy of the goal (lanes/queue/g351-probes), as a file.
const DROPPING_POLICY: &str = "import std.classified;
fn count(audit: Channel[RevealEntry]): Int {
    var n = 0;
    var more = true;
    while more {
        match try_recv(audit) {
            Some(e) => { n = n + 1; },
            None => { more = false; },
        }
    }
    n
}
fn reveal3(audit: Channel[RevealEntry]): Int with Suspend {
    let c = classify(\"4111222233334444\");
    var released = 0;
    var i = 0;
    while i < 3 {
        match cls_reveal_str(c, audit, 7, 1, i, 1) {
            Ok(s) => { released = released + 1; },
            Err(e) => { print(\"refused\"); },
        }
        i = i + 1;
    }
    released
}
pub fn main() with Suspend {
    let a = channel(1, DropNewest);
    print(\"DropNewest released\", reveal3(a), \"entries kept\", count(a));
    let b = channel(1, DropOldest);
    print(\"DropOldest released\", reveal3(b), \"entries kept\", count(b));
    let f = channel(1, Fail);
    print(\"Fail released\", reveal3(f), \"entries kept\", count(f));
}
";

const DROPPING_POLICY_OUT: &str = "refused\nrefused\nDropNewest released 1 entries kept 1\nrefused\nrefused\nDropOldest released 1 entries kept 1\nrefused\nrefused\nFail released 1 entries kept 1\n";

/// The scenarios of the test units as one program: which entries stay, in order, and that the entry is queued before the value is
/// used, for an Int and a Str payload, on every policy.
const POLICIES: &str = "import std.classified;
fn objects(audit: Channel[RevealEntry]): Int {
    var code = 0;
    var more = true;
    while more {
        match try_recv(audit) {
            Some(e) => { code = code * 10 + e.object + 1; },
            None => { more = false; },
        }
    }
    code
}
fn reveal_ints(audit: Channel[RevealEntry], n: Int): Int with Suspend {
    let c = classify(5);
    var released = 0;
    var i = 0;
    while i < n {
        match cls_reveal_int(c, audit, 1, 1, i, 1) {
            Ok(v) => { released = released + v; },
            Err(e) => { print(\"refused\", i); },
        }
        i = i + 1;
    }
    released
}
fn consumer(audit: Channel[RevealEntry], out: Channel[Int], n: Int) with Suspend {
    var i = 0;
    while i < n {
        let e = recv(audit);
        discard send(out, e.object);
        i = i + 1;
    }
}
pub fn main() with Suspend, Spawn {
    let dn = channel(2, DropNewest);
    print(\"DropNewest\", reveal_ints(dn, 4), objects(dn));
    print(\"DropNewest again\", reveal_ints(dn, 1), objects(dn));
    let dold = channel(2, DropOldest);
    print(\"DropOldest\", reveal_ints(dold, 4), objects(dold));
    let fl = channel(2, Fail);
    print(\"Fail\", reveal_ints(fl, 3), objects(fl));
    let bl = channel(1, Block);
    let out = channel(8, Block);
    let h = spawn consumer(bl, out, 3);
    print(\"Block\", reveal_ints(bl, 3));
    h.join();
    print(\"Block order\", recv(out), recv(out), recv(out));
    let q = channel(1, DropNewest);
    let s = classify(\"078-05-1120\");
    match cls_reveal_str(s, q, 1, 2, 3, 4) {
        Ok(v) => {
            match try_recv(q) {
                Some(e) => { print(\"entry before the Str value\", e.object); },
                None => { print(\"no entry\"); },
            }
            print(\"value length\", len(v));
        },
        Err(e) => { print(\"refused\"); },
    }
}
";

const POLICIES_OUT: &str = "refused 2\nrefused 3\nDropNewest 10 12\nDropNewest again 5 1\nrefused 2\nrefused 3\nDropOldest 10 12\nrefused 2\nFail 10 12\nBlock 15\nBlock order 0 1 2\nentry before the Str value 3\nvalue length 11\n";

/// STEPS 5 (F5): riverflow R creates the audit channel, hands it to a sibling over a channel and finishes; the sibling reveals into
/// it. On the base the C runtime had freed the channel (R was its only possible receiver) and `rt_send_dead` absorbed the entry
/// while the value was released; the interpreter queued it. Since lane 351 a channel type that `__cls_audit_send` targets is never
/// local, so the C runtime keeps it as the interpreter does and every engine agrees.
const FREED_ROUTE: &str = "import std.classified;
fn r_make(inbox: Channel[Channel[RevealEntry]]): Int with Suspend {
    let a = channel(1, Block);
    discard send(inbox, a);
    1
}
fn s_reveal(inbox: Channel[Channel[RevealEntry]]): Int with Suspend {
    yield();
    yield();
    let audit = recv(inbox);
    yield();
    let c = classify(\"4111222233334444\");
    match cls_reveal_str(c, audit, 7, 1, 1, 1) {
        Ok(s) => { print(\"released\", len(s)); 1 },
        Err(e) => { print(\"refused\"); 0 },
    }
}
pub fn main() with Suspend, Spawn {
    let inbox = channel(1, Block);
    let r = spawn r_make(inbox);
    let s = spawn s_reveal(inbox);
    print(\"r\", r.join());
    print(\"s\", s.join());
}
";

fn scratch_program(name: &str, body: &str) -> PathBuf {
    let d = repo().join("scratch/classified_351");
    std::fs::create_dir_all(&d).expect("scratch/classified_351");
    let p = d.join(name);
    std::fs::write(&p, body).expect("write the program");
    p
}

/// The stdout of the interpreter, `--run-mir` and `--run-c`, each asserted to succeed and to equal `want`.
fn assert_three_engines(file: &Path, want: &str) {
    for (engine, args) in [("interpreter", &[][..]), ("--run-mir", &["--run-mir"][..]), ("--run-c", &["--run-c"][..])] {
        let out = run(args, file);
        assert_eq!(out.status.code(), Some(0), "{engine}: {}", report(&out));
        assert_eq!(text(&out.stdout), want, "{engine}: {}", report(&out));
        assert!(!all(&out).contains(PAN), "{engine}: the card number reached the output: {}", report(&out));
    }
}

/// Emits C, builds it with gcc -O0 and ASan plus UBSan, runs it with leak detection: the stdout, and no sanitizer report.
fn sanitized_stdout(file: &Path) -> String {
    let c = file.with_extension("c");
    let bin = file.with_extension("asan");
    let emit = Command::new(BIN).arg("--emit-c").arg(file).arg("-o").arg(&c).current_dir(file.parent().unwrap()).output().expect("--emit-c");
    assert!(emit.status.success(), "--emit-c failed: {}", report(&emit));
    let cc = Command::new("gcc")
        .args(["-O0", "-g", "-w", "-fsanitize=address,undefined", "-fno-sanitize-recover=undefined", "-o"])
        .arg(&bin)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("run gcc");
    assert!(cc.status.success(), "gcc failed: {}", text(&cc.stderr));
    let mut cmd = Command::new(&bin);
    cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    let out = output_within(&mut cmd, scaled(120), "the sanitized program").unwrap_or_else(|e| panic!("{e}"));
    let _ = std::fs::remove_file(&c);
    let _ = std::fs::remove_file(&bin);
    let stderr = text(&out.stderr);
    assert!(out.status.success(), "the sanitized program failed: {}", report(&out));
    assert!(!stderr.contains("Sanitizer") && !stderr.contains("runtime error") && !stderr.contains("leak"), "a sanitizer reported: {stderr}");
    text(&out.stdout)
}

#[test]
fn audit_351_the_dropping_policy_probe_now_refuses_and_keeps_every_entry() {
    let f = scratch_program("dropping_policy.cm", DROPPING_POLICY);
    assert_three_engines(&f, DROPPING_POLICY_OUT);
    assert_eq!(sanitized_stdout(&f), DROPPING_POLICY_OUT);
}

#[test]
fn audit_351_every_policy_agrees_on_three_engines_and_under_the_sanitizers() {
    let f = scratch_program("policies.cm", POLICIES);
    assert_three_engines(&f, POLICIES_OUT);
    assert_eq!(sanitized_stdout(&f), POLICIES_OUT);
}

#[test]
fn audit_351_the_test_units_pass_with_no_engine_diff() {
    let f = proto().join("tests/testing/std/classified_351_audit_t.cm");
    let out = run(&["test"], &f);
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    let last = text(&out.stdout).lines().rev().find(|l| l.starts_with("test result:")).unwrap_or_default().to_string();
    assert!(last.starts_with("test result: ok.") && last.contains(" 0 engine diffs") && last.contains("12 units"), "{}", report(&out));
}

#[test]
fn audit_351_the_freed_channel_route_keeps_the_audit_channel_in_every_engine() {
    let f = scratch_program("freed_route.cm", FREED_ROUTE);
    assert_three_engines(&f, "r 1\nreleased 16\ns 1\n");
    assert_eq!(sanitized_stdout(&f), "r 1\nreleased 16\ns 1\n");
    // The audit channel's creation site is not local, so the runtime never frees it (no `rt_send_dead` for an audit entry).
    let c = f.with_extension("c");
    let emit = Command::new(BIN).arg("--emit-c").arg(&f).arg("-o").arg(&c).current_dir(f.parent().unwrap()).output().expect("--emit-c");
    assert!(emit.status.success(), "{}", report(&emit));
    let body = std::fs::read_to_string(&c).expect("the emitted C");
    let _ = std::fs::remove_file(&c);
    let audit_site = body.lines().find(|l| l.contains("rt_chan_new(") && l.contains("sizeof(") && l.contains("RevealEntry")).map(|l| l.to_string());
    let site = audit_site.as_deref().and_then(|l| l.split("RT_CHLOC_").nth(1)).and_then(|r| r.split('_').next()).unwrap_or_else(|| panic!("no audit channel site in the C"));
    let prefix = format!("#define RT_CHLOC_{site}_ ");
    let flag: u64 = body.lines().find_map(|l| l.strip_prefix(&prefix)).and_then(|v| v.trim().parse().ok()).unwrap_or_else(|| panic!("missing {prefix} in the C"));
    assert_eq!(flag & 3, 0, "the audit channel site {site} is local (flag={flag})");
}

#[test]
fn audit_351_the_audit_send_outside_classified_cm_is_e1501() {
    let f = scratch_program("audit_send_default.cm", "import std.classified;\npub fn main() with Suspend {\n    let a = channel(1, DropNewest);\n    match __cls_audit_send(a, RevealEntry { principal: 1, kind: 1, object: 1, reason: 1 }) {\n        Ok(u) => { print(\"queued\"); },\n        Err(e) => { print(\"refused\"); },\n    }\n}\n");
    for (engine, out) in [("interpreter", run(&[], &f)), ("--run-c", run(&["--run-c"], &f)), ("--run-mir", run(&["--run-mir"], &f))] {
        assert_refused(engine, &out, "E1501", &[AUDIT_SEND_MSG]);
    }
}

// ---------- arena_351 (S3, D3) ----------

fn big_label_program(label: &str, budget: u32, field_ty: &str, n: u32) -> String {
    let show = if field_ty == "Str" { "len(n.label)".to_string() } else { "cls_mask_last(n.label, 4)".to_string() };
    format!(
        "import std.classified;\nstruct Node {{ x: Int, label: {field_ty} }}\npub fn main() {{\n    var big = \"\";\n    var i = 0;\n    while i < {n} {{\n        big = big + \"4111222233334444\";\n        i = i + 1;\n    }}\n    arena a budget {budget} {{\n        let n = Node.new_in(a, x: 4, label: {label});\n        print(\"field fits\", n.x, {show});\n    }}\n}}\n",
        label = label
    )
}

const OVER_BUDGET: &str = "arena budget exceeded (budget 64 bytes, used 0, attempted 1640 bytes)";

#[test]
fn arena_351_a_large_classified_str_field_is_charged_like_a_str_field() {
    // Probe s3_arena_classified_field: 100 copies of a 16-byte text is a 1,600-byte label; the plan charges 16 + 8 + 16 + 1,600.
    let cls = scratch_program("arena_cls.cm", &big_label_program("classify(big)", 64, "Classified[Str]", 100));
    let plain = scratch_program("arena_plain.cm", &big_label_program("big", 64, "Str", 100));
    for (engine, args) in [("interpreter", &[][..]), ("--run-mir", &["--run-mir"][..]), ("--run-c", &["--run-c"][..])] {
        let c = run(args, &cls);
        let p = run(args, &plain);
        assert_eq!(c.status.code(), Some(1), "{engine}: {}", report(&c));
        assert!(text(&c.stderr).contains(OVER_BUDGET), "{engine}: {}", report(&c));
        assert!(!text(&c.stdout).contains("field fits"), "{engine}: the classified field fit the budget: {}", report(&c));
        assert_eq!(p.status.code(), Some(1), "{engine}: {}", report(&p));
        assert_eq!(text(&c.stderr), text(&p.stderr), "{engine}: the two arenas stop with different messages");
        assert!(!text(&c.stdout).contains(PAN), "{engine}: the card number reached the output: {}", report(&c));
    }
}

#[test]
fn arena_351_a_small_classified_str_field_within_its_budget_runs_on_three_engines_and_under_the_sanitizers() {
    // 40 bytes: "4111222233334444" is 16 bytes, so 2.5 copies; the program builds 40 bytes with three parts.
    let f = scratch_program(
        "arena_small.cm",
        "import std.classified;\nstruct Node { x: Int, label: Classified[Str] }\npub fn main() {\n    let s = \"4111222233334444\" + \"4111222233334444\" + \"55556666\";\n    arena a budget 96 {\n        let n = Node.new_in(a, x: 4, label: classify(s));\n        print(\"field fits\", n.x, cls_mask_last(n.label, 4));\n    }\n}\n",
    );
    assert_three_engines(&f, "field fits 4 ****6666\n");
    assert_eq!(sanitized_stdout(&f), "field fits 4 ****6666\n");
    // The charge is 16 + 8 + 16 + 40 = 80: a budget of 72 is too small for it, as for a Str field.
    let tight = scratch_program("arena_tight.cm", &std::fs::read_to_string(&f).unwrap().replace("budget 96", "budget 72"));
    let out = run(&[], &tight);
    assert_eq!(out.status.code(), Some(1), "{}", report(&out));
    assert!(text(&out.stderr).contains("attempted 80 bytes"), "{}", report(&out));
}
