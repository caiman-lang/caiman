//! Lane 389: the pattern advisor spike (`caiman-proto --advise`), docs/design/PATTERN_ADVISOR_SPIKE.md.
//!
//! Three groups of tests, picked by name: `seeds` runs the advisor live on the ten seeded ports and checks the labels;
//! `optin` checks that the mode is opt-in and that its directive, scope and counters work; `score` is the scorer: it reads
//! only the committed files of prototype/tests/advise_389/ (labels.tsv, raw_seeds.txt, raw_slice.txt, raw_corpus.txt,
//! corpus_files.txt, control_files.txt, review_50.tsv), recomputes every number from them and prints one verdict line per
//! detector. A verdict of FAIL or NOT MEASURED does not fail the test: the test fails only when the committed files disagree
//! with each other.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const RULES: [&str; 4] = ["manual_try", "state_never_built", "state_wildcard", "type_code"];

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").canonicalize().unwrap()
}

fn data(name: &str) -> PathBuf {
    root().join("prototype/tests/advise_389").join(name)
}

fn read(name: &str) -> String {
    std::fs::read_to_string(data(name)).unwrap_or_else(|e| panic!("cannot read {}: {}", name, e))
}

/// Runs the binary from the repository root, so the shown paths are the same on every checkout.
fn run(args: &[&str]) -> Output {
    Command::new(BIN).args(args).current_dir(root()).env_remove("CAIMAN_TRACE").output().expect("run caiman-proto")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).to_string()
}

#[derive(Debug, Clone)]
struct Hint {
    path: String,
    line: usize,
    rule: String,
    name: String,
}

#[derive(Debug, Default, Clone)]
struct Summary {
    files: usize,
    lines: usize,
    hints: usize,
    per_rule: BTreeMap<String, usize>,
    allowed: usize,
    silent: usize,
    skipped: usize,
}

/// `<path>:<line>: hint[<rule>] in <fn|enum|struct> <name>: <what> (fix: <text>)`.
fn parse_hints(out: &str) -> Vec<Hint> {
    let mut v = Vec::new();
    for l in out.lines() {
        let Some(at) = l.find(": hint[") else { continue };
        let (head, rest) = (&l[..at], &l[at + 7..]);
        let (path, line) = head.rsplit_once(':').expect("path:line");
        let (rule, rest) = rest.split_once("] in ").expect("] in");
        let (_kind, rest) = rest.split_once(' ').expect("kind name");
        let name = rest.split_once(": ").map(|x| x.0).unwrap_or(rest);
        v.push(Hint { path: path.to_string(), line: line.parse().expect("line"), rule: rule.to_string(), name: name.to_string() });
    }
    v
}

/// `advise: <files> files, <lines> lines, <hints> hints (<rule> n, ...), <allowed> allowed, <silent> silent, <skipped> skipped`.
fn parse_summary(out: &str) -> Summary {
    let l = out.lines().rev().find(|l| l.starts_with("advise: ") && l.contains(" files, ")).unwrap_or_else(|| panic!("no summary line in:\n{}", out));
    let num = |w: &str, s: &str| -> usize { s.trim().strip_suffix(w).unwrap_or_else(|| panic!("{:?} lacks {:?}", s, w)).trim().parse().unwrap() };
    let body = l.strip_prefix("advise: ").unwrap();
    let (a, rest) = body.split_once(" (").expect("rule list");
    let (rules, tail) = rest.split_once("), ").expect("rule list end");
    let mut it = a.split(", ");
    let mut s = Summary { files: num("files", it.next().unwrap()), lines: num("lines", it.next().unwrap()), hints: num("hints", it.next().unwrap()), ..Default::default() };
    for r in rules.split(", ") {
        let (n, c) = r.rsplit_once(' ').expect("rule count");
        s.per_rule.insert(n.to_string(), c.parse().unwrap());
    }
    let mut t = tail.split(", ");
    s.allowed = num("allowed", t.next().unwrap());
    s.silent = num("silent", t.next().unwrap());
    s.skipped = num("skipped", t.next().unwrap());
    s
}

#[derive(Debug, Clone)]
struct Label {
    file: String,
    function: String,
    rule: String,
    expect_hit: bool,
}

fn labels() -> Vec<Label> {
    let t = read("labels.tsv");
    let mut it = t.lines();
    assert_eq!(it.next().unwrap(), "file\tfunction\trule\texpect\tkind");
    it.map(|l| {
        let c: Vec<&str> = l.split('\t').collect();
        assert_eq!(c.len(), 5, "{}", l);
        assert!(c[3] == "hit" || c[3] == "silent", "{}", l);
        assert!(["positive", "twin", "mutant_pos", "mutant_neg"].contains(&c[4]), "{}", l);
        assert_eq!(c[3] == "hit", c[4] == "positive" || c[4] == "mutant_pos", "expect follows kind: {}", l);
        Label { file: c[0].to_string(), function: c[1].to_string(), rule: c[2].to_string(), expect_hit: c[3] == "hit" }
    })
    .collect()
}

fn base(path: &str) -> &str {
    path.rsplit('/').next().unwrap()
}

/// The mechanics of one rule on the seeded ports: (positives found, positives, hints on twins and negative mutants, stray hints).
fn mechanics(hints: &[Hint], labels: &[Label], rule: &str) -> (usize, usize, usize, usize) {
    let mine: Vec<&Label> = labels.iter().filter(|l| l.rule == rule).collect();
    let hit_of = |l: &Label| hints.iter().any(|h| base(&h.path) == l.file && h.name == l.function && h.rule == rule);
    let any_of = |l: &Label| hints.iter().any(|h| base(&h.path) == l.file && h.name == l.function);
    let positives = mine.iter().filter(|l| l.expect_hit).count();
    let found = mine.iter().filter(|l| l.expect_hit && hit_of(l)).count();
    let false_hints = mine.iter().filter(|l| !l.expect_hit && any_of(l)).count();
    // A hint of this rule on a function or type that no label names.
    let stray = hints.iter().filter(|h| h.rule == rule && !labels.iter().any(|l| l.file == base(&h.path) && l.function == h.name)).count();
    (found, positives, false_hints, stray)
}

fn seed_files() -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(data("")).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n.starts_with("seed_") && n.ends_with(".cm")).collect();
    v.sort();
    v.iter().map(|n| format!("prototype/tests/advise_389/{}", n)).collect()
}

#[test]
fn seeds_recall_and_silence_per_rule() {
    let files = seed_files();
    assert_eq!(files.len(), 10, "ten seed files");
    let mut args = vec!["--advise", "--all"];
    args.extend(files.iter().map(|s| s.as_str()));
    let o = run(&args);
    assert!(o.status.success(), "exit {:?}: {}", o.status.code(), text(&o.stderr));
    let out = text(&o.stdout);
    let (hints, labels) = (parse_hints(&out), labels());
    let mut bad = Vec::new();
    for rule in RULES {
        let (found, positives, false_hints, stray) = mechanics(&hints, &labels, rule);
        println!("{}: recall {}/{} ({:.2}), hints on twins and negative mutants {}, stray hints {}", rule, found, positives, found as f64 / positives as f64, false_hints, stray);
        if (found as f64) < 0.9 * positives as f64 || false_hints > 0 || stray > 0 {
            bad.push(rule);
        }
    }
    assert!(bad.is_empty(), "rules below the mechanics bar: {:?}\n{}", bad, out);
}

fn scratch(sub: &str) -> PathBuf {
    let d = root().join("scratch/advise_389").join(sub);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn write(dir: &PathBuf, name: &str, src: &str) -> String {
    std::fs::write(dir.join(name), src).unwrap();
    format!("scratch/advise_389/{}/{}", dir.file_name().unwrap().to_string_lossy(), name)
}

#[test]
fn optin_default_modes_never_print_a_hint() {
    for f in seed_files() {
        for mode in [vec![], vec!["--emit-c"], vec!["--lint-report"], vec!["test"]] {
            let mut args: Vec<&str> = mode.clone();
            args.push(&f);
            let o = run(&args);
            let all = format!("{}{}", text(&o.stdout), text(&o.stderr));
            assert!(!all.contains("hint["), "{:?} {}: prints a hint:\n{}", mode, f, all);
        }
    }
}

#[test]
fn optin_usage_is_exit_two_and_a_usage_line() {
    for args in [vec!["--advise"], vec!["--advise", "--all"]] {
        let o = run(&args);
        assert_eq!(o.status.code(), Some(2), "{:?}", args);
        assert!(text(&o.stderr).starts_with("usage: "), "{:?}: {}", args, text(&o.stderr));
        assert!(!text(&o.stderr).contains("error: "), "one usage line, no error line");
    }
}

#[test]
fn optin_prints_hint_lines_and_one_summary_and_exits_zero() {
    let o = run(&["--advise", "--all", "prototype/tests/advise_389/seed_01_io_write_all.cm"]);
    assert_eq!(o.status.code(), Some(0));
    let out = text(&o.stdout);
    let hints = parse_hints(&out);
    assert_eq!(hints.iter().filter(|h| h.rule == "manual_try").count(), 3, "{}", out);
    assert!(out.contains("hint[manual_try] in fn write_all_pos: "), "{}", out);
    assert!(out.contains("(fix: "), "every hint names its fix:\n{}", out);
    let s = parse_summary(&out);
    assert_eq!((s.files, s.hints, s.allowed, s.skipped), (1, 3, 0, 0), "{}", out);
    assert_eq!(out.lines().filter(|l| l.starts_with("advise: ")).count(), 1);
    assert_eq!(text(&o.stderr), "", "nothing on stderr");
}

#[test]
fn optin_without_all_only_packages_with_a_manifest_are_reported() {
    let o = run(&["--advise", "prototype/tests/advise_389/seed_01_io_write_all.cm"]);
    assert_eq!(o.status.code(), Some(0));
    let s = parse_summary(&text(&o.stdout));
    assert_eq!((s.files, s.hints), (0, 0), "{}", text(&o.stdout));
}

const ALLOW_BASE: &str = "enum E { A }\nimpl Error for E { code: \"E_X\", retryable: false, personal: false }\nfn src(n: Int): Result[E, Int] { if n < 0 { Err(E::A) } else { Ok(n) } }\n";
const ALLOW_TAIL: &str = "fn one(n: Int): Result[E, Int] {\n    let v = match src(n) { Ok(x) => x, Err(e) => { return Err(e); } };\n    Ok(v)\n}\nfn two(n: Int): Result[E, Int] {\n    let v = match src(n) { Ok(x) => x, Err(e) => { return Err(e); } };\n    Ok(v)\n}\npub fn main() { print(one(1), two(2)); }\n";

#[test]
fn optin_allow_hint_with_a_reason_silences_exactly_its_function() {
    let d = scratch("allow");
    let f = write(&d, "ok.cm", &format!("{}// allow-hint: manual_try reason=\"kept so the trace shows the match\"\n{}", ALLOW_BASE, ALLOW_TAIL));
    let o = run(&["--advise", "--all", &f]);
    assert_eq!(o.status.code(), Some(0));
    let out = text(&o.stdout);
    let hints = parse_hints(&out);
    assert_eq!(hints.iter().map(|h| h.name.as_str()).collect::<Vec<_>>(), vec!["two"], "{}", out);
    let s = parse_summary(&out);
    assert_eq!((s.hints, s.allowed), (1, 1), "{}", out);
    assert!(!out.contains("bad directive"), "{}", out);
}

#[test]
fn optin_allow_hint_without_a_reason_or_with_an_unknown_rule_is_reported_and_does_not_silence() {
    let d = scratch("allow");
    for (name, directive) in [("noreason.cm", "// allow-hint: manual_try\n"), ("unknown.cm", "// allow-hint: no_such_rule reason=\"x\"\n"), ("emptyreason.cm", "// allow-hint: manual_try reason=\"\"\n")] {
        let f = write(&d, name, &format!("{}{}{}", ALLOW_BASE, directive, ALLOW_TAIL));
        let o = run(&["--advise", "--all", &f]);
        assert_eq!(o.status.code(), Some(0), "{}", name);
        let out = text(&o.stdout);
        assert!(out.contains(&format!("advise: bad directive at {}:4", f)), "{}: {}", name, out);
        let s = parse_summary(&out);
        assert_eq!((s.hints, s.allowed), (2, 0), "{}: {}", name, out);
    }
}

#[test]
fn optin_a_file_that_does_not_load_is_counted_as_skipped_not_an_error() {
    let d = scratch("skip");
    let missing = write(&d, "missing_import.cm", "import nothing.here;\npub fn main() { print(1); }\n");
    let broken = write(&d, "broken.cm", "fn ( {\n");
    let good = write(&d, "good.cm", &format!("{}{}", ALLOW_BASE, ALLOW_TAIL));
    let o = run(&["--advise", "--all", &missing, &broken, &good, "scratch/advise_389/skip/does_not_exist.cm"]);
    assert_eq!(o.status.code(), Some(0));
    let out = text(&o.stdout);
    let s = parse_summary(&out);
    assert!(s.skipped >= 3, "{}", out);
    assert_eq!(s.hints, 2, "{}", out);
    assert!(!text(&o.stderr).contains("error: "), "{}", text(&o.stderr));
}

fn never_built(out: &str) -> Vec<String> {
    parse_hints(out).into_iter().filter(|h| h.rule == "state_never_built").map(|h| h.name).collect()
}

const MODE_ENUM: &str = "enum Mode { Idle, Busy }\nfn name(m: Mode): Str { match m { Mode::Idle => \"idle\", Mode::Busy => \"busy\" } }\n";

#[test]
fn optin_never_built_exemptions_decode_targets_exposed_enums_and_test_blocks() {
    let d = scratch("exempt");
    // Control: matched, never built, not exempt: both variants are hinted.
    let plain = write(&d, "plain.cm", &format!("{}pub fn main() {{ print(1); }}\n", MODE_ENUM));
    let out = text(&run(&["--advise", "--all", &plain]).stdout);
    assert_eq!(never_built(&out), vec!["Mode".to_string(), "Mode".to_string()], "{}", out);
    // A decode target that has the enum as a field type exempts the enum (transitively).
    let dec = write(&d, "decode.cm", &format!("struct Cmd {{ id: Int, mode: Mode }}\n{}fn parse(s: Str): Result[DecodeError, Cmd] {{ let raw = raw_input(s); decode[Cmd](raw) }}\npub fn main() {{ print(parse(\"id=7;mode=1\")); }}\n", MODE_ENUM));
    let out = text(&run(&["--advise", "--all", &dec]).stdout);
    assert!(never_built(&out).is_empty(), "{}", out);
    // A variant built only inside a test block is still not built by the program.
    let tb = write(&d, "testblock.cm", &format!("{}fn mk(): Mode {{ Mode::Idle }}\ntest \"builds busy\" {{ let m = Mode::Busy; assert_eq(name(m), \"busy\"); }}\npub fn main() {{ print(name(mk())); }}\n", MODE_ENUM));
    let out = text(&run(&["--advise", "--all", &tb]).stdout);
    assert_eq!(never_built(&out), vec!["Mode".to_string()], "{}", out);
    // An enum listed in `exposes` of its package manifest is exempt; the same enum is hinted when only main is exposed.
    for (sub, exposes, expect) in [("pk_exposed", "[\"Mode\", \"main\"]", 0usize), ("pk_hidden", "[\"main\"]", 2usize)] {
        let pd = scratch(sub);
        std::fs::write(pd.join("caiman.toml"), format!("package = \"{}\"\nlayer = 1\ndepends = []\nexposes = {}\n", sub, exposes)).unwrap();
        let f = write(&pd, "m.cm", &format!("{}pub fn main() {{ print(1); }}\n", MODE_ENUM));
        let out = text(&run(&["--advise", &f]).stdout);
        assert_eq!(never_built(&out).len(), expect, "{}: {}", sub, out);
    }
}

#[test]
fn optin_type_code_counts_unresolvable_bases_as_silent() {
    let d = scratch("silent");
    let src = "struct Row { kind: Int, n: Int }\nfn pick(rows: borrow Vec[Row], i: Int): Int {\n    if rows[i].kind == 1 { return 1; }\n    if rows[i].kind == 2 { return 2; }\n    0\n}\npub fn main() { let rows = [Row { kind: 1, n: 2 }]; print(pick(rows, 0)); }\n";
    let f = write(&d, "silent.cm", src);
    let out = text(&run(&["--advise", "--all", &f]).stdout);
    let s = parse_summary(&out);
    assert_eq!(s.hints, 0, "{}", out);
    assert!(s.silent >= 2, "{}", out);
}

#[test]
fn optin_no_error_line_is_printed_by_the_module() {
    let src = std::fs::read_to_string(root().join("prototype/src/advise.rs")).expect("prototype/src/advise.rs");
    assert_eq!(src.matches("eprintln!(\"error: {}\"").count(), 0);
}

// ---------- the scorer ----------

fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
        0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
        0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
        0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    let mut m = data.to_vec();
    m.push(0x80);
    while m.len() % 64 != 56 {
        m.push(0);
    }
    m.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for chunk in m.chunks(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[4 * i], chunk[4 * i + 1], chunk[4 * i + 2], chunk[4 * i + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let mut v = h;
        for i in 0..64 {
            let s1 = v[4].rotate_right(6) ^ v[4].rotate_right(11) ^ v[4].rotate_right(25);
            let ch = (v[4] & v[5]) ^ (!v[4] & v[6]);
            let t1 = v[7].wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = v[0].rotate_right(2) ^ v[0].rotate_right(13) ^ v[0].rotate_right(22);
            let maj = (v[0] & v[1]) ^ (v[0] & v[2]) ^ (v[1] & v[2]);
            let t2 = s0.wrapping_add(maj);
            v = [t1.wrapping_add(t2), v[0], v[1], v[2], v[3].wrapping_add(t1), v[4], v[5], v[6]];
        }
        for i in 0..8 {
            h[i] = h[i].wrapping_add(v[i]);
        }
    }
    h.iter().map(|x| format!("{:08x}", x)).collect()
}

/// The Wilson 95 percent lower bound of `k` accepted out of `n` judged.
fn wilson_lower(k: usize, n: usize) -> f64 {
    if n == 0 {
        return 0.0;
    }
    let (k, n, z) = (k as f64, n as f64, 1.959964);
    let p = k / n;
    (p + z * z / (2.0 * n) - z * ((p * (1.0 - p) + z * z / (4.0 * n)) / n).sqrt()) / (1.0 + z * z / n)
}

/// The detector of a rule: S1 manual_try, S2 state_machine (both its rules), S3 type_code.
fn detector(rule: &str) -> usize {
    match rule {
        "manual_try" => 1,
        "state_never_built" | "state_wildcard" => 2,
        "type_code" => 3,
        other => panic!("unknown rule {}", other),
    }
}

const DETECTORS: [(usize, &str); 3] = [(1, "manual_try"), (2, "state_machine"), (3, "type_code")];

fn raw(name: &str) -> (Vec<Hint>, Summary) {
    let t = read(name);
    let (h, s) = (parse_hints(&t), parse_summary(&t));
    assert_eq!(h.len(), s.hints, "{}: hint lines against the summary", name);
    assert_eq!(s.per_rule.values().sum::<usize>(), s.hints, "{}: per rule against the total", name);
    for r in RULES {
        assert_eq!(h.iter().filter(|x| x.rule == r).count(), s.per_rule.get(r).copied().unwrap_or(0), "{}: rule {}", name, r);
    }
    (h, s)
}

#[test]
fn score_recomputes_every_number_from_the_committed_files() {
    let labels = labels();
    // The corpus list: path and line count of every file.
    let corpus: Vec<(String, usize)> = read("corpus_files.txt").lines().map(|l| { let (p, n) = l.split_once('\t').unwrap(); (p.to_string(), n.parse().unwrap()) }).collect();
    let slice_lines: usize = corpus.iter().filter(|(p, _)| ["std/", "broker/", "examples/", "bench/"].iter().any(|d| p.starts_with(d))).map(|c| c.1).sum();
    let slice_files = corpus.iter().filter(|(p, _)| ["std/", "broker/", "examples/", "bench/"].iter().any(|d| p.starts_with(d))).count();
    let corpus_lines: usize = corpus.iter().map(|c| c.1).sum();
    let (seeds, seeds_sum) = raw("raw_seeds.txt");
    let (slice, slice_sum) = raw("raw_slice.txt");
    let (cor, cor_sum) = raw("raw_corpus.txt");
    println!("corpus: {} files, {} lines (corpus_files.txt); summary of raw_corpus.txt: {} files, {} lines, {} hints, {} silent, {} skipped", corpus.len(), corpus_lines, cor_sum.files, cor_sum.lines, cor_sum.hints, cor_sum.silent, cor_sum.skipped);
    println!("slice: {} files, {} lines (corpus_files.txt: std, broker, examples, bench); summary of raw_slice.txt: {} files, {} lines, {} hints, {} silent, {} skipped", slice_files, slice_lines, slice_sum.files, slice_sum.lines, slice_sum.hints, slice_sum.silent, slice_sum.skipped);
    println!("seeds: {} files, {} hints", seeds_sum.files, seeds_sum.hints);
    assert_eq!(seeds_sum.files, 10);
    assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");

    // Mechanics per rule from the committed raw output of the seeds.
    let mut mech: BTreeMap<usize, bool> = BTreeMap::new();
    for rule in RULES {
        let (found, positives, false_hints, stray) = mechanics(&seeds, &labels, rule);
        let ok = positives > 0 && (found as f64) >= 0.9 * positives as f64 && false_hints == 0 && stray == 0;
        println!("mechanics {}: recall {}/{}, hints on twins and negative mutants {}, stray {}: {}", rule, found, positives, false_hints, stray, if ok { "PASS" } else { "FAIL" });
        let e = mech.entry(detector(rule)).or_insert(true);
        *e = *e && ok;
    }

    // Natural firings, the review file and the judged count.
    let review = read("review_50.tsv");
    let mut rit = review.lines();
    let header: Vec<&str> = rit.next().expect("header").split('\t').collect();
    assert_eq!(header, vec!["id", "kind", "rule", "path", "line", "hint", "context", "model_opinion", "human"]);
    let rows: Vec<Vec<&str>> = rit.map(|l| l.split('\t').collect()).collect();
    assert_eq!(rows.len(), 50, "the review file has exactly 50 rows");
    for r in &rows {
        assert_eq!(r.len(), 9, "{:?}", r);
    }
    // The order rule: natural firings by sha256 of `<path>:<line>:<rule>`, ascending, cut at 50; seeded hits fill the rest.
    let mut keyed: Vec<(String, &Hint)> = cor.iter().map(|h| (sha256_hex(format!("{}:{}:{}", h.path, h.line, h.rule).as_bytes()), h)).collect();
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    let natural_rows: Vec<&Vec<&str>> = rows.iter().filter(|r| r[1] == "natural").collect();
    assert_eq!(natural_rows.len(), keyed.len().min(50), "natural rows against the firings over the corpus");
    for (r, (_, h)) in natural_rows.iter().zip(keyed.iter()) {
        assert_eq!((r[2], r[3], r[4]), (h.rule.as_str(), h.path.as_str(), h.line.to_string().as_str()), "review order");
    }
    for r in rows.iter().filter(|r| r[1] == "seeded") {
        assert!(seeds.iter().any(|h| h.rule == r[2] && h.path == r[3] && h.line.to_string() == r[4]), "seeded row {:?} is not a seed hit", r);
    }
    assert!(rows.iter().all(|r| r[1] == "natural" || r[1] == "seeded"));
    let judged_of = |rule_det: usize| -> (usize, usize) {
        // (judged, accepted) over the natural rows of the detector
        let mut j = 0;
        let mut a = 0;
        for r in &natural_rows {
            if detector(r[2]) != rule_det {
                continue;
            }
            match r[8].trim().to_lowercase().as_str() {
                "accept" => { j += 1; a += 1; }
                "reject" => { j += 1; }
                _ => {}
            }
        }
        (j, a)
    };

    let mut all_slice = 0usize;
    for (n, name) in DETECTORS {
        let slice_n = slice.iter().filter(|h| detector(&h.rule) == n).count();
        all_slice += slice_n;
        let rate = slice_n as f64 * 1000.0 / slice_lines as f64;
        let natural = cor.iter().filter(|h| detector(&h.rule) == n).count();
        let (judged, accepted) = judged_of(n);
        let unjudged = natural.saturating_sub(judged);
        let verdict = if judged >= 20 && (accepted as f64) < 0.8 * judged as f64 {
            "FAIL"
        } else if natural < 20 || unjudged > 0 {
            "NOT MEASURED"
        } else if (accepted as f64) >= 0.8 * judged as f64 {
            "PASS"
        } else {
            "FAIL"
        };
        println!(
            "S{} {}: mechanics {}; firing bar {} ({:.3} per 1000 lines); precision {} ({} natural firings, {} judged{})",
            n,
            name,
            if mech[&n] { "PASS" } else { "FAIL" },
            if rate <= 1.0 { "PASS" } else { "FAIL" },
            rate,
            verdict,
            natural,
            judged,
            if judged > 0 { format!(", {} accepted, Wilson lower bound {:.2}", accepted, wilson_lower(accepted, judged)) } else { String::new() }
        );
    }
    let together = all_slice as f64 * 1000.0 / slice_lines as f64;
    println!("ALL three together: firing bar {} ({:.3} per 1000 lines, {} hints over {} lines of the slice)", if together <= 2.0 { "PASS" } else { "FAIL" }, together, all_slice, slice_lines);
    // Rates over the whole corpus, reported with no bar.
    for (n, name) in DETECTORS {
        let c = cor.iter().filter(|h| detector(&h.rule) == n).count();
        println!("corpus S{} {}: {} firings, {:.3} per 1000 lines of {}", n, name, c, c as f64 * 1000.0 / corpus_lines as f64, corpus_lines);
    }
    println!("silent (type_code, base type not readable): slice {}, corpus {}", slice_sum.silent, cor_sum.silent);
    // The control files: a hint here is a false-positive candidate.
    let control: BTreeSet<String> = read("control_files.txt").lines().map(|s| s.to_string()).collect();
    assert_eq!(control.len(), 20, "twenty control files");
    let corpus_paths: BTreeSet<&str> = corpus.iter().map(|c| c.0.as_str()).collect();
    assert!(control.iter().all(|c| corpus_paths.contains(c.as_str())), "control files are corpus files");
    let on_control: Vec<&Hint> = cor.iter().filter(|h| control.contains(&h.path)).collect();
    println!("hints on the 20 control files: {}", on_control.len());
    for h in on_control {
        println!("  control {}:{} {}", h.path, h.line, h.rule);
    }
}
