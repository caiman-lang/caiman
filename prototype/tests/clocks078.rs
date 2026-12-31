//! Lane 078 (DECISIONS 103.76 AD1, AD3): the `wall_clock_ms` and `monotonic_ms` builtins, apart from `now()`.
//!
//! * C1 `unseeded_*`: the wall clock is within 1 s of the host date on 10 reads; the monotonic clock never decreases over
//!   1,000,000 reads. Both in the interpreter and in the C backend.
//! * C2 `seeded_*`: a program that reads both clocks prints the same trace for the same seed over 100 runs (interpreter; the C
//!   backend has no seeded schedule until lane 077).
//! * C4 `types_and_ranges_agree`: the interpreter and the C backend print the same facts about the values (Int, wall clock in
//!   the epoch-millisecond range, monotonic clock not negative).
//! * C5 `without_clock_effect_*`: a function without `Clock` that calls either builtin gets E0301 in both backends; an
//!   `idempotent fn` that calls one gets E0408.
//!
//! Generated files go to `scratch/clocks078/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/clocks078"), "run"))
}

fn write(name: &str, src: &str) -> PathBuf {
    let p = scratch().join(format!("{name}.cm"));
    fs::write(&p, src).unwrap();
    p
}

fn run(args: &[&str], cm: &Path) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).arg(cm);
    common::output_within(&mut cmd, common::scaled(300), "caiman-proto").unwrap_or_else(|m| panic!("{m}"))
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64
}

const WALL_10: &str = "pub fn main() with Clock {\n    var i = 0;\n    while i < 10 {\n        print(\"wall\", wall_clock_ms());\n        i = i + 1;\n    }\n}\n";

const MONO_1M: &str = "pub fn main() with Clock {\n    var last = monotonic_ms();\n    var bad = 0;\n    var i = 0;\n    while i < 1000000 {\n        let t = monotonic_ms();\n        if t < last {\n            bad = bad + 1;\n        }\n        last = t;\n        i = i + 1;\n    }\n    print(\"decreases\", bad);\n}\n";

/// The numbers that follow `wall` on the printed lines of `out`.
fn walls(out: &str) -> Vec<i64> {
    out.lines().filter_map(|l| l.split("prints: wall ").nth(1).or_else(|| l.strip_prefix("wall "))).map(|n| n.trim().parse().unwrap()).collect()
}

fn check_wall(args: &[&str]) {
    let cm = write("wall10", WALL_10);
    let before = now_ms();
    let o = run(args, &cm);
    let after = now_ms();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let w = walls(&stdout(&o));
    assert_eq!(w.len(), 10, "{}", stdout(&o));
    for v in w {
        assert!(v >= before - 1000 && v <= after + 1000, "wall clock {v} is not within 1 s of the host date [{before}, {after}]");
    }
}

fn check_mono(args: &[&str]) {
    let cm = write("mono1m", MONO_1M);
    let o = run(args, &cm);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(stdout(&o).contains("decreases 0"), "{}", stdout(&o));
}

#[test]
fn unseeded_wall_clock_is_within_1s_of_host_date_interpreter() {
    check_wall(&[]);
}

#[test]
fn unseeded_wall_clock_is_within_1s_of_host_date_c() {
    check_wall(&["--run-c"]);
}

#[test]
fn unseeded_monotonic_never_decreases_interpreter() {
    check_mono(&[]);
}

#[test]
fn unseeded_monotonic_never_decreases_c() {
    check_mono(&["--run-c"]);
}

const BOTH: &str = "pub fn main() with Clock {\n    let w = wall_clock_ms();\n    let m = monotonic_ms();\n    let n = now();\n    print(\"w\", w);\n    print(\"m\", m);\n    print(\"n\", n);\n    print(\"later\", wall_clock_ms() >= w, monotonic_ms() >= m);\n}\n";

#[test]
fn seeded_runs_repeat_over_100_runs() {
    let cm = write("both", BOTH);
    let mut first: Option<String> = None;
    for _ in 0..100 {
        let o = run(&["--seed", "42"], &cm);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let out = stdout(&o);
        match &first {
            None => first = Some(out),
            Some(f) => assert_eq!(&out, f),
        }
    }
    // The start comes from the seed: another seed reads other values.
    let other = stdout(&run(&["--seed", "43"], &cm));
    assert_ne!(first.unwrap(), other);
}

#[test]
fn seeded_clocks_do_not_read_the_host() {
    let cm = write("both_host", BOTH);
    let a = stdout(&run(&["--seed", "5"], &cm));
    std::thread::sleep(std::time::Duration::from_millis(1100));
    assert_eq!(a, stdout(&run(&["--seed", "5"], &cm)));
}

/// The facts both backends print about the values; no digits of the values themselves.
const SHAPE: &str = "pub fn main() with Clock {\n    let w: Int = wall_clock_ms();\n    let m: Int = monotonic_ms();\n    print(\"wall in range\", w > 1600000000000 && w < 4000000000000);\n    print(\"mono not negative\", m >= 0);\n    print(\"later\", wall_clock_ms() >= w - 1000, monotonic_ms() >= m);\n}\n";

#[test]
fn types_and_ranges_agree() {
    let cm = write("shape", SHAPE);
    let facts = |args: &[&str]| -> Vec<String> {
        let o = run(args, &cm);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        stdout(&o).lines().filter(|l| l.contains("in range") || l.contains("not negative") || l.contains("later")).map(|l| l.rsplit("prints: ").next().unwrap().to_string()).collect()
    };
    let i = facts(&[]);
    assert_eq!(i, vec!["wall in range true", "mono not negative true", "later true true"]);
    assert_eq!(i, facts(&["--run-c"]));
}

fn rejected_with(args: &[&str], name: &str, src: &str, code: &str) {
    let cm = write(name, src);
    let o = run(args, &cm);
    let all = format!("{}{}", stdout(&o), String::from_utf8_lossy(&o.stderr));
    assert!(!o.status.success() && all.contains(code), "expected {code}: {all}");
}

#[test]
fn without_clock_effect_is_e0301_in_both_backends() {
    for (name, call) in [("wall", "wall_clock_ms"), ("mono", "monotonic_ms")] {
        let src = format!("pub fn main() {{\n    print({call}());\n}}\n");
        rejected_with(&[], &format!("neg_{name}_i"), &src, "E0301");
        rejected_with(&["--run-c"], &format!("neg_{name}_c"), &src, "E0301");
    }
}

#[test]
fn idempotent_fn_calling_a_clock_is_e0408() {
    let src = "idempotent fn stamp(): Int with Clock {\n    wall_clock_ms()\n}\npub fn main() with Clock {\n    print(stamp());\n}\n";
    rejected_with(&[], "neg_idem", src, "E0408");
}
