//! Lane 081 (DECISIONS 103.76 AD3): the test clock, a runtime override of `wall_clock_ms` and `monotonic_ms`.
//!
//! `--test-clock` (or `CAIMAN_TEST_CLOCK=1` when the program is compiled or interpreted) makes both clocks virtual and still: they
//! start at the value the seed gives (seed 0 when there is none) and move only by `test_clock_advance(ms)`.
//!
//! * C1 `advance_moves_both_clocks_by_exactly_n_*`: after `test_clock_advance(n)` each clock reads exactly n more, for several n.
//! * C2 `production_*`: the default C has no test-clock text and no symbol (nm), a build with the flag has the anchor; a default
//!   binary ignores `CAIMAN_TEST_CLOCK` at run time; `test_clock_advance` is refused without the flag in both engines.
//! * C3 `never_backward_*`, `deterministic_*`: a negative or overflowing advance stops the program; same seed, same output.
//! * C5 `engines_agree_*`: the interpreter and the C backend print the same clock values, unseeded and for 10 seeds.
//!
//! Generated files go to `scratch/test_clock_081/` (git-ignored).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Mutex, OnceLock};

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn scratch() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| common::private_dir(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/test_clock_081"), "run"))
}

/// Writes `<name>.cm` in the scratch directory. Lane 496 (B-1794): a program file belongs to one test. Tests run on parallel
/// threads, and `fs::write` truncates before it writes, so a compiler that opens a file another test is rewriting can read an
/// empty program (`cgen: unsupported: a program without main`). The first thread to write a name owns it; a second thread
/// writing the same name panics with both test names.
fn write(name: &str, src: &str) -> PathBuf {
    static OWNERS: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());
    let me = std::thread::current().name().map_or_else(|| "?".to_string(), str::to_string);
    {
        let mut owners = OWNERS.lock().unwrap_or_else(|e| e.into_inner());
        let owner = owners.entry(name.to_string()).or_insert_with(|| me.clone());
        if *owner != me {
            let owner = owner.clone();
            drop(owners);
            panic!("the program file {name}.cm is written by two tests, `{owner}` and `{me}`: they run in parallel and one can read it half written (lane 496); give each test its own file name");
        }
    }
    let p = scratch().join(format!("{name}.cm"));
    fs::write(&p, src).unwrap();
    p
}

/// Runs the compiler binary with `args` and the file; the test-clock environment variable is removed unless `env` sets it.
fn run(args: &[&str], cm: &Path, env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).arg(cm).env_remove("CAIMAN_TEST_CLOCK").env_remove("CAIMAN_SEED");
    for (k, v) in env {
        cmd.env(k, v);
    }
    common::output_within(&mut cmd, common::scaled(300), "caiman-proto").unwrap_or_else(|m| panic!("{m}"))
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// The lines the program printed that start with `T`, with the interpreter's trace prefix removed.
fn facts(o: &Output) -> Vec<String> {
    stdout(o)
        .lines()
        .filter_map(|l| {
            let l = l.split("prints: ").nth(1).unwrap_or(l);
            l.strip_prefix("T ").map(str::to_string)
        })
        .collect()
}

/// Reads both clocks, advances by each number of `steps`, reads again; prints the two differences of every step.
fn advance_program(steps: &[i64]) -> String {
    let mut s = String::from("pub fn main() with Clock {\n    var w = wall_clock_ms();\n    var m = monotonic_ms();\n");
    for n in steps {
        s.push_str(&format!(
            "    test_clock_advance({n});\n    let w2 = wall_clock_ms();\n    let m2 = monotonic_ms();\n    print(\"T\", {n}, w2 - w, m2 - m);\n    w = w2;\n    m = m2;\n"
        ));
    }
    s.push_str("}\n");
    s
}

const STEPS: [i64; 7] = [1, 0, 1500, 86_400_000, 7, 0, 999_999_999_999];

/// `name` is the program file of the calling test: the interpreter test and the C test each have their own (lane 496, B-1794).
fn check_c1(name: &str, args: &[&str], env: &[(&str, &str)]) {
    let cm = write(name, &advance_program(&STEPS));
    let o = run(args, &cm, env);
    assert!(o.status.success(), "{args:?}: {}{}", stdout(&o), stderr(&o));
    let want: Vec<String> = STEPS.iter().map(|n| format!("{n} {n} {n}")).collect();
    assert_eq!(facts(&o), want, "{args:?}");
}

#[test]
fn advance_moves_both_clocks_by_exactly_n_interpreter() {
    check_c1("advance_interpreter", &["--test-clock"], &[]);
    check_c1("advance_interpreter", &[], &[("CAIMAN_TEST_CLOCK", "1")]);
    check_c1("advance_interpreter", &["--test-clock", "--seed", "5"], &[]);
}

#[test]
fn advance_moves_both_clocks_by_exactly_n_c() {
    check_c1("advance_c", &["--run-c", "--test-clock"], &[]);
    check_c1("advance_c", &["--run-c"], &[("CAIMAN_TEST_CLOCK", "1")]);
    check_c1("advance_c", &["--run-c", "--test-clock"], &[("CAIMAN_SEED", "5")]);
}

/// The clocks do not move with the scheduler: a yield between two reads leaves them equal, with and without a seed.
const STILL: &str = "pub fn main() with Clock, Suspend {\n    let w = wall_clock_ms();\n    let m = monotonic_ms();\n    yield();\n    yield();\n    print(\"T\", wall_clock_ms() - w, monotonic_ms() - m);\n}\n";

#[test]
fn the_clocks_are_still_between_advances() {
    let cm = write("still", STILL);
    for args in [&["--test-clock"][..], &["--test-clock", "--seed", "3"], &["--run-c", "--test-clock"]] {
        let o = run(args, &cm, &[]);
        assert!(o.status.success(), "{args:?}: {}{}", stdout(&o), stderr(&o));
        assert_eq!(facts(&o), vec!["0 0".to_string()], "{args:?}");
    }
    let o = run(&["--run-c", "--test-clock"], &cm, &[("CAIMAN_SEED", "3")]);
    assert_eq!(facts(&o), vec!["0 0".to_string()], "seeded C");
}

const READ_ONLY: &str = "pub fn main() with Clock {\n    print(\"T\", wall_clock_ms(), monotonic_ms());\n    test_clock_advance(10);\n    print(\"T\", wall_clock_ms(), monotonic_ms());\n}\n";

#[test]
fn engines_agree_unseeded_and_on_ten_seeds() {
    let cm = write("read", READ_ONLY);
    let i = run(&["--test-clock"], &cm, &[]);
    let c = run(&["--run-c", "--test-clock"], &cm, &[]);
    assert!(i.status.success() && c.status.success(), "{}{}{}", stdout(&i), stderr(&c), stdout(&c));
    assert_eq!(facts(&i), facts(&c), "unseeded");
    assert_eq!(facts(&i).len(), 2);
    let mut starts = std::collections::BTreeSet::new();
    for seed in 1..=10 {
        let s = seed.to_string();
        let i = run(&["--test-clock", "--seed", &s], &cm, &[]);
        let c = run(&["--run-c", "--test-clock"], &cm, &[("CAIMAN_SEED", &s)]);
        assert!(i.status.success() && c.status.success(), "seed {seed}: {}{}", stderr(&i), stderr(&c));
        assert_eq!(facts(&i), facts(&c), "seed {seed}");
        starts.insert(facts(&i)[0].clone());
    }
    assert!(starts.len() >= 9, "the seed gives the start: {} distinct starts of 10", starts.len());
}

#[test]
fn deterministic_per_seed() {
    let cm = write("read_det", READ_ONLY);
    for args in [&["--test-clock", "--seed", "42"][..], &["--test-clock"], &["--run-c", "--test-clock"]] {
        let first = facts(&run(args, &cm, &[]));
        assert_eq!(first.len(), 2, "{args:?}");
        for _ in 0..20 {
            assert_eq!(facts(&run(args, &cm, &[])), first, "{args:?}");
        }
    }
    let first = facts(&run(&["--run-c", "--test-clock"], &cm, &[("CAIMAN_SEED", "42")]));
    for _ in 0..20 {
        assert_eq!(facts(&run(&["--run-c", "--test-clock"], &cm, &[("CAIMAN_SEED", "42")])), first);
    }
    assert_eq!(first, facts(&run(&["--test-clock", "--seed", "42"], &cm, &[])), "seed 42 in both engines");
}

/// A long run of random-looking advances: neither clock ever reads less than before, and the sum is exact.
#[test]
fn never_backward_over_many_advances() {
    let mut s = String::from("pub fn main() with Clock {\n    var last_w = wall_clock_ms();\n    var last_m = monotonic_ms();\n    let w0 = last_w;\n    var bad = 0;\n    var sum = 0;\n    var i = 0;\n    while i < 20000 {\n        let n = (i * 7919) % 1000;\n        test_clock_advance(n);\n        sum = sum + n;\n        let w = wall_clock_ms();\n        let m = monotonic_ms();\n        if w < last_w {\n            bad = bad + 1;\n        }\n        if m < last_m {\n            bad = bad + 1;\n        }\n        last_w = w;\n        last_m = m;\n        i = i + 1;\n    }\n");
    s.push_str("    print(\"T\", bad, last_w - w0 - sum);\n}\n");
    let cm = write("many", &s);
    for args in [&["--test-clock"][..], &["--run-c", "--test-clock"]] {
        let o = run(args, &cm, &[]);
        assert!(o.status.success(), "{args:?}: {}{}", stdout(&o), stderr(&o));
        assert_eq!(facts(&o), vec!["0 0".to_string()], "{args:?}");
    }
}

#[test]
fn a_negative_or_overflowing_advance_stops_the_program() {
    for (name, n) in [("neg", "-1"), ("big", "9000000000000000")] {
        let cm = write(name, &format!("pub fn main() with Clock {{\n    test_clock_advance({n});\n    print(\"T\", \"after\");\n}}\n"));
        let mut msgs = Vec::new();
        for args in [&["--test-clock"][..], &["--run-c", "--test-clock"]] {
            let o = run(args, &cm, &[]);
            assert!(!o.status.success(), "{name} {args:?} must fail");
            assert!(facts(&o).is_empty(), "{name} {args:?} printed after the failed advance");
            let e = stderr(&o);
            assert!(e.contains("test_clock_advance"), "{name} {args:?}: {e}");
            msgs.push(e.contains("0 to") || e.contains("at most") || e.contains("at least"));
        }
        assert!(msgs.iter().all(|m| *m), "{name}: the message names the range");
    }
}

#[test]
fn production_refuses_the_advance_call_in_both_engines() {
    let cm = write("refuse", "pub fn main() with Clock {\n    test_clock_advance(5);\n    print(\"T\", \"after\");\n}\n");
    for args in [&[][..], &["--run-c"], &["--emit-c"]] {
        let o = run(args, &cm, &[]);
        assert!(!o.status.success(), "{args:?} must refuse");
        assert!(stderr(&o).contains("--test-clock"), "{args:?}: {}", stderr(&o));
        assert!(!stdout(&o).contains("T after"), "{args:?}");
    }
}

#[test]
fn production_has_no_test_clock_text_or_symbol() {
    let cm = write("prod_nm", READ_ONLY.replace("    test_clock_advance(10);\n", "").as_str());
    let emit = |extra: &[&str], out: &str| -> String {
        let c = scratch().join(out);
        let o = Command::new(BIN).arg("--emit-c").args(extra).arg(&cm).arg("-o").arg(&c).env_remove("CAIMAN_TEST_CLOCK").output().unwrap();
        assert!(o.status.success(), "{}", stderr(&o));
        fs::read_to_string(&c).unwrap()
    };
    let plain = emit(&[], "prod.c");
    for needle in ["RT_TEST_CLOCK", "rt_tc_", "test_clock_advance"] {
        assert!(!plain.contains(needle), "the default C contains {needle}");
    }
    let tc = emit(&["--test-clock"], "tc.c");
    assert!(tc.contains("void rt_tc_anchor(void)") && tc.contains("rt_tc_read(1)"));
    let build = |text: &str, name: &str| -> PathBuf {
        let c = scratch().join(format!("{name}.c"));
        fs::write(&c, text).unwrap();
        let bin = scratch().join(name);
        let cc = Command::new("gcc").args(["-O0", "-pthread", "-w", "-o"]).arg(&bin).arg(&c).arg("-lm").output().expect("run gcc");
        assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
        bin
    };
    let nm = |bin: &Path| String::from_utf8_lossy(&Command::new("nm").arg(bin).output().unwrap().stdout).into_owned();
    let (prod_bin, tc_bin) = (build(&plain, "prod_bin"), build(&tc, "tc_bin"));
    let (p, t) = (nm(&prod_bin), nm(&tc_bin));
    assert!(!p.contains("rt_tc_"), "the default binary has a test-clock symbol");
    assert!(t.contains("rt_tc_anchor"), "the test-clock binary has no anchor symbol");
    // The default binary ignores the override at run time: its wall clock is the host's, not the virtual start.
    let host_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    let o = Command::new(&prod_bin).env("CAIMAN_TEST_CLOCK", "1").env_remove("CAIMAN_SEED").output().unwrap();
    let line = String::from_utf8_lossy(&o.stdout).lines().find(|l| l.starts_with("T ")).unwrap().to_string();
    let wall: i64 = line.split(' ').nth(1).unwrap().parse().unwrap();
    assert!((wall - host_ms).abs() < 60_000, "the default binary read {wall}, host {host_ms}");
}

/// `caiman test` has no flag for it: a unit uses the test clock with `CAIMAN_TEST_CLOCK=1`, on both engines; without it the unit fails.
#[test]
fn caiman_test_units_use_the_environment_variable() {
    let cm = write("unit", "test \"clock advance\" {\n    let a = monotonic_ms();\n    test_clock_advance(250);\n    check monotonic_ms() - a == 250;\n}\n");
    let on = run(&["test", "--engine", "both"], &cm, &[("CAIMAN_TEST_CLOCK", "1")]);
    assert!(on.status.success() && stdout(&on).contains("1 passed") && stdout(&on).contains("0 engine diffs"), "{}{}", stdout(&on), stderr(&on));
    let off = run(&["test", "--engine", "both"], &cm, &[]);
    assert!(!off.status.success() && stdout(&off).contains("--test-clock"), "{}{}", stdout(&off), stderr(&off));
}
