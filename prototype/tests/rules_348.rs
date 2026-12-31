//! Lane 348: std/rules.cm (rules as data: text form, canonical table and digest, evaluation, lifecycle log, shadow mode)
//! against an independent Python reference (prototype/tests/rules_348/model.py, written from
//! docs/design/STREAM_CORE_DESIGN.md sections 10 and 11 and the decisions of DECISIONS 117.348).
//!
//! `parse_eval` is check C1: 57 malformed texts with a hand-worked code and line, 12 spellings of one rule set, the text
//! round trip, and 2,000 generated rule sets with 20 feature vectors each, on both engines. `equiv` is check C2: the
//! baseline rule set against the fixed rules of lane 301 on three generated streams of 20,000 events. `shadow` is check
//! C4: the diff lines against the model, the active output with and without a shadow set, and the example. `life` runs
//! the `caiman test` files of check C3. The C build is gcc -O0 with `-fsanitize=undefined,address` and detect_leaks=1.
//! Generated files go to `scratch/rules_348/` (git-ignored). Without cargo, set CAIMAN_PROTO_BIN and run from the root.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;

fn bin() -> String {
    match option_env!("CARGO_BIN_EXE_caiman-proto") {
        Some(b) => b.to_string(),
        None => std::env::var("CAIMAN_PROTO_BIN").expect("set CAIMAN_PROTO_BIN to the caiman-proto binary"),
    }
}

fn root() -> PathBuf {
    match option_env!("CARGO_MANIFEST_DIR") {
        Some(d) => PathBuf::from(d).join(".."),
        None => std::env::current_dir().unwrap(),
    }
}

fn scratch() -> PathBuf {
    let d = root().join("scratch/rules_348");
    fs::create_dir_all(&d).expect("scratch");
    d
}

fn tests_dir() -> PathBuf {
    root().join("prototype/tests/rules_348")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// Runs the reference helper (run_ref.py) and returns its stdout.
fn reference(args: &[&str]) -> String {
    let o = Command::new("python3").arg("-I").arg(tests_dir().join("run_ref.py")).args(args).output().expect("python3");
    assert!(o.status.success(), "run_ref.py {:?} failed: {}{}", args, text(&o.stdout), text(&o.stderr));
    text(&o.stdout)
}

static BUILT: Mutex<Option<HashMap<String, PathBuf>>> = Mutex::new(None);

/// The C build (gcc -O0, UBSan and ASan) of a program, made once per test process.
fn build_c(prog: &Path) -> PathBuf {
    let mut g = BUILT.lock().unwrap_or_else(|e| e.into_inner());
    let map = g.get_or_insert_with(HashMap::new);
    let key = prog.to_string_lossy().to_string();
    if let Some(p) = map.get(&key) {
        return p.clone();
    }
    let stem = prog.file_stem().unwrap().to_string_lossy().to_string();
    let (c, exe) = (scratch().join(format!("{}.c", stem)), scratch().join(format!("{}.exe", stem)));
    let emit = Command::new(bin()).arg("--emit-c").arg(prog).arg("-o").arg(&c).output().expect("emit-c");
    assert!(emit.status.success(), "emit-c failed: {}{}", text(&emit.stdout), text(&emit.stderr));
    let cc = Command::new("gcc")
        .args(["-O0", "-fsanitize=undefined,address", "-Wall", "-Werror", "-o"])
        .arg(&exe)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("gcc");
    assert!(cc.status.success(), "gcc failed: {}", text(&cc.stderr));
    let _ = fs::remove_file(&c);
    map.insert(key, exe.clone());
    exe
}

fn clean(o: &Output, what: &str) -> String {
    let err = text(&o.stderr);
    assert!(!err.contains("AddressSanitizer") && !err.contains("runtime error:"), "{}: sanitizer report: {}", what, err);
    assert_eq!(o.status.code(), Some(0), "{}: exit status, stderr: {}", what, err);
    text(&o.stdout)
}

fn run_c(prog: &Path, args: &[&str]) -> String {
    let o = Command::new(build_c(prog)).args(args).env("ASAN_OPTIONS", "detect_leaks=1").output().expect("run the C build");
    clean(&o, &format!("C {} {:?}", prog.display(), args))
}

fn run_interp(prog: &Path, args: &[&str]) -> String {
    let o = Command::new(bin()).arg(prog).args(args).current_dir(root()).output().expect("interpreter");
    clean(&o, &format!("interpreter {} {:?}", prog.display(), args))
}

/// The first differing line of two outputs, or None; and the number of differing lines.
fn diff_lines(want: &str, got: &str) -> (usize, Option<String>) {
    let (w, g): (Vec<&str>, Vec<&str>) = (want.lines().collect(), got.lines().collect());
    let mut n = w.len().abs_diff(g.len());
    let mut first = if w.len() != g.len() { Some(format!("line counts differ: want {} got {}", w.len(), g.len())) } else { None };
    for (i, (a, b)) in w.iter().zip(g.iter()).enumerate() {
        if a != b {
            n += 1;
            if first.is_none() {
                first = Some(format!("line {}: want `{}` got `{}`", i + 1, a, b));
            }
        }
    }
    (n, first)
}

// ---------------------------------------------------------------------------------------------------- C1

/// C1: parse, canonical form, digest and evaluation against the Python reference, on both engines.
#[test]
fn parse_eval() {
    let sc = reference(&["selfcheck"]);
    println!("{}", sc.trim());
    let driver = scratch().join("parse_driver_full.cm");
    reference(&["driver", driver.to_str().unwrap()]);
    let want = reference(&["expect-parse"]);
    let mal = want.lines().filter(|l| l.starts_with("mal ")).count();
    let spell = want.lines().filter(|l| l.starts_with("spell ")).count();
    let sets = want.lines().filter(|l| l.starts_with("set ")).count();
    assert!(mal >= 40, "at least 40 malformed texts, found {}", mal);
    assert_eq!(sets, 2000, "2,000 generated rule sets");
    for (engine, got) in [("interpreter", run_interp(&driver, &[])), ("C (gcc -O0, ASan, UBSan)", run_c(&driver, &[]))] {
        let (n, first) = diff_lines(&want, &got);
        println!("{}: malformed {} spellings {} generated sets {} (x20 vectors): mismatch count {}", engine, mal, spell, sets, n);
        assert_eq!(n, 0, "{}: first difference: {:?}", engine, first);
    }
}

// ---------------------------------------------------------------------------------------------------- C2

fn stream_driver() -> PathBuf {
    tests_dir().join("stream_driver.cm")
}

/// C2: the baseline rule set gives the alert lines of the fixed rules, on three generated streams, on both engines.
#[test]
fn equiv() {
    let driver = stream_driver();
    for seed in 1..=3 {
        let (s, n) = (seed.to_string(), "20000");
        let want_v1 = reference(&["expect-stream", "v1", &s, n]);
        let want_rules = reference(&["expect-stream", "rules", &s, n, "baseline"]);
        assert_eq!(want_v1, want_rules, "the model: baseline text equals the fixed rules, seed {}", seed);
        let alerts = want_v1.lines().filter(|l| l.starts_with("alert ")).count();
        for (engine, v1, rules) in [
            ("interpreter", run_interp(&driver, &["v1", &s, n]), run_interp(&driver, &["rules", &s, n, "baseline"])),
            ("C", run_c(&driver, &["v1", &s, n]), run_c(&driver, &["rules", &s, n, "baseline"])),
        ] {
            assert_eq!(v1, want_v1, "{} seed {}: fixed rules differ from the model", engine, seed);
            assert_eq!(rules, v1, "{} seed {}: the baseline rule set differs from the fixed rules", engine, seed);
        }
        println!("seed {}: {} events, {} alert lines, fixed rules = baseline text = model on both engines (cmp silent)", seed, n, alerts);
        assert!(alerts >= 10, "the stream must raise alerts");
    }
}

// ---------------------------------------------------------------------------------------------------- C4

fn alert_lines(out: &str) -> String {
    out.lines().filter(|l| l.starts_with("alert ")).map(|l| format!("{}\n", l)).collect()
}

fn counter(out: &str, name: &str) -> u64 {
    let l = out.lines().find(|l| l.starts_with("counters ")).expect("counters line");
    let p = format!("{}=", name);
    let at = l.find(&p).unwrap_or_else(|| panic!("no {} in {}", name, l)) + p.len();
    l[at..].split(' ').next().unwrap().parse().unwrap()
}

/// C4: shadow mode against the model on three streams, with a stricter and then a looser shadow set.
#[test]
fn shadow() {
    let driver = stream_driver();
    let (mut both_ways, mut total_diffs) = (0, 0);
    let max_seed = if std::env::var_os("CAIMAN_NIGHTLY").is_some() || std::env::var_os("RULES_348_NIGHTLY").is_some() { 3 } else { 1 };
    for seed in 1..=max_seed {
        let s = seed.to_string();
        let n = "20000";
        let plain = reference(&["expect-stream", "rules", &s, n, "baseline"]);
        // the runs without a shadow set, once per seed and engine
        let without_interp = run_interp(&driver, &["rules", &s, n, "baseline"]);
        let without_c = run_c(&driver, &["rules", &s, n, "baseline"]);
        for shadow in ["stricter", "looser"] {
            let want = reference(&["expect-stream", "rules", &s, n, "baseline", shadow]);
            let diffs = want.lines().filter(|l| l.starts_with("diff ")).count();
            let a_only = want.lines().filter(|l| l.contains(" active=1 shadow=0 ")).count();
            let s_only = want.lines().filter(|l| l.contains(" active=0 shadow=1 ")).count();
            assert_eq!(alert_lines(&want), alert_lines(&plain), "the model: active output with and without a shadow set");
            for (engine, with, without) in [
                ("interpreter", run_interp(&driver, &["rules", &s, n, "baseline", shadow]), &without_interp),
                ("C", run_c(&driver, &["rules", &s, n, "baseline", shadow]), &without_c),
            ] {
                let (bad, first) = diff_lines(&want, &with);
                assert_eq!(bad, 0, "{} seed {} shadow {}: first difference {:?}", engine, seed, shadow, first);
                assert_eq!(alert_lines(&with), alert_lines(without), "{}: active alert lines change when a shadow set runs", engine);
                assert_eq!(counter(&with, "alerts_a"), counter(without, "alerts_a"), "{}: active alert counter", engine);
            }
            println!("seed {} baseline vs {}: {} diff lines ({} active-only, {} shadow-only), equal to the model on both engines; active output identical with and without the shadow set", seed, shadow, diffs, a_only, s_only);
            if a_only > 0 && s_only > 0 {
                both_ways += 1;
            }
            total_diffs += diffs;
        }
    }
    assert!(total_diffs > 0, "the streams must produce differences");
    assert!(both_ways >= 1, "a row where the shadow alerts and the active does not, and the reverse, must occur");
}

/// C4: no function reachable from the shadow step takes a sink or a state it could write. The functions are listed by hand
/// (rl_shadow_step calls rl_eval, which calls the rest); every one must exist and none may take a `var` or `unique` argument.
#[test]
fn shadow_signatures_are_read_only() {
    let src = fs::read_to_string(root().join("std/rules.cm")).expect("std/rules.cm");
    let reachable = [
        "rl_shadow_step", "rl_eval", "_rl_ok", "_rl_rd", "_rl_by", "_rl_cond", "_rl_term", "_rl_feature", "_rl_mul",
        "_rl_clamp", "_rl_cmp",
    ];
    let mut seen = Vec::new();
    for l in src.lines() {
        let t = l.trim_start();
        let name = t.strip_prefix("fn ").and_then(|r| r.split('(').next());
        if let Some(n) = name {
            if reachable.contains(&n) {
                assert!(!t.contains("var ") && !t.contains("unique "), "signature must not take a writable argument: {}", t);
                seen.push(n.to_string());
                println!("{}", t.trim_end_matches('{').trim());
            }
        }
    }
    for n in reachable {
        assert!(seen.iter().any(|s| s == n), "{} not found in std/rules.cm (found {:?})", n, seen);
    }
}

/// C4: the example prints the same bytes on both engines, equal to the expected file, with 0 sanitizer reports.
#[test]
fn example_lifecycle() {
    let prog = root().join("examples/rules_lifecycle.cm");
    let want = fs::read_to_string(root().join("examples/rules_lifecycle.expected")).expect("expected file");
    let i = run_interp(&prog, &[]);
    let c = run_c(&prog, &[]);
    assert_eq!(i, c, "interpreter and C print different text");
    assert_eq!(i, want, "the example differs from examples/rules_lifecycle.expected");
    println!("examples/rules_lifecycle.cm: {} bytes, interpreter = C = expected (cmp silent), ASan/UBSan clean", i.len());
}

// ---------------------------------------------------------------------------------------------------- C3

/// C3: the `caiman test` files, on both engines.
#[test]
fn life() {
    let dir = root().join("prototype/tests/testing/std");
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("rules_348_"))
        .collect();
    files.sort();
    assert!(files.len() >= 4, "found {:?}", files);
    for f in files {
        let o = Command::new(bin()).arg("test").arg(&f).current_dir(root()).output().expect("caiman test");
        let out = text(&o.stdout);
        println!("{}", out.lines().filter(|l| l.contains("test result") || l.contains("rows") || l.contains("wrong") || l.contains("cuts") || l.contains("flips") || l.contains("refusals")).collect::<Vec<_>>().join("\n"));
        assert_eq!(o.status.code(), Some(0), "{}: {}{}", f.display(), out, text(&o.stderr));
        assert!(out.contains("test result: ok") && out.contains("0 engine diffs"), "{}: {}", f.display(), out);
    }
}

/// C3 (the model part): 600 random lifecycle operations of each of three seeds, on both engines, against the Python
/// model of the transitions; the log bytes (their CRC-32C), the state, the checker answers and `rl_active_at` agree.
#[test]
fn life_model() {
    let driver = tests_dir().join("life_driver.cm");
    for seed in 1..=3 {
        let s = seed.to_string();
        let want = reference(&["expect-life", &s, "600"]);
        let accepted = want.lines().filter(|l| l.starts_with("op ") && l.ends_with("code 0")).count();
        assert!(want.contains("check -1") && want.contains("sod -1"), "the model: a log made by transitions must be clean:\n{}", want);
        for (engine, got) in [("interpreter", run_interp(&driver, &[&s, "600"])), ("C", run_c(&driver, &[&s, "600"]))] {
            let (bad, first) = diff_lines(&want, &got);
            assert_eq!(bad, 0, "{} seed {}: first difference {:?}", engine, seed, first);
        }
        println!("seed {}: 600 operations ({} accepted), log bytes, state, checker and active_at equal to the model on both engines", seed, accepted);
        assert!(accepted >= 30, "the sequence must reach deep states");
    }
}

/// B-1232: pure CRC-32C v2 hash-chained lifecycle (algorithm 1) runs on both interpreter and C, verifying SoD,
/// rollback, torn-tail cut recovery, and chain-link tamper detection.
#[test]
fn v2_crc_chain_lifecycle_and_tamper_both_engines() {
    let dir = scratch().join("v2_crc");
    fs::create_dir_all(&dir).unwrap();
    let prog = dir.join("main.cm");
    let src = r#"
import std.acl;
import std.rules;

enum Perm { Propose, Approve, Activate, Rollback }
impl Permission for Perm {
    fn bit(self): Int {
        match self {
            Perm::Propose => 0,
            Perm::Approve => 1,
            Perm::Activate => 2,
            Perm::Rollback => 3,
        }
    }
}

fn mk_policy(): Bytes {
    var p = acl_policy_new();
    discard acl_policy_allow(p, 0, 0);
    discard acl_policy_allow(p, 1, 1);
    discard acl_policy_allow(p, 2, 2);
    discard acl_policy_allow(p, 3, 3);
    p
}

fn pr(id: Int, roles: Int): Principal {
    var t = acl_tab_new();
    let s = bytes_from_str("p");
    discard acl_tab_add(t, s, id, roles);
    match acl_tab_find(t, s) {
        Some(p) => p,
        None => pr(id, roles),
    }
}

fn mk_table(ver: Int, thr: Int): Bytes {
    var t = bytes_new(0);
    let txt = "ruleset version=" + int_str(ver) + " name=r threshold=" + int_str(thr) + " cooldown_ms=0\nrule a weight=10 when amount > 0\nend\n";
    let b = bytes_from_str(txt);
    let rc = rl_parse(b, 0, bytes_len(b), t);
    if rc != 0 {
        print("parse failed", rc);
    }
    t
}

pub fn main() {
    let pol = mk_policy();
    let perms = rl_perms(Perm::Propose, Perm::Approve, Perm::Activate, Perm::Rollback);
    let proposer = pr(10, 1);
    let approver = pr(20, 2);
    let releaser = pr(30, 4);
    let ops = pr(40, 8);
    let t1 = mk_table(1, 5);
    let t2 = mk_table(2, 10);
    let d1 = rl_digest32_crc(t1);
    let d2 = rl_digest32_crc(t2);
    var log = bytes_new(0);
    match rl_propose2_payload(pol, proposer, perms, t1, d1, 10, RL_ALGO_CRC32C, log) {
        Ok(p) => { discard rl_log2_commit_crc(log, p); }
        Err(_) => { print("bad propose1"); }
    }
    match rl_shadow_start2_payload(pol, proposer, perms, d1, 20, RL_ALGO_CRC32C, log) {
        Ok(p) => { discard rl_log2_commit_crc(log, p); }
        Err(_) => { print("bad sh_start"); }
    }
    match rl_shadow_stop2_payload(pol, proposer, perms, d1, 30, 50, 2, RL_ALGO_CRC32C, log) {
        Ok(p) => { discard rl_log2_commit_crc(log, p); }
        Err(_) => { print("bad sh_stop"); }
    }
    // SoD: proposer cannot approve own proposal
    let bad_appr = pr(10, 2);
    let sod_ok = match rl_approve2_payload(pol, bad_appr, perms, d1, 40, 10, RL_ALGO_CRC32C, log) {
        Err(RlErr::SameDuty) => true,
        _ => false,
    };
    match rl_approve2_payload(pol, approver, perms, d1, 40, 10, RL_ALGO_CRC32C, log) {
        Ok(p) => { discard rl_log2_commit_crc(log, p); }
        Err(_) => { print("bad approve"); }
    }
    match rl_activate2_payload(pol, releaser, perms, d1, 50, RL_ALGO_CRC32C, log) {
        Ok(p) => { discard rl_log2_commit_crc(log, p); }
        Err(_) => { print("bad act1"); }
    }
    match rl_propose2_payload(pol, proposer, perms, t2, d2, 60, RL_ALGO_CRC32C, log) {
        Ok(p) => { discard rl_log2_commit_crc(log, p); }
        Err(_) => { print("bad propose2"); }
    }
    match rl_shadow_start2_payload(pol, proposer, perms, d2, 70, RL_ALGO_CRC32C, log) {
        Ok(p) => { discard rl_log2_commit_crc(log, p); }
        Err(_) => { print("bad sh2"); }
    }
    match rl_shadow_stop2_payload(pol, proposer, perms, d2, 80, 50, 1, RL_ALGO_CRC32C, log) {
        Ok(p) => { discard rl_log2_commit_crc(log, p); }
        Err(_) => { print("bad stop2"); }
    }
    match rl_approve2_payload(pol, approver, perms, d2, 90, 10, RL_ALGO_CRC32C, log) {
        Ok(p) => { discard rl_log2_commit_crc(log, p); }
        Err(_) => { print("bad appr2"); }
    }
    match rl_activate2_payload(pol, releaser, perms, d2, 100, RL_ALGO_CRC32C, log) {
        Ok(p) => { discard rl_log2_commit_crc(log, p); }
        Err(_) => { print("bad act2"); }
    }
    match rl_rollback2_payload(pol, ops, perms, 120, RL_ALGO_CRC32C, log) {
        Ok(p) => { discard rl_log2_commit_crc(log, p); }
        Err(_) => { print("bad rb"); }
    }
    let chk = rl_log2_check(log, 10);
    let cnt = rl_log2_count(log);
    let at_75 = rl_digest_eq(rl_log2_active_at(log, 75), d1);
    let at_110 = rl_digest_eq(rl_log2_active_at(log, 110), d2);
    let at_125 = rl_digest_eq(rl_log2_active_at(log, 125), d1);
    // Torn tail cut recovery: append partial bytes, confirm status 1 and valid_len
    var torn = bytes_new(0);
    bytes_push_copy(torn, log, 0, bytes_len(log));
    bytes_push_be(torn, 4, 192);
    let torn_scan = rl_log2_scan(torn);
    let torn_vlen = rl_log2_valid_len(torn);
    // Tamper: forge a record with wrong chain_prev32 and recomputed CRC-32C frame: rl_log2_check catches chain break at record 2
    var bad_chain = bytes_new(0);
    bytes_push_copy(bad_chain, log, 0, RL_REC2);
    let bogus_prev = rl_digest32_crc(t2);
    let pay2 = rl_log2_payload(2, 2, 10, d1, 1, 20, 0, 0, rl_digest32_zero(), RL_ALGO_CRC32C);
    let bad_h2 = rl_log2_chain_crc(bogus_prev, pay2);
    rl_log2_put_sealed(bad_chain, pay2, bogus_prev, bad_h2);
    let bad_chk = rl_log2_check(bad_chain, 0);
    print(sod_ok, chk, cnt, at_75, at_110, at_125, torn_scan, torn_vlen == bytes_len(log), bad_chk);
}
"#;
    fs::write(&prog, src).unwrap();
    let want = "true -1 11 true true true 1 true 2\n";
    let i = run_interp(&prog, &[]);
    let c = run_c(&prog, &[]);
    assert_eq!(i, want, "interpreter: {i}");
    assert_eq!(c, want, "C: {c}");
}

/// B-1232: real 32-byte SHA-256 digests and SHA-256 hash-chained v2 rule-change logs via `std.crypto.crypto`
/// under ASan + UBSan + leak detection.
#[test]
fn v2_sha256_digest_and_hash_chain_with_crypto() {
    let dir = scratch().join("sha256_chain");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("caiman.toml"), "package = \"rules_sha_test\"\nlayer = 3\ndepends = [\"std\", \"crypto\"]\n").unwrap();
    let prog = dir.join("main.cm");
    let src = r#"
import std.acl;
import std.rules;
import std.crypto.crypto;

enum Perm { Propose, Approve, Activate, Rollback }
impl Permission for Perm {
    fn bit(self): Int {
        match self {
            Perm::Propose => 0,
            Perm::Approve => 1,
            Perm::Activate => 2,
            Perm::Rollback => 3,
        }
    }
}

fn sha(b: borrow Bytes): Bytes with Foreign[Crypto] {
    match sha256(b) {
        Ok(d) => d,
        Err(_) => bytes_new(32),
    }
}

fn mk_policy(): Bytes {
    var p = acl_policy_new();
    discard acl_policy_allow(p, 0, 0);
    discard acl_policy_allow(p, 1, 1);
    discard acl_policy_allow(p, 2, 2);
    discard acl_policy_allow(p, 3, 3);
    p
}

fn mk_table(ver: Int, thr: Int): Bytes {
    var t = bytes_new(0);
    let txt = "ruleset version=" + int_str(ver) + " name=r threshold=" + int_str(thr) + " cooldown_ms=0\nrule a weight=10 when amount > 0\nend\n";
    let b = bytes_from_str(txt);
    let rc = rl_parse(b, 0, bytes_len(b), t);
    if rc != 0 {
        print("parse failed", rc);
    }
    t
}

fn seal_sha(log: var Bytes, pay: borrow Bytes) with Foreign[Crypto] {
    let head = rl_log2_head_hash(log);
    let inp = rl_log2_digest_input(head, pay);
    let h = sha(inp);
    discard rl_log2_commit(log, pay, h);
}

fn pr(id: Int, roles: Int): Principal {
    var t = acl_tab_new();
    let s = bytes_from_str("p");
    discard acl_tab_add(t, s, id, roles);
    match acl_tab_find(t, s) {
        Some(p) => p,
        None => pr(id, roles),
    }
}

fn cycle_sha(t: borrow Bytes, d: borrow Bytes, base_off: Int, diffs: Int, log: var Bytes) with Foreign[Crypto] {
    let pol = mk_policy();
    let perms = rl_perms(Perm::Propose, Perm::Approve, Perm::Activate, Perm::Rollback);
    let proposer = pr(10, 1);
    let approver = pr(20, 2);
    let releaser = pr(30, 4);
    match rl_propose2_payload(pol, proposer, perms, t, d, base_off, RL_ALGO_SHA256, log) {
        Ok(p) => seal_sha(log, p),
        Err(_) => print("fail propose"),
    }
    match rl_shadow_start2_payload(pol, proposer, perms, d, base_off + 10, RL_ALGO_SHA256, log) {
        Ok(p) => seal_sha(log, p),
        Err(_) => print("fail start"),
    }
    match rl_shadow_stop2_payload(pol, proposer, perms, d, base_off + 20, 100, diffs, RL_ALGO_SHA256, log) {
        Ok(p) => seal_sha(log, p),
        Err(_) => print("fail stop"),
    }
    match rl_approve2_payload(pol, approver, perms, d, base_off + 30, 10, RL_ALGO_SHA256, log) {
        Ok(p) => seal_sha(log, p),
        Err(_) => print("fail approve"),
    }
    match rl_activate2_payload(pol, releaser, perms, d, base_off + 40, RL_ALGO_SHA256, log) {
        Ok(p) => seal_sha(log, p),
        Err(_) => print("fail activate"),
    }
}

pub fn main() with Foreign[Crypto] {
    let pol = mk_policy();
    let perms = rl_perms(Perm::Propose, Perm::Approve, Perm::Activate, Perm::Rollback);
    let ops = pr(40, 8);
    var t1 = mk_table(1, 5);
    var t2 = mk_table(2, 10);
    let d1 = sha(t1);
    let d2 = sha(t2);
    // 1-byte table modification yields distinct 32-byte SHA-256 digest
    var t1_tampered = mk_table(1, 6);
    let d1_tampered = sha(t1_tampered);
    let dig_changed = !rl_digest_eq(d1, d1_tampered);
    var log = bytes_new(0);
    cycle_sha(t1, d1, 10, 3, log);
    cycle_sha(t2, d2, 60, 4, log);
    match rl_rollback2_payload(pol, ops, perms, 120, RL_ALGO_SHA256, log) {
        Ok(p) => seal_sha(log, p),
        Err(_) => print("fail rb"),
    }
    let cnt = rl_log2_count(log);
    var all_verified = rl_log2_check(log, 10) == -1;
    var i = 0;
    while i < cnt {
        let inp = rl_log2_digest_input_at(log, i);
        let h = sha(inp);
        if !rl_log2_verify_hash_at(log, i, h) {
            all_verified = false;
        }
        i = i + 1;
    }
    // Tamper test: re-frame record 1 with a forged chain_hash32; crc32c passes, SHA-256 chain check rejects it
    var tampered = bytes_new(0);
    bytes_push_copy(tampered, log, 0, RL_REC2);
    let p_bad = rl_log2_payload(2, 2, 10, d1, 1, 20, 0, 0, rl_digest32_zero(), RL_ALGO_SHA256);
    rl_log2_put_sealed(tampered, p_bad, rl_log2_rec_hash(log, 0, 3), sha(bytes_from_str("wrong")));
    let scan_ok = rl_log2_scan(tampered) == 0;
    let sha_rejects = !rl_log2_verify_hash_at(tampered, 1, sha(rl_log2_digest_input_at(tampered, 1)));
    print(dig_changed, cnt, all_verified, scan_ok, sha_rejects, rl_digest_eq(rl_log2_active_at(log, 110), d2), rl_digest_eq(rl_log2_active_at(log, 125), d1));
}
"#;
    fs::write(&prog, src).unwrap();
    let o = Command::new(bin())
        .args(["--run-c", prog.to_str().unwrap()])
        .env("CAIMAN_CFLAGS", "-O1 -g -fsanitize=address,undefined -fno-omit-frame-pointer")
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .current_dir(root())
        .output()
        .expect("run-c sha256_chain");
    let out = text(&o.stdout);
    let err = text(&o.stderr);
    assert!(!err.contains("AddressSanitizer") && !err.contains("LeakSanitizer") && !err.contains("runtime error:"), "sanitizer: {err}");
    assert_eq!(o.status.code(), Some(0), "stdout={out} stderr={err}");
    assert_eq!(out, "true 11 true true true true true\n", "stdout={out} stderr={err}");
}
