//! Allocation profile at run time (lane 020, docs/spec/ALLOC_REPORT_SPEC.md section 4).
//!
//! Each program is emitted with `--alloc-profile`, built with `gcc -O2 -Wall -Werror`, run with `CAIMAN_STATS=1` and
//! `CAIMAN_ALLOC_REPORT`, and the report is read back. Checked here: the counts of a program with known counts are
//! exact (C3 of the lane's checks); the report's totals equal the CAIMAN_STATS line and the site counts add up to them
//! (C2); a seeded leak is named by site in the leak list, in the growth view and by the loop check the gate runs (C3,
//! C4); a normal `--emit-c` has no trace of the profiler (C1; `tools/emit_identity.py` compares whole corpora).
//!
//! Generated files go to `scratch/alloc_runtime/` (git-ignored).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn proto() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn root() -> PathBuf {
    proto().join("..")
}

fn scratch() -> PathBuf {
    let d = root().join("scratch/alloc_runtime");
    fs::create_dir_all(&d).expect("create scratch/alloc_runtime");
    d
}

fn program(name: &str) -> PathBuf {
    proto().join("tests/alloc_programs").join(format!("{name}.cm"))
}

// ----- a small JSON reader (the report is ours; no crates) -----

#[derive(Debug, Clone)]
enum J {
    Num(f64),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
    Null,
}

impl J {
    fn get(&self, k: &str) -> &J {
        match self {
            J::Obj(v) => v.iter().find(|(n, _)| n == k).map(|(_, x)| x).unwrap_or(&J::Null),
            _ => &J::Null,
        }
    }
    fn n(&self) -> u64 {
        match self {
            J::Num(x) => *x as u64,
            other => panic!("not a number: {:?}", other),
        }
    }
    fn s(&self) -> &str {
        match self {
            J::Str(x) => x,
            other => panic!("not a string: {:?}", other),
        }
    }
    fn arr(&self) -> &[J] {
        match self {
            J::Arr(x) => x,
            other => panic!("not an array: {:?}", other),
        }
    }
    fn obj(&self) -> &[(String, J)] {
        match self {
            J::Obj(x) => x,
            other => panic!("not an object: {:?}", other),
        }
    }
}

struct P<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> P<'a> {
    fn ws(&mut self) {
        while self.i < self.b.len() && (self.b[self.i] as char).is_whitespace() {
            self.i += 1;
        }
    }
    fn val(&mut self) -> J {
        self.ws();
        match self.b[self.i] {
            b'{' => {
                self.i += 1;
                let mut v = Vec::new();
                loop {
                    self.ws();
                    if self.b[self.i] == b'}' {
                        self.i += 1;
                        return J::Obj(v);
                    }
                    if self.b[self.i] == b',' {
                        self.i += 1;
                        continue;
                    }
                    let k = match self.val() {
                        J::Str(s) => s,
                        o => panic!("object key {:?}", o),
                    };
                    self.ws();
                    assert_eq!(self.b[self.i], b':');
                    self.i += 1;
                    let x = self.val();
                    v.push((k, x));
                }
            }
            b'[' => {
                self.i += 1;
                let mut v = Vec::new();
                loop {
                    self.ws();
                    if self.b[self.i] == b']' {
                        self.i += 1;
                        return J::Arr(v);
                    }
                    if self.b[self.i] == b',' {
                        self.i += 1;
                        continue;
                    }
                    v.push(self.val());
                }
            }
            b'"' => {
                self.i += 1;
                let mut s = String::new();
                while self.b[self.i] != b'"' {
                    if self.b[self.i] == b'\\' {
                        self.i += 1;
                    }
                    s.push(self.b[self.i] as char);
                    self.i += 1;
                }
                self.i += 1;
                J::Str(s)
            }
            b'n' => {
                self.i += 4;
                J::Null
            }
            b't' => {
                self.i += 4;
                J::Num(1.0)
            }
            b'f' => {
                self.i += 5;
                J::Num(0.0)
            }
            _ => {
                let st = self.i;
                while self.i < self.b.len() && (self.b[self.i] == b'-' || self.b[self.i] == b'.' || self.b[self.i].is_ascii_digit() || self.b[self.i] == b'e') {
                    self.i += 1;
                }
                J::Num(std::str::from_utf8(&self.b[st..self.i]).unwrap().parse().expect("a number"))
            }
        }
    }
}

fn parse(text: &str) -> J {
    let mut p = P { b: text.as_bytes(), i: 0 };
    p.val()
}

// ----- building and running -----

struct Run {
    report: J,
    report_path: PathBuf,
    stats: Vec<(String, u64)>,
    stdout: String,
}

impl Run {
    fn stat(&self, k: &str) -> u64 {
        self.stats.iter().find(|(n, _)| n == k).unwrap_or_else(|| panic!("no stat {k}")).1
    }
    /// (kind, line, count, frees, live, bytes, zeroed, copied) of every site in the report.
    fn sites(&self) -> Vec<Site> {
        self.report
            .get("sites")
            .obj()
            .iter()
            .map(|(id, s)| Site {
                id: id.clone(),
                kind: s.get("kind").s().to_string(),
                line: s.get("line").n(),
                count: s.get("count").n(),
                frees: s.get("frees").n(),
                live: s.get("live").n(),
                bytes: s.get("bytes").n(),
                zeroed: s.get("zeroed_bytes").n(),
                copied: s.get("copied_bytes").n(),
            })
            .collect()
    }
}

#[derive(Debug)]
struct Site {
    id: String,
    kind: String,
    line: u64,
    count: u64,
    frees: u64,
    live: u64,
    bytes: u64,
    zeroed: u64,
    copied: u64,
}

/// Builds `src` (with its `let n = <count>;` line set when `count` is given) with the profile and runs it.
fn run(src: &Path, tag: &str, count: Option<u32>, env: &[(&str, &str)]) -> Run {
    let mut text = fs::read_to_string(src).expect("read the program");
    if let Some(n) = count {
        let at = text.find("\n    let n = ").expect("an indented `let n = ` line") + 5;
        let end = at + text[at..].find(';').expect("a semicolon");
        text.replace_range(at..end, &format!("let n = {n}"));
    }
    // The copy keeps the program's name: site ids contain the file, so two runs of one program (two loop counts) must
    // build from the same path. The tests share it, so the build and the run are serialized.
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = scratch();
    let stem = src.file_stem().unwrap().to_string_lossy().to_string();
    let cm = dir.join(format!("{stem}.cm"));
    fs::write(&cm, &text).expect("write the program");
    let c = dir.join(format!("{tag}.c"));
    let emit = Command::new(BIN).env("CAIMAN_TRACE", "on").args(["--emit-c", "--alloc-profile"]).arg(&cm).arg("-o").arg(&c).output().expect("run --emit-c");
    assert!(emit.status.success(), "--emit-c --alloc-profile failed for {}: {}", src.display(), String::from_utf8_lossy(&emit.stderr));
    let exe = dir.join(tag);
    let cc = Command::new("gcc").args(["-O2", "-Wall", "-Werror", "-o"]).arg(&exe).arg(&c).arg("-lm").output().expect("run gcc");
    assert!(cc.status.success(), "gcc failed for {}: {}", src.display(), String::from_utf8_lossy(&cc.stderr));
    let rp = dir.join(format!("{tag}.report.json"));
    let _ = fs::remove_file(&rp);
    let mut cmd = Command::new(&exe);
    cmd.env("CAIMAN_TRACE", "on");
    cmd.env("CAIMAN_STATS", "1").env("CAIMAN_ALLOC_REPORT", &rp).env("CAIMAN_TRACE", "off");
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("run the program");
    assert!(out.status.success(), "{} failed: {}", src.display(), String::from_utf8_lossy(&out.stderr));
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let line = stderr.lines().find(|l| l.starts_with("stats:")).expect("a stats line (CAIMAN_STATS=1)");
    let stats: Vec<(String, u64)> = line
        .trim_start_matches("stats: ")
        .split(' ')
        .filter_map(|kv| kv.split_once('=').map(|(k, v)| (k.to_string(), v.parse().unwrap())))
        .collect();
    let report = parse(&fs::read_to_string(&rp).expect("the program wrote its report"));
    Run { report, report_path: rp, stats, stdout: String::from_utf8_lossy(&out.stdout).to_string() }
}

fn tool(args: &[&str]) -> (i32, String) {
    let o = Command::new("python3").arg(root().join("tools/alloc_report.py")).args(args).output().expect("run alloc_report.py");
    (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).to_string())
}

/// C2 on one run: the report's totals are the CAIMAN_STATS line, the sites add up to them.
fn check_totals(r: &Run, what: &str) {
    let t = r.report.get("totals");
    for (rk, sk) in [
        ("allocs", "allocs"),
        ("frees", "frees"),
        ("live", "live"),
        ("bytes_new", "bytes_new"),
        ("peak_live_bytes", "peak_live_bytes"),
        ("bytes_copied", "bytes_copied"),
        ("bytes_zeroed", "bytes_zeroed"),
    ] {
        assert_eq!(t.get(rk).n(), r.stat(sk), "{what}: totals.{rk} differs from the CAIMAN_STATS line");
    }
    let sites = r.sites();
    assert_eq!(sites.iter().map(|s| s.count).sum::<u64>(), t.get("allocs").n(), "{what}: site counts do not add up to totals.allocs");
    assert_eq!(sites.iter().map(|s| s.frees).sum::<u64>(), t.get("frees").n(), "{what}: site frees do not add up");
    assert_eq!(sites.iter().map(|s| s.live).sum::<u64>(), t.get("live").n(), "{what}: site live blocks do not add up");
    assert_eq!(sites.iter().map(|s| s.zeroed).sum::<u64>(), t.get("bytes_zeroed").n(), "{what}: site zeroed bytes do not add up");
    for s in &sites {
        assert_eq!(s.count - s.frees, s.live, "{what}: site {} count - frees != live", s.id);
    }
    assert!(r.report.get("provenance").get("program").s().ends_with(".cm"), "{what}: the report names its program");
}

fn kind_total<F: Fn(&Site) -> u64>(r: &Run, kind: &str, f: F) -> u64 {
    r.sites().iter().filter(|s| s.kind == kind).map(f).sum()
}

// ----- tests -----

#[test]
fn a_program_with_known_counts_is_counted_exactly() {
    let r = run(&program("known"), "known", None, &[]);
    check_totals(&r, "known");
    // n = 100 iterations: bytes_new(64), bytes_with_cap(8) grown once, int_str (freed), a spawn of `leaf` and its join.
    assert_eq!(kind_total(&r, "bytes_new", |s| s.count), 100);
    assert_eq!(kind_total(&r, "bytes_new", |s| s.bytes), 6400);
    assert_eq!(kind_total(&r, "bytes_new", |s| s.zeroed), 6400);
    assert_eq!(kind_total(&r, "bytes_new", |s| s.frees), 100, "freed at the end of each iteration");
    assert_eq!(kind_total(&r, "bytes_with_cap", |s| s.count), 100);
    assert_eq!(kind_total(&r, "bytes_with_cap", |s| s.bytes), 800);
    assert_eq!(kind_total(&r, "bytes_with_cap", |s| s.zeroed), 0, "with_cap is not zeroed");
    assert_eq!(kind_total(&r, "bytes_grow", |s| s.count), 100, "three 4-byte pushes into cap 8 grow once");
    assert_eq!(kind_total(&r, "bytes_grow", |s| s.bytes), 1600, "the grown block is 16 bytes");
    assert_eq!(kind_total(&r, "int_str", |s| s.count), 100);
    assert_eq!(kind_total(&r, "int_str", |s| s.live), 0, "since lane 320 (D3, B-700) the text of a private Str binding is freed in C");
    assert_eq!(kind_total(&r, "int_str", |s| s.frees), 100, "each text is freed at the end of its iteration");
    // frames: 100 spawned `leaf` frames plus the root frame of main.
    assert_eq!(kind_total(&r, "frame", |s| s.count), 101);
    assert_eq!(kind_total(&r, "frame", |s| s.live), 0, "all frames are freed before exit");
    assert!(kind_total(&r, "task", |s| s.count) >= 200, "a task record and its frame list per spawn");
    // the sites carry the lines of the program: bytes_new is on line 10
    let bn = r.sites().into_iter().find(|s| s.kind == "bytes_new").unwrap();
    assert_eq!(bn.line, 10);
    // the buffers copied by pushes are counted at the pushing site: push_be copies no source bytes, and since lane 213
    // (B-038) the grow's copy of the 8 filled bytes is counted there (100 iterations, 800 bytes)
    assert_eq!(kind_total(&r, "bytes_grow", |s| s.copied), 800, "each grow copies the 8 filled bytes, counted at the pushing site");
    let _ = &r.stdout;
}

/// Lane 323 (B-250): sites that share a line, a kind and a callee are told apart by their order. Each site id gets its own
/// count: the static report gives the literal size of each `bytes_new`, and the run-time bytes of the site with that id are
/// its count times that size, so two sites whose slots were swapped would fail here.
#[test]
fn two_sites_on_one_line_each_get_their_own_count() {
    let r = run(&program("same_line"), "same_line", None, &[]);
    check_totals(&r, "same_line");
    let cm = scratch().join("same_line.cm");
    let o = Command::new(BIN).env("CAIMAN_TRACE", "on").args(["--emit-allocs", "--json"]).arg(&cm).output().expect("run --emit-allocs");
    assert!(o.status.success(), "--emit-allocs failed: {}", String::from_utf8_lossy(&o.stderr));
    let stat = parse(&String::from_utf8_lossy(&o.stdout));
    let runtime = r.sites();
    let mut seen = 0;
    for s in stat.get("sites").arr() {
        if s.get("kind").s() != "bytes_new" {
            continue;
        }
        let (size, id, ordinal, line) = (s.get("size").n(), s.get("id").s(), s.get("ordinal").n(), s.get("line").n());
        let want = if size == 3 { 3 } else { 7 };
        let site = runtime.iter().find(|x| x.id == id).unwrap_or_else(|| panic!("site {id} (line {line}, `pick`, ordinal {ordinal}) is not in the run-time report"));
        assert_eq!(site.count, want, "site {id} (line {line}, `pick`, ordinal {ordinal}, bytes_new({size})): its own run-time count");
        assert_eq!(site.bytes, want * size, "site {id} (line {line}, `pick`, ordinal {ordinal}, bytes_new({size})): its own run-time bytes");
        seen += 1;
    }
    assert_eq!(seen, 3, "three bytes_new sites on the line");
}

#[test]
fn totals_equal_the_stats_line_on_a_set_of_programs() {
    let progs = proto().join("tests/programs");
    let mut list: Vec<(String, PathBuf)> = vec![];
    for n in ["known", "clean", "leak_chan", "leak_cell", "leak_cell_parked"] {
        list.push((n.to_string(), program(n)));
    }
    for n in [
        "f25_one_path",
        "f25_reassign_after_move",
        "f25_outer_reassign",
        "cgen_s17_spawn_chain",
        "cgen_s14_chan_types",
        "cell_display",
        "cnv_2_ok_int_str_of_an_integer",
        "growbytes_ok_bytes_new_unchanged",
        "bytes_3_ok_copy_and_eq",
        "arena_budget_4_ok_nested_arenas",
        "arena_budget_7_ok_suspend_inside_the_block",
    ] {
        list.push((n.to_string(), progs.join(format!("{n}.cm"))));
    }
    list.push(("channel_pipeline".to_string(), root().join("examples/channel_pipeline.cm")));
    for (name, p) in list {
        let r = run(&p, &format!("tot_{name}"), None, &[]);
        check_totals(&r, &name);
    }
}

#[test]
fn a_seeded_leak_is_named_by_its_site() {
    // The live count is one block per iteration. The `channel` site also holds the two blocks of the channel table that
    // grew during the run (measured at 100, 200 and 400 iterations: n + 2), so its count is the iterations plus 2.
    // Lane 445 (B-831) frees the box with its arena, so leak_cell.cm no longer leaks (it is a clean program, see the next test); the
    // seeded box leak is leak_cell_parked.cm: n parked riverflows keep their arenas, and the `new_in` box in each.
    for (name, kind, line, live) in [("leak_chan", "chan", 8u64, 202u64), ("leak_cell_parked", "box", 11u64, 200u64)] {
        let r = run(&program(name), name, Some(200), &[("CAIMAN_ALLOC_SAMPLE_ALLOCS", "40")]);
        let leaks = r.report.get("leaks").arr().to_vec();
        let site = r.sites().into_iter().find(|s| s.kind == kind).unwrap_or_else(|| panic!("{name}: no {kind} site"));
        assert_eq!(site.line, line, "{name}: the leaking site is on the line of the allocation");
        let lk = leaks.iter().find(|l| l.get("site").s() == site.id).unwrap_or_else(|| panic!("{name}: the leak list does not name {}", site.id));
        assert_eq!(lk.get("live").n(), live, "{name}: one live block per iteration");
        // the tool names the file and line
        let (rc, out) = tool(&["leaks", r.report_path.to_str().unwrap()]);
        assert_eq!(rc, 0);
        assert!(out.contains(&format!("{name}.cm:{line}")) && out.contains(kind), "{name}: leaks view: {out}");
        // the growth view: the live bytes of this site only rise across the samples, and `growth` says so
        let (rc, out) = tool(&["growth", r.report_path.to_str().unwrap()]);
        assert_eq!(rc, 1, "{name}: growth must flag the leak: {out}");
        assert!(out.contains(&site.id) && out.contains(&format!("{name}.cm:{line}")), "{name}: growth view: {out}");
    }
}

#[test]
fn a_clean_loop_has_no_growing_site() {
    let r = run(&program("clean"), "clean", Some(400), &[("CAIMAN_ALLOC_SAMPLE_ALLOCS", "100")]);
    check_totals(&r, "clean");
    assert!(r.report.get("growth").get("at").arr().len() >= 4, "the allocation clock sampled the run");
    let (rc, out) = tool(&["growth", r.report_path.to_str().unwrap()]);
    assert_eq!(rc, 0, "a clean loop must not be flagged: {out}");
    // everything this loop makes is freed: only the runtime's own blocks are live at exit
    for s in r.sites() {
        if s.kind != "runtime" {
            assert_eq!(s.live, 0, "{}: live at exit", s.kind);
        }
    }
    // the arena buffer is linked to its arena
    let ab = r.sites().into_iter().find(|s| s.kind == "arena_bytes").expect("an arena_bytes site");
    let arena_id = r.report.get("sites").get(&ab.id).get("arena").s().to_string();
    let arena = r.sites().into_iter().find(|s| s.id == arena_id).expect("the arena site");
    assert_eq!(arena.kind, "arena");
    assert_eq!(r.report.get("arenas").get(&arena_id).get("count").n(), 400);
    assert_eq!(r.report.get("arenas").get(&arena_id).get("budget").n(), 400 * 1000);
    assert_eq!(r.report.get("arenas").get(&arena_id).get("peak_used").n(), 120, "16 + 100 rounded up to 8");
}

/// The gate rule (C4): the programs of the leak corpus run at two loop counts with the profile; no site's live blocks
/// may grow with the count. The seeded leaks must fail the same check.
#[test]
fn the_loop_check_passes_the_leak_corpus_and_fails_the_seeded_leaks() {
    let progs = proto().join("tests/programs");
    let clean: Vec<(String, PathBuf)> = vec![
        ("clean".into(), program("clean")),
        ("f25_one_path".into(), progs.join("f25_one_path.cm")),
        ("f25_reassign_after_move".into(), progs.join("f25_reassign_after_move.cm")),
        ("f25_outer_reassign".into(), progs.join("f25_outer_reassign.cm")),
    ];
    for (name, p) in clean {
        let a = run(&p, &format!("lc_{name}_100"), Some(100), &[]);
        let b = run(&p, &format!("lc_{name}_400"), Some(400), &[]);
        let (rc, out) = tool(&["loopcheck", a.report_path.to_str().unwrap(), b.report_path.to_str().unwrap()]);
        assert_eq!(rc, 0, "{name} must not grow with the loop count: {out}");
    }
    // The live blocks of the leaking site at the two loop counts: one per iteration (the `channel` site holds 2 more).
    // (leak_cell.cm is clean since lane 445, B-831: its boxes are freed with the arena; leak_cell_parked.cm is the seeded box leak.)
    for (name, line, grows) in [("leak_chan", 8, "102 -> 402"), ("leak_cell_parked", 11, "100 -> 400")] {
        let a = run(&program(name), &format!("lc_{name}_100"), Some(100), &[]);
        let b = run(&program(name), &format!("lc_{name}_400"), Some(400), &[]);
        let (rc, out) = tool(&["loopcheck", a.report_path.to_str().unwrap(), b.report_path.to_str().unwrap()]);
        assert_eq!(rc, 1, "{name} must be flagged: {out}");
        assert!(out.lines().any(|l| l.contains(&format!("{name}.cm:{line}")) && l.contains(grows)), "{name}: {out}");
    }
}

/// Lane 445 (B-831): the box of a `Cell` field (made by `new_in`, line 12) and the box a `set` makes (line 13) are linked into the
/// arena's block list, so an arena per iteration frees them with the struct: both `box` sites count one block per iteration and
/// end with 0 live, and the loop check passes. This was lane 020's seeded leak (live 200 at line 13) before lane 445.
#[test]
fn a_cell_box_is_freed_with_its_arena() {
    let r = run(&program("leak_cell"), "cellbox", Some(200), &[]);
    check_totals(&r, "leak_cell");
    let boxes: Vec<Site> = r.sites().into_iter().filter(|s| s.kind == "box").collect();
    assert_eq!(boxes.iter().map(|s| s.line).collect::<Vec<_>>(), vec![12, 13], "the new_in box and the set box, one site each");
    for s in &boxes {
        assert_eq!((s.count, s.live), (200, 0), "line {}: one box per iteration, all freed with the arena", s.line);
    }
    let a = run(&program("leak_cell"), "lc_cellbox_100", Some(100), &[]);
    let b = run(&program("leak_cell"), "lc_cellbox_400", Some(400), &[]);
    let (rc, out) = tool(&["loopcheck", a.report_path.to_str().unwrap(), b.report_path.to_str().unwrap()]);
    assert_eq!(rc, 0, "leak_cell must not grow with the loop count: {out}");
}

#[test]
fn the_report_is_valid_json_with_the_documented_keys_and_the_tool_reads_it() {
    let r = run(&program("known"), "known_keys", None, &[]);
    for k in ["schema", "provenance", "size_classes", "totals", "sites", "arenas", "leaks", "growth", "riverflows"] {
        assert!(!matches!(r.report.get(k), J::Null), "missing key {k}");
    }
    assert_eq!(r.report.get("schema").s(), "caiman-alloc-report/1");
    assert_eq!(r.report.get("size_classes").arr().len(), 8);
    for s in r.sites() {
        assert_eq!(r.report.get("sites").get(&s.id).get("size_hist").arr().len(), 9);
        assert_eq!(s.id.len(), 16);
    }
    // the riverflows: 101 tasks (main and 100 spawned)
    assert_eq!(r.report.get("riverflows").get("count").n(), 101);
    assert!(r.report.get("riverflows").get("peak_live_bytes_max").n() > 0);
    // python's json module reads it, and the tool's summary and top work on it
    let py = Command::new("python3").args(["-c", "import json,sys; json.load(open(sys.argv[1]))"]).arg(&r.report_path).status().unwrap();
    assert!(py.success());
    let (rc, out) = tool(&["summary", r.report_path.to_str().unwrap()]);
    assert_eq!(rc, 0, "{out}");
    assert!(out.contains("bytes_new") && out.contains("frame"), "{out}");
    let (rc, out) = tool(&["top", r.report_path.to_str().unwrap(), "-n", "3"]);
    assert_eq!(rc, 0, "{out}");
}

#[test]
fn the_static_ids_are_the_run_time_ids() {
    // Every site the run reports with a count is a site `--emit-allocs` lists with the same id, kind and line.
    let p = program("known");
    let r = run(&p, "known_ids", None, &[]);
    let copy = scratch().join("known.cm"); // the file the run was built from
    let o = Command::new(BIN).env("CAIMAN_TRACE", "on").args(["--emit-allocs", "--json"]).arg(&copy).output().unwrap();
    assert!(o.status.success());
    let st = parse(&String::from_utf8_lossy(&o.stdout));
    for s in r.sites() {
        if s.kind == "runtime" {
            continue;
        }
        let m = st.get("sites").arr().iter().find(|x| x.get("id").s() == s.id).unwrap_or_else(|| panic!("run-time site {} ({}) is not in the static list", s.id, s.kind));
        assert_eq!(m.get("kind").s(), s.kind);
        assert_eq!(m.get("line").n(), s.line);
    }
}

#[test]
fn without_the_flag_the_emitted_c_has_no_trace_of_the_profiler() {
    let p = program("known");
    let off = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&p).env_remove("CAIMAN_ALLOC").output().unwrap();
    assert!(off.status.success());
    let t = String::from_utf8_lossy(&off.stdout);
    for needle in ["RT_AT", "RT_ALLOC_PROFILE", "rt_prof", "alloc_report", "rt_site_tab", "CAIMAN_ALLOC"] {
        assert!(!t.contains(needle), "the default emit-c contains `{needle}`");
    }
    let on = Command::new(BIN).env("CAIMAN_TRACE", "on").args(["--emit-c", "--alloc-profile"]).arg(&p).output().unwrap();
    let on2 = Command::new(BIN).env("CAIMAN_TRACE", "on").arg("--emit-c").arg(&p).env("CAIMAN_ALLOC", "1").output().unwrap();
    assert!(on.status.success() && on2.status.success());
    assert!(String::from_utf8_lossy(&on.stdout).contains("RT_ALLOC_PROFILE"));
    assert_eq!(on.stdout, on2.stdout, "CAIMAN_ALLOC=1 is the same as --alloc-profile");
    let again = Command::new(BIN).env("CAIMAN_TRACE", "on").args(["--emit-c", "--alloc-profile"]).arg(&p).output().unwrap();
    assert_eq!(on.stdout, again.stdout, "the profile build is deterministic");
}

/// Core map integration (lane 020, step 7): `alloc=` claims are checked against the call graph and against the run.
#[test]
fn the_core_map_alloc_claims_are_checked_against_the_run() {
    let p = program("known");
    let r = run(&p, "known_core", None, &[]);
    let copy = scratch().join("known.cm");
    let o = Command::new(BIN).env("CAIMAN_TRACE", "on").args(["--emit-allocs", "--json"]).arg(&copy).output().unwrap();
    assert!(o.status.success());
    let sj = scratch().join("known_core.sites.json");
    fs::write(&sj, &o.stdout).unwrap();
    let pieces = scratch().join("known_core_pieces.cm");
    let check = |text: &str| -> (i32, String) {
        fs::write(&pieces, text).unwrap();
        let o = Command::new("python3")
            .arg(root().join("tools/alloc_report.py"))
            .args(["core-map", pieces.to_str().unwrap(), "--static", sj.to_str().unwrap(), "--report", r.report_path.to_str().unwrap()])
            .output()
            .unwrap();
        (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).to_string())
    };
    // `leaf` allocates nothing of its own: the claim holds statically and in the run.
    let (rc, out) = check("// core: id=t.leaf alloc=no\nfn leaf(k: Int): Int {}\n");
    assert_eq!(rc, 0, "{out}");
    assert!(out.contains("run: 0 allocation(s)"), "{out}");
    // `main` allocates: alloc=yes is clean and shows what the run saw; alloc=no fails.
    let (rc, out) = check("// core: id=t.main alloc=yes\nfn main() {}\n");
    assert_eq!(rc, 0, "{out}");
    assert!(out.contains("run: ") && !out.contains("run: 0 allocation(s)"), "{out}");
    let (rc, out) = check("// core: id=t.main alloc=no\nfn main() {}\n");
    assert_eq!(rc, 1, "{out}");
    assert!(out.contains("FAIL t.main"), "{out}");
}
