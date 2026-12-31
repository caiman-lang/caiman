//! Lane 577 (check C2): the key and the file rules of the corpus result ledger (`tests/common/ledger.rs`, DECISIONS 117.577).
//! A unit that ended equal is recorded under a content key and the tree; an invocation in the same tree does not rebuild it.
//! These tests prove the key is sound (each change that can change a verdict gives another key and carries nothing), that a
//! failed unit is never recorded, and the file, deadline and progress rules. They build no corpus and use fake tool strings and
//! trees, never the process environment and never `ledger::global`. Every directory is under `scratch/gate_ledger/`.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

mod common;
use common::ledger::{self, Config, Counts, Ident, Ledger, Mode, UnitEnd};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const TREE_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const TREE_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const HEAD: &str = "1111111111111111111111111111111111111111";

/// A fresh directory for one test, under the process's private scratch directory.
fn test_dir(name: &str) -> PathBuf {
    let parent = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/gate_ledger");
    let d = common::private_dir(&parent, "run").join(name);
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).expect("create the test directory");
    d
}

fn ident(tool: &str, tree: &str) -> Ident {
    Ident { tool: tool.to_string(), tree: tree.to_string(), head: HEAD.to_string(), dirty: false }
}

fn open_in(dir: &Path, step: &str, tool: &str, tree: &str) -> Ledger {
    let cfg = Config { dir: dir.join("ledger"), step: step.to_string(), deadline: None };
    Ledger::open(cfg, ident(tool, tree)).expect("open the ledger")
}

fn os(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}

/// The gcc argument list of a unit: the flags, then `-o <out> <c> -lm`, as `check` builds it.
fn gcc_args(flags: &[&str], out: &Path, c: &Path) -> Vec<OsString> {
    let mut v = os(flags);
    v.push("-o".into());
    v.push(out.into());
    v.push(c.into());
    v.push("-lm".into());
    v
}

/// What the harness does with one unit: carried when its key is held, else run, and recorded only when it ended equal.
fn harness_unit(led: &Ledger, mode: &Mode, key: &str, ends_equal: bool, runs: &mut usize) -> UnitEnd {
    if led.carried(key) {
        mode.unit(UnitEnd::Carried);
        return UnitEnd::Carried;
    }
    *runs += 1;
    if ends_equal {
        led.record(key, 0.25);
        mode.unit(UnitEnd::Compiled);
        UnitEnd::Compiled
    } else {
        mode.unit(UnitEnd::Failed);
        UnitEnd::Failed
    }
}

/// `recorded` is held and carried (the positive control, so no test passes vacuously); `other` is not held and a unit with
/// that key runs (carried 0, one run).
fn assert_only_recorded_is_carried(led: &Ledger, recorded: &str, other: &str, what: &str) {
    assert_ne!(recorded, other, "{what}: the two keys are equal");
    assert!(led.carried(recorded), "{what}: the recorded unit is not carried");
    let (mut runs, mut other_runs) = (0, 0);
    let m = led.mode("control", 1);
    assert_eq!(harness_unit(led, &m, recorded, true, &mut runs), UnitEnd::Carried);
    let c = m.finish();
    assert_eq!((c.carried, c.compiled, runs), (1, 0, 0), "{what}: control counts {c:?}");
    assert!(!led.carried(other), "{what}: the changed unit is carried");
    let m = led.mode("changed", 1);
    assert_eq!(harness_unit(led, &m, other, true, &mut other_runs), UnitEnd::Compiled);
    let c = m.finish();
    assert_eq!((c.carried, c.compiled, other_runs), (0, 1, 1), "{what}: changed-unit counts {c:?}");
}

/// A variable reader over a fixed list.
fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: HashMap<String, String> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    move |k: &str| map.get(k).cloned()
}

fn lines_of(path: &Path) -> Vec<String> {
    fs::read_to_string(path).expect("read the file").lines().map(String::from).collect()
}

#[test]
fn a_changed_byte_of_the_c_file_gives_another_key_and_carries_nothing() {
    let d = test_dir("changed_c_byte");
    let (c, out) = (d.join("a.c"), d.join("a.bin"));
    fs::write(&c, "int main(void) { return 0; }\n").unwrap();
    let args = gcc_args(&["-O0", "-Wall"], &out, &c);
    let k1 = ledger::unit_key(&c, &args, &out, b"1\n", Some(0)).unwrap();
    assert_eq!(k1, ledger::unit_key(&c, &args, &out, b"1\n", Some(0)).unwrap(), "the key is stable");
    fs::write(&c, "int main(void) { return 1; }\n").unwrap();
    let k2 = ledger::unit_key(&c, &args, &out, b"1\n", Some(0)).unwrap();
    assert_ne!(k1, k2);
    let led = open_in(&d, "diff_c", "tool-a", TREE_A);
    led.record(&k1, 1.0);
    assert_only_recorded_is_carried(&led, &k1, &k2, "a changed C byte");
}

#[test]
fn rt_os_portable_against_a_default_ledger_carries_nothing() {
    let d = test_dir("rt_os_portable");
    let dir = d.join("ledger");
    let dir_text = dir.to_string_lossy().to_string();
    // (a) the step names: the default `diff_c`, and `diff_c_portable` under RT_OS=portable; one directory, two files.
    let plain = Config::from_env("diff_c", 1000, &env(&[("CAIMAN_LEDGER_DIR", &dir_text), ("CAIMAN_LEDGER_DEADLINE", "none")])).unwrap().unwrap();
    let linux = Config::from_env("diff_c", 1000, &env(&[("CAIMAN_LEDGER_DIR", &dir_text), ("RT_OS", "linux"), ("CAIMAN_LEDGER_DEADLINE", "none")])).unwrap().unwrap();
    let portable = Config::from_env("diff_c", 1000, &env(&[("CAIMAN_LEDGER_DIR", &dir_text), ("RT_OS", "portable"), ("CAIMAN_LEDGER_DEADLINE", "none")])).unwrap().unwrap();
    assert_eq!(plain.step, "diff_c");
    assert_eq!(linux.step, "diff_c");
    assert_eq!(portable.step, "diff_c_portable");
    let c = d.join("same.c");
    fs::write(&c, "int main(void) { return 0; }\n").unwrap();
    let out = d.join("same.bin");
    let key = ledger::unit_key(&c, &gcc_args(&["-O0"], &out, &c), &out, b"", Some(0)).unwrap();
    let default_ledger = Ledger::open(plain, ident("tool-a", TREE_A)).unwrap();
    default_ledger.record(&key, 1.0);
    assert!(default_ledger.carried(&key));
    let portable_ledger = Ledger::open(portable, ident("tool-a", TREE_A)).unwrap();
    assert_ne!(default_ledger.tsv_path(), portable_ledger.tsv_path());
    assert!(!portable_ledger.carried(&key), "a portable ledger carried a unit the default one recorded");
    let m = portable_ledger.mode("portable", 1);
    let mut runs = 0;
    assert_eq!(harness_unit(&portable_ledger, &m, &key, true, &mut runs), UnitEnd::Compiled);
    assert_eq!((m.finish().carried, runs), (0, 1));
    // (b) the emitted C differs with RT_OS, so even one forced stem carries nothing across the two.
    let src = d.join("tiny.cm");
    fs::write(&src, "pub fn main() { print(1); }\n").unwrap();
    let emit = |os_name: &str| -> PathBuf {
        let out = d.join(format!("tiny_{os_name}.c"));
        let o = Command::new(BIN).env("RT_OS", os_name).arg("--emit-c").arg(&src).arg("-o").arg(&out).output().expect("run --emit-c");
        assert!(o.status.success(), "--emit-c under RT_OS={os_name} failed: {}", String::from_utf8_lossy(&o.stderr));
        out
    };
    let (c_linux, c_portable) = (emit("linux"), emit("portable"));
    assert_ne!(fs::read(&c_linux).unwrap(), fs::read(&c_portable).unwrap(), "the C text is the same under both RT_OS values");
    let bin = d.join("tiny.bin");
    let k_linux = ledger::unit_key(&c_linux, &gcc_args(&["-O0"], &bin, &c_linux), &bin, b"1\n", Some(0)).unwrap();
    let k_portable = ledger::unit_key(&c_portable, &gcc_args(&["-O0"], &bin, &c_portable), &bin, b"1\n", Some(0)).unwrap();
    assert_ne!(k_linux, k_portable);
    let forced = Config { dir: dir.clone(), step: "forced".to_string(), deadline: None };
    let led = Ledger::open(forced, ident("tool-a", TREE_A)).unwrap();
    led.record(&k_linux, 1.0);
    assert_only_recorded_is_carried(&led, &k_linux, &k_portable, "RT_OS=portable on one stem");
}

#[test]
fn another_gcc_argument_gives_another_key_and_carries_nothing() {
    let d = test_dir("other_gcc_argument");
    let (c, out) = (d.join("a.c"), d.join("a.bin"));
    fs::write(&c, "int main(void) { return 0; }\n").unwrap();
    let key = |flags: &[&str]| ledger::unit_key(&c, &gcc_args(flags, &out, &c), &out, b"1\n", Some(0)).unwrap();
    let (k0, k2, k2s) = (key(&["-O0", "-Wall"]), key(&["-O2", "-Wall"]), key(&["-O0", "-Wall", "-Wno-array-bounds"]));
    let led = open_in(&d, "diff_c", "tool-a", TREE_A);
    led.record(&k0, 1.0);
    assert_only_recorded_is_carried(&led, &k0, &k2, "-O2 for -O0");
    assert_only_recorded_is_carried(&led, &k0, &k2s, "an added -Wno flag");
    assert_ne!(k2, k2s);
}

#[test]
fn another_expected_output_gives_another_key_and_carries_nothing() {
    let d = test_dir("other_expected_output");
    let (c, out) = (d.join("a.c"), d.join("a.bin"));
    fs::write(&c, "int main(void) { return 0; }\n").unwrap();
    let args = gcc_args(&["-O0"], &out, &c);
    let key = |stdout: &[u8], code: Option<i32>| ledger::unit_key(&c, &args, &out, stdout, code).unwrap();
    let k = key(b"12\n", Some(0));
    let led = open_in(&d, "diff_c", "tool-a", TREE_A);
    led.record(&k, 1.0);
    assert_only_recorded_is_carried(&led, &k, &key(b"13\n", Some(0)), "one stdout byte");
    assert_only_recorded_is_carried(&led, &k, &key(b"12\n", Some(1)), "another exit code");
    assert_only_recorded_is_carried(&led, &k, &key(b"12\n", None), "no exit code (a signal)");
    // the zero byte keeps `1` + exit `20` apart from `` + exit `120`-like joins.
    assert_ne!(key(b"1", Some(20)), key(b"", Some(120)));
}

#[test]
fn another_tool_line_carries_nothing() {
    let d = test_dir("other_tool_line");
    let k = ledger::key_from(&"1".repeat(64), &"2".repeat(64), &"3".repeat(64));
    {
        let led = open_in(&d, "diff_c", "tool-a", TREE_A);
        led.record(&k, 1.0);
    }
    assert!(open_in(&d, "diff_c", "tool-a", TREE_A).carried(&k), "the same tool and tree carry the unit");
    let led = open_in(&d, "diff_c", "tool-b", TREE_A);
    assert!(!led.carried(&k), "another tool line carried a unit");
    let m = led.mode("m", 1);
    let mut runs = 0;
    assert_eq!(harness_unit(&led, &m, &k, true, &mut runs), UnitEnd::Compiled);
    assert_eq!((m.finish().carried, runs), (0, 1));
}

#[test]
fn another_tree_carries_nothing_and_the_same_tree_again_carries_it() {
    let d = test_dir("other_tree");
    let k = ledger::key_from(&"4".repeat(64), &"5".repeat(64), &"6".repeat(64));
    {
        let led = open_in(&d, "diff_c", "tool-a", TREE_A);
        led.record(&k, 1.0);
        assert!(led.carried(&k));
    }
    let other = open_in(&d, "diff_c", "tool-a", TREE_B);
    assert!(!other.carried(&k), "another tree carried a unit");
    assert_eq!(other.carried_keys(), 0);
    let m = other.mode("m", 1);
    let mut runs = 0;
    assert_eq!(harness_unit(&other, &m, &k, true, &mut runs), UnitEnd::Compiled);
    assert_eq!((m.finish().carried, runs), (0, 1));
    drop(other);
    // the other tree's line is in the file untouched; the first tree still carries its own key, and the second its own.
    let text = fs::read_to_string(d.join("ledger/diff_c.tsv")).unwrap();
    assert_eq!(text.lines().filter(|l| l.contains(&k)).count(), 2, "one line per tree");
    assert!(open_in(&d, "diff_c", "tool-a", TREE_A).carried(&k), "the same tree again carries the unit");
    assert!(open_in(&d, "diff_c", "tool-a", TREE_B).carried(&k), "the second tree carries what it recorded");
}

#[test]
fn another_output_path_or_another_input_c_path_gives_the_same_key() {
    let d = test_dir("other_paths");
    fs::create_dir_all(d.join("one")).unwrap();
    fs::create_dir_all(d.join("two/deeper")).unwrap();
    let (c1, out1) = (d.join("one/prog.c"), d.join("one/prog"));
    let (c2, out2) = (d.join("two/deeper/other_name.c"), d.join("two/deeper/other_bin"));
    fs::write(&c1, "int main(void) { return 0; }\n").unwrap();
    fs::write(&c2, "int main(void) { return 0; }\n").unwrap();
    let k1 = ledger::unit_key(&c1, &gcc_args(&["-O2", "-Wall"], &out1, &c1), &out1, b"7\n", Some(0)).unwrap();
    let k2 = ledger::unit_key(&c2, &gcc_args(&["-O2", "-Wall"], &out2, &c2), &out2, b"7\n", Some(0)).unwrap();
    assert_eq!(k1, k2, "the key depends on a path under the per-process directory");
    let k3 = ledger::unit_key(&c2, &gcc_args(&["-O2", "-Wall", "-Wextra"], &out2, &c2), &out2, b"7\n", Some(0)).unwrap();
    assert_ne!(k1, k3, "a flag that is not a path must change the key");
    let led = open_in(&d, "diff_c", "tool-a", TREE_A);
    led.record(&k1, 1.0);
    assert!(led.carried(&k2));
}

#[test]
fn a_failed_unit_is_not_in_the_file_and_runs_again() {
    let d = test_dir("failed_unit");
    let k = ledger::key_from(&"7".repeat(64), &"8".repeat(64), &"9".repeat(64));
    let tsv = d.join("ledger/diff_c.tsv");
    let mut runs = 0;
    {
        let led = open_in(&d, "diff_c", "tool-a", TREE_A);
        let m = led.mode("first", 1);
        assert_eq!(harness_unit(&led, &m, &k, false, &mut runs), UnitEnd::Failed);
        let c = m.finish();
        assert_eq!((c.failed, c.carried, c.compiled, runs), (1, 0, 0, 1));
    }
    assert!(!fs::read_to_string(&tsv).unwrap().contains(&k), "a failed unit is in the file");
    assert_eq!(lines_of(&tsv).len(), 1, "only the header");
    {
        let led = open_in(&d, "diff_c", "tool-a", TREE_A);
        assert!(!led.carried(&k));
        let m = led.mode("second", 1);
        assert_eq!(harness_unit(&led, &m, &k, false, &mut runs), UnitEnd::Failed);
        assert_eq!(runs, 2, "the failed unit did not run again");
    }
    {
        // it ends equal at last: recorded, and the next invocation carries it.
        let led = open_in(&d, "diff_c", "tool-a", TREE_A);
        let m = led.mode("third", 1);
        assert_eq!(harness_unit(&led, &m, &k, true, &mut runs), UnitEnd::Compiled);
        assert_eq!(runs, 3);
    }
    let led = open_in(&d, "diff_c", "tool-a", TREE_A);
    let m = led.mode("fourth", 1);
    assert_eq!(harness_unit(&led, &m, &k, true, &mut runs), UnitEnd::Carried);
    assert_eq!(runs, 3, "the recorded unit ran again");
}

#[test]
fn a_torn_last_line_is_ignored_and_cut_from_the_file() {
    let d = test_dir("torn_line");
    let tsv = d.join("ledger/diff_c.tsv");
    let (ka, kb, kc) = (
        ledger::key_from(&"a".repeat(64), &"1".repeat(64), &"2".repeat(64)),
        ledger::key_from(&"b".repeat(64), &"1".repeat(64), &"2".repeat(64)),
        ledger::key_from(&"c".repeat(64), &"1".repeat(64), &"2".repeat(64)),
    );
    {
        let led = open_in(&d, "diff_c", "tool-a", TREE_A);
        led.record(&ka, 1.0);
    }
    // A line with all six fields, but cut before its newline (the process was killed in the append).
    {
        use std::io::Write;
        let mut f = fs::OpenOptions::new().append(true).open(&tsv).unwrap();
        write!(f, "{kb}\t{TREE_A}\t{HEAD}\t1.000\t0.50\t1700000000").unwrap();
    }
    assert!(!fs::read(&tsv).unwrap().ends_with(b"\n"));
    let led = open_in(&d, "diff_c", "tool-a", TREE_A);
    assert!(led.carried(&ka), "the complete line before the torn one is carried");
    assert!(!led.carried(&kb), "a torn last line was carried");
    assert!(fs::read(&tsv).unwrap().ends_with(b"\n"), "the torn line was not cut");
    assert_eq!(lines_of(&tsv).len(), 2, "header and the complete line");
    led.record(&kc, 1.0);
    drop(led);
    let lines = lines_of(&tsv);
    assert_eq!(lines.len(), 3, "the next record did not land on its own line: {lines:?}");
    assert!(lines[2].starts_with(&kc));
    let led = open_in(&d, "diff_c", "tool-a", TREE_A);
    assert!(led.carried(&ka) && led.carried(&kc) && !led.carried(&kb));
}

#[test]
fn a_file_with_another_tool_line_becomes_a_stale_file() {
    let d = test_dir("stale_file");
    let ldir = d.join("ledger");
    let k = ledger::key_from(&"d".repeat(64), &"e".repeat(64), &"f".repeat(64));
    {
        let led = open_in(&d, "diff_c", "tool-a", TREE_A);
        led.record(&k, 1.0);
    }
    let header = |t: &str| format!("# caiman-ledger/1 tool={t}");
    {
        let led = open_in(&d, "diff_c", "tool-b", TREE_A);
        assert!(!led.carried(&k));
    }
    let stale1 = lines_of(&ldir.join("diff_c.tsv.stale-1"));
    assert_eq!(stale1.len(), 2, "the stale file keeps its header and its line");
    assert_eq!(stale1[0], header("tool-a"));
    assert!(stale1[1].starts_with(&k));
    assert_eq!(lines_of(&ldir.join("diff_c.tsv")), vec![header("tool-b")], "the new file holds only the new header");
    {
        let led = open_in(&d, "diff_c", "tool-c", TREE_A);
        assert!(!led.carried(&k));
    }
    assert_eq!(lines_of(&ldir.join("diff_c.tsv.stale-2")), vec![header("tool-b")], "a third tool makes stale-2");
    assert_eq!(lines_of(&ldir.join("diff_c.tsv.stale-1")), stale1, "stale-1 is untouched");
    assert_eq!(lines_of(&ldir.join("diff_c.tsv")), vec![header("tool-c")]);
    // the same tool again keeps its file.
    open_in(&d, "diff_c", "tool-c", TREE_A);
    assert!(!ldir.join("diff_c.tsv.stale-3").exists());
}

#[test]
fn the_default_deadline_is_85_percent_of_the_gate_step_limit() {
    let dir = "/tmp/caiman-ledger-unused";
    let cfg = |pairs: &[(&str, &str)]| {
        let mut all = vec![("CAIMAN_LEDGER_DIR", dir)];
        all.extend_from_slice(pairs);
        Config::from_env("diff_c", 1_000_000, &env(&all))
    };
    assert_eq!(cfg(&[("GATE_LOAD_FACTOR", "2")]).unwrap().unwrap().deadline, Some(1_000_000 + 6120));
    assert_eq!(cfg(&[("GATE_STEP_TIMEOUT", "1000")]).unwrap().unwrap().deadline, Some(1_000_000 + 850));
    assert_eq!(cfg(&[("GATE_STEP_TIMEOUT", "1000"), ("GATE_LOAD_FACTOR", "3")]).unwrap().unwrap().deadline, Some(1_000_850), "the timeout wins");
    assert_eq!(cfg(&[("GATE_LOAD_FACTOR", "1")]).unwrap().unwrap().deadline, Some(1_000_000 + 3060));
    assert_eq!(ledger::gate_step_limit(&env(&[("GATE_LOAD_FACTOR", "3")])), Ok(10800));
    assert_eq!(ledger::gate_step_limit(&env(&[("GATE_STEP_TIMEOUT", "77")])), Ok(77));
    assert!(ledger::gate_step_limit(&env(&[("GATE_STEP_TIMEOUT", "soon")])).is_err());
    assert!(ledger::gate_step_limit(&env(&[("GATE_LOAD_FACTOR", "x")])).is_err());
    // without either variable the load decides: one of 3600, 7200 or 10800.
    let limit = ledger::gate_step_limit(&env(&[])).unwrap();
    assert!([3600, 7200, 10800].contains(&limit), "limit {limit}");
    assert_eq!(ledger::default_deadline(5, &env(&[("GATE_STEP_TIMEOUT", "100")])), Ok(Some(90)));
    // a zero limit is no limit (GNU timeout reads 0 as no timeout), so no deadline
    assert_eq!(ledger::default_deadline(5, &env(&[("GATE_STEP_TIMEOUT", "0")])), Ok(None));
    assert_eq!(cfg(&[("GATE_STEP_TIMEOUT", "0")]).unwrap().unwrap().deadline, None);
    assert_eq!(cfg(&[("GATE_LOAD_FACTOR", "0")]).unwrap().unwrap().deadline, None);
    // CAIMAN_LEDGER_DEADLINE
    assert_eq!(cfg(&[("CAIMAN_LEDGER_DEADLINE", "none")]).unwrap().unwrap().deadline, None);
    assert_eq!(cfg(&[("CAIMAN_LEDGER_DEADLINE", "123")]).unwrap().unwrap().deadline, Some(123));
    assert!(cfg(&[("CAIMAN_LEDGER_DEADLINE", "soon")]).is_err());
    assert!(cfg(&[("CAIMAN_LEDGER_DEADLINE", "-5")]).is_err());
    // the directory: unset or empty is off, a relative one is an error, the step name is checked.
    assert_eq!(Config::from_env("diff_c", 0, &env(&[])), Ok(None));
    assert_eq!(Config::from_env("diff_c", 0, &env(&[("CAIMAN_LEDGER_DIR", "")])), Ok(None));
    assert!(Config::from_env("diff_c", 0, &env(&[("CAIMAN_LEDGER_DIR", "relative/dir")])).is_err());
    assert!(cfg(&[("CAIMAN_LEDGER_STEP", "a/b")]).is_err());
    assert!(cfg(&[("CAIMAN_LEDGER_STEP", "a b")]).is_err());
    assert_eq!(cfg(&[("CAIMAN_LEDGER_STEP", "mine")]).unwrap().unwrap().step, "mine");
    assert_eq!(cfg(&[("RT_OS", "portable")]).unwrap().unwrap().step, "diff_c_portable");
    assert_eq!(cfg(&[("RT_OS", "Portable")]).unwrap().unwrap().step, "diff_c", "only exactly `portable` counts");
    assert_eq!(cfg(&[("RT_OS", "macos")]).unwrap().unwrap().step, "diff_c_macos");
    assert_eq!(cfg(&[("RT_OS", "Macos")]).unwrap().unwrap().step, "diff_c", "only exactly `macos` counts");
    // the load factor
    assert_eq!(ledger::load_factor_from(25.0, 12), 3);
    assert_eq!(ledger::load_factor_from(0.5, 12), 1);
    assert_eq!(ledger::load_factor_from(13.0, 12), 2);
    assert_eq!(ledger::load_factor_from(12.0, 12), 1);
    assert_eq!(ledger::load_factor_from(100.0, 12), 3);
    assert_eq!(ledger::load_factor_from(0.0, 12), 1);
}

#[test]
fn past_deadline_follows_the_configured_deadline() {
    let d = test_dir("past_deadline");
    let make = |deadline: Option<u64>, step: &str| Ledger::open(Config { dir: d.join("ledger"), step: step.to_string(), deadline }, ident("tool-a", TREE_A)).unwrap();
    assert!(make(Some(1), "past").past_deadline());
    assert!(!make(Some(ledger::unix_now() + 100_000), "future").past_deadline());
    assert!(!make(None, "none").past_deadline());
}

/// The fields of a progress.json, in file order, read by python's json module: `key=<json value>` per line.
fn progress_fields(path: &Path) -> Vec<String> {
    let code = "import json,sys\nd=json.load(open(sys.argv[1]))\nfor k in d:\n    print(k+'='+json.dumps(d[k]))";
    let o = Command::new("python3").args(["-I", "-c", code]).arg(path).output().expect("run python3");
    assert!(o.status.success(), "progress.json is not valid JSON: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).lines().map(String::from).collect()
}

fn field(fields: &[String], name: &str) -> String {
    let p = format!("{name}=");
    fields.iter().find_map(|f| f.strip_prefix(&p)).unwrap_or_else(|| panic!("no field {name} in {fields:?}")).to_string()
}

#[test]
fn progress_json_sums_the_modes_and_names_the_state() {
    let d = test_dir("progress_json");
    let tool = "a\"b\\c\u{1}d";
    let led = Ledger::open(Config { dir: d.join("ledger"), step: "diff_c".to_string(), deadline: None }, ident(tool, TREE_A)).unwrap();
    assert_eq!(led.progress_path(), d.join("ledger/diff_c.progress.json"));
    let a = led.mode("a", 3);
    let b = led.mode("b", 2);
    let f = progress_fields(led.progress_path());
    let names: Vec<&str> = f.iter().map(|l| l.split('=').next().unwrap()).collect();
    assert_eq!(names, ["schema", "step", "tool", "head", "tree", "dirty", "units_total", "units_done", "units_failed", "carried", "state", "updated"]);
    assert_eq!(field(&f, "schema"), "\"caiman-ledger-progress/1\"");
    assert_eq!(field(&f, "step"), "\"diff_c\"");
    assert_eq!(field(&f, "tool"), r#""a\"b\\c\u0001d""#);
    assert_eq!(field(&f, "head"), format!("\"{HEAD}\""));
    assert_eq!(field(&f, "tree"), format!("\"{TREE_A}\""));
    assert_eq!(field(&f, "dirty"), "false");
    assert_eq!((field(&f, "units_total").as_str(), field(&f, "units_done").as_str(), field(&f, "state").as_str()), ("5", "0", "\"running\""));
    a.unit(UnitEnd::Compiled);
    a.unit(UnitEnd::Carried);
    b.unit(UnitEnd::Skipped);
    b.unit(UnitEnd::Unsupported);
    let f = progress_fields(led.progress_path());
    assert_eq!((field(&f, "units_done").as_str(), field(&f, "carried").as_str(), field(&f, "units_failed").as_str()), ("4", "1", "0"), "counts are summed over both modes");
    assert_eq!(field(&f, "state"), "\"running\"", "a mode has not finished");
    let ca = a.finish();
    let cb = b.finish();
    assert_eq!((ca.total, ca.done, ca.compiled, ca.carried, ca.left()), (3, 2, 1, 1, 1));
    assert_eq!((cb.total, cb.done, cb.skipped, cb.unsupported, cb.left()), (2, 2, 1, 1, 0));
    let f = progress_fields(led.progress_path());
    assert_eq!(field(&f, "state"), "\"budget\"", "all modes ended and a unit is left");
    assert_eq!((field(&f, "units_total").as_str(), field(&f, "units_done").as_str()), ("5", "4"));
    // a failed unit makes the state failed, whatever else is going on.
    let c = led.mode("c", 1);
    c.unit(UnitEnd::Failed);
    let f = progress_fields(led.progress_path());
    assert_eq!((field(&f, "state").as_str(), field(&f, "units_failed").as_str()), ("\"failed\"", "1"));
    let c_counts = c.finish();
    assert_eq!(c_counts.failed, 1);
    // no temp file is left behind.
    let leftovers: Vec<String> = fs::read_dir(d.join("ledger")).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n.contains(".tmp-")).collect();
    assert!(leftovers.is_empty(), "temp files left: {leftovers:?}");
    // done: every unit of every mode ended.
    let d2 = Ledger::open(Config { dir: d.join("ledger2"), step: "diff_c".to_string(), deadline: None }, ident("tool-a", TREE_A)).unwrap();
    let m = d2.mode("m", 2);
    m.unit(UnitEnd::Compiled);
    m.unit(UnitEnd::Carried);
    m.finish();
    assert_eq!(field(&progress_fields(d2.progress_path()), "state"), "\"done\"");
}

#[test]
fn a_panic_while_a_unit_guard_lives_counts_one_failed_unit() {
    let d = test_dir("unit_guard");
    let led = open_in(&d, "fuzz_tail", "tool-a", TREE_A);
    let m = led.mode("fuzz_tail", 3);
    let g = m.guard();
    m.unit(UnitEnd::Compiled);
    g.disarm();
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _g = m.guard();
        panic!("a unit failed on purpose");
    }));
    assert!(r.is_err());
    let c = m.finish();
    assert_eq!((c.done, c.compiled, c.failed, c.left()), (2, 1, 1, 1));
    assert_eq!(field(&progress_fields(led.progress_path()), "state"), "\"failed\"");
}

#[test]
fn the_budget_and_mode_lines_have_the_d6_format() {
    let c = Counts { total: 10, done: 7, carried: 3, compiled: 2, skipped: 1, unsupported: 1, failed: 0 };
    assert_eq!(c.left(), 3);
    assert_eq!(c.line("diff_c_o2"), "ledger diff_c_o2: compiled: 2 carried: 3 skipped: 1 unsupported: 1 failed: 0 left: 3 of 10");
    assert!(c.line("x").contains("compiled: 2 carried: 3"));
    assert_eq!(c.budget_line(), "BUDGET: 7 of 10 units checked (3 carried); run this step again to continue");
    assert_eq!(Counts::default().left(), 0);
    assert_eq!(Counts { total: 1, done: 5, ..Counts::default() }.left(), 0, "left saturates");
}

#[test]
fn the_identity_commands_work() {
    assert_eq!(ledger::sha256_bytes(b"abc").unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    let d = test_dir("identity");
    let f = d.join("abc.txt");
    fs::write(&f, "abc").unwrap();
    assert_eq!(ledger::sha256_file(&f).unwrap(), ledger::sha256_bytes(b"abc").unwrap());
    assert!(ledger::sha256_file(&d.join("missing")).is_err());
    let big = vec![b'x'; 3_000_000];
    assert_eq!(ledger::sha256_bytes(&big).unwrap().len(), 64);
    let tool = ledger::tool_id(Path::new(BIN)).unwrap();
    assert_eq!(tool.matches(':').count(), 3, "sha256:gcc:kernel:libc, got {tool}");
    assert!(tool.split(':').nth(1).unwrap().contains(' '), "the gcc field holds the version and the machine: {tool}");
    assert!(!tool.contains('\n'));
    let (tree, head, _dirty) = ledger::git_state(&Path::new(env!("CARGO_MANIFEST_DIR")).join("..")).unwrap();
    assert!(tree.len() >= 40 && head.len() >= 40);
    assert!(ledger::git_state(&d.join("nope")).is_err(), "a missing directory has no git state");
    let args = os(&["-O2", "-o", "/p/out", "/p/in.c", "-lm"]);
    assert_eq!(ledger::args_bytes(&args, Path::new("/p/out"), Path::new("/p/in.c")), b"-O2\0-o\0-lm\0".to_vec());
    assert_eq!(ledger::expected_bytes(b"hi\n", Some(3)), b"hi\n\x003".to_vec());
    assert_eq!(ledger::expected_bytes(b"", None), b"\x00signal".to_vec());
}

#[test]
fn b2036_runtime_env_vars_in_tool_id_and_directory_lock_serialize_invocations() {
    let tool_plain = ledger::tool_id_with_env(Path::new(BIN), &env(&[])).unwrap();
    let tool_env = ledger::tool_id_with_env(
        Path::new(BIN),
        &env(&[
            ("CAIMAN_EPOLL", "1"),
            ("CAIMAN_CRC", "table"),
            ("CAIMAN_SEED", "42"),
            ("CAIMAN_STATS", "1"),
            ("UBSAN_OPTIONS", "print_stacktrace=1"),
            ("LSAN_OPTIONS", "verbosity=1:log_threads=1"),
        ]),
    )
    .unwrap();
    assert_ne!(tool_plain, tool_env);
    assert_eq!(tool_env.matches(':').count(), 3, "colon count must remain 3 even with colons in LSAN_OPTIONS: {tool_env}");
    for expected_piece in [
        "CAIMAN_EPOLL=1",
        "CAIMAN_CRC=table",
        "CAIMAN_SEED=42",
        "CAIMAN_STATS=1",
        "UBSAN_OPTIONS=print_stacktrace=1",
        "LSAN_OPTIONS=verbosity=1%3Alog_threads=1",
    ] {
        assert!(tool_env.contains(expected_piece), "missing {expected_piece} in {tool_env}");
    }

    // Two concurrent invocations on one ledger directory serialize on the step lock and observe different tool env lines as stale.
    let d = test_dir("b2036_lock");
    let k = ledger::key_from(&"7".repeat(64), &"8".repeat(64), &"9".repeat(64));
    let led1 = open_in(&d, "diff_c", &tool_plain, TREE_A);
    let d_thread = d.clone();
    let k_thread = k.clone();
    let tool_same = tool_plain.clone();
    let handle = std::thread::spawn(move || {
        let led2 = open_in(&d_thread, "diff_c", &tool_same, TREE_A);
        led2.carried(&k_thread)
    });
    std::thread::sleep(std::time::Duration::from_millis(80));
    led1.record(&k, 0.5);
    drop(led1);
    assert!(handle.join().unwrap(), "second invocation must serialize behind first and see recorded key");

    // Different inherited runtime env rotates the ledger to .stale-1 instead of carrying stale results.
    let led_env = open_in(&d, "diff_c", &tool_env, TREE_A);
    assert!(!led_env.carried(&k), "changed runtime env must not carry from plain ledger");
    assert!(d.join("ledger/diff_c.tsv.stale-1").exists());
}
