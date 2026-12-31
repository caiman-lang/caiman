//! Lane 344 (B-986): std/time.cm and std/timedata.cm against an independent oracle, Python's datetime and zoneinfo (and `zdump` for the
//! transition seconds). Each check builds a program from `prototype/tests/time_344/`, runs it in the interpreter and in the C backend
//! (gcc -O0 with ASan and UBSan), and compares the printed lines with what `oracle.py` prints. Generated files go to
//! `scratch/time_344/` (git-ignored).
//!
//!  * C1 `c1_civil_against_python`: 5,000 instants (an LCG seeded 344, half uniform over 0001 to 9999, half dense over 1969 to 2100,
//!    plus the fixed edges) at the offsets 0, 3600 and -16200: year, month, day, hour, minute, second, millisecond, weekday and day of
//!    year; the inverse; the weekday and the days between; 1,000 add-months and 1,000 add-years rows; 24 invalid inputs; agreement with
//!    std/text.cm on 2,000 instants.
//!  * C2 `c2_iso_against_python`: 500 instants with offsets from -12:00 to +14:00 written by `time_w_iso` equal to `isoformat`, read
//!    back to the same instant and offset, and the refusals.
//!  * C3 `c3_zones_against_zoneinfo_and_zdump`, `c3_generator_reproduces_timedata`, `c3_the_library_never_reads_the_host`.
//!  * C4 `c4_clock_*`: `time_now_ms` without `with Clock` is E0301, and a seeded run is repeatable.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn dir() -> PathBuf {
    root().join("prototype/tests/time_344")
}

fn scratch() -> PathBuf {
    let d = root().join("scratch/time_344");
    fs::create_dir_all(&d).expect("scratch/time_344");
    d
}

fn python(args: &[&str]) -> String {
    let o = Command::new("python3").arg(dir().join(args[0])).args(&args[1..]).output().expect("python3 is needed as the oracle");
    assert!(o.status.success(), "oracle {:?} failed: {}", args, String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).to_string()
}

/// The program's stdout in the interpreter.
fn run_interp(src: &Path) -> String {
    let mut cmd = Command::new(BIN);
    cmd.arg(src);
    let o = common::output_within(&mut cmd, common::scaled(900), "interpreter").unwrap_or_else(|m| panic!("{m}"));
    assert!(o.status.success(), "interpreter failed on {}: {}{}", src.display(), String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).to_string()
}

/// The program's stdout built with `--emit-c` and gcc -O0 -fsanitize=undefined,address; a sanitizer report or a leak fails.
fn run_c(src: &Path) -> String {
    let name = src.file_stem().unwrap().to_string_lossy().to_string();
    let c = scratch().join(format!("{name}.c"));
    let exe = scratch().join(format!("{name}.bin"));
    let emit = Command::new(BIN).arg("--emit-c").arg(src).arg("-o").arg(&c).output().expect("emit-c");
    assert!(emit.status.success(), "emit-c failed: {}{}", String::from_utf8_lossy(&emit.stdout), String::from_utf8_lossy(&emit.stderr));
    let cc = Command::new("gcc")
        .args(["-O0", "-fsanitize=undefined,address", "-Wall", "-Werror", "-o"])
        .arg(&exe)
        .arg(&c)
        .arg("-lm")
        .output()
        .expect("gcc");
    assert!(cc.status.success(), "gcc failed: {}", String::from_utf8_lossy(&cc.stderr));
    let mut cmd = Command::new(&exe);
    cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    let o = common::output_within(&mut cmd, common::scaled(900), "C binary").unwrap_or_else(|m| panic!("{m}"));
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    assert!(!err.contains("AddressSanitizer") && !err.contains("runtime error:") && !err.contains("LeakSanitizer"), "sanitizer report: {err}");
    assert!(o.status.success(), "C binary failed: {err}");
    let _ = fs::remove_file(&c);
    let _ = fs::remove_file(&exe);
    String::from_utf8_lossy(&o.stdout).to_string()
}

/// Compares two line lists; returns the number of differing lines and panics with the first few when there are any.
fn compare(what: &str, got: &str, want: &str) -> usize {
    let g: Vec<&str> = got.lines().collect();
    let w: Vec<&str> = want.lines().collect();
    let mut bad = 0;
    let mut shown = Vec::new();
    for i in 0..g.len().max(w.len()) {
        let (a, b) = (g.get(i).copied().unwrap_or("<missing>"), w.get(i).copied().unwrap_or("<missing>"));
        if a != b {
            bad += 1;
            if shown.len() < 5 {
                shown.push(format!("line {}: program `{}` oracle `{}`", i + 1, a, b));
            }
        }
    }
    println!("{what}: {} lines compared, {} mismatches", g.len().max(w.len()), bad);
    assert_eq!(bad, 0, "{what}: {} mismatches, first: {:#?}", bad, shown);
    bad
}

fn both_engines(prog: &Path, want: &str, what: &str) {
    let i = run_interp(prog);
    compare(&format!("{what} (interpreter vs Python)"), &i, want);
    let c = run_c(prog);
    compare(&format!("{what} (C backend vs Python)"), &c, want);
}

/// DECISIONS 117.54 (train T33): `civil_prog.cm` runs 300 instants and 50 add-months and add-years rows with no argument, so that the
/// mir_diff walk stays short; the check runs the full counts, 5,000 and 1,000, from a copy in `scratch/time_344/` (git-ignored, inside the
/// repository so that `import std.*` resolves) in which the two numbers are replaced.
fn civil_full_counts() -> PathBuf {
    let text = fs::read_to_string(dir().join("civil_prog.cm")).expect("civil_prog.cm");
    assert!(text.contains("let total = 300;") && text.contains("let rows = 50;"), "the small defaults of civil_prog.cm changed");
    let full = text.replace("let total = 300;", "let total = 5000;").replace("let rows = 50;", "let rows = 1000;");
    let path = scratch().join("civil_prog.cm");
    fs::write(&path, full).expect("write the full-count copy");
    path
}

#[test]
fn c1_civil_against_python() {
    let want = python(&["oracle.py", "civil"]);
    println!("oracle lines: {} (5,000 instants x 3 offsets, 5,000 day rows, 1,000 add-months, 1,000 add-years, 1 summary)", want.lines().count());
    assert!(want.lines().last().unwrap().starts_with("INV 24 INVERSE_BAD 0 TEXT 2000 TEXT_BAD 0"));
    both_engines(&civil_full_counts(), &want, "C1 civil");
}

#[test]
fn c2_iso_against_python() {
    let want = python(&["oracle.py", "iso"]);
    let writes = want.lines().filter(|l| l.starts_with("I ") && !l.ends_with(" false")).count();
    let refused = want.lines().filter(|l| l.starts_with("I ") && l.ends_with(" false")).count();
    println!("oracle: {writes} texts written, {refused} refusals; the last line says ROUNDTRIP_BAD 0");
    assert!(writes >= 500 && refused >= 7);
    both_engines(&dir().join("iso_prog.cm"), &want, "C2 iso");
}

#[test]
fn c3_zones_against_zoneinfo_and_zdump() {
    let summary = python(&["oracle.py", "zone-summary"]);
    println!("{summary}");
    let data = python(&["oracle.py", "zone-data"]);
    let template = fs::read_to_string(dir().join("zone_prog.cm")).unwrap();
    assert!(template.contains("// @@GENERATED@@"));
    let prog = scratch().join("zone_run.cm");
    fs::write(&prog, template.replace("// @@GENERATED@@", &data)).unwrap();
    let want = python(&["oracle.py", "zone-expect"]);
    if summary.contains("SKIP") {
        println!("SKIP: zdump is absent on this host; the zdump transition rows and the local-time rows were not generated");
    }
    let offsets = want.lines().filter(|l| l.starts_with("O ")).count();
    let locals = want.lines().filter(|l| l.starts_with("L ")).count();
    println!("C3: {offsets} offset queries and {locals} local-to-UTC queries over 9 zones");
    assert!(offsets >= 9 * 2000);
    both_engines(&prog, &want, "C3 zones");
}

#[test]
fn c3_generator_reproduces_timedata() {
    let file = fs::read_to_string(root().join("std/timedata.cm")).expect("std/timedata.cm");
    let header = file.lines().nth(1).unwrap_or("");
    assert!(header.contains("tzdata 2026f-rearguard"), "the header of std/timedata.cm must name tzdata 2026f-rearguard: {header}");
    let date = header.split(", ").find(|p| p.len() == 10 && p.as_bytes()[4] == b'-' && p.as_bytes()[7] == b'-').map(str::to_string);
    let date = date.unwrap_or_else(|| panic!("the header of std/timedata.cm must carry the generation date: {header}"));
    let ver = Command::new("python3").arg(dir().join("gen_zones.py")).arg("--print-version").output().expect("python3");
    let host_version = String::from_utf8_lossy(&ver.stdout).trim().to_string();
    let zdump = Command::new("zdump").arg("-V").output();
    if zdump.is_err() || !ver.status.success() {
        println!("SKIP: zdump or the tzdata version file is absent on this host; std/timedata.cm was not regenerated");
        return;
    }
    if host_version != "2026f-rearguard" {
        println!("SKIP: this host has tzdata {host_version}, std/timedata.cm was generated from 2026f-rearguard; not regenerated");
        return;
    }
    let out = scratch().join("timedata_regenerated.cm");
    let g = Command::new("python3").arg(dir().join("gen_zones.py")).arg(&out).args(["--date", &date]).output().expect("python3");
    assert!(g.status.success(), "generator failed: {}", String::from_utf8_lossy(&g.stderr));
    let now = fs::read(&out).unwrap();
    assert!(now == file.as_bytes(), "the generator output differs from std/timedata.cm (tzdata {host_version}, date {date})");
    println!("C3 generator: tzdata {host_version}, {} bytes, identical to std/timedata.cm", now.len());
}

/// B-1199: verifies DST transitions (before/at/after spring-forward and fall-back) and local-to-UTC gap/overlap resolution
/// in years 2040 and 2050 across all 9 shipped zones against Python's `zoneinfo` on both interpreter and C backend.
#[test]
fn c3_post_2037_dst_transitions_in_2040_and_2050_match_python() {
    let py = r#"
import datetime as dt
from zoneinfo import ZoneInfo

zones = ["UTC", "America/Caracas", "America/Bogota", "America/Mexico_City", "America/New_York",
         "America/Sao_Paulo", "Europe/London", "Europe/Madrid", "Asia/Tokyo"]
cm_lines = [
    "import std.data;",
    "import std.time;",
    "fn chk_off(name: Str, sec: Int, want: Int) {",
    "    match time_zone_by_name(name) {",
    "        Some(z) => {",
    "            let got = time_zone_offset(z, sec * 1000);",
    "            print(\"O\", name, sec, got);",
    "            if got != want { exit(1); }",
    "        },",
    "        None => { exit(1); },",
    "    }",
    "}",
    "fn chk_l2u(name: Str, local_sec: Int, later: Bool, want: Int, has_want: Bool) {",
    "    match time_zone_by_name(name) {",
    "        Some(z) => match time_local_to_utc(z, local_sec * 1000, later) {",
    "            Some(u) => { print(\"L\", name, local_sec, later, u / 1000); if !has_want || u / 1000 != want { exit(1); } },",
    "            None => { print(\"L\", name, local_sec, later, \"none\"); if has_want { exit(1); } },",
    "        },",
    "        None => { exit(1); },",
    "    }",
    "}",
    "pub fn main() {",
]
want_lines = []
for z in zones:
    zi = ZoneInfo(z)
    for y in (2040, 2050):
        # Probe Jan 1, Jul 1, and every hour around Mar/Oct/Nov transitions:
        for m, d in ((1, 1), (7, 1)):
            sec = int(dt.datetime(y, m, d, 12, 0, tzinfo=dt.timezone.utc).timestamp())
            off = int(dt.datetime.fromtimestamp(sec, zi).utcoffset().total_seconds())
            cm_lines.append(f'    chk_off("{z}", {sec}, {off});')
            want_lines.append(f"O {z} {sec} {off}")
        # Find DST transitions in year y by scanning day-by-day then hour/second:
        prev_off = int(dt.datetime(y, 1, 1, 0, 0, tzinfo=dt.timezone.utc).astimezone(zi).utcoffset().total_seconds())
        cur = dt.datetime(y, 1, 2, 0, 0, tzinfo=dt.timezone.utc)
        end = dt.datetime(y + 1, 1, 1, 0, 0, tzinfo=dt.timezone.utc)
        while cur < end:
            off = int(cur.astimezone(zi).utcoffset().total_seconds())
            if off != prev_off:
                # Binary search exact transition second in [cur - 1 day, cur]
                lo = int((cur - dt.timedelta(days=1)).timestamp())
                hi = int(cur.timestamp())
                while lo + 1 < hi:
                    mid = (lo + hi) // 2
                    if int(dt.datetime.fromtimestamp(mid, zi).utcoffset().total_seconds()) == prev_off:
                        lo = mid
                    else:
                        hi = mid
                for s in (lo, hi, hi + 1):
                    so = int(dt.datetime.fromtimestamp(s, zi).utcoffset().total_seconds())
                    cm_lines.append(f'    chk_off("{z}", {s}, {so});')
                    want_lines.append(f"O {z} {s} {so}")
                # Check midpoint of gap or overlap:
                lmid = (hi + prev_off + hi + off) // 2
                for later in (False, True):
                    matches = []
                    for cand_off in (prev_off, off):
                        u = lmid - cand_off
                        if int(dt.datetime.fromtimestamp(u, zi).utcoffset().total_seconds()) == cand_off:
                            matches.append(u)
                    matches = sorted(set(matches))
                    if matches:
                        w = matches[-1] if later else matches[0]
                        cm_lines.append(f'    chk_l2u("{z}", {lmid}, {"true" if later else "false"}, {w}, true);')
                        want_lines.append(f"L {z} {lmid} {'true' if later else 'false'} {w}")
                    else:
                        cm_lines.append(f'    chk_l2u("{z}", {lmid}, {"true" if later else "false"}, 0, false);')
                        want_lines.append(f"L {z} {lmid} {'true' if later else 'false'} none")
                prev_off = off
            cur += dt.timedelta(days=1)
cm_lines.append("}")
print("\n".join(cm_lines))
print("===WANT===")
print("\n".join(want_lines))
"#;
    let o = Command::new("python3").args(["-I", "-c", py]).output().expect("python3");
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let out = String::from_utf8_lossy(&o.stdout);
    let (src, want) = out.split_once("===WANT===\n").expect("split");
    let prog = write("post_2037_dst.cm", src);
    both_engines(&prog, want, "B-1199 post-2037 DST transitions (2040, 2050)");
}

#[test]
fn c3_the_library_never_reads_the_host() {
    for f in ["std/time.cm", "std/timedata.cm"] {
        let text = fs::read_to_string(root().join(f)).unwrap();
        for (n, line) in text.lines().enumerate() {
            assert!(!line.contains("file_") && !line.contains("io_file"), "{f}:{}: `{}` mentions a file builtin", n + 1, line.chars().take(80).collect::<String>());
        }
    }
    println!("C3: no `file_` or `io_file` in std/time.cm and std/timedata.cm");
}

fn write(name: &str, src: &str) -> PathBuf {
    let p = scratch().join(name);
    fs::write(&p, src).unwrap();
    p
}

#[test]
fn c4_clock_without_the_effect_is_e0301() {
    let p = write("clock_fail.cm", "import std.time;\npub fn main() {\n    print(time_now_ms());\n}\n");
    let i = Command::new(BIN).arg(&p).output().unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&i.stdout), String::from_utf8_lossy(&i.stderr));
    assert!(!i.status.success() && text.contains("E0301"), "interpreter: {text}");
    let c = Command::new(BIN).arg("--run-c").arg(&p).output().unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&c.stdout), String::from_utf8_lossy(&c.stderr));
    assert!(!c.status.success() && text.contains("E0301"), "C backend: {text}");
    println!("C4: time_now_ms without `with Clock` is E0301 in the interpreter and in the C backend");
}

#[test]
fn c4_clock_seeded_runs_repeat() {
    let p = write(
        "clock_seed.cm",
        "import std.time;\npub fn main() with Clock {\n    let a = time_now_ms();\n    let b = time_now_ms();\n    print(a > 1600000000000, a);\n    print(b >= a);\n}\n",
    );
    let run = |seed: &str| {
        let o = Command::new(BIN).args(["--seed", seed]).arg(&p).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).to_string()
    };
    let (a, b) = (run("7"), run("7"));
    println!("C4 seed 7, run 1:\n{a}run 2:\n{b}");
    assert_eq!(a, b, "two runs with --seed 7 must print the same");
    assert!(a.contains("true"), "the virtual clock is in the epoch-millisecond range: {a}");
}
