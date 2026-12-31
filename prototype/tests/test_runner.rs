//! Lane 039: the test runner (`caiman-proto test`). Each test runs the real binary on the files in tests/testing/ or on
//! a file written here, with `CAIMAN_STATE_DIR` pointing at a private directory so `--failed` and `--fast` state never
//! leaks between tests.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn manifest() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("test_runner_{}", name));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn run_in(state: &Path, args: &[&str]) -> Output {
    Command::new(BIN).arg("test").args(args).env("CAIMAN_STATE_DIR", state).current_dir(manifest()).output().expect("run caiman-proto test")
}

fn text(o: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

fn demo() -> &'static str {
    "tests/testing/demo/dur_demo.cm"
}

/// C1: test blocks, examples and `?` work on both engines; a failing row names `file:line` and shows got and want.
#[test]
fn c1_failures_name_the_unit_and_show_the_values() {
    let st = scratch("c1");
    let o = run_in(&st, &[demo()]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(1), "{}", t);
    assert!(t.contains("FAIL tests/testing/demo/dur_demo.cm:16  a failing check shows values"), "{}", t);
    assert!(t.contains("check double(2) == 5   (line 17)"), "{}", t);
    assert!(t.contains("double(2) = 4"), "{}", t);
    // examples: the row is the name, the call is printed with its value, and the replay line is `file:line`
    assert!(t.contains("FAIL tests/testing/demo/dur_demo.cm:32  double examples"), "{}", t);
    assert!(t.contains("double(5) = 10"), "{}", t);
    assert!(t.contains("replay: caiman test tests/testing/demo/dur_demo.cm:32"), "{}", t);
    // `?` ends the unit as a failure carrying the error
    assert!(t.contains("the test ended on `?` with Err(DurError::NoUnit)"), "{}", t);
    // a bare variant in a cell resolves against the declared types
    assert!(t.contains("= Err(DurError::BadUnit(120))"), "{}", t);
    // todo and panics rows
    assert!(t.contains("TODO tests/testing/demo/dur_demo.cm:44"), "{}", t);
    assert!(t.contains("the call returned; the row expects it to stop"), "{}", t);
    assert!(t.contains("9 passed; 5 failed; 1 todo; 0 errors; 0 engine diffs; 15 units, engines interp+c"), "{}", t);
}

/// C1: isolation. The reader must find an empty disk whatever ran before it.
#[test]
fn c1_units_run_on_a_fresh_disk() {
    let st = scratch("iso");
    let o = run_in(&st, &["tests/testing/isolation.cm"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert!(text(&o).contains("3 passed"), "{}", text(&o));
    // the C engine alone, one job: the order is writer, reader, writer in one binary
    let o = run_in(&st, &["tests/testing/isolation.cm", "--engine", "c", "-j", "1"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
}

/// The JSON lines carry the stable resource record of DECISIONS 103.46.
#[test]
fn json_lines_have_the_resource_record() {
    let st = scratch("json");
    let o = run_in(&st, &["tests/testing/shapes_037.cm", "--json"]);
    let t = String::from_utf8_lossy(&o.stdout).to_string();
    let lines: Vec<&str> = t.lines().collect();
    // 6 units from the file, each on two engines
    assert_eq!(lines.len(), 12, "{}", t);
    for l in &lines {
        assert!(l.starts_with("{\"schema\":\"caiman-test/1\",\"unit\":"), "{}", l);
        for key in [
            "\"file\":", "\"line\":", "\"name\":", "\"kind\":", "\"engine\":", "\"verdict\":\"pass\"", "\"seed\":", "\"reached\":[",
            "\"wall_us\":", "\"allocs\":", "\"frees\":", "\"live\":", "\"bytes_new\":", "\"peak_live_bytes\":", "\"bytes_copied\":",
            "\"bytes_zeroed\":", "\"frames\":", "\"peak_rss_kb\":", "\"instructions\":", "\"cycles\":", "\"ops\":",
        ] {
            assert!(l.contains(key), "missing {} in {}", key, l);
        }
    }
    // the C engine measures allocations and RSS; the interpreter counts operations instead
    let c = lines.iter().find(|l| l.contains("\"engine\":\"c\"")).unwrap();
    assert!(!c.contains("\"allocs\":null") && !c.contains("\"peak_rss_kb\":null") && c.contains("\"ops\":null"), "{}", c);
    let i = lines.iter().find(|l| l.contains("\"engine\":\"interp\"")).unwrap();
    assert!(i.contains("\"allocs\":null") && !i.contains("\"ops\":null"), "{}", i);
    // --out writes the same lines next to the human text
    let f = st.join("out.jsonl");
    let o = run_in(&st, &["tests/testing/shapes_037.cm", "--out", f.to_str().unwrap()]);
    assert!(text(&o).contains("test result: ok"), "{}", text(&o));
    assert_eq!(std::fs::read_to_string(&f).unwrap().lines().count(), 12);
}

#[test]
fn wide_mode_shows_the_resource_columns() {
    let st = scratch("wide");
    let o = run_in(&st, &["tests/testing/shapes_037.cm", "--wide"]);
    let t = text(&o);
    assert!(t.contains("allocs") && t.contains("peak_live") && t.contains("zeroed") && t.contains("rss"), "{}", t);
    assert!(t.contains("PASS  tests/testing/shapes_037.cm:12"), "{}", t);
}

/// C2 (real side): the shapes pass here; tools/test_revert_037.sh shows them failing with the rule reverted.
#[test]
fn c2_shapes_pass_on_the_fixed_checker() {
    let st = scratch("shapes");
    let o = run_in(&st, &["tests/testing/shapes_037.cm", "tests/testing/compile/shape_bare_uppercase.cm", "tests/testing/compile/shape_not_exhaustive.cm"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert!(text(&o).contains("8 passed; 0 failed"), "{}", text(&o));
}

/// File-level compile-fail: the code and the caret line must match a real diagnostic; a wrong caret fails.
#[test]
fn compile_fail_checks_code_and_caret_line() {
    let st = scratch("cf");
    let d = st.join("cf");
    std::fs::create_dir_all(d.join("compile")).unwrap();
    let ok: String = "// expect: compile E1413\nenum S { A, B }\nfn f(s: S): Int { match s { S::A => 1, Bb => 2 } }\n//                                                  ^ E1413 no variant `Bb`\npub fn main() { print(f(S::A)); }\n".to_string();
    let wrong_line = ok.replace("enum S { A, B }\n", "enum S { A, B }\n//   ^ E1413\n");
    let wrong_code = ok.replace("^ E1413 no variant", "^ E1407 no variant");
    let compiles = "// expect: compile E1413\npub fn main() { print(1); }\n";
    for (n, src) in [("ok", &ok[..]), ("wrong_line", &wrong_line[..]), ("wrong_code", &wrong_code[..]), ("compiles", compiles)] {
        std::fs::write(d.join("compile").join(format!("{}.cm", n)), src).unwrap();
    }
    let o = run_in(&st, &[d.join("compile").to_str().unwrap()]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(1), "{}", t);
    assert!(t.contains("1 passed; 3 failed"), "{}", t);
    assert!(t.contains("the program compiled; expected E1413"), "{}", t);
    assert!(t.contains("caret at line") && t.contains("expected E1407"), "{}", t);
}

#[test]
fn selectors_narrow_the_run() {
    let st = scratch("sel");
    let count = |args: &[&str]| -> usize {
        let mut a = vec!["--list"];
        a.extend_from_slice(args);
        String::from_utf8_lossy(&run_in(&st, &a).stdout).lines().filter(|l| !l.is_empty()).count()
    };
    let all = count(&[demo()]);
    assert_eq!(all, 15);
    // file:line: a test by any line of its body, a row by its line, an examples block by its header line
    assert_eq!(count(&["tests/testing/demo/dur_demo.cm:18"]), 1);
    assert_eq!(count(&["tests/testing/demo/dur_demo.cm:40"]), 1);
    assert_eq!(count(&["tests/testing/demo/dur_demo.cm:29"]), 3, "the header of `examples double` takes its rows");
    // name glob (a word with no wildcard is a substring) and --kind
    assert_eq!(count(&[demo(), "arithmetic"]), 1);
    assert_eq!(count(&[demo(), "*question*"]), 1);
    assert_eq!(count(&[demo(), "--kind", "test"]), 3);
    assert_eq!(count(&[demo(), "--kind", "examples"]), 12);
    // shards partition the units
    let (a, b, c) = (count(&[demo(), "--shard", "1/3"]), count(&[demo(), "--shard", "2/3"]), count(&[demo(), "--shard", "3/3"]));
    assert_eq!(a + b + c, all, "{} {} {}", a, b, c);
    // the matrix selectors (lane 040 matrix): an unknown value stops the run and lists the valid ones (R2 fixed this
    // check: R-MAT-5 is a real rule now, so the unknown value is the one that must fail)
    let o = run_in(&st, &["--rule", "R-NOPE-9"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(text(&o).contains("unknown rule `R-NOPE-9`; valid values:"), "{}", text(&o));
}

/// `--failed` reruns only the last run's failures; `--fast` skips units measured slower than the budget.
#[test]
fn failed_and_fast_use_the_stored_state() {
    let st = scratch("state");
    let list = |args: &[&str]| -> usize {
        let mut a = vec!["--list"];
        a.extend_from_slice(args);
        String::from_utf8_lossy(&run_in(&st, &a).stdout).lines().filter(|l| !l.is_empty()).count()
    };
    let first = run_in(&st, &[demo()]);
    assert_eq!(first.status.code(), Some(1));
    assert_eq!(list(&[demo(), "--failed"]), 6, "5 failures and the todo row");
    let again = run_in(&st, &[demo(), "--failed"]);
    assert!(text(&again).contains("0 passed; 5 failed; 1 todo"), "{}", text(&again));
    // a stored time over the budget removes the unit from `--fast`
    std::fs::write(st.join("times.tsv"), "tests/testing/demo/dur_demo.cm:16\t5000\ntests/testing/demo/dur_demo.cm:32\t900\n").unwrap();
    assert_eq!(list(&[demo(), "--fast"]), 14);
    assert_eq!(list(&[demo(), "--fast", "--budget-ms", "100"]), 13);
}

/// `--changed` selects the files that reach a changed or untracked file (conservative: whole files).
#[test]
fn changed_selects_files_that_reach_a_changed_file() {
    let st = scratch("changed");
    let probe = manifest().join("tests/testing/zz_changed_probe.cm");
    std::fs::write(&probe, "fn one(): Int { 1 }\nexamples one { () => 1; }\n").unwrap();
    let o = Command::new(BIN)
        .args(["test", "--list", "--changed", "tests/testing"])
        .env("CAIMAN_STATE_DIR", &st)
        .current_dir(manifest())
        .output()
        .unwrap();
    let _ = std::fs::remove_file(&probe);
    let t = text(&o);
    assert!(t.contains("tests/testing/zz_changed_probe.cm:2"), "{}", t);
    let o = run_in(&st, &["--list", "--changed", "--since", "--oops", "tests/testing"]);
    assert_eq!(o.status.code(), Some(2), "a --since value that looks like an option is refused: {}", text(&o));
}

#[test]
fn b1879_changed_works_inside_git_ignored_scratch_tree() {
    let st = scratch("changed_ignored");
    let tree = manifest().join("../scratch/b1879_ignored_tree/tests/testing");
    std::fs::create_dir_all(&tree).unwrap();
    let probe = tree.join("zz_ignored_probe.cm");
    std::fs::write(&probe, "fn one(): Int { 1 }\nexamples one { () => 1; }\n").unwrap();
    let o = Command::new(BIN)
        .args(["test", "--list", "--changed", "tests/testing"])
        .env("CAIMAN_STATE_DIR", &st)
        .current_dir(manifest().join("../scratch/b1879_ignored_tree"))
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(manifest().join("../scratch/b1879_ignored_tree"));
    let t = text(&o);
    assert!(o.status.success(), "{}", t);
    assert!(t.contains("tests/testing/zz_ignored_probe.cm:2"), "{}", t);
}

/// A stop in an `examples` row is a row (`=> panics`), and the text is checked.
#[test]
fn panics_rows_check_the_stop_text() {
    let st = scratch("panics");
    let f = st.join("p.cm");
    std::fs::write(
        &f,
        "fn big(n: Int): Int { n * 4611686018427387904 }\nexamples big {\n    3 => panics \"overflow\";\n    3 => panics \"nope\";\n    0 => panics;\n    1 => 4611686018427387904;\n}\n",
    )
    .unwrap();
    let o = run_in(&st, &[f.to_str().unwrap()]);
    let t = text(&o);
    assert!(t.contains("2 passed; 2 failed"), "{}", t);
    assert!(t.contains("stopped with `integer overflow`, expected text `nope`"), "{}", t);
    assert!(t.contains("the call returned; the row expects it to stop"), "{}", t);
}

/// `todo` type-checks and stops with "not implemented"; a test of it is red-first.
#[test]
fn todo_functions_fail_with_not_implemented() {
    let st = scratch("todo");
    let f = st.join("t.cm");
    std::fs::write(&f, "fn later(n: Int): Int = todo;\ntest \"later works\" { check later(1) == 2; }\n").unwrap();
    let o = run_in(&st, &[f.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(1));
    assert!(text(&o).contains("not implemented: later"), "{}", text(&o));
    // outside `caiman test` the function builds and stops when called
    let g = st.join("g.cm");
    std::fs::write(&g, "fn later(n: Int): Int = todo;\npub fn main() { print(later(1)); }\n").unwrap();
    let o = Command::new(BIN).arg(&g).output().unwrap();
    assert_eq!(o.status.code(), Some(70));
}

/// Test items are absent from every other build: a program with tests runs like the same program without them.
#[test]
fn test_items_are_dropped_from_normal_builds() {
    let st = scratch("strip");
    let f = st.join("s.cm");
    std::fs::write(&f, "fn one(): Int { 1 }\ntest \"t\" { check one() == 2; }\nexamples one { () => 3; }\npub fn main() { print(one()); }\n").unwrap();
    let o = Command::new(BIN).arg(&f).output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "1"); // the quiet default of lane 044 prints the text only
    let c = Command::new(BIN).arg("--emit-c").arg(&f).output().unwrap();
    assert!(c.status.success());
    assert!(!String::from_utf8_lossy(&c.stdout).contains("__unit"));
}

/// `check` keeps short-circuit semantics and `||` reports once, with both sides.
#[test]
fn check_short_circuits_and_captures_both_sides_of_or() {
    let st = scratch("check");
    let f = st.join("c.cm");
    std::fs::write(
        &f,
        "fn boom(): Int { 1 / 0 }\nfn two(): Int { 2 }\n\
         test \"and stops at the first false\" { check two() == 3 && boom() == 1; }\n\
         test \"or does not evaluate the right side when the left holds\" { check two() == 2 || boom() == 1; }\n\
         test \"or reports once\" { check two() == 3 || two() == 4; }\n",
    )
    .unwrap();
    let o = run_in(&st, &[f.to_str().unwrap()]);
    let t = text(&o);
    assert!(t.contains("1 passed; 2 failed"), "{}", t);
    assert!(!t.contains("division"), "the right side of && ran after a false left: {}", t);
    assert_eq!(t.matches("two() = 2").count(), 3, "or reports one failure with both sides, && one: {}", t);
}

/// A differential run flags a disagreement only when there is one; `--engine` limits the run.
#[test]
fn engine_selection() {
    let st = scratch("eng");
    let o = run_in(&st, &["tests/testing/diff_seed.cm", "--engine", "interp"]);
    assert!(text(&o).contains("engines interp,"), "{}", text(&o));
    assert_eq!(o.status.code(), Some(0));
    let o = run_in(&st, &["tests/testing/diff_seed.cm", "--engine", "c", "--sanitize"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert!(text(&o).contains("ASan+UBSan"));
}

/// `--seed` is replayed: the report line carries it.
#[test]
fn seed_is_part_of_the_replay_line() {
    let st = scratch("seed");
    let o = run_in(&st, &[demo(), "--seed", "7", "--engine", "interp"]);
    assert!(text(&o).contains("replay: caiman test tests/testing/demo/dur_demo.cm:16 --seed 7"), "{}", text(&o));
}

/// `--perf` adds instruction and cycle counts to the C engine's record (the runtime's own counters, lane 144 R2).
#[test]
fn perf_counters_appear_with_the_flag() {
    let st = scratch("perf");
    let o = run_in(&st, &["tests/testing/shapes_037.cm:12", "--engine", "c", "--perf", "--json"]);
    let t = String::from_utf8_lossy(&o.stdout).to_string();
    // perf may be installed but refused (paranoid setting): then the fields stay null, which is also a valid record
    assert!(t.contains("\"instructions\":"), "{}", t);
    assert!(t.lines().all(|l| l.contains("\"verdict\":\"pass\"")), "{}", t);
}

/// The guide's testing section quotes tests/testing/guide_tests.cm verbatim; the file passes.
#[test]
fn the_guide_example_is_a_real_passing_file() {
    let st = scratch("guide");
    let src = std::fs::read_to_string(manifest().join("tests/testing/guide_tests.cm")).unwrap();
    let guide = std::fs::read_to_string(manifest().join("../docs/spec/LANGUAGE_GUIDE.md")).unwrap();
    assert!(guide.contains(&src), "docs/spec/LANGUAGE_GUIDE.md section 16 no longer quotes tests/testing/guide_tests.cm");
    let o = run_in(&st, &["tests/testing/guide_tests.cm"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert!(text(&o).contains("4 passed"), "{}", text(&o));
}

/// `--watch` blocks on file events (inotify) and reruns when a test file is saved.
#[cfg(target_os = "linux")]
#[test]
fn watch_reruns_when_a_file_changes() {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    let st = scratch("watch");
    let f = st.join("w.cm");
    std::fs::write(&f, "fn one(): Int { 1 }\nexamples one { () => 1; }\n").unwrap();
    let mut child = Command::new(BIN)
        .args(["test", f.to_str().unwrap(), "--watch", "--engine", "interp"])
        .env("CAIMAN_STATE_DIR", &st)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut next = |want: &str| -> String {
        loop {
            let l = lines.next().expect("watch output ended").unwrap();
            if l.contains(want) {
                return l;
            }
        }
    };
    assert!(next("test result").contains("test result: ok. 1 passed"));
    next("watching");
    std::fs::write(&f, "fn one(): Int { 2 }\nexamples one { () => 1; }\n").unwrap();
    assert!(next("test result").contains("test result: FAILED. 0 passed; 1 failed"));
    let _ = child.kill();
    let _ = child.wait();
}

/// The JSON records of a run: (unit, engine, verdict) per line.
fn records(o: &Output) -> Vec<(String, String, String)> {
    let field = |l: &str, k: &str| -> String {
        let pat = format!("\"{}\":\"", k);
        let i = l.find(&pat).map(|i| i + pat.len()).unwrap_or(0);
        l[i..].split('"').next().unwrap_or("").to_string()
    };
    String::from_utf8_lossy(&o.stdout).lines().filter(|l| l.starts_with('{')).map(|l| (field(l, "unit"), field(l, "engine"), field(l, "verdict"))).collect()
}

/// Lane 144 R2 (B-465): two examples rows on one line are two units. Their ids add the index on the line; a line with
/// one unit keeps `file:line`; `file:line:index` selects one of them.
#[test]
fn r2_rows_on_one_line_have_distinct_ids() {
    let st = scratch("r2_ids");
    let f = "tests/testing/runner/rows_one_line.cm";
    let o = run_in(&st, &[f, "--json"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let mut ids: Vec<(String, String)> = records(&o).into_iter().filter(|x| x.1 == "interp").map(|x| (x.0, x.2)).collect();
    ids.sort();
    let mut want = vec![
        ("tests/testing/runner/rows_one_line.cm:7:0".to_string(), "pass".to_string()),
        ("tests/testing/runner/rows_one_line.cm:7:1".to_string(), "pass".to_string()),
        ("tests/testing/runner/rows_one_line.cm:8".to_string(), "pass".to_string()),
        ("tests/testing/runner/rows_one_line.cm:11".to_string(), "pass".to_string()),
    ];
    want.sort();
    assert_eq!(ids, want, "{}", text(&o));
    // the selector names one unit of the line: the second row alone
    let one = run_in(&st, &[&format!("{}:7:1", f), "--engine", "interp", "--json"]);
    let rec = records(&one);
    assert_eq!(rec.len(), 1, "{}", text(&one));
    assert_eq!(rec[0].0, "tests/testing/runner/rows_one_line.cm:7:1");
    // --list shows the same ids
    let l = run_in(&st, &["--list", f]);
    assert!(text(&l).contains("examples  tests/testing/runner/rows_one_line.cm:7:1  2 => 4"), "{}", text(&l));
}

/// Lane 144 R2 (B-465 timeouts): a unit that runs past `--timeout-ms` is `timeout` on both engines, the other unit still
/// passes, and the whole run ends within twice the limit plus compile time.
#[test]
fn r2_a_spinning_unit_times_out_on_both_engines() {
    let st = scratch("r2_timeout");
    let t0 = std::time::Instant::now();
    let o = run_in(&st, &["tests/testing/runner/loops_forever.cm", "--timeout-ms", "500", "--json"]);
    let wall = t0.elapsed();
    let r = records(&o);
    assert!(r.contains(&("tests/testing/runner/loops_forever.cm:3".to_string(), "interp".to_string(), "timeout".to_string())), "{:?}", r);
    assert!(r.contains(&("tests/testing/runner/loops_forever.cm:3".to_string(), "c".to_string(), "timeout".to_string())), "{:?}", r);
    assert!(r.contains(&("tests/testing/runner/loops_forever.cm:7".to_string(), "interp".to_string(), "pass".to_string())), "{:?}", r);
    assert!(r.contains(&("tests/testing/runner/loops_forever.cm:7".to_string(), "c".to_string(), "pass".to_string())), "{:?}", r);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    // 2 x 500 ms of limit, and the C compile of the file (generous slack for a loaded machine)
    assert!(wall < std::time::Duration::from_millis(2 * 500 + 5000), "took {:?}", wall);
    let human = run_in(&st, &["tests/testing/runner/loops_forever.cm", "--timeout-ms", "500", "--engine", "interp"]);
    assert!(text(&human).contains("ran longer than 500 ms"), "{}", text(&human));
    assert!(text(&human).contains("FAIL tests/testing/runner/loops_forever.cm:3  spins"), "{}", text(&human));
}

/// Lane 144 R2 (perf): the C engine's `--perf` counts come from the runtime, from the first user instruction. An empty
/// unit costs far less than the `perf stat` wrapper did (855,464 instructions).
#[cfg_attr(not(target_os = "linux"), ignore = "hardware instruction counters are Linux perf_event_open only; macOS has no unprivileged counters")]
#[test]
fn r2_perf_counts_start_at_the_user_program() {
    let st = scratch("r2_perf");
    let o = run_in(&st, &["tests/testing/runner/loops_forever.cm:7", "--engine", "c", "--perf", "--json"]);
    let t = String::from_utf8_lossy(&o.stdout).to_string();
    let n: u64 = t
        .split("\"instructions\":")
        .nth(1)
        .and_then(|s| s.split(',').next())
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| panic!("no instruction count (the kernel refused the counters?): {}", t));
    assert!(n < 171_000, "instructions {} (the empty unit cost was 855,464 under perf stat)", n);
}

/// Lane 144 R3 (B-537): a failing check reports its values over the typed unit channel, so the value text arrives as
/// the quoted text of the value. The unit fails on both engines with the same record (`agree` true, no `diff`).
/// `check` is the Caiman argument of `pick` (a Str that is returned unchanged; the test compares it with "x").
fn r3_typed_failure(name: &str, check: &str, human_want: &str, json_want: &str) {
    let st = scratch(name);
    let f = st.join(format!("{}.cm", name));
    std::fs::write(&f, format!("fn pick(s: Str): Str {{\n    s\n}}\n\ntest \"typed\" {{\n    check pick({}) == \"x\";\n}}\n", check)).unwrap();
    let file = f.to_string_lossy().to_string();
    let json = run_in(&st, &[&file, "--engine", "both", "--json"]);
    let j = String::from_utf8_lossy(&json.stdout).to_string();
    assert_eq!(json.status.code(), Some(1), "{}", text(&json));
    let recs: Vec<&str> = j.lines().filter(|l| l.starts_with('{')).collect();
    assert_eq!(recs.len(), 2, "{}", j);
    for r in &recs {
        assert!(r.contains("\"verdict\":\"fail\""), "{}", r);
        assert!(r.contains("\"agree\":true"), "{}", r);
        // the same failure line, source and quoted value text on each engine
        assert_eq!(r.matches(json_want).count(), 1, "want `{}` in {}", json_want, r);
    }
    assert!(recs.iter().any(|r| r.contains("\"engine\":\"interp\"")) && recs.iter().any(|r| r.contains("\"engine\":\"c\"")), "{}", j);
    let human = run_in(&st, &[&file, "--engine", "both"]);
    let t = text(&human);
    assert!(t.contains(human_want), "want `{}` in:\n{}", human_want, t);
    assert!(t.contains("0 engine diffs"), "{}", t);
    assert!(!t.contains("the engines disagree"), "{}", t);
}

/// Lane 144 R3: a value with ` / ` is one field, not split at the slash.
#[test]
fn r3_a_value_with_a_slash_arrives_whole() {
    r3_typed_failure(
        "r3_slash",
        "\"a / b\"",
        r#"pick("a / b") = "a / b""#,
        r#""values":[["pick(\"a / b\")","\"a / b\""]]"#,
    );
}

/// Lane 144 R3: a Str with double quotes is quoted with `\"`.
#[test]
fn r3_a_value_with_quotes_is_escaped() {
    r3_typed_failure(
        "r3_quotes",
        "\"say \\\"hi\\\"\"",
        r#"pick("say \"hi\"") = "say \"hi\"""#,
        r#""values":[["pick(\"say \\\"hi\\\"\")","\"say \\\"hi\\\"\""]]"#,
    );
}

/// Lane 144 R3: a multi-line Str prints on one line, its newline as `\n`.
#[test]
fn r3_a_multi_line_value_is_one_quoted_line() {
    r3_typed_failure(
        "r3_newline",
        "\"one\\ntwo\"",
        r#"pick("one\ntwo") = "one\ntwo""#,
        r#""values":[["pick(\"one\\ntwo\")","\"one\\ntwo\""]]"#,
    );
}

/// Lane 144 R4: resource assertions in the header comment of a test. The fixtures are written here; the numbers are the
/// measured ones of the C engine (3 Bytes of 16, 8 and 4 bytes, all live together: allocs 3, bytes_new 3, peak 28).
const R4_BUFFERS: &str = "test \"buffers\" {\n    let a = bytes_new(16);\n    let b = bytes_new(8);\n    let c = bytes_new(4);\n    check bytes_len(a) + bytes_len(b) + bytes_len(c) == 28;\n}\n";
/// Lane 144 R4: a leak that never frees its allocation. Earlier seeds (a private `let s`, a plain struct field, and a `unique`
/// record field) were freed by lanes 320, 350, 540, and `B-1945`. This seed stores a `Str` in a `Cell` inside an `arena`,
/// which keeps the `Str` pinned until exit (measured on the C engine: allocs 4, frees 3, live 1). The structs follow the test
/// so the header stays on line 1 and the test on line 2.
const R4_LEAK: &str = "test \"leak\" {\n    arena a {\n        let k = K.new_in(a, c: Tag { s: \"a\" });\n        k.c.set(Tag { s: int_str(5) });\n        check k.c.get().s == \"5\";\n    }\n}\nstruct Tag { s: Str }\nstruct K { c: Cell[Tag] }\n";

/// Runs one fixture (the header comment on line 1, the test on line 2) on the C engine; returns the status and the text.
fn r4_fixture(name: &str, header: &str, body: &str, extra: &[&str]) -> (Output, String, String) {
    let st = scratch(name);
    let f = st.join(format!("{}.cm", name));
    std::fs::write(&f, format!("{}\n{}", header, body)).unwrap();
    let file = f.to_string_lossy().to_string();
    let mut args = vec![file.as_str(), "--engine", "c"];
    args.extend_from_slice(extra);
    let o = run_in(&st, &args);
    let t = text(&o);
    let j = String::from_utf8_lossy(&o.stdout).to_string();
    (o, t, j)
}

/// The C record of a JSON run (the one line with `"engine":"c"`).
fn r4_c_record(j: &str) -> &str {
    j.lines().find(|l| l.starts_with('{') && l.contains("\"engine\":\"c\"")).unwrap_or_else(|| panic!("no C record in {}", j))
}

/// Lane 144 R4 (allocs<=N): the limit at the measured value passes; one below it fails, on the header line.
#[test]
fn r4_allocs_at_the_measured_value_passes_and_one_below_fails() {
    let (o, t, j) = r4_fixture("r4_allocs_pass", "// expect: allocs<=3", R4_BUFFERS, &["--json"]);
    assert_eq!(o.status.code(), Some(0), "{}", t);
    assert!(r4_c_record(&j).contains("\"verdict\":\"pass\"") && j.contains("\"expect\":[{\"assert\":\"allocs<=3\",\"result\":\"pass\",\"measured\":3}]"), "{}", j);
    let (o, t, j) = r4_fixture("r4_allocs_fail", "// expect: allocs<=2", R4_BUFFERS, &[]);
    assert_eq!(o.status.code(), Some(1), "{}", t);
    assert!(t.contains("check allocs<=2   (line 1)") && t.contains("value = allocs 3 > 2"), "{}", t);
    let (_, _, j2) = r4_fixture("r4_allocs_fail_json", "// expect: allocs<=2", R4_BUFFERS, &["--json"]);
    assert!(r4_c_record(&j2).contains("\"verdict\":\"fail\"") && j2.contains("\"result\":\"fail\",\"measured\":3"), "{}", j2);
    let _ = j;
}

/// Lane 144 R4 (bytes<=N, the `bytes_new` counter): at the measured value passes; one below fails.
#[test]
fn r4_bytes_at_the_measured_value_passes_and_one_below_fails() {
    let (o, t, _) = r4_fixture("r4_bytes_pass", "// expect: bytes<=3", R4_BUFFERS, &[]);
    assert_eq!(o.status.code(), Some(0), "{}", t);
    let (o, t, _) = r4_fixture("r4_bytes_fail", "// expect: bytes<=2", R4_BUFFERS, &[]);
    assert_eq!(o.status.code(), Some(1), "{}", t);
    assert!(t.contains("check bytes<=2   (line 1)") && t.contains("value = bytes_new 3 > 2"), "{}", t);
}

/// Lane 144 R4 (peak<=N): the highest live bytes of the test (28) passes; 27 fails.
#[test]
fn r4_peak_at_the_measured_value_passes_and_one_below_fails() {
    let (o, t, _) = r4_fixture("r4_peak_pass", "// expect: peak<=28", R4_BUFFERS, &[]);
    assert_eq!(o.status.code(), Some(0), "{}", t);
    let (o, t, _) = r4_fixture("r4_peak_fail", "// expect: peak<=27", R4_BUFFERS, &[]);
    assert_eq!(o.status.code(), Some(1), "{}", t);
    assert!(t.contains("check peak<=27   (line 1)") && t.contains("value = peak_live_bytes 28 > 27"), "{}", t);
}

/// Lane 144 R4 (live==0): a test that frees everything passes; a seeded leak (an allocation still live at exit) fails.
#[test]
fn r4_live_zero_passes_when_everything_is_freed_and_fails_on_a_seeded_leak() {
    let (o, t, _) = r4_fixture("r4_live_pass", "// expect: live==0", R4_BUFFERS, &[]);
    assert_eq!(o.status.code(), Some(0), "{}", t);
    let (o, t, _) = r4_fixture("r4_live_fail", "// expect: live==0", R4_LEAK, &[]);
    assert_eq!(o.status.code(), Some(1), "{}", t);
    assert!(t.contains("check live==0   (line 1)") && t.contains("value = live 1 > 0"), "{}", t);
}

/// Lane 144 R4: the interpreter has no counters. Its record says `not measured`, it passes, and the C record is the
/// only one that measures; with both engines the unit fails once, and the engines are not reported as disagreeing.
#[test]
fn r4_the_interpreter_says_not_measured_and_still_passes() {
    let st0 = scratch("r4_interp");
    let f0 = st0.join("interp.cm");
    std::fs::write(&f0, format!("// expect: allocs<=3 live==0\n{}", R4_BUFFERS)).unwrap();
    let o = run_in(&st0, &[f0.to_str().unwrap(), "--engine", "interp", "--json"]);
    let t = text(&o);
    let j = String::from_utf8_lossy(&o.stdout).to_string();
    assert_eq!(o.status.code(), Some(0), "{}", t);
    let interp = j.lines().find(|l| l.starts_with('{') && l.contains("\"engine\":\"interp\"")).unwrap_or_else(|| panic!("no interp record: {}", j));
    assert!(interp.contains("\"verdict\":\"pass\"") && interp.contains("\"result\":\"not measured\",\"measured\":null"), "{}", interp);
    assert!(!interp.contains("\"result\":\"pass\"") && !interp.contains("\"result\":\"fail\""), "{}", interp);
    let st = scratch("r4_interp_both");
    let f = st.join("both.cm");
    std::fs::write(&f, format!("// expect: peak<=27\n{}", R4_BUFFERS)).unwrap();
    let both = run_in(&st, &[f.to_str().unwrap(), "--engine", "both", "--json"]);
    let jb = String::from_utf8_lossy(&both.stdout).to_string();
    assert_eq!(both.status.code(), Some(1), "{}", text(&both));
    assert!(jb.contains("\"agree\":true"), "{}", jb);
    let t2 = text(&run_in(&st, &[f.to_str().unwrap(), "--engine", "both"]));
    assert!(t2.contains("1 failed") && !t2.contains("engines disagree") && t2.contains("0 engine diffs"), "{}", t2);
}

/// Lane 144 R4 (`--leaks`): the seeded leak fails with `leak: N allocations still live`; a header `expect: leaks`
/// exempts a deliberate leak; without the flag the leak passes as before.
#[test]
fn r4_leaks_flag_fails_a_leak_unless_the_header_exempts_it() {
    let (o, _, _) = r4_fixture("r4_leaks_plain", "", R4_LEAK, &[]);
    assert_eq!(o.status.code(), Some(0));
    let (o, t, _) = r4_fixture("r4_leaks_flag", "", R4_LEAK, &["--leaks"]);
    assert_eq!(o.status.code(), Some(1), "{}", t);
    assert!(t.contains("leak: 1 allocations still live"), "{}", t);
    let (o, t, _) = r4_fixture("r4_leaks_exempt", "// expect: leaks", R4_LEAK, &["--leaks"]);
    assert_eq!(o.status.code(), Some(0), "{}", t);
}

/// Lane 329 (B-914, DECISIONS 117.329): a row that expects `=> panics` is not counted by `--leaks`, because the trap path
/// ends the process without freeing. The fixture holds one live allocation at the trap (line 11) and has a normal row that
/// leaks a text (line 14; a Str stored in a `Cell` inside an `arena`, which keeps 1 allocation live until exit after `B-1945`
/// freed `Str` in `unique` record fields): under `--engine c --leaks` the panic row passes and prints its live number as not counted, the
/// normal row still fails with `leak: N allocations still live`.
const PANIC_ROW_FIXTURE: &str = "fn trap_holding(i: Int): UInt8 {\n    let b = bytes_new(2);\n    bytes_get(b, i)\n}\nstruct Tag { s: Str } struct K { c: Cell[Tag] }\nfn leaks_text(n: Int): Bool {\n    arena a { let k = K.new_in(a, c: Tag { s: \"a\" }); k.c.set(Tag { s: int_str(n) }); k.c.get().s == \"5\" }\n}\nexamples trap_holding {\n    5 => panics \"bytes index out of range\";\n}\nexamples leaks_text {\n    5 => true;\n}\n";

#[test]
fn leaks_does_not_count_a_row_that_expects_a_panic() {
    let (o, t, j) = r4_fixture("leaks_panic_row", "", PANIC_ROW_FIXTURE, &["--leaks", "--json"]);
    assert_eq!(o.status.code(), Some(1), "{}\n{}", t, j);
    let rec = |line: usize| {
        j.lines().find(|l| l.starts_with('{') && l.contains("\"engine\":\"c\"") && l.contains(&format!("\"line\":{},", line))).unwrap_or_else(|| panic!("no C record for line {}: {}", line, j)).to_string()
    };
    let panic_row = rec(11);
    assert!(panic_row.contains("\"verdict\":\"pass\""), "{}", panic_row);
    assert!(panic_row.contains("\"result\":\"not counted\",\"measured\":1"), "the live number stays visible: {}", panic_row);
    assert!(!panic_row.contains("\"check\":\"--leaks\""), "{}", panic_row);
    let normal_row = rec(14);
    assert!(normal_row.contains("\"verdict\":\"fail\"") && normal_row.contains("\"check\":\"--leaks\""), "{}", normal_row);
    // the human report: one failure, on the normal row, and the not-counted note under the panic row
    let (o2, t2, _) = r4_fixture("leaks_panic_row_text", "", PANIC_ROW_FIXTURE, &["--leaks", "--wide"]);
    assert_eq!(o2.status.code(), Some(1), "{}", t2);
    assert!(t2.contains("1 failed") && t2.contains("leak: 1 allocations still live"), "{}", t2);
    assert_eq!(t2.matches("leak: ").count(), 1, "only the normal row leaks: {}", t2);
    assert!(t2.contains("expect --leaks: not counted: the row expects a panic (live 1)"), "{}", t2);
}

// ---------------------------------------------------------------------------------------------------------------
// Lane 131: `each` cells in examples rows (DECISIONS 116.131).

const EACH_ROWS: &str = "tests/testing/each/each_rows.cm";
const EACH_FAIL: &str = "tests/testing/demo/each_fail.cm";

fn run_env(state: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut c = Command::new(BIN);
    c.arg("test").args(args).env("CAIMAN_STATE_DIR", state).current_dir(manifest());
    for (k, v) in env {
        c.env(k, v);
    }
    c.output().expect("run caiman-proto test")
}

fn json_field<'a>(l: &'a str, key: &str) -> &'a str {
    let k = format!("\"{}\":", key);
    let rest = &l[l.find(&k).unwrap_or_else(|| panic!("no {} in {}", key, l)) + k.len()..];
    if let Some(r) = rest.strip_prefix('"') {
        let mut end = 0;
        let b = r.as_bytes();
        while end < b.len() && !(b[end] == b'"' && (end == 0 || b[end - 1] != b'\\')) {
            end += 1;
        }
        &r[..end]
    } else {
        rest.split([',', '}']).next().unwrap_or("")
    }
}

/// The rows of one `each` row on both engines: (engine, name) per JSON record, after checking that every record passed
/// and that the engines agreed.
fn each_rows(name: &str, line: usize) -> (Vec<String>, Vec<String>, String) {
    let st = scratch(name);
    let sel = format!("{}:{}", EACH_ROWS, line);
    let o = run_in(&st, &[&sel, "--json"]);
    let j = String::from_utf8_lossy(&o.stdout).to_string();
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let (mut interp, mut c) = (Vec::new(), Vec::new());
    for l in j.lines().filter(|l| l.starts_with('{')) {
        assert_eq!(json_field(l, "verdict"), "pass", "{}", l);
        assert_eq!(json_field(l, "agree"), "true", "{}", l);
        let n = json_field(l, "name").to_string();
        if json_field(l, "engine") == "interp" { interp.push(n) } else { c.push(n) }
    }
    assert_eq!(interp, c, "the engines ran different rows");
    let human = text(&run_in(&st, &[&sel]));
    (interp, c, human)
}

/// C1: a range of at most 1,000 values runs every value, in both engines, with the same row names.
#[test]
fn c131_each_range_up_to_1000_runs_every_value() {
    let (rows, _, human) = each_rows("c131_full", 29);
    assert_eq!(rows.len(), 1000);
    for n in [0, 1, 500, 999] {
        assert!(rows.contains(&format!("{} => true", n)), "{}", n);
    }
    assert!(human.contains("each n in 0..1000 => true: exhaustive 1000 of 1000; 0 of 1000 rows failed"), "{}", human);
}

/// C1: a larger range is sampled: both ends always run, plus 200 interior values from the seed.
#[test]
fn c131_each_large_range_is_sampled_with_both_ends() {
    let (rows, _, human) = each_rows("c131_sampled", 30);
    assert_eq!(rows.len(), 206, "{:?}", rows);
    for n in [0, 1, 2, 999997, 999998, 999999] {
        assert!(rows.contains(&format!("{} => true", n)), "end {} missing", n);
    }
    assert!(human.contains("sampled 206 of 1000000, seed 0"), "{}", human);
    // another seed draws other interior values and keeps the ends
    let st = scratch("c131_sampled_seed");
    let j = String::from_utf8_lossy(&run_in(&st, &[&format!("{}:30", EACH_ROWS), "--json", "--engine", "interp", "--seed", "5"]).stdout).to_string();
    let other: Vec<String> = j.lines().filter(|l| l.starts_with('{')).map(|l| json_field(l, "name").to_string()).collect();
    assert!(other.contains(&"999999 => true".to_string()) && other.contains(&"0 => true".to_string()));
    assert_ne!(other, rows);
}

/// C1: a list cell runs its values in the written order.
#[test]
fn c131_each_list_cell_runs_each_value() {
    let (rows, _, _) = each_rows("c131_list", 34);
    assert_eq!(rows, vec!["-7 => -1", "-1 => -1", "-100 => -1"]);
}

/// C1: a Bool cell runs both values; the cell variable in the expected value is replaced too.
#[test]
fn c131_each_bool_cell_runs_both_values() {
    let (rows, _, _) = each_rows("c131_bool", 38);
    assert_eq!(rows, vec!["false => !false", "true => !true"]);
}

/// C1: an enum cell runs every variant.
#[test]
fn c131_each_enum_cell_runs_every_variant() {
    let (rows, _, _) = each_rows("c131_enum", 42);
    assert_eq!(rows, vec!["Light::Red => Light::Red", "Light::Amber => Light::Amber", "Light::Green => Light::Green"]);
}

/// C1: `where` removes the values its function rejects (the odd ones would fail the row) and the report says so.
#[test]
fn c131_each_where_guard_removes_values() {
    let (rows, _, human) = each_rows("c131_where", 25);
    assert_eq!(rows.len(), 500);
    assert!(rows.iter().all(|r| r.split(' ').next().unwrap().parse::<i64>().unwrap() % 2 == 0), "{:?}", rows);
    assert!(human.contains("each n in 0..1000 where is_even => true: exhaustive 500 of 1000, `where is_even` skipped 500"), "{}", human);
}

/// C1: every `each` fixture agrees on both engines with C via gcc -O2, and under ASan+UBSan.
#[test]
fn c131_each_rows_agree_under_gcc_o2_and_asan() {
    let st = scratch("c131_o2");
    let o = run_env(&st, &["tests/testing/each"], &[("CAIMAN_TEST_OPT", "-O2")]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(0), "{}", t);
    assert!(t.contains("0 failed; 0 todo; 0 errors; 0 engine diffs; 1730 units, engines interp+c (cc -O2)"), "{}", t);
    let o = run_in(&st, &["tests/testing/each", "--sanitize", "-j", "8"]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(0), "{}", t);
    assert!(t.contains("0 engine diffs; 1730 units, engines interp+c (cc -O0, ASan+UBSan)"), "{}", t);
}

fn shrunk_lines(t: &str) -> Vec<String> {
    t.lines().filter(|l| l.starts_with("    shrunk:") || l.starts_with("EACH") || l.starts_with("    seed:") || l.starts_with("    replay:")).map(|l| l.to_string()).collect()
}

/// C2: a seeded failing property prints the shrunk row, the seed and the replay line; both engines shrink to it.
#[test]
fn c131_failing_each_row_prints_the_shrunk_row_seed_and_replay() {
    let st = scratch("c131_fail");
    let o = run_in(&st, &[EACH_FAIL, "--seed", "7"]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(1), "{}", t);
    assert!(t.contains("    shrunk: 123457 => true   (interp and c)\n      below(123457) = false"), "{}", t);
    assert!(t.contains("    shrunk: 438 => true   (interp and c)"), "{}", t);
    assert!(t.contains("    seed: 7\n    replay: caiman test tests/testing/demo/each_fail.cm:7 --seed 7"), "{}", t);
    assert!(t.contains("promote: caiman test tests/testing/demo/each_fail.cm:7 --seed 7 --promote   (adds `123457 => true;` under line 7)"), "{}", t);
    assert!(t.contains("0 engine diffs"), "{}", t);
    // one report per `each` row: the other failing rows are counted, not printed
    assert_eq!(t.matches("    shrunk:").count(), 2, "{}", t);
}

/// C2: the same seed gives the same report on two runs, and each engine on its own shrinks to the same row.
#[test]
fn c131_shrinking_repeats_under_the_seed_and_per_engine() {
    let st = scratch("c131_repeat");
    let a = shrunk_lines(&text(&run_in(&st, &[EACH_FAIL, "--seed", "11"])));
    let b = shrunk_lines(&text(&run_in(&st, &[EACH_FAIL, "--seed", "11"])));
    assert!(!a.is_empty());
    assert_eq!(a, b);
    let i = text(&run_in(&st, &[EACH_FAIL, "--seed", "11", "--engine", "interp"]));
    let c = text(&run_in(&st, &[EACH_FAIL, "--seed", "11", "--engine", "c"]));
    assert!(i.contains("    shrunk: 123457 => true   (interp)"), "{}", i);
    assert!(c.contains("    shrunk: 123457 => true   (c)"), "{}", c);
}

/// C2: `--promote` writes the shrunk row under its `each` row, once; the row then runs as an ordinary row.
#[test]
fn c131_promote_appends_the_shrunk_row_once() {
    let st = scratch("c131_promote");
    let f = st.join("each_fail.cm");
    std::fs::copy(manifest().join(EACH_FAIL), &f).unwrap();
    let fs = f.to_str().unwrap();
    let t = text(&run_in(&st, &[fs, "--seed", "3", "--promote"]));
    assert!(t.contains("promoted: ") && t.contains(":8  123457 => true;"), "{}", t);
    let body = std::fs::read_to_string(&f).unwrap();
    assert!(body.contains("    each n in 0..1000000 => true;\n    123457 => true;\n"), "{}", body);
    assert!(body.contains("    each n in 0..1000 where is_even => true;\n    438 => true;\n"), "{}", body);
    let t = text(&run_in(&st, &[fs, "--seed", "3", "--promote"]));
    assert!(t.contains("already holds `123457 => true;`"), "{}", t);
    assert_eq!(std::fs::read_to_string(&f).unwrap().matches("123457 => true;").count(), 1);
    // the promoted row is its own unit on its own line
    let t = text(&run_in(&st, &[&format!("{}:8", fs)]));
    assert!(t.contains("123457 => true") && t.contains("1 failed") && t.contains("1 units"), "{}", t);
}

/// E2, E3: a row the runner cannot expand is a runner verdict (generator starved), and the other rows still run.
#[test]
fn c131_starved_generator_is_a_runner_verdict() {
    let st = scratch("c131_starved");
    let t = text(&run_in(&st, &["tests/testing/demo/each_errors.cm"]));
    assert!(t.contains("each n in 0..1000 where is_zero => n\n    generator starved: 1 of 1000 values of `n` pass `where is_zero`"), "{}", t);
    assert!(t.contains("1 passed; 0 failed; 0 todo; 1 errors"), "{}", t);
}

/// C3 and B-509 (c): the compile-fail files of `each` (existing codes only), and a `unique` parameter row built fresh.
#[test]
fn c131_compile_fail_files_and_unique_rows() {
    let st = scratch("c131_cf");
    let mut args: Vec<String> = std::fs::read_dir(manifest().join("tests/testing/compile"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with("each_"))
        .map(|n| format!("tests/testing/compile/{}", n))
        .collect();
    args.sort();
    assert_eq!(args.len(), 5);
    let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let o = run_in(&st, &refs);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert!(text(&o).contains("5 passed"), "{}", text(&o));
    let o = run_in(&st, &["tests/testing/each/each_unique.cm"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert!(text(&o).contains("10 passed"), "{}", text(&o));
}

/// M3 (B-507): a failing `check` shows each value of its call chain once, in evaluation order. The golden file is the
/// runner's text without the wall time; the counters of the second test in the file must not fail (each call ran once),
/// nor the checks that read a variable before a later argument changes it (the order of the expression is kept).
#[test]
fn m3_check_chains_show_each_value_once() {
    let st = scratch("m3_chain");
    let o = run_in(&st, &["tests/testing/runner/chain_values.cm"]);
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let golden = std::fs::read_to_string(manifest().join("tests/testing/runner/chain_values.golden")).unwrap();
    assert_eq!(without_wall_time(&out).trim_end(), golden.trim_end(), "{}", out);
    assert!(!out.contains("check ka == 1 && kb == 1 && kc == 1"), "{}", out);
    assert!(!out.contains("check pair(k, bump(k, 5)) == 5"), "{}", out);
}

/// The runner's text with the wall time of the summary line left out (it varies from run to run).
fn without_wall_time(t: &str) -> String {
    t.lines()
        .map(|l| {
            if !l.starts_with("test result:") {
                return l.to_string();
            }
            let parts: Vec<&str> = l.split(", ").collect();
            let time = parts.iter().position(|p| p.strip_suffix('s').is_some_and(|n| n.parse::<f64>().is_ok()));
            parts[..time.unwrap_or(parts.len())].join(", ")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The JSON records of a run as (unit, verdict, reason) for one engine; the reason is empty when it is null.
fn verdicts_with_reason(o: &Output) -> Vec<(String, String, String)> {
    let field = |l: &str, k: &str| -> String {
        let pat = format!("\"{}\":\"", k);
        match l.find(&pat) {
            Some(i) => l[i + pat.len()..].split('"').next().unwrap_or("").to_string(),
            None => String::new(),
        }
    };
    String::from_utf8_lossy(&o.stdout).lines().filter(|l| l.starts_with('{')).map(|l| (field(l, "unit"), field(l, "verdict"), field(l, "reason"))).collect()
}

/// Lane 359 (B-721): `=> panics "deadlock"` passes when the run halted with the deadlock message.
fn deadlock_rows_pass(engine: &str) {
    let st = scratch(&format!("deadlock_pass_{}", engine));
    let f = "tests/testing/runner/deadlock_units.cm";
    let o = run_in(&st, &[f, "--engine", engine, "--json"]);
    let r = verdicts_with_reason(&o);
    for line in [23, 28, 29, 33] {
        let id = format!("{}:{}", f, line);
        assert!(r.iter().any(|(u, v, why)| *u == id && v == "pass" && why.is_empty()), "{} {}: {:?}\n{}", engine, id, r, text(&o));
    }
    assert_eq!(r.len(), 4, "{:?}", r);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let h = run_in(&st, &[f, "--engine", engine]);
    assert!(text(&h).contains("test result: ok. 4 passed; 0 failed"), "{}", text(&h));
}

/// Lane 359 (B-721): a deadlock fails a bare `panics`, a `panics` with other text, and a `test` block, each with its own
/// reason; a `panics "deadlock"` row on a call that returns keeps the old reason.
fn deadlock_rows_fail(engine: &str) {
    let st = scratch(&format!("deadlock_fail_{}", engine));
    let f = "tests/testing/demo/deadlock_fail.cm";
    let o = run_in(&st, &[f, "--engine", engine, "--json"]);
    let r = verdicts_with_reason(&o);
    let want = [
        (18, "deadlocked, not a stop: a bare `panics` row does not accept a deadlock; give the text deadlock to expect one"),
        (23, "deadlocked, not a stop: the row expects text `boom`, the halt says `deadlock: every unfinished riverflow is blocked`"),
        (27, "the call returned; the row expects it to stop"),
        (31, "deadlock: every unfinished riverflow is blocked"),
    ];
    for (line, why) in want {
        let id = format!("{}:{}", f, line);
        assert!(r.iter().any(|(u, v, w)| *u == id && v == "fail" && w == why), "{} {}: {:?}", engine, id, r);
    }
    assert_eq!(r.len(), 4, "{:?}", r);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
}

#[test]
fn deadlock_rows_pass_on_the_interpreter() {
    deadlock_rows_pass("interp");
}

#[test]
fn deadlock_rows_pass_on_the_c_engine() {
    deadlock_rows_pass("c");
}

#[test]
fn deadlock_rows_fail_with_their_reasons_on_the_interpreter() {
    deadlock_rows_fail("interp");
}

#[test]
fn deadlock_rows_fail_with_their_reasons_on_the_c_engine() {
    deadlock_rows_fail("c");
}

// ---- Lane 478: B-1270 (an eprint inside a test block) and B-1561 (the runner's scratch directory) ----

/// The runner on `args` with `TMPDIR` set for the child only, so the test controls where the scratch directory goes.
fn run_with_tmpdir(state: &Path, tmpdir: &Path, args: &[&str]) -> Output {
    Command::new(BIN).arg("test").args(args).env("CAIMAN_STATE_DIR", state).env("TMPDIR", tmpdir).current_dir(manifest()).output().expect("run caiman-proto test")
}

fn entries(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
    v.sort();
    v
}

/// B-1270: the interpreter's trace holds the private eprint entries that the C engine prints to stderr; they are not stdout.
#[test]
fn b1270_an_eprint_in_a_test_block_agrees_on_every_engine_mode() {
    let st = scratch("b1270");
    for mode in [&[][..], &["--engine", "interp"][..], &["--engine", "c"][..]] {
        let mut args: Vec<&str> = mode.to_vec();
        args.push("tests/testing/runner_478_eprint.cm");
        let o = run_in(&st, &args);
        let t = text(&o);
        assert_eq!(o.status.code(), Some(0), "mode {:?}: {}", mode, t);
        assert!(t.contains("test result: ok. 3 passed; 0 failed; 0 todo; 0 errors; 0 engine diffs; 3 units"), "mode {:?}: {}", mode, t);
        assert!(!t.contains("engines disagree"), "mode {:?}: {}", mode, t);
    }
}

/// B-1270: an eprint does not hide a real failure; the unit still fails on both engines, and they agree about it.
#[test]
fn b1270_a_failing_check_after_an_eprint_still_fails_on_both_engines() {
    let st = scratch("b1270_fail");
    let src = st.join("eprint_fail.cm");
    std::fs::write(&src, "test \"an eprint then a wrong check\" {\n    eprint(\"to stderr\");\n    print(\"to stdout\");\n    check 2 * 2 == 5;\n}\n").unwrap();
    for mode in [&[][..], &["--engine", "interp"][..], &["--engine", "c"][..]] {
        let mut args: Vec<&str> = mode.to_vec();
        args.push(src.to_str().unwrap());
        let o = run_in(&st, &args);
        let t = text(&o);
        assert_eq!(o.status.code(), Some(1), "mode {:?}: {}", mode, t);
        assert!(t.contains("FAIL ") && t.contains("an eprint then a wrong check"), "mode {:?}: {}", mode, t);
        assert!(t.contains("0 passed; 1 failed; 0 todo; 0 errors; 0 engine diffs; 1 units"), "mode {:?}: {}", mode, t);
    }
}

/// B-1561 (C2, test b): a panic of the real binary while it holds its scratch directory leaves no `caiman-test-*` entry (the seam
/// `CAIMAN_TEST_RUNNER_PANIC_AFTER_SCRATCH` panics right after `temp_root`; without the guard the directory stays).
#[test]
fn b1561_a_panic_in_the_run_leaves_no_scratch_directory() {
    let st = scratch("b1561_panic_state");
    let tmp = scratch("b1561_panic_tmp");
    let ok = tmp.join("ok.cm");
    std::fs::write(&ok, "test \"trivial\" {\n    check 1 + 1 == 2;\n}\n").unwrap();
    let o = Command::new(BIN)
        .arg("test")
        .args(["--engine", "interp", ok.to_str().unwrap()])
        .env("CAIMAN_STATE_DIR", &st)
        .env("TMPDIR", &tmp)
        .env("CAIMAN_TEST_RUNNER_PANIC_AFTER_SCRATCH", "1")
        .current_dir(manifest())
        .output()
        .unwrap();
    let t = text(&o);
    assert_eq!(o.status.code(), Some(101), "the run must panic: {}", t);
    assert!(t.contains("CAIMAN_TEST_RUNNER_PANIC_AFTER_SCRATCH is set"), "{}", t);
    assert_eq!(entries(&tmp), vec!["ok.cm".to_string()], "left behind: {}", t);
}

/// B-1561: a run whose front end fails leaves no `caiman-test-*` entry in its TMPDIR (a pin; the base already passes it).
#[test]
fn b1561_a_front_end_error_leaves_no_scratch_directory() {
    let st = scratch("b1561_fe_state");
    let tmp = scratch("b1561_fe_tmp");
    let src = tmp.join("bad.cm");
    std::fs::write(&src, "test \"a type error\" {\n    check 1 + \"x\" == 2;\n}\n").unwrap();
    let o = run_with_tmpdir(&st, &tmp, &[src.to_str().unwrap()]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(1), "{}", t);
    assert!(t.contains("1 errors"), "{}", t);
    assert_eq!(entries(&tmp), vec!["bad.cm".to_string()], "left behind: {}", t);
}

/// B-1561: each runner start removes the `caiman-test-<pid>-<nanos>` directories whose process no longer exists, and nothing else.
#[test]
fn b1561_the_runner_sweeps_the_directories_of_dead_processes_and_only_those() {
    let st = scratch("b1561_sweep_state");
    let tmp = scratch("b1561_sweep_tmp");
    let outside = scratch("b1561_sweep_outside");
    std::fs::write(outside.join("keep.txt"), "untouched").unwrap();
    let before_outside = entries(&outside);
    // a pid that existed and is gone: a child the test spawned and reaped
    let mut child = Command::new("true").spawn().unwrap();
    let dead = child.id();
    child.wait().unwrap();
    assert!(!Path::new(&format!("/proc/{}", dead)).exists(), "the pid {} is still alive", dead);
    let me = std::process::id();
    let gone = tmp.join(format!("caiman-test-{}-1", dead));
    std::fs::create_dir_all(gone.join("f0")).unwrap();
    std::fs::write(gone.join("f0").join("units.c"), "x").unwrap();
    let live = tmp.join(format!("caiman-test-{}-2", me));
    std::fs::create_dir_all(&live).unwrap();
    let keep = ["caiman-test-abc-1".to_string(), format!("caiman-test-{}-x", dead)];
    for k in &keep {
        std::fs::create_dir_all(tmp.join(k)).unwrap();
    }
    let file = tmp.join(format!("caiman-test-{}-3", dead));
    std::fs::write(&file, "a regular file").unwrap();
    let link = tmp.join(format!("caiman-test-{}-4", dead));
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    let ok = tmp.join("ok.cm");
    std::fs::write(&ok, "test \"trivial\" {\n    check 1 + 1 == 2;\n}\n").unwrap();

    let o = run_with_tmpdir(&st, &tmp, &["--engine", "interp", ok.to_str().unwrap()]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(0), "{}", t);
    assert!(!gone.exists(), "the directory of the dead pid {} is still there", dead);
    assert!(live.is_dir(), "the directory of a live pid was removed");
    for k in &keep {
        assert!(tmp.join(k).is_dir(), "{} was removed", k);
    }
    assert!(file.is_file(), "the regular file was removed");
    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "the symlink was removed or followed");
    assert_eq!(entries(&outside), before_outside, "the symlink target was touched");
    assert_eq!(std::fs::read_to_string(outside.join("keep.txt")).unwrap(), "untouched");
    // the run's own directory is gone too: what is left is exactly what the test made
    let mut want: Vec<String> = vec!["ok.cm".to_string(), format!("caiman-test-{}-2", me), format!("caiman-test-{}-3", dead), format!("caiman-test-{}-4", dead)];
    want.extend(keep.iter().cloned());
    want.sort();
    assert_eq!(entries(&tmp), want);
}

/// B-1735: an empty `CAIMAN_TEST_RUNNER_PANIC_AFTER_SCRATCH` export must not panic.
#[test]
fn b1735_empty_panic_after_scratch_env_does_not_panic() {
    let st = scratch("b1735_empty_env_state");
    let tmp = scratch("b1735_empty_env_tmp");
    let ok = tmp.join("ok.cm");
    std::fs::write(&ok, "test \"trivial\" {\n    check 1 + 1 == 2;\n}\n").unwrap();
    let o = Command::new(BIN)
        .arg("test")
        .args(["--engine", "interp", ok.to_str().unwrap()])
        .env("CAIMAN_STATE_DIR", &st)
        .env("TMPDIR", &tmp)
        .env("CAIMAN_TEST_RUNNER_PANIC_AFTER_SCRATCH", "")
        .current_dir(manifest())
        .output()
        .unwrap();
    let t = text(&o);
    assert_eq!(o.status.code(), Some(0), "empty panic env must not panic: {t}");
    assert!(t.contains("1 passed; 0 failed"), "{t}");
    assert_eq!(entries(&tmp), vec!["ok.cm".to_string()], "left behind: {t}");
}

/// B-1736: advisory `.lock` sweeping removes a dead run's directory even when its pid was reused, and preserves a locked directory even when its pid is absent in this pid namespace.
#[test]
fn b1736_reused_pid_does_not_keep_dead_run_directory() {
    use std::io::Write;
    let st = scratch("b1736_sweep_state");
    let tmp = scratch("b1736_sweep_tmp");

    let mut child = Command::new("true").spawn().unwrap();
    let dead = child.id();
    child.wait().unwrap();
    let live_reused_pid = std::process::id();

    // Dead run whose pid was reused by `live_reused_pid`: `.lock` is initialized & unlocked.
    let reused_dead = tmp.join(format!("caiman-test-{}-99", live_reused_pid));
    std::fs::create_dir_all(reused_dead.join("f0")).unwrap();
    std::fs::write(reused_dead.join(".lock"), b"1").unwrap();

    // Live run from another pid namespace (`dead` is not alive here): `.lock` is held open and locked.
    let other_ns_live = tmp.join(format!("caiman-test-{}-100", dead));
    std::fs::create_dir_all(&other_ns_live).unwrap();
    let mut lf = std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(other_ns_live.join(".lock")).unwrap();
    lf.try_lock().unwrap();
    lf.write_all(b"1").unwrap();

    let ok = tmp.join("ok.cm");
    std::fs::write(&ok, "test \"trivial\" {\n    check 1 + 1 == 2;\n}\n").unwrap();

    let o = run_with_tmpdir(&st, &tmp, &["--engine", "interp", ok.to_str().unwrap()]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(0), "{t}");
    assert!(!reused_dead.exists(), "dead run directory with reused pid {live_reused_pid} was not swept");
    assert!(other_ns_live.is_dir(), "actively locked directory from another pid namespace was swept");

    drop(lf);
    let o2 = run_with_tmpdir(&st, &tmp, &["--engine", "interp", ok.to_str().unwrap()]);
    assert_eq!(o2.status.code(), Some(0), "{}", text(&o2));
    assert!(!other_ns_live.exists(), "unlocked directory was not swept after lock release");
}

// ---- Lane 484: a run that names a file with no test, check or example block says `NO UNITS`, not `ok` ----

/// A whole program with a `main` and no unit: what the `tests/std` `// expect: c-only ok` family is.
const NO_UNIT_SRC: &str = "// expect: c-only ok\nfn one(): Int { 1 }\npub fn main() { print(one()); }\n";
const ONE_TEST_SRC: &str = "fn one(): Int { 1 }\ntest \"one is one\" { check one() == 1; }\n";

fn write_fixture(dir: &Path, name: &str, src: &str) -> String {
    let f = dir.join(name);
    std::fs::write(&f, src).unwrap();
    f.to_string_lossy().to_string()
}

fn summary_line(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).lines().find(|l| l.starts_with("test result:")).unwrap_or("").to_string()
}

fn note_of(f: &str) -> String {
    format!("NOTE {}  no test, check or example block in this file; nothing ran", f)
}

/// (a) the only named file holds no unit: `NO UNITS`, exit 1, one NOTE naming the file, on every engine mode.
#[test]
fn c484_a_named_file_with_no_unit_is_no_units() {
    let st = scratch("n484a");
    let f = write_fixture(&st, "prog.cm", NO_UNIT_SRC);
    for extra in [&[][..], &["--engine", "interp"][..], &["--engine", "c"][..]] {
        let mut args = vec![f.as_str()];
        args.extend_from_slice(extra);
        let o = run_in(&st, &args);
        let t = text(&o);
        let line = summary_line(&o);
        assert_eq!(o.status.code(), Some(1), "{:?}: {}", extra, t);
        assert!(line.starts_with("test result: NO UNITS. 0 passed; 0 failed; 0 todo; 0 errors; 0 engine diffs; 0 units, engines "), "{:?}: {}", extra, t);
        assert!(!t.contains("test result: ok"), "{:?}: {}", extra, t);
        assert_eq!(t.matches(&note_of(&f)).count(), 1, "{:?}: {}", extra, t);
        println!("{:?}: {}", extra, line);
    }
}

/// (b) `--json`: exit 1, the NOTE on stderr, stdout is what the mode printed before (nothing for 0 units).
#[test]
fn c484_json_run_of_a_no_unit_file_exits_1_with_the_note_on_stderr() {
    let st = scratch("n484b");
    let f = write_fixture(&st, "prog.cm", NO_UNIT_SRC);
    let o = run_in(&st, &[f.as_str(), "--json"]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(String::from_utf8_lossy(&o.stderr).contains(&note_of(&f)), "{}", text(&o));
    assert!(!String::from_utf8_lossy(&o.stdout).contains("NO UNITS"), "{}", text(&o));
    assert!(String::from_utf8_lossy(&o.stdout).trim().is_empty(), "{}", text(&o));
}

/// (c) a file with one passing test is unchanged: `ok`, exit 0, no NOTE.
#[test]
fn c484_a_file_with_a_unit_is_unchanged() {
    let st = scratch("n484c");
    let f = write_fixture(&st, "one.cm", ONE_TEST_SRC);
    let o = run_in(&st, &[f.as_str()]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(0), "{}", t);
    assert!(summary_line(&o).starts_with("test result: ok. 1 passed; 0 failed; 0 todo; 0 errors; 0 engine diffs; 1 units, engines interp+c"), "{}", t);
    assert!(!t.contains("NOTE"), "{}", t);
}

/// (d) two files, one with a unit and one without: the verdict comes from the units, one NOTE names the empty file.
#[test]
fn c484_a_mixed_run_keeps_ok_and_notes_the_empty_file() {
    let st = scratch("n484d");
    let full = write_fixture(&st, "one.cm", ONE_TEST_SRC);
    let empty = write_fixture(&st, "prog.cm", NO_UNIT_SRC);
    let o = run_in(&st, &[full.as_str(), empty.as_str()]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(0), "{}", t);
    assert!(summary_line(&o).starts_with("test result: ok. 1 passed;"), "{}", t);
    assert_eq!(t.matches(&note_of(&empty)).count(), 1, "{}", t);
    assert!(!t.contains(&note_of(&full)), "{}", t);
    assert!(!t.contains("NO UNITS"), "{}", t);
}

/// (e) a directory that holds only the no-unit file is a normal run: `ok`, 0 units, exit 0, one NOTE naming the directory.
#[test]
fn c484_a_directory_with_no_unit_stays_ok_and_says_how_many_it_found() {
    let st = scratch("n484e");
    let dir = st.join("progs");
    std::fs::create_dir_all(&dir).unwrap();
    write_fixture(&dir, "prog.cm", NO_UNIT_SRC);
    let d = dir.to_string_lossy().to_string();
    let o = run_in(&st, &[d.as_str()]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(0), "{}", t);
    assert!(summary_line(&o).starts_with("test result: ok. 0 passed; 0 failed; 0 todo; 0 errors; 0 engine diffs; 0 units, engines "), "{}", t);
    assert_eq!(t.matches(&format!("NOTE {}  0 units found under this path", d)).count(), 1, "{}", t);
    assert!(!t.contains("NO UNITS"), "{}", t);
}

/// (f) a filter that matches nothing is not the file's fault: `ok`, 0 units, exit 0, no NO UNITS.
#[test]
fn c484_a_filter_that_matches_nothing_is_not_no_units() {
    let st = scratch("n484f");
    let f = write_fixture(&st, "one.cm", ONE_TEST_SRC);
    let o = run_in(&st, &[f.as_str(), "--name", "zzz_matches_nothing"]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(0), "{}", t);
    assert!(summary_line(&o).starts_with("test result: ok. 0 passed;"), "{}", t);
    assert!(summary_line(&o).contains("0 units"), "{}", t);
    assert!(!t.contains("NO UNITS"), "{}", t);
}

/// (g) a compile-fail file is one unit.
#[test]
fn c484_a_compile_fail_file_counts_as_a_unit() {
    let st = scratch("n484g");
    let src = "// expect: compile E1413\nenum S { A, B }\nfn f(s: S): Int { match s { S::A => 1, Bb => 2 } }\n//                                                  ^ E1413 no variant `Bb`\npub fn main() { print(f(S::A)); }\n";
    let f = write_fixture(&st, "cf.cm", src);
    let o = run_in(&st, &[f.as_str()]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(0), "{}", t);
    assert!(summary_line(&o).starts_with("test result: ok. 1 passed;"), "{}", t);
    assert!(summary_line(&o).contains("1 units"), "{}", t);
    assert!(!t.contains("NOTE"), "{}", t);
}

/// (h) a file that holds only an `examples` block counts.
#[test]
fn c484_a_file_with_only_an_examples_block_counts() {
    let st = scratch("n484h");
    let f = write_fixture(&st, "ex.cm", "fn one(): Int { 1 }\nexamples one { () => 1; }\n");
    let o = run_in(&st, &[f.as_str()]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(0), "{}", t);
    assert!(summary_line(&o).starts_with("test result: ok. 1 passed;"), "{}", t);
    assert!(!t.contains("NOTE"), "{}", t);
}

/// (i) `--list` on a no-unit file prints nothing to run, exits 0 and does not say NO UNITS.
#[test]
fn c484_list_of_a_no_unit_file_exits_0() {
    let st = scratch("n484i");
    let f = write_fixture(&st, "prog.cm", NO_UNIT_SRC);
    let o = run_in(&st, &[f.as_str(), "--list"]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(0), "{}", t);
    assert!(!t.contains("NO UNITS"), "{}", t);
    assert!(String::from_utf8_lossy(&o.stdout).trim().is_empty(), "{}", t);
}

// ---- B-1825: a command selecting zero units of a file still checks the front end ----

fn run_bench_in(state: &Path, args: &[&str]) -> Output {
    Command::new(BIN).arg("bench").args(args).env("CAIMAN_STATE_DIR", state).current_dir(manifest()).output().expect("run caiman-proto bench")
}

fn run_plain_in(args: &[&str]) -> Output {
    Command::new(BIN).args(args).current_dir(manifest()).output().expect("run caiman-proto")
}

fn b1825_pkg_tree(name: &str, exposes: &str, depends: &str, main_src: &str) -> (PathBuf, PathBuf) {
    let root = scratch(name);
    let lib = root.join("lib");
    let app = root.join("app");
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(lib.join("caiman.toml"), format!("package = \"lib\"\nlayer = 1\nexposes = [{exposes}]\n")).unwrap();
    std::fs::write(
        lib.join("lib.cm"),
        "trait Show { fn show(borrow self): Int; }\nstruct Sq { n: Int }\nimpl Show for Sq { fn show(borrow self): Int { self.n } }\npub fn mk(n: Int): Sq { Sq { n: n } }\n",
    )
    .unwrap();
    std::fs::write(app.join("caiman.toml"), format!("package = \"app\"\nlayer = 2\ndepends = [{depends}]\nexposes = [\"main\"]\n")).unwrap();
    let entry = app.join("main.cm");
    std::fs::write(&entry, main_src).unwrap();
    (root, entry)
}

/// Find a shard I/2 that selects 0 units of `entry` (when `entry` has 1 unit, either 1/2 or 2/2 selects 0).
fn empty_shard_for(state: &Path, entry: &Path) -> &'static str {
    let p = entry.to_str().unwrap();
    let o1 = run_in(state, &[p, "--list", "--shard", "1/2"]);
    if String::from_utf8_lossy(&o1.stdout).trim().is_empty() { "1/2" } else { "2/2" }
}

/// B-1825: `test --shard I/2` selecting 0 units, `test --kind examples` on a file without rows, and `bench` on a file
/// without a bench block must all refuse E1501 (main or helper) and E1401 (helper or unit) just as the plain run does.
#[test]
fn b1825_zero_selected_units_still_refuses_e1501_and_e1401() {
    let st = scratch("b1825");

    // 1. E1501 in main (hidden trait call), with a valid test block that lands in the other shard
    let (_, e1501_main) = b1825_pkg_tree(
        "b1825_e1501_main",
        "\"mk\", \"Sq\"",
        "\"lib\"",
        "import lib.lib;\npub fn main() { let x = mk(1); let n = x.show(); print(n); }\ntest \"valid\" { check 1 == 1; }\n",
    );
    let plain = run_plain_in(&[e1501_main.to_str().unwrap()]);
    assert_eq!(plain.status.code(), Some(1), "{}", text(&plain));
    assert!(text(&plain).contains("error[E1501]"), "{}", text(&plain));

    let shard = empty_shard_for(&st, &e1501_main);
    let o_shard = run_in(&st, &[e1501_main.to_str().unwrap(), "--shard", shard]);
    assert_eq!(o_shard.status.code(), Some(1), "shard {shard} accepted E1501:\n{}", text(&o_shard));
    assert!(text(&o_shard).contains("error[E1501]"), "shard {shard}:\n{}", text(&o_shard));

    let o_kind = run_in(&st, &[e1501_main.to_str().unwrap(), "--kind", "examples"]);
    assert_eq!(o_kind.status.code(), Some(1), "--kind examples accepted E1501:\n{}", text(&o_kind));
    assert!(text(&o_kind).contains("error[E1501]"), "--kind examples:\n{}", text(&o_kind));

    let o_bench = run_bench_in(&st, &[e1501_main.to_str().unwrap()]);
    assert_eq!(o_bench.status.code(), Some(1), "bench accepted E1501:\n{}", text(&o_bench));
    assert!(text(&o_bench).contains("error[E1501]"), "bench:\n{}", text(&o_bench));

    // 2. E1401 in a helper function (plain run refuses it too)
    let (_, e1401_helper) = b1825_pkg_tree(
        "b1825_e1401_helper",
        "\"mk\", \"Sq\", \"Show\"",
        "\"lib\"",
        "fn bad(): Int { let y: Int = true; 1 }\npub fn main() { print(bad()); }\ntest \"valid\" { check 1 == 1; }\n",
    );
    let plain2 = run_plain_in(&[e1401_helper.to_str().unwrap()]);
    assert_eq!(plain2.status.code(), Some(1), "{}", text(&plain2));
    assert!(text(&plain2).contains("error[E1401]"), "{}", text(&plain2));

    let shard2 = empty_shard_for(&st, &e1401_helper);
    let o_shard2 = run_in(&st, &[e1401_helper.to_str().unwrap(), "--shard", shard2]);
    assert_eq!(o_shard2.status.code(), Some(1), "shard {shard2} accepted E1401:\n{}", text(&o_shard2));
    assert!(text(&o_shard2).contains("error[E1401]"), "shard {shard2}:\n{}", text(&o_shard2));

    let o_kind2 = run_in(&st, &[e1401_helper.to_str().unwrap(), "--kind", "examples"]);
    assert_eq!(o_kind2.status.code(), Some(1), "--kind examples accepted E1401:\n{}", text(&o_kind2));
    assert!(text(&o_kind2).contains("error[E1401]"), "--kind examples:\n{}", text(&o_kind2));

    let o_bench2 = run_bench_in(&st, &[e1401_helper.to_str().unwrap()]);
    assert_eq!(o_bench2.status.code(), Some(1), "bench accepted E1401:\n{}", text(&o_bench2));
    assert!(text(&o_bench2).contains("error[E1401]"), "bench:\n{}", text(&o_bench2));

    // 3. E1401 inside a test block itself when --shard or --kind skips it
    let e1401_test = write_fixture(&st, "e1401_test.cm", "pub fn main() { print(1); }\ntest \"bad\" { let y: Int = true; check 1 == 1; }\n");
    let shard3 = empty_shard_for(&st, Path::new(&e1401_test));
    let o_shard3 = run_in(&st, &[&e1401_test, "--shard", shard3]);
    assert_eq!(o_shard3.status.code(), Some(1), "shard {shard3} accepted E1401 in test:\n{}", text(&o_shard3));
    assert!(text(&o_shard3).contains("error[E1401]"), "shard {shard3}:\n{}", text(&o_shard3));

    let o_kind3 = run_in(&st, &[&e1401_test, "--kind", "examples"]);
    assert_eq!(o_kind3.status.code(), Some(1), "--kind examples accepted E1401 in test:\n{}", text(&o_kind3));
    assert!(text(&o_kind3).contains("error[E1401]"), "--kind examples:\n{}", text(&o_kind3));

    // 4. Control: E1401 in `main` with valid test block is still accepted by `test` (both with and without --shard)
    let (_, e1401_main) = b1825_pkg_tree(
        "b1825_e1401_main",
        "\"mk\", \"Sq\"",
        "\"lib\"",
        "import lib.lib;\npub fn main() { let y: Int = true; print(y); }\ntest \"valid\" { check 1 == 1; }\n",
    );
    let shard4 = empty_shard_for(&st, &e1401_main);
    let o_ctrl = run_in(&st, &[e1401_main.to_str().unwrap(), "--shard", shard4]);
    assert_eq!(o_ctrl.status.code(), Some(0), "shard {shard4} must keep p11 behavior:\n{}", text(&o_ctrl));
}

/// B-1825 / B-1912: `bench --seeds` on a concurrent row inside a package tree checks the seed program with the package context.
#[test]
fn b1825_bench_seeds_uses_package_context() {
    let st = scratch("b1825_seeds");
    // Accepted: concurrent row using exposed trait `Show` from `lib` passes all seeds + C
    let (_, ok_entry) = b1825_pkg_tree(
        "b1825_seeds_ok",
        "\"mk\", \"Sq\", \"Show\"",
        "\"lib\", \"std\"",
        "import std.sync;\nimport lib.lib;\nfn racer(ch: Channel[Int], v: Int) with Suspend { discard send(ch, v); }\n\
         fn conc_show(n: Int): Int with Suspend, Spawn { let ch = ch_int_new(2); spawn racer(ch, n); let x = mk(recv(ch)); x.show() }\n\
         pub fn main() { print(1); }\n\
         bench conc_show { 7 => 7; }\n",
    );
    let ok = run_bench_in(&st, &[ok_entry.to_str().unwrap(), "--check-only", "--seeds", "1..4", "--json"]);
    let ok_t = text(&ok);
    assert_eq!(ok.status.code(), Some(0), "{ok_t}");
    assert!(ok_t.contains("\"verdict\":\"pass\"") && ok_t.contains("\"seed_units\":4"), "{ok_t}");

    // Refused: concurrent row using hidden trait `Show` from `lib` fails with E1501 under --seeds
    let (_, bad_entry) = b1825_pkg_tree(
        "b1825_seeds_bad",
        "\"mk\", \"Sq\"",
        "\"lib\", \"std\"",
        "import std.sync;\nimport lib.lib;\nfn racer(ch: Channel[Int], v: Int) with Suspend { discard send(ch, v); }\n\
         fn conc_show(n: Int): Int with Suspend, Spawn { let ch = ch_int_new(2); spawn racer(ch, n); let x = mk(recv(ch)); x.show() }\n\
         pub fn main() { print(1); }\n\
         bench conc_show { 7 => 7; }\n",
    );
    let bad = run_bench_in(&st, &[bad_entry.to_str().unwrap(), "--check-only", "--seeds", "1..4"]);
    let bad_t = text(&bad);
    assert_eq!(bad.status.code(), Some(1), "{bad_t}");
    assert!(bad_t.contains("error[E1501]"), "{bad_t}");
}

/// B-1912: concurrent `bench --seeds` enforces typed package rules (`E1407` non-exhaustive sealed match and `E1502`
/// undeclared dependency) on the seed program, and accepts the exhaustive `_` arm across all seeds + C.
#[test]
fn b1912_bench_seeds_concurrent_row_enforces_e1407_and_e1502() {
    let st = scratch("b1912_seeds");
    // E1407: sealed trait from `lib` matched without `_` inside a concurrent bench function
    let root_e1407 = scratch("b1912_e1407");
    std::fs::create_dir_all(root_e1407.join("lib")).unwrap();
    std::fs::create_dir_all(root_e1407.join("app")).unwrap();
    std::fs::write(root_e1407.join("lib/caiman.toml"), "package = \"lib\"\nlayer = 1\nexposes = [\"Shape\", \"Sq\", \"Ci\", \"mk_shape\"]\n").unwrap();
    std::fs::write(
        root_e1407.join("lib/lib.cm"),
        "sealed trait Shape { fn area(borrow self): Int; }\nstruct Sq { n: Int }\nstruct Ci { r: Int }\n\
         impl Shape for Sq { fn area(borrow self): Int { self.n } }\nimpl Shape for Ci { fn area(borrow self): Int { self.r } }\n\
         pub fn mk_shape(n: Int): dyn Shape { Sq { n: n } }\n",
    )
    .unwrap();
    std::fs::write(root_e1407.join("app/caiman.toml"), "package = \"app\"\nlayer = 2\ndepends = [\"lib\", \"std\"]\nexposes = [\"main\"]\n").unwrap();
    let entry_1407 = root_e1407.join("app/main.cm");
    std::fs::write(
        &entry_1407,
        "import std.sync;\nimport lib.lib;\nenum Pick { Sq(Int), Ci(Int) }\n\
         fn racer(ch: Channel[Int], v: Int) with Suspend { discard send(ch, v); }\n\
         fn conc_match(n: Int): Int with Suspend, Spawn { let ch = ch_int_new(2); spawn racer(ch, n); let d = mk_shape(recv(ch)); match d { Sq(s) => s.n, Ci(c) => c.r } }\n\
         pub fn main() { print(1); }\n\
         bench conc_match { 5 => 5; }\n",
    )
    .unwrap();
    let o_bad = run_bench_in(&st, &[entry_1407.to_str().unwrap(), "--check-only", "--seeds", "1..4"]);
    assert_eq!(o_bad.status.code(), Some(1), "{}", text(&o_bad));
    assert!(text(&o_bad).contains("error[E1407]"), "{}", text(&o_bad));

    // Exhaustive `_ => 0` arm on the same concurrent bench row passes all 4 seeds + C
    std::fs::write(
        &entry_1407,
        "import std.sync;\nimport lib.lib;\nenum Pick { Sq(Int), Ci(Int) }\n\
         fn racer(ch: Channel[Int], v: Int) with Suspend { discard send(ch, v); }\n\
         fn conc_match(n: Int): Int with Suspend, Spawn { let ch = ch_int_new(2); spawn racer(ch, n); let d = mk_shape(recv(ch)); match d { Sq(s) => s.n, Ci(c) => c.r, _ => 0 } }\n\
         pub fn main() { print(1); }\n\
         bench conc_match { 5 => 5; }\n",
    )
    .unwrap();
    let o_ok = run_bench_in(&st, &[entry_1407.to_str().unwrap(), "--check-only", "--seeds", "1..4", "--json"]);
    assert_eq!(o_ok.status.code(), Some(0), "{}", text(&o_ok));
    assert!(text(&o_ok).contains("\"verdict\":\"pass\"") && text(&o_ok).contains("\"seed_units\":4"), "{}", text(&o_ok));

    // E1502: concurrent row calling exposed trait from `lib` via `mid`, when `app` depends only on `mid` + `std`
    let root_e1502 = scratch("b1912_e1502");
    std::fs::create_dir_all(root_e1502.join("lib")).unwrap();
    std::fs::create_dir_all(root_e1502.join("mid")).unwrap();
    std::fs::create_dir_all(root_e1502.join("app")).unwrap();
    std::fs::write(root_e1502.join("lib/caiman.toml"), "package = \"lib\"\nlayer = 1\nexposes = [\"mk\", \"Sq\", \"Show\"]\n").unwrap();
    std::fs::write(
        root_e1502.join("lib/lib.cm"),
        "trait Show { fn show(borrow self): Int; }\nstruct Sq { n: Int }\nimpl Show for Sq { fn show(borrow self): Int { self.n } }\npub fn mk(n: Int): Sq { Sq { n: n } }\n",
    )
    .unwrap();
    std::fs::write(root_e1502.join("mid/caiman.toml"), "package = \"mid\"\nlayer = 2\ndepends = [\"lib\"]\nshared = [\"lib\"]\nexposes = [\"get\"]\n").unwrap();
    std::fs::write(root_e1502.join("mid/mid.cm"), "import lib.lib;\npub fn get(n: Int): Sq { mk(n) }\n").unwrap();
    std::fs::write(root_e1502.join("app/caiman.toml"), "package = \"app\"\nlayer = 3\ndepends = [\"mid\", \"std\"]\nexposes = [\"main\"]\n").unwrap();
    let entry_1502 = root_e1502.join("app/main.cm");
    std::fs::write(
        &entry_1502,
        "import std.sync;\nimport mid.mid;\n\
         fn racer(ch: Channel[Int], v: Int) with Suspend { discard send(ch, v); }\n\
         fn conc_get(n: Int): Int with Suspend, Spawn { let ch = ch_int_new(2); spawn racer(ch, n); let x = get(recv(ch)); x.show() }\n\
         pub fn main() { print(1); }\n\
         bench conc_get { 3 => 3; }\n",
    )
    .unwrap();
    let o_1502 = run_bench_in(&st, &[entry_1502.to_str().unwrap(), "--check-only", "--seeds", "1..4"]);
    assert_eq!(o_1502.status.code(), Some(1), "{}", text(&o_1502));
    assert!(text(&o_1502).contains("error[E1502]"), "{}", text(&o_1502));
}

/// B-1625: NUL and other control characters in test titles and failing check Str values must be escaped (`\0`, `\x01`),
/// never emitted as raw control bytes, and both engines must agree on them.
#[test]
fn b1625_nul_and_controls_are_escaped_in_titles_and_failures() {
    let st = scratch("b1625");
    // Use Caiman string escapes (`\0`, `\x01`) or raw bytes? Caiman lexer parses `\0` and `\x01` into raw bytes in the Str.
    let f = write_fixture(
        &st,
        "ctrl.cm",
        "fn pick(s: Str): Str { s }\n\
         test \"title\\0with\\x01ctrl\" {\n\
             check pick(\"val\\0with\\x01ctrl\\x7fend\") == \"x\";\n\
         }\n",
    );
    // 1. --list prints escaped title, no raw NUL or \x01
    let list = run_in(&st, &[&f, "--list"]);
    assert_eq!(list.status.code(), Some(0), "{}", text(&list));
    let list_bytes = &list.stdout;
    assert!(!list_bytes.contains(&0u8) && !list_bytes.contains(&1u8), "raw control in --list: {:?}", String::from_utf8_lossy(list_bytes));
    assert!(String::from_utf8_lossy(list_bytes).contains("title\\0with\\x01ctrl"), "{}", String::from_utf8_lossy(list_bytes));

    // 2. --wide and failure output on both engines: escaped title and escaped value, 0 engine diffs, no raw NUL/\x01/\x7f
    let both = run_in(&st, &[&f, "--wide", "--engine", "both"]);
    assert_eq!(both.status.code(), Some(1), "{}", text(&both));
    assert!(!both.stdout.contains(&0u8) && !both.stdout.contains(&1u8) && !both.stdout.contains(&0x7fu8), "raw control in stdout: {:?}", both.stdout);
    let out = text(&both);
    assert!(out.contains("title\\0with\\x01ctrl"), "title not escaped:\n{out}");
    assert!(out.contains("val\\0with\\x01ctrl\\x7fend"), "value not escaped:\n{out}");
    assert!(out.contains("0 engine diffs"), "engines disagreed:\n{out}");
}

/// B-1625 / B-1329: `=> panics ""` must fail on a deadlock (on both engines), not pass as a substring match.
#[test]
fn b1625_panics_empty_string_fails_on_deadlock() {
    let st = scratch("b1625_deadlock_empty");
    let f = write_fixture(
        &st,
        "dl_empty.cm",
        "import std.sync;\n\
         fn block_forever(x: Int): Int with Suspend {\n\
             let ch = ch_int_new(1);\n\
             recv(ch) + x\n\
         }\n\
         examples block_forever {\n\
             1 => panics \"\";\n\
         }\n",
    );
    for engine in ["interp", "c"] {
        let o = run_in(&st, &[&f, "--engine", engine]);
        let t = text(&o);
        assert_eq!(o.status.code(), Some(1), "{engine}: {t}");
        assert!(t.contains("deadlocked, not a stop: empty `panics \"\"`"), "{engine}: {t}");
    }
}

/// B-1625 / B-1330: `run_compile_fail` fails when a different coded rule fires than expected.
#[test]
fn b1625_compile_fail_fails_when_different_coded_rule_fires() {
    let st = scratch("b1625_diff_code");
    let f = write_fixture(
        &st,
        "wrong_rule.cm",
        "// expect: compile E1413\n\
         pub fn main() { let x: Int = true; print(x); }\n",
    );
    let o = run_in(&st, &[&f]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(1), "{t}");
    assert!(t.contains("expected E1413") && t.contains("error[E1401]"), "{t}");
}

/// B-1330: coded package rules (`LoadError::Fatal` with `error[E....]`) pass only when the named rule matches and fail
/// when a different coded package rule fires.
#[test]
fn b1330_compile_fail_coded_package_rule_fails_on_different_code() {
    let st = scratch("b1330_pkg_rule");
    let ok = write_fixture(&st, "ok_e1606.cm", "// expect: compile E1606\n// allow: too_long\npub fn main() { print(1); }\n");
    let o_ok = run_in(&st, &[&ok]);
    assert_eq!(o_ok.status.code(), Some(0), "{}", text(&o_ok));

    let wrong = write_fixture(&st, "wrong_pkg_code.cm", "// expect: compile E1501\n// allow: too_long\npub fn main() { print(1); }\n");
    let o_wrong = run_in(&st, &[&wrong]);
    let t_wrong = text(&o_wrong);
    assert_eq!(o_wrong.status.code(), Some(1), "{t_wrong}");
    assert!(t_wrong.contains("expected E1501") && t_wrong.contains("error[E1606]"), "{t_wrong}");
}

/// B-1331: `each` shrink rounds in C must use `--seed`, so a schedule-dependent failing property shrinks identically
/// across repeated `--engine c --seed S` runs and has 0 engine diffs under `--engine both --seed S`.
#[test]
fn b1331_each_shrink_rounds_follow_seed_in_c_and_interp() {
    let st = scratch("b1331_shrink_seed");
    // Probe seeds 1..=20 on the 3-racer program to find a seed S whose winner differs from unseeded C (10).
    let probe = write_fixture(
        &st,
        "probe.cm",
        "import std.sync;\n\
         fn racer(ch: Channel[Int], v: Int) with Suspend { discard send(ch, v); }\n\
         fn first(a: Int): Int with Suspend, Spawn {\n\
             let ch = ch_int_new(4);\n\
             spawn racer(ch, a);\n\
             spawn racer(ch, a + 1);\n\
             spawn racer(ch, a + 2);\n\
             recv(ch)\n\
         }\n\
         pub fn main() with Spawn, Suspend { print(first(10)); }\n",
    );
    let mut chosen: Option<(u64, String)> = None;
    for s in 1..=20u64 {
        let o = run_plain_in(&["--seed", &s.to_string(), &probe]);
        let out = text(&o);
        let v = out.lines().find_map(|l| l.split("prints: ").nth(1)).unwrap_or("").trim().to_string();
        if v == "11" || v == "12" {
            chosen = Some((s, v));
            break;
        }
    }
    let (seed, want_val) = chosen.expect("expected a seed in 1..=20 producing 11 or 12");
    let seed_s = seed.to_string();

    // Property fails iff n >= 50 && first(10) == want_val.
    // Sampling 0..1000000 hits both ends (999999 >= 50), so under `--seed S` it must shrink all the way to `50 => true` in BOTH engines.
    let prop = write_fixture(
        &st,
        "prop.cm",
        &format!(
            "import std.sync;\n\
             fn racer(ch: Channel[Int], v: Int) with Suspend {{ discard send(ch, v); }}\n\
             fn first(a: Int): Int with Suspend, Spawn {{\n\
                 let ch = ch_int_new(4);\n\
                 spawn racer(ch, a);\n\
                 spawn racer(ch, a + 1);\n\
                 spawn racer(ch, a + 2);\n\
                 recv(ch)\n\
             }}\n\
             fn prop(n: Int): Bool with Suspend, Spawn {{\n\
                 !(n >= 50 && first(10) == {want_val})\n\
             }}\n\
             examples prop {{\n\
                 each n in 0..1000000 => true;\n\
             }}\n"
        ),
    );
    let run1 = run_in(&st, &[&prop, "--seed", &seed_s, "--engine", "both"]);
    let run2 = run_in(&st, &[&prop, "--seed", &seed_s, "--engine", "c"]);
    let t1 = text(&run1);
    let t2 = text(&run2);
    assert_eq!(run1.status.code(), Some(1), "{t1}");
    assert_eq!(run2.status.code(), Some(1), "{t2}");
    assert!(t1.contains("    shrunk: 50 => true   (interp and c)"), "shrunk row mismatch or unseeded C:\n{t1}");
    assert!(t1.contains("0 engine diffs"), "engine diff in shrink:\n{t1}");
    assert!(t2.contains("    shrunk: 50 => true   (c)"), "C shrink mismatch:\n{t2}");
}

/// B-1332: `bench --seeds` detects a `Bytes` content divergence inside `Option[Bytes]` and `Vec[Bytes]` even when printed forms match.
#[test]
fn b1332_bench_seeds_detects_bytes_divergence_in_option_and_vec() {
    let st = scratch("b1332_opt_vec");

    // 1. Option[Bytes]: two senders race 4-byte payloads with different contents; printed form is `Some(Bytes(4))` on all schedules.
    let opt_racy = write_fixture(
        &st,
        "opt_racy.cm",
        "import std.sync;\n\
         fn racer(ch: Channel[Int], v: Int) with Suspend { discard send(ch, v); }\n\
         fn opt_bytes(a: Int): Option[Bytes] with Suspend, Spawn {\n\
             let ch = ch_int_new(4);\n\
             spawn racer(ch, a);\n\
             spawn racer(ch, a + 1);\n\
             var b = bytes_with_cap(4);\n\
             bytes_push_be(b, 4, recv(ch));\n\
             Some(b)\n\
         }\n\
         bench opt_bytes { 1; }\n",
    );
    let o_opt = run_bench_in(&st, &[&opt_racy, "--json", "--check-only", "--seeds", "1..8"]);
    let t_opt = text(&o_opt);
    assert_eq!(o_opt.status.code(), Some(1), "racy Option[Bytes] passed:\n{t_opt}");
    assert!(t_opt.contains("\"verdict\":\"fail\"") && t_opt.contains("digest="), "{t_opt}");

    // Control: equal Option[Bytes] contents pass all 8 seeds + C.
    let opt_ok = write_fixture(
        &st,
        "opt_ok.cm",
        "import std.sync;\n\
         fn racer(ch: Channel[Int], v: Int) with Suspend { discard send(ch, v); }\n\
         fn opt_bytes(a: Int): Option[Bytes] with Suspend, Spawn {\n\
             let ch = ch_int_new(4);\n\
             spawn racer(ch, a);\n\
             spawn racer(ch, a);\n\
             var b = bytes_with_cap(4);\n\
             bytes_push_be(b, 4, recv(ch));\n\
             Some(b)\n\
         }\n\
         bench opt_bytes { 1; }\n",
    );
    let o_opt_ok = run_bench_in(&st, &[&opt_ok, "--json", "--check-only", "--seeds", "1..8"]);
    assert_eq!(o_opt_ok.status.code(), Some(0), "{}", text(&o_opt_ok));
    assert!(text(&o_opt_ok).contains("\"verdict\":\"pass\"") && text(&o_opt_ok).contains("\"seed_units\":8"), "{}", text(&o_opt_ok));

    // 2. Option[Bytes] with matching prefix and diverging suffix still catches the content divergence via digest=.
    let suffix_racy = write_fixture(
        &st,
        "suffix_racy.cm",
        "import std.sync;\n\
         fn racer(ch: Channel[Int], v: Int) with Suspend { discard send(ch, v); }\n\
         fn opt_bytes8(a: Int): Option[Bytes] with Suspend, Spawn {\n\
             let ch = ch_int_new(4);\n\
             spawn racer(ch, a);\n\
             spawn racer(ch, a + 1);\n\
             var b = bytes_with_cap(8);\n\
             bytes_push_be(b, 4, 42);\n\
             bytes_push_be(b, 4, recv(ch));\n\
             Some(b)\n\
         }\n\
         bench opt_bytes8 { 1; }\n",
    );
    let o_suffix = run_bench_in(&st, &[&suffix_racy, "--json", "--check-only", "--seeds", "1..8"]);
    let t_suffix = text(&o_suffix);
    assert_eq!(o_suffix.status.code(), Some(1), "racy 8-byte Option[Bytes] passed:\n{t_suffix}");
    assert!(t_suffix.contains("\"verdict\":\"fail\"") && t_suffix.contains("digest="), "{t_suffix}");

    // Control: None in Option[Bytes] passes all 8 seeds + C.
    // Note: Vec[Bytes] is rejected by types.rs with E0111 (R-VAR-1); AST digest patching for Vec[Bytes] is tested in benchrun::tests.
    let opt_none = write_fixture(
        &st,
        "opt_none.cm",
        "import std.sync;\n\
         fn racer(ch: Channel[Int], v: Int) with Suspend { discard send(ch, v); }\n\
         fn opt_bytes(a: Int): Option[Bytes] with Suspend, Spawn {\n\
             let ch = ch_int_new(4);\n\
             spawn racer(ch, a);\n\
             spawn racer(ch, a + 1);\n\
             discard recv(ch);\n\
             None\n\
         }\n\
         bench opt_bytes { 1; }\n",
    );
    let o_none = run_bench_in(&st, &[&opt_none, "--json", "--check-only", "--seeds", "1..8"]);
    assert_eq!(o_none.status.code(), Some(0), "{}", text(&o_none));
    assert!(text(&o_none).contains("\"verdict\":\"pass\"") && text(&o_none).contains("\"seed_units\":8"), "{}", text(&o_none));
}

/// B-1863: `testlower::walk_block` walks `Stmt::IndexAssign` for both `Rewrite` (`check` inside `IndexAssign` value)
/// and `Facts.has_try` (`?` inside `IndexAssign` value), and `c500_06`'s `test` block runs in the gate with 0 engine diffs and 0 leaks.
#[test]
fn b1863_index_assign_facts_rewrite_and_c500_06_test_block() {
    let st = scratch("b1863_index_assign");

    // 1. M3a Rewrite: `v[0] = { check false; 0 };` fails cleanly on both engines with `check false`, not E1402 `unknown function check#`.
    let o_rw = run_in(&st, &["tests/testing/runner/index_assign_rewrite.cm"]);
    let t_rw = text(&o_rw);
    assert_eq!(o_rw.status.code(), Some(1), "{t_rw}");
    assert!(t_rw.contains("FAIL ") && t_rw.contains("check false"), "{t_rw}");
    assert!(t_rw.contains("0 passed; 1 failed; 0 todo; 0 errors; 0 engine diffs; 1 units"), "{t_rw}");

    // 2. M2b Facts.has_try: `v[0] = ok_val()?;` wraps the unit in `try` instead of failing with E0502.
    let o_try = run_in(&st, &["tests/testing/runner/index_assign_try_facts.cm"]);
    let t_try = text(&o_try);
    assert_eq!(o_try.status.code(), Some(0), "{t_try}");
    assert!(t_try.contains("1 passed; 0 failed; 0 todo; 0 errors; 0 engine diffs; 1 units"), "{t_try}");

    // 3. `c500_06`'s `test` block runs on both engines in the gate.
    let o_c500 = run_in(&st, &["tests/programs/c500_06_test_block_holds_the_shape.cm"]);
    let t_c500 = text(&o_c500);
    assert_eq!(o_c500.status.code(), Some(0), "{t_c500}");
    assert!(t_c500.contains("1 passed; 0 failed; 0 todo; 0 errors; 0 engine diffs; 1 units"), "{t_c500}");

    // 4. Both new runner fixtures measure 0 live leaks under `--engine c --leaks`.
    let o_leaks = run_in(
        &st,
        &[
            "--engine",
            "c",
            "--leaks",
            "--json",
            "tests/testing/runner/index_assign_rewrite.cm",
            "tests/testing/runner/index_assign_try_facts.cm",
        ],
    );
    let t_leaks = text(&o_leaks);
    let lines: Vec<&str> = t_leaks.lines().filter(|l| l.contains("\"schema\":\"caiman-test/1\"")).collect();
    assert_eq!(lines.len(), 2, "expected 2 jsonl records:\n{t_leaks}");
    for l in lines {
        assert!(l.contains("\"live\":0"), "expected 0 leaks in {l}");
    }
}

#[test]
fn b2216_check_with_scoped_operand_runs_in_both_engines() {
    let st = scratch("b2216_scoped_check");
    let f = write_fixture(
        &st,
        "scoped.cm",
        "unique type Boxed { o: Option[Bytes] }\n\
         fn mkn(n: Int): Boxed { Boxed { o: Some(bytes_new(n)) } }\n\
         fn f(x: Int): Int { x + 1 }\n\
         test \"scoped_ok\" {\n\
             check { mkn(1).o } != None;\n\
             check (if true { mkn(2).o } else { None }) != None;\n\
         }\n\
         test \"values_still_printed\" {\n\
             check f(1) != f(1);\n\
         }\n\
         pub fn main() {\n\
             discard ({ mkn(1).o } != None);\n\
         }\n",
    );
    let o = run_in(&st, &["--wide", &f]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(1), "{t}");
    assert!(t.contains("PASS") && t.contains("scoped_ok"), "{t}");
    assert!(t.contains("FAIL") && t.contains("values_still_printed"), "{t}");
    assert!(t.contains("1 passed; 1 failed; 0 todo; 0 errors; 0 engine diffs; 2 units"), "{t}");
    assert!(t.contains("f(1) = 2"), "{t}");
}

#[test]
fn b1011_expect_engine_selector_and_unknown_word_refusal() {
    let st = scratch("b1011_engine");
    let f = write_fixture(
        &st,
        "eng.cm",
        "fn fast_check(): Int { 42 }\n\
         // expect: engine c\n\
         test \"c_only_unit\" {\n\
             var s = 0;\n\
             var i = 0;\n\
             while i < 100 {\n\
                 s = s + 1;\n\
                 i = i + 1;\n\
             }\n\
             check s == 100;\n\
         }\n\
         test \"both_engines_unit\" {\n\
             check fast_check() == 42;\n\
         }\n",
    );
    // Default run: c_only_unit runs on C only (agree: null), both_engines_unit runs on interp+c (agree: true).
    let o = run_in(&st, &["--json", &f]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(0), "{t}");
    let c_only_recs: Vec<&str> = t.lines().filter(|l| l.contains("\"c_only_unit\"")).collect();
    assert_eq!(c_only_recs.len(), 1, "expected 1 c-only record, got:\n{t}");
    assert!(c_only_recs[0].contains("\"engine\":\"c\"") && c_only_recs[0].contains("\"agree\":null"), "{}", c_only_recs[0]);
    let both_recs: Vec<&str> = t.lines().filter(|l| l.contains("\"both_engines_unit\"")).collect();
    assert_eq!(both_recs.len(), 2, "expected 2 records for both_engines_unit, got:\n{t}");
    assert!(both_recs.iter().all(|l| l.contains("\"agree\":true")), "{t}");

    // `--engine interp` skips the `expect: engine c` unit cleanly.
    let o_interp = run_in(&st, &["--engine", "interp", "--json", &f]);
    let t_interp = text(&o_interp);
    assert_eq!(o_interp.status.code(), Some(0), "{t_interp}");
    assert!(!t_interp.contains("\"c_only_unit\""), "{t_interp}");
    assert!(t_interp.contains("\"both_engines_unit\""), "{t_interp}");

    // Unknown engine word is refused with a clear message.
    let bad = write_fixture(
        &st,
        "bad_eng.cm",
        "// expect: engine wasm\n\
         test \"bad\" {\n\
             check 1 == 1;\n\
         }\n",
    );
    let o_bad = run_in(&st, &[&bad]);
    let t_bad = text(&o_bad);
    assert_ne!(o_bad.status.code(), Some(0), "{t_bad}");
    assert!(t_bad.contains("unknown engine `wasm`"), "{t_bad}");
}
