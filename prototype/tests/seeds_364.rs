//! Lane 364 (goal lanes/queue/364-seeds-in-test-and-bench.md): seeds in the test runner and in bench.
//!
//! * B-1069 (C1, C2): `caiman test --seed N` seeds the C side of both engines through CAIMAN_SEED, so a unit that depends
//!   on the schedule gives the same result in the interpreter and in C; a CAIMAN_SEED left in the caller's environment never
//!   reaches a C child of a run that did not ask for a seed.
//! * B-825 (C3): `bench --seeds A..B` tells two `Bytes` results of one length apart by a content digest; the C reference run
//!   stays unseeded (DECISIONS 117.364 D3).
//!
//! Every test writes its own program and runs the real binary; no tracked `.cm` file (DECISIONS 117.54).

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn manifest() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn write(name: &str, text: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("seeds_364");
    std::fs::create_dir_all(&d).unwrap();
    let p = d.join(name);
    std::fs::write(&p, text).unwrap();
    p
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).to_string()
}

/// `caiman-proto test FILE ARGS` with CAIMAN_SEED removed from the environment, then `env` set.
fn test_run(path: &PathBuf, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut c = Command::new(BIN);
    c.arg("test").arg(path).args(args).current_dir(manifest()).env_remove("CAIMAN_SEED").env_remove("CAIMAN_TRACE");
    for (k, v) in env {
        c.env(k, v);
    }
    c.output().expect("run caiman-proto test")
}

fn bench(path: &PathBuf, args: &[&str]) -> Output {
    let mut c = Command::new(BIN);
    c.arg("bench").arg(path).args(args).current_dir(manifest()).env_remove("CAIMAN_SEED");
    c.output().expect("run caiman-proto bench")
}

fn rows(o: &Output) -> Vec<String> {
    String::from_utf8_lossy(&o.stdout).lines().filter(|l| l.starts_with('{')).map(|l| l.to_string()).collect()
}

fn field(row: &str, key: &str) -> Option<String> {
    let at = row.find(&format!("\"{}\":", key))? + key.len() + 3;
    let rest = &row[at..];
    let end = rest.find(|c| c == ',' || c == '}').unwrap_or(rest.len());
    Some(rest[..end].trim_matches('"').to_string())
}

fn reason(row: &str) -> String {
    let at = row.find("\"reason\":\"").map_or(0, |a| a + "\"reason\":\"".len());
    row[at..at + row[at..].find('"').unwrap_or(0)].to_string()
}

/// Three riverflows race to send into one channel; the unit takes the first value received. `main` prints the same value, so
/// the schedule sensitivity of the program is readable from the interpreter's trace (`caiman-proto --seed N FILE`).
const RACE: &str = r#"
import std.sync;

fn racer(ch: Channel[Int], v: Int) with Suspend {
    discard send(ch, v);
}

fn first(a: Int): Int with Suspend, Spawn {
    let ch = ch_int_new(4);
    spawn racer(ch, a);
    spawn racer(ch, a + 1);
    spawn racer(ch, a + 2);
    recv(ch)
}

test "first receive" {
    let v = first(10);
    print("first", v);
    check v >= 10;
}

pub fn main() with Spawn, Suspend {
    print("first", first(10));
}
"#;

/// The value `main` printed under the interpreter's seed `n`: the trace line `riverflow 0 prints: first V`.
fn printed(path: &PathBuf, n: u64) -> String {
    let o = Command::new(BIN).arg("--seed").arg(n.to_string()).arg(path).current_dir(manifest()).env_remove("CAIMAN_SEED").output().expect("run");
    text(&o.stdout).lines().chain(text(&o.stderr).lines()).find_map(|l| l.split("prints: ").nth(1).map(|v| v.to_string())).unwrap_or_default()
}

/// C1 (B-1069): for N = 1 to 20, `test FILE --engine both --seed N` ends with 0 engine diffs, and the printed value takes at
/// least 2 distinct values over the 20 seeds (so the unit is schedule sensitive).
#[test]
fn c1_seeded_both_engines_agree_on_a_schedule_dependent_unit() {
    let p = write("c1_race.cm", RACE);
    let mut values = BTreeSet::new();
    let mut diffs = Vec::new();
    for n in 1..=20u64 {
        values.insert(printed(&p, n));
        let o = test_run(&p, &["--engine", "both", "--seed", &n.to_string()], &[]);
        let out = text(&o.stdout);
        if !(o.status.success() && out.contains("; 0 engine diffs")) {
            diffs.push(format!("seed {}: {}", n, out.lines().filter(|l| l.contains("engine") || l.contains("disagree")).collect::<Vec<_>>().join(" | ")));
        }
    }
    eprintln!("distinct printed values over seeds 1..20: {:?}", values);
    assert!(values.len() >= 2, "the unit is not schedule sensitive: {:?}", values);
    assert!(diffs.is_empty(), "{} of 20 seeds report an engine diff:\n{}", diffs.len(), diffs.join("\n"));
}

/// C2 (B-1069): with no `--seed`, a CAIMAN_SEED in the caller's environment never reaches the C children (the lane 077 text
/// `CAIMAN_SEED expects a number` would fail every C unit); with `--seed 7` the children get 7, not the caller's text.
#[test]
fn c2_the_callers_caiman_seed_never_reaches_the_children() {
    let p = write("c2_race.cm", RACE);
    let o = test_run(&p, &["--engine", "both"], &[("CAIMAN_SEED", "notanumber")]);
    let out = text(&o.stdout);
    assert!(o.status.success() && out.contains("; 0 engine diffs"), "unseeded run with a bad CAIMAN_SEED:\n{}\n{}", out, text(&o.stderr));
    assert!(!out.contains("CAIMAN_SEED expects a number") && !text(&o.stderr).contains("CAIMAN_SEED expects a number"), "{}", out);

    let clean = test_run(&p, &["--engine", "both", "--seed", "7", "--json"], &[]);
    let bad = test_run(&p, &["--engine", "both", "--seed", "7", "--json"], &[("CAIMAN_SEED", "notanumber")]);
    for (name, o) in [("clean", &clean), ("bad variable", &bad)] {
        let r = rows(o);
        assert_eq!(r.len(), 2, "{}: {}", name, text(&o.stdout)); // one record per engine
        assert!(o.status.success(), "{}: {}", name, text(&o.stdout));
        for rec in &r {
            assert_eq!(field(rec, "seed").unwrap(), "7", "{}", rec);
            assert_eq!(field(rec, "verdict").unwrap(), "pass", "{}: {}", name, rec);
            assert_eq!(field(rec, "agree").unwrap(), "true", "{}: {}", name, rec);
        }
    }
}

/// C2: `--engine c` takes the same path: a bad CAIMAN_SEED in the environment and no `--seed` still passes.
#[test]
fn c2_engine_c_alone_ignores_the_callers_caiman_seed() {
    let p = write("c2_race_c.cm", RACE);
    let o = test_run(&p, &["--engine", "c"], &[("CAIMAN_SEED", "notanumber")]);
    assert!(o.status.success(), "{}\n{}", text(&o.stdout), text(&o.stderr));
}

/// Two senders race; the row returns the first value received as a 4-byte `Bytes` (`LEFT` and `RIGHT` are the two values).
fn bytes_race(left: &str, right: &str) -> String {
    format!(
        r#"
import std.sync;

fn racer(ch: Channel[Int], v: Int) with Suspend {{
    discard send(ch, v);
}}

fn first_bytes(a: Int): Bytes with Suspend, Spawn {{
    let ch = ch_int_new(4);
    spawn racer(ch, {left});
    spawn racer(ch, {right});
    var b = bytes_with_cap(4);
    bytes_push_be(b, 4, recv(ch));
    b
}}

bench first_bytes {{ 1; }}
"#
    )
}

/// C3 (B-825): a racy 4-byte Bytes row fails the seeds with a reason that holds `seed`, `digest=` and the reproduce command.
#[test]
fn c3_a_racy_bytes_row_fails_with_a_digest_and_the_reproduce_command() {
    let p = write("c3_racy.cm", &bytes_race("a", "a + 1"));
    let o = bench(&p, &["--json", "--check-only", "--seeds", "1..8"]);
    let r = rows(&o);
    assert_eq!(r.len(), 1, "{}\n{}", text(&o.stdout), text(&o.stderr));
    assert_eq!(o.status.code(), Some(1), "the racy Bytes row passed: {}", r[0]);
    let why = reason(&r[0]);
    assert_eq!(field(&r[0], "verdict").unwrap(), "fail", "{}", r[0]);
    assert!(why.contains("seed") && why.contains("digest=") && why.contains("caiman-proto bench") && why.contains("--seeds"), "{}", why);
    eprintln!("{}", why);
}

/// C3: two senders that send equal content pass the 8 seeds and the C run.
#[test]
fn c3_a_bytes_row_with_equal_content_passes_all_seeds() {
    let p = write("c3_stable.cm", &bytes_race("a", "a"));
    let o = bench(&p, &["--json", "--check-only", "--seeds", "1..8"]);
    let r = rows(&o);
    assert_eq!(r.len(), 1, "{}\n{}", text(&o.stdout), text(&o.stderr));
    assert!(o.status.success(), "{}", r[0]);
    assert_eq!(field(&r[0], "verdict").unwrap(), "pass", "{}", r[0]);
    assert_eq!(field(&r[0], "seed_units").unwrap(), "8", "{}", r[0]);
    let t = bench(&p, &["--check-only", "--seeds", "1..8"]);
    let out = text(&t.stdout);
    assert!(out.contains("8+C"), "{}", out);
    eprintln!("{}", out.lines().find(|l| l.contains("8+C")).unwrap_or(""));
}

/// C3: a row returning a 1 MiB Bytes passes with the same digest on both sides, and its JSON record stays small.
#[test]
fn c3_a_one_mib_bytes_row_passes_and_its_record_is_small() {
    let src = r#"
import std.sync;

fn racer(ch: Channel[Int], v: Int) with Suspend {
    discard send(ch, v);
}

fn big(a: Int): Bytes with Suspend, Spawn {
    let ch = ch_int_new(4);
    spawn racer(ch, a);
    spawn racer(ch, a);
    var b = bytes_new(1048568);
    bytes_push_be(b, 8, recv(ch));
    b
}

bench big { 5; }
"#;
    let p = write("c3_big.cm", src);
    let o = bench(&p, &["--json", "--check-only", "--seeds", "1..8"]);
    let r = rows(&o);
    assert_eq!(r.len(), 1, "{}\n{}", text(&o.stdout), text(&o.stderr));
    assert!(o.status.success(), "{}", r[0]);
    assert_eq!(field(&r[0], "verdict").unwrap(), "pass", "{}", r[0]);
    assert_eq!(field(&r[0], "seed_units").unwrap(), "8", "{}", r[0]);
    eprintln!("1 MiB row: JSON record is {} bytes", r[0].len());
    assert!(r[0].len() < 4000, "{}", r[0].len());
}

/// C3: a row that returns Int keeps its reason text: no digest appears.
#[test]
fn c3_an_int_row_reason_has_no_digest() {
    let src = r#"
import std.sync;

fn racer(ch: Channel[Int], v: Int) with Suspend {
    discard send(ch, v);
}

fn first_recv(a: Int): Int with Suspend, Spawn {
    let ch = ch_int_new(4);
    spawn racer(ch, a);
    spawn racer(ch, a + 1);
    recv(ch)
}

bench first_recv { 1; }
"#;
    let p = write("c3_int.cm", src);
    let o = bench(&p, &["--json", "--check-only", "--seeds", "1..8"]);
    let r = rows(&o);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o.stdout));
    let why = reason(&r[0]);
    assert!(why.contains("seed") && why.contains("returned") && !why.contains("digest"), "{}", why);
}
