//! Lane 186 (B-752, DECISIONS 116.186): the leak check of lane 144 R4 under the gate rules. `caiman-proto test
//! tests/testing --engine c --leaks` must leak only in the units of the committed baseline tests/leaks_baseline.tsv
//! (columns: unit, engine, class, backlog row, reason). A leak outside the baseline fails, and so does a baseline row
//! whose unit ran and no longer leaks, or whose unit is gone (delete the row: the file only shrinks). A unit that did
//! not finish (a timeout under load) proves nothing either way: it is listed as `unmeasured: N`, and env
//! LEAKS_REQUIRE_ALL=1 (the nightly) fails when N is above 0; the two units that no run can measure, by design, are named in
//! UNMEASURED_BY_DESIGN and are not counted (lane 360, B-1082). Classes: `by-design` (B-473, root-task channels live until exit) and `real` (a leak
//! with its backlog row). A row that expects a panic is not counted by `--leaks` (lane 329, B-914, DECISIONS 117.329): the
//! trap path frees nothing, so the class `artifact` that held those rows is gone.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
// Train T36: BASE's 74 real rows and 146 in all (117.47), less lane 350's 40 stale rows (DECISIONS 117.350, 117.72: real 34, MAX_ROWS 106), less the
// 5 rows of train T35 that measure live 0 on the merged compiler (money_377_edges_t.cm:206 and :304, io_372_ip4_str_t.cm:5 and :12,
// text_304_str_t.cm:61): real 29, MAX_ROWS 101. The 29 rows left that cite 117.47 are the streamstore_347 rows (stage 2, Str in a record field).
// Train T41: the six streamstore_381_cap.cm rows (lane 381, 3 to 9 live blocks each, a multiple of 3 per ss_dir) are admitted under 117.47 by the owner
// (decision 10, 2026-11-07, DECISIONS 117.47a): real 29 to 35, MAX_ROWS 101 to 107.
// Lane 342 comes back in train T41 (owner decision 6, 2026-11-07, DECISIONS 117.57): its six units that leak only through the runtime
// channel tables (B-473) are by-design rows: by-design 72 to 78, MAX_ROWS 107 to 113.
// Lane 349 comes back in train T43 (DECISIONS 117.349): its unit obs_349_owner_t.cm:12 leaks only through the runtime channel tables
// (B-473), one by-design row: by-design 78 to 79, MAX_ROWS 113 to 114.
// Lane 351 comes back in train T43 (DECISIONS 117.351): the twelve units of classified_351_audit_t.cm leak only through the channel tables and the buffer of
// their audit channel (B-473): by-design 79 to 91, MAX_ROWS 114 to 126.
// Lane 540 (B-1528, DECISIONS 117.540): C counts a Str held in a plain record or enum field, so the 35 streamstore rows (B-700, the ss_dir shape)
// measure live 0 and are deleted: real 35 to 0, MAX_ROWS 126 to 91.
// Lane 492 (DECISIONS 117.492): a channel that is a `let` binding and a spawn argument is freed by its counts, so 19 by-design units (byt_6, six of
// classified_342, one of classified_342_wrapper_t, eleven of classified_351_audit_t) measure live 0: those rows go, by-design 91 to 72, MAX_ROWS 126 to 107.
// Train T58 (lanes 540 and 492 together): 540 deletes the 35 real rows and 492 the 19 by-design rows, no row twice: by-design 91 to 72, real 35 to 0, MAX_ROWS 126 to 72.
// B-473: refcounted channel ends + drop elaboration across AST-C and MIR-C freed the remaining 71 sync_a_channels, sync_b_locks and sync_z_validator rows: by-design 72 to 1, MAX_ROWS 72 to 1.
const CLASSES: [(&str, usize); 2] = [("by-design", 1), ("real", 0)];
const MAX_ROWS: usize = 1;
/// Lane 360 (B-1082, DECISIONS 117.360): the two units that the run can never measure, by design. Each entry is (unit id,
/// a marker that the unit's source line must contain, the reason). `unmeasured` leaves these out, so LEAKS_REQUIRE_ALL=1
/// fails on any other unmeasured unit; a listed unit that the run measured, or that is not in the run, fails with
/// "delete the entry", so the list only shrinks.
const UNMEASURED_BY_DESIGN: [(&str, &str, &str); 2] = [
    ("tests/testing/runner/loops_forever.cm:3", "test \"spins\"", "spins on purpose; the runner's timeout test"),
    ("tests/testing/demo/dur_demo.cm:44", "examples later", "a todo example; nothing runs"),
];

struct Row {
    unit: String,
    engine: String,
    class: String,
    backlog: String,
    reason: String,
}

fn read_baseline(text: &str) -> Vec<Row> {
    text.lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let c: Vec<&str> = l.split('\t').collect();
            assert_eq!(c.len(), 5, "a baseline row has 5 tab-separated columns: {:?}", l);
            Row { unit: c[0].to_string(), engine: c[1].to_string(), class: c[2].to_string(), backlog: c[3].to_string(), reason: c[4].to_string() }
        })
        .collect()
}

/// What one `--leaks --json` run measured on the C engine: unit id to Some(leaked), or None when the unit did not
/// finish (timeout, build error), so its leak state is unknown.
fn measured(jsonl: &str) -> BTreeMap<String, Option<bool>> {
    let mut out = BTreeMap::new();
    for l in jsonl.lines().filter(|l| l.contains("\"engine\":\"c\"")) {
        let unit = field(l, "unit").expect("a unit id");
        let verdict = field(l, "verdict").unwrap_or_default();
        let leaked = l.contains("\"check\":\"--leaks\"");
        let finished = (verdict == "pass" || verdict == "fail") && !l.contains("\"live\":null");
        out.insert(unit, if finished { Some(leaked) } else { None });
    }
    out
}

/// The string value of `"key":"..."` in one JSON line (the runner writes ids and verdicts without escapes).
fn field(line: &str, key: &str) -> Option<String> {
    let pat = format!("\"{}\":\"", key);
    let at = line.find(&pat)? + pat.len();
    Some(line[at..].split('"').next()?.to_string())
}

/// The gate rule: (units that leak but have no baseline row, baseline rows whose unit finished without a leak, baseline
/// rows whose unit is not in the run at all: the unit was deleted or renamed).
fn compare(baseline: &[Row], seen: &BTreeMap<String, Option<bool>>) -> (Vec<String>, Vec<String>, Vec<String>) {
    let known: BTreeSet<&str> = baseline.iter().filter(|r| r.engine == "c").map(|r| r.unit.as_str()).collect();
    let new_leaks = seen.iter().filter(|(u, l)| **l == Some(true) && !known.contains(u.as_str())).map(|(u, _)| u.clone()).collect();
    let stale = baseline.iter().filter(|r| seen.get(&r.unit) == Some(&Some(false))).map(|r| r.unit.clone()).collect();
    let gone = baseline.iter().filter(|r| r.engine == "c" && !seen.contains_key(&r.unit)).map(|r| r.unit.clone()).collect();
    (new_leaks, stale, gone)
}

fn is_by_design(unit: &str) -> bool {
    UNMEASURED_BY_DESIGN.iter().any(|(u, _, _)| *u == unit)
}

/// The units whose leak state is unknown (timeout, build error) and that are not listed in UNMEASURED_BY_DESIGN, in
/// unit-id order.
fn unmeasured(seen: &BTreeMap<String, Option<bool>>) -> Vec<String> {
    seen.iter().filter(|(u, l)| l.is_none() && !is_by_design(u)).map(|(u, _)| u.clone()).collect()
}

/// The listed units that were unmeasured in this run, in unit-id order.
fn unmeasured_by_design(seen: &BTreeMap<String, Option<bool>>) -> Vec<String> {
    seen.iter().filter(|(u, l)| l.is_none() && is_by_design(u)).map(|(u, _)| u.clone()).collect()
}

/// The listed units that the run measured or did not contain: the entry is stale (delete it).
fn stale_by_design(seen: &BTreeMap<String, Option<bool>>) -> Vec<String> {
    UNMEASURED_BY_DESIGN.iter().filter(|(u, _, _)| seen.get(*u) != Some(&None)).map(|(u, _, _)| u.to_string()).collect()
}

/// B-798: a run that left units unmeasured passes the gate (they prove nothing either way), but says so. `require_all`
/// (env LEAKS_REQUIRE_ALL=1, for the nightly) turns any unmeasured unit into a failure.
fn check_unmeasured(unmeasured: &[String], require_all: bool) -> Result<(), String> {
    if require_all && !unmeasured.is_empty() {
        return Err(format!("LEAKS_REQUIRE_ALL=1: {} unit(s) were not measured (timeout or build error): {:#?}", unmeasured.len(), unmeasured));
    }
    Ok(())
}

/// Prints `unmeasured: N` and the ids, then `unmeasured by design: M`, and writes the unmeasured ids to
/// scratch/leaks_unmeasured.txt (one per line).
fn report_unmeasured(ids: &[String], by_design: &[String]) {
    println!("unmeasured: {}", ids.len());
    for u in ids {
        println!("  {}", u);
    }
    println!("unmeasured by design: {}", by_design.len());
    for u in by_design {
        println!("  {}", u);
    }
    let _ = std::fs::write(proto().join("../scratch/leaks_unmeasured.txt"), ids.iter().map(|u| format!("{}\n", u)).collect::<String>());
}

fn proto() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn run_leaks(target: &Path, out: &Path) -> String {
    let _ = std::fs::remove_file(out);
    let o = Command::new(BIN)
        .current_dir(proto())
        .arg("test")
        .arg(target)
        .args(["--engine", "c", "--leaks", "--json", "--timeout-ms", "10000", "--out"])
        .arg(out)
        .env_remove("CAIMAN_TRACE")
        .output()
        .expect("run caiman-proto test");
    std::fs::read_to_string(out).unwrap_or_else(|e| panic!("no JSON from the run ({}): {}", e, String::from_utf8_lossy(&o.stderr)))
}

fn scratch() -> PathBuf {
    let d = proto().join("../scratch/leaks_baseline");
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn baseline_rows_are_well_formed() {
    let rows = read_baseline(&std::fs::read_to_string(proto().join("tests/leaks_baseline.tsv")).unwrap());
    let backlog = std::fs::read_to_string(proto().join("../BACKLOG.md")).ok();
    assert!(rows.len() <= MAX_ROWS, "{} rows, at most {}", rows.len(), MAX_ROWS);
    let mut units = BTreeSet::new();
    for r in &rows {
        assert!(units.insert((&r.unit, &r.engine)), "duplicate row {}", r.unit);
        assert_eq!(r.engine, "c", "{}: leaks are measured on the C engine", r.unit);
        assert!(CLASSES.iter().any(|(c, _)| *c == r.class), "{}: class {:?}", r.unit, r.class);
        assert!(!r.reason.trim().is_empty(), "{}: a row needs a reason", r.unit);
        if r.class == "real" || r.class == "by-design" {
            let valid_id = match r.backlog.strip_prefix("B-") {
                Some(digits) => !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()),
                None => false,
            };
            assert!(
                valid_id && backlog.as_ref().map_or(true, |bl| bl.contains(&format!("| {} |", r.backlog))),
                "{}: {} is not a valid backlog row",
                r.unit,
                r.backlog
            );
        }
    }
    for (class, cap) in CLASSES {
        let n = rows.iter().filter(|r| r.class == class).count();
        assert!(n <= cap, "{} `{}` rows, at most {}", n, class, cap);
    }
}

#[test]
fn tests_testing_leaks_only_in_the_baseline() {
    let rows = read_baseline(&std::fs::read_to_string(proto().join("tests/leaks_baseline.tsv")).unwrap());
    let jsonl = run_leaks(Path::new("tests/testing"), &scratch().join("corpus.jsonl"));
    let seen = measured(&jsonl);
    assert!(seen.len() > 1000, "the run measured {} C units", seen.len());
    let (new_leaks, stale, gone) = compare(&rows, &seen);
    let none = unmeasured(&seen);
    let by_design = unmeasured_by_design(&seen);
    report_unmeasured(&none, &by_design);
    if let Err(e) = check_unmeasured(&none, std::env::var("LEAKS_REQUIRE_ALL").as_deref() == Ok("1")) {
        panic!("{}", e);
    }
    assert!(stale_by_design(&seen).is_empty(), "UNMEASURED_BY_DESIGN entries whose unit was measured or is not in the run (delete the entry): {:#?}", stale_by_design(&seen));
    assert!(gone.is_empty(), "baseline rows whose unit is not in the run (delete the row): {:#?}", gone);
    assert!(new_leaks.is_empty(), "units that leak and are not in tests/leaks_baseline.tsv (fix the leak, or add a row with its class and backlog row): {:#?}", new_leaks);
    assert!(stale.is_empty(), "baseline rows that no longer leak (delete them from tests/leaks_baseline.tsv): {:#?}", stale);
}

/// The rule itself on a fixture: a seeded leak (lane 144 C4: `int_str(5)` kept alive; after `B-1945` freed `Str` in `unique`
/// records, stored in a `Cell` inside an `arena`, which keeps 1 allocation live until exit) that is not in the baseline fails
/// the check, and a baseline row for a unit that does not leak fails as stale.
#[test]
fn a_seeded_leak_and_a_stale_row_both_fail() {
    let dir = scratch();
    let fx = dir.join("seeded.cm");
    std::fs::write(&fx, "test \"leak\" {\n    arena a {\n        let k = K.new_in(a, c: Tag { s: \"a\" });\n        k.c.set(Tag { s: int_str(5) });\n        check k.c.get().s == \"5\";\n    }\n}\n\ntest \"clean\" {\n    check 1 + 1 == 2;\n}\n\nstruct Tag { s: Str }\nstruct K { c: Cell[Tag] }\n").unwrap();
    let seen = measured(&run_leaks(&fx, &dir.join("seeded.jsonl")));
    let id = |line: usize| seen.keys().find(|k| k.ends_with(&format!("seeded.cm:{}", line))).cloned().unwrap_or_else(|| panic!("unit at line {} in {:?}", line, seen));
    let (leak, clean) = (id(1), id(9));
    assert_eq!(seen[&leak], Some(true), "the seeded leak leaks");
    assert_eq!(seen[&clean], Some(false), "the clean unit does not");
    let rows = read_baseline(&std::fs::read_to_string(proto().join("tests/leaks_baseline.tsv")).unwrap());
    let (new_leaks, stale, _) = compare(&rows, &seen);
    assert_eq!(new_leaks, vec![leak.clone()], "a leak outside the baseline fails the check");
    assert!(stale.is_empty());
    let with_stale = vec![Row { unit: clean.clone(), engine: "c".into(), class: "real".into(), backlog: "B-700".into(), reason: "fixture".into() }, Row { unit: leak, engine: "c".into(), class: "real".into(), backlog: "B-700".into(), reason: "fixture".into() }];
    let (new_leaks, stale, _) = compare(&with_stale, &seen);
    assert!(new_leaks.is_empty(), "a baselined leak passes");
    assert_eq!(stale, vec![clean], "a row whose unit no longer leaks fails as stale");
}

/// A timeout line of the runner (`verdict` timeout, `live` null) is unmeasured, and a finished line is not.
#[test]
fn measured_reports_a_timeout_line_as_unmeasured() {
    let line = |unit: &str, verdict: &str, check: &str, live: &str| format!("{{\"schema\":\"caiman-test/1\",\"unit\":\"{}\",\"engine\":\"c\",\"verdict\":\"{}\"{},\"live\":{}}}\n", unit, verdict, check, live);
    let jsonl = [line("t.cm:1", "timeout", "", "null"), line("t.cm:5", "pass", "", "0"), line("t.cm:9", "fail", ",\"check\":\"--leaks\"", "3")].concat();
    let seen = measured(&jsonl);
    assert_eq!(seen["t.cm:1"], None);
    assert_eq!(seen["t.cm:5"], Some(false));
    assert_eq!(seen["t.cm:9"], Some(true));
    assert_eq!(unmeasured(&seen), vec!["t.cm:1".to_string()]);
}

/// The rule of LEAKS_REQUIRE_ALL on its own: unmeasured units pass without it and fail with it; none always passes.
#[test]
fn require_all_rejects_unmeasured_units_only_when_asked() {
    let ids = vec!["t.cm:1".to_string()];
    assert!(check_unmeasured(&ids, false).is_ok());
    let e = check_unmeasured(&ids, true).unwrap_err();
    assert!(e.contains("t.cm:1"), "the failure names the unit: {}", e);
    assert!(check_unmeasured(&[], true).is_ok());
}

/// The nightly switch end to end: with an injected None this test fails under LEAKS_REQUIRE_ALL=1 and passes without it,
/// without failing spuriously when LEAKS_REQUIRE_ALL=1 is set on the outer `leaks_baseline` target (B-1501).
#[test]
fn unmeasured_fails() {
    if std::env::var_os("CAIMAN_TEST_UNMEASURED_PROBE").is_some() {
        let mut seen = BTreeMap::new();
        seen.insert("t.cm:1".to_string(), None);
        seen.insert("t.cm:5".to_string(), Some(false));
        let none = unmeasured(&seen);
        if let Err(e) = check_unmeasured(&none, std::env::var("LEAKS_REQUIRE_ALL").as_deref() == Ok("1")) {
            panic!("{}", e);
        }
        return;
    }
    let exe = std::env::current_exe().expect("current_exe");
    let pass_out = Command::new(&exe)
        .args(["--exact", "unmeasured_fails"])
        .env("CAIMAN_TEST_UNMEASURED_PROBE", "1")
        .env_remove("LEAKS_REQUIRE_ALL")
        .output()
        .expect("spawn probe without LEAKS_REQUIRE_ALL");
    assert!(
        pass_out.status.success(),
        "unmeasured_fails probe should pass without LEAKS_REQUIRE_ALL=1: {}{}",
        String::from_utf8_lossy(&pass_out.stdout),
        String::from_utf8_lossy(&pass_out.stderr)
    );
    let fail_out = Command::new(&exe)
        .args(["--exact", "unmeasured_fails"])
        .env("CAIMAN_TEST_UNMEASURED_PROBE", "1")
        .env("LEAKS_REQUIRE_ALL", "1")
        .output()
        .expect("spawn probe with LEAKS_REQUIRE_ALL=1");
    assert!(!fail_out.status.success(), "unmeasured_fails probe must fail under LEAKS_REQUIRE_ALL=1");
    let combined = format!("{}{}", String::from_utf8_lossy(&fail_out.stdout), String::from_utf8_lossy(&fail_out.stderr));
    assert!(combined.contains("LEAKS_REQUIRE_ALL=1") && combined.contains("t.cm:1"), "unexpected probe failure output: {combined}");
}

/// B-799: a baseline row whose unit id is not in the run (the unit was deleted or renamed) is returned as gone, whether
/// the row's unit is absent or merely unmeasured (a timeout is in `seen`, so it is not gone).
#[test]
fn a_row_for_a_deleted_unit_fails() {
    let row = |unit: &str| Row { unit: unit.into(), engine: "c".into(), class: "real".into(), backlog: "B-700".into(), reason: "fixture".into() };
    let mut seen = BTreeMap::new();
    seen.insert("t.cm:1".to_string(), Some(true));
    seen.insert("t.cm:5".to_string(), None);
    let rows = vec![row("t.cm:1"), row("t.cm:5"), row("t.cm:77")];
    let (new_leaks, stale, gone) = compare(&rows, &seen);
    assert!(new_leaks.is_empty() && stale.is_empty());
    assert_eq!(gone, vec!["t.cm:77".to_string()], "only the row whose unit is absent is gone");
}

/// Lane 360 (B-1082): the by-design list names exactly two units, once each, each with a reason.
#[test]
fn the_by_design_list_holds_exactly_two_units() {
    assert_eq!(UNMEASURED_BY_DESIGN.len(), 2, "a third unit is not added by accident: change this count with the DECISIONS note");
    let ids: BTreeSet<&str> = UNMEASURED_BY_DESIGN.iter().map(|(u, _, _)| *u).collect();
    assert_eq!(ids.len(), 2, "the two ids differ");
    assert!(UNMEASURED_BY_DESIGN.iter().all(|(_, marker, reason)| !marker.is_empty() && !reason.trim().is_empty()));
}

/// Lane 360 (B-1082): each listed unit's source line (read from the tree) holds its marker, so a moved line fails loudly.
#[test]
fn each_by_design_unit_still_sits_on_its_line() {
    for (unit, marker, _) in UNMEASURED_BY_DESIGN {
        let (file, line) = unit.rsplit_once(':').expect("a unit id is file:line");
        let line: usize = line.parse().expect("a line number");
        let text = std::fs::read_to_string(proto().join(file)).unwrap_or_else(|e| panic!("{}: {}", file, e));
        let at = text.lines().nth(line - 1).unwrap_or_default();
        assert!(at.contains(marker), "{}: line {} is {:?}, expected it to contain {:?}; derive the id again from a run", unit, line, at, marker);
    }
}

/// Lane 360 (B-1082, D1 "leaves out"): `unmeasured` leaves the listed ids out and keeps every other, so
/// LEAKS_REQUIRE_ALL=1 passes with only the listed units unmeasured and still fails on any other.
#[test]
fn the_by_design_list_is_left_out_of_unmeasured() {
    let [(a, _, _), (b, _, _)] = UNMEASURED_BY_DESIGN;
    let mut seen = BTreeMap::new();
    seen.insert(a.to_string(), None);
    seen.insert(b.to_string(), None);
    seen.insert("t.cm:1".to_string(), None);
    seen.insert("t.cm:5".to_string(), Some(false));
    assert_eq!(unmeasured(&seen), vec!["t.cm:1".to_string()], "any other unmeasured unit is kept");
    let mut both = vec![a.to_string(), b.to_string()];
    both.sort();
    assert_eq!(unmeasured_by_design(&seen), both, "the listed units, in unit-id order");
    assert!(stale_by_design(&seen).is_empty());
    assert!(check_unmeasured(&unmeasured(&seen), true).is_err(), "LEAKS_REQUIRE_ALL=1 still fails on t.cm:1");
    seen.remove("t.cm:1");
    assert!(check_unmeasured(&unmeasured(&seen), true).is_ok(), "only the listed units: LEAKS_REQUIRE_ALL=1 passes");
}

/// Lane 360 (B-1082, D1 (b)): a listed unit that the run measured, or that is not in the run, is stale ("delete the entry"),
/// so the list only shrinks; a measured one is then counted by the normal rules again.
#[test]
fn a_by_design_unit_that_was_measured_or_is_gone_is_stale() {
    let [(a, _, _), (b, _, _)] = UNMEASURED_BY_DESIGN;
    let mut seen = BTreeMap::new();
    seen.insert(a.to_string(), None);
    seen.insert(b.to_string(), None);
    assert!(stale_by_design(&seen).is_empty(), "both unmeasured: nothing is stale");
    seen.insert(a.to_string(), Some(false));
    assert_eq!(stale_by_design(&seen), vec![a.to_string()], "a listed unit that finished: delete the entry");
    assert!(unmeasured_by_design(&seen) == vec![b.to_string()], "a measured unit is no longer reported as unmeasured by design");
    seen.insert(a.to_string(), Some(true));
    assert_eq!(stale_by_design(&seen), vec![a.to_string()], "a listed unit that finished and leaks is stale too");
    seen.remove(b);
    assert_eq!(stale_by_design(&seen), vec![a.to_string(), b.to_string()], "a listed unit that is not in the run: delete the entry");
}
