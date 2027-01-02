//! `caiman-proto test`: the test runner (lane 039, docs/design/TESTING_DESIGN_2.md section 5.3, DECISIONS 103.33, 103.46, 103.47).
//!
//! A file with `test` and `examples` items is lowered by testlower.rs into one program whose `main` runs the unit named
//! by `arg(0)`. The interpreter runs each unit in a fresh interpreter; the C backend compiles the program once and runs
//! the binary once per unit (a fresh process in a fresh temporary directory, `-j` at a time). Both engines run by
//! default and any difference in the unit's output is a failure of its own ("diff").
//!
//! Result lines (`--json`, `--out FILE`): one JSON object per unit and engine, schema `caiman-test/1`, field names and
//! units stable (lanes 040, 048, bench and the graph read them; see TESTING_RUNNER.md).

use crate::interp::{SimConfig, UnitRecord};
use crate::parser::{self, Program};
use crate::testlower::{self, Source, UnitSpec};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::rc::Rc;
use std::time::Instant;

#[path = "each_run.rs"]
mod each_run;

const USAGE: &str = "usage: caiman-proto test [path[:line]] [name-glob] [--kind test|examples|compile_fail] [--engine interp|c|both]\n\
    \x20      [--seed N] [--sanitize] [-j N] [--wide] [--json] [--out FILE] [--failed] [--changed [--since COMMIT]]\n\
    \x20      [--piece ID] [--rule R-..] [--code E....] (the units of one matrix row, tools/matrix_gen.py --select)\n\
    \x20      [--fast [--budget-ms N]] [--shard I/N] [--profile NAME] [--watch] [--list] [--perf] [--timeout-ms N]\n\
    \x20      [--promote] (writes the shrunk row of a failing `each` row into the file, under that row)\n\
    \x20      (a unit id is file:line, or file:line:index on a line that holds more than one unit)\n\
    \x20      (an unfiltered run that names a file and finds 0 units in all prints `test result: NO UNITS.` and exits 1)";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Engine {
    Interp,
    C,
    Both,
}

#[derive(Clone, Debug)]
struct Opts {
    paths: Vec<(PathBuf, Option<usize>)>,
    names: Vec<String>,
    kinds: Vec<String>,
    engine: Engine,
    seed: Option<u64>,
    sanitize: bool,
    jobs: usize,
    wide: bool,
    json: bool,
    out: Option<String>,
    failed: bool,
    changed: bool,
    since: Option<String>,
    fast: bool,
    budget_ms: u64,
    shard: Option<(usize, usize)>,
    profile: Option<String>,
    watch: bool,
    list: bool,
    perf: bool,
    /// `--piece`, `--rule`, `--code`: (kind, value); the units are those of the matrix row (see `selector_units`).
    select: Vec<(String, String)>,
    /// Per-unit limit in milliseconds (`--timeout-ms`, profile key `timeout_ms`): a unit that runs longer is a timeout.
    timeout_ms: u64,
    /// The `:index` of a `path:line:index` selector (the position of a unit on a line that holds more than one).
    slot: Option<usize>,
    /// `--leaks` (profile key `leaks`): a C unit whose allocations are still live at exit fails, unless its header says
    /// `// expect: leaks` (lane 144 R4).
    leaks: bool,
    /// `--promote`: the shrunk row of a failing `each` row is written into the file, under the `each` row (lane 131).
    promote: bool,
}

impl Default for Opts {
    fn default() -> Opts {
        Opts {
            paths: vec![],
            names: vec![],
            kinds: vec![],
            engine: Engine::Both,
            seed: None,
            sanitize: false,
            jobs: 4,
            wide: false,
            json: false,
            out: None,
            failed: false,
            changed: false,
            since: None,
            fast: false,
            budget_ms: 1000,
            shard: None,
            profile: None,
            watch: false,
            list: false,
            perf: false,
            select: vec![],
            timeout_ms: 30000,
            slot: None,
            leaks: false,
            promote: false,
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Command line, profiles.

fn parse_args(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts::default();
    let mut it = args.iter().peekable();
    // A profile is read first so that explicit options override it.
    let mut profile = None;
    {
        let mut j = args.iter();
        while let Some(a) = j.next() {
            if a == "--profile" {
                profile = j.next().cloned();
            }
        }
    }
    if let Some(p) = &profile {
        apply_profile(&mut o, p)?;
        o.profile = Some(p.clone());
    }
    let need = |it: &mut std::iter::Peekable<std::slice::Iter<String>>, a: &str| -> Result<String, String> {
        it.next().cloned().ok_or_else(|| format!("{} needs a value", a))
    };
    while let Some(a) = it.next() {
        match a.as_str() {
            "--kind" => o.kinds.extend(need(&mut it, a)?.split(',').map(|s| s.to_string())),
            "--engine" => {
                o.engine = match need(&mut it, a)?.as_str() {
                    "interp" => Engine::Interp,
                    "c" => Engine::C,
                    "both" => Engine::Both,
                    other => return Err(format!("--engine expects interp, c or both, got `{}`", other)),
                }
            }
            "--seed" => o.seed = Some(need(&mut it, a)?.parse().map_err(|_| "--seed expects a number".to_string())?),
            "--sanitize" => o.sanitize = true,
            "--promote" => o.promote = true,
            "-j" => o.jobs = need(&mut it, a)?.parse().map_err(|_| "-j expects a number".to_string())?,
            "--wide" => o.wide = true,
            "--json" => o.json = true,
            "--out" => o.out = Some(need(&mut it, a)?),
            "--failed" => o.failed = true,
            "--changed" => o.changed = true,
            "--since" => o.since = Some(need(&mut it, a)?),
            "--fast" => o.fast = true,
            "--budget-ms" => o.budget_ms = need(&mut it, a)?.parse().map_err(|_| "--budget-ms expects a number".to_string())?,
            "--shard" => {
                let v = need(&mut it, a)?;
                let (i, n) = v.split_once('/').ok_or("--shard expects I/N")?;
                let (i, n): (usize, usize) = (i.parse().map_err(|_| "--shard expects I/N")?, n.parse().map_err(|_| "--shard expects I/N")?);
                if i == 0 || n == 0 || i > n {
                    return Err("--shard I/N needs 1 <= I <= N".to_string());
                }
                o.shard = Some((i, n));
            }
            "--profile" => {
                it.next();
            }
            "--watch" => o.watch = true,
            "--list" => o.list = true,
            "--perf" => o.perf = true,
            "--leaks" => o.leaks = true,
            "--timeout-ms" => o.timeout_ms = need(&mut it, a)?.parse().map_err(|_| "--timeout-ms expects a number".to_string())?,
            "--name" => o.names.push(need(&mut it, a)?),
            "--piece" | "--rule" | "--code" => {
                let kind = a[2..].to_string();
                o.select.push((kind, need(&mut it, a)?));
            }
            s if s.starts_with('-') => return Err(format!("unknown option `{}`", s)),
            s => {
                // path[:line[:index]] when the path exists; otherwise a name glob, except a word that names a file or a
                // directory (its path part ends `.cm` or `/`): a mistyped path is a usage error, not a glob that selects
                // nothing (lane 560, ref, ref, DECISIONS 117.560 D1).
                let (p, line, slot) = split_selector(s);
                if Path::new(p).exists() {
                    o.paths.push((PathBuf::from(p), line));
                    o.slot = slot;
                } else if p.ends_with(".cm") || p.ends_with('/') {
                    return Err(format!("no such path: {}", s));
                } else {
                    o.names.push(s.to_string());
                }
            }
        }
    }
    if o.paths.is_empty() {
        o.paths.push((PathBuf::from("."), None));
    }
    if o.jobs == 0 {
        o.jobs = 1;
    }
    Ok(o)
}

/// `path[:line[:index]]`: the path, the line and the index of a unit id (the digits at the end; a name glob has none).
fn split_selector(s: &str) -> (&str, Option<usize>, Option<usize>) {
    fn num(x: &str) -> Option<usize> {
        if !x.is_empty() && x.chars().all(|c| c.is_ascii_digit()) {
            x.parse().ok()
        } else {
            None
        }
    }
    if let Some((rest, last)) = s.rsplit_once(':') {
        if let Some(n) = num(last) {
            if let Some((p, l)) = rest.rsplit_once(':') {
                if let Some(line) = num(l) {
                    return (p, Some(line), Some(n));
                }
            }
            return (rest, Some(n), None);
        }
    }
    (s, None, None)
}

/// `caiman-test.toml`: `[profile.NAME]` sections of `key = value` lines (a subset of TOML). Built-ins: `smoke`, `pre-push`,
/// `full`. Keys: kind, engine, fast, changed, since, budget_ms, jobs, seed, timeout_ms.
fn apply_profile(o: &mut Opts, name: &str) -> Result<(), String> {
    let mut found: Option<BTreeMap<String, String>> = None;
    let mut dir = std::env::current_dir().ok();
    while let Some(d) = dir {
        let f = d.join("caiman-test.toml");
        if let Ok(text) = std::fs::read_to_string(&f) {
            let mut cur: Option<String> = None;
            let mut map: BTreeMap<String, String> = BTreeMap::new();
            for line in text.lines() {
                let t = line.trim();
                if t.is_empty() || t.starts_with('#') {
                    continue;
                }
                if let Some(h) = t.strip_prefix('[').and_then(|x| x.strip_suffix(']')) {
                    cur = h.strip_prefix("profile.").map(|s| s.trim().trim_matches('"').to_string());
                    continue;
                }
                if cur.as_deref() == Some(name) {
                    if let Some((k, v)) = t.split_once('=') {
                        map.insert(k.trim().to_string(), v.trim().trim_matches('"').to_string());
                    }
                }
            }
            if cur.is_some() || !map.is_empty() {
                if !map.is_empty() {
                    found = Some(map);
                    break;
                }
            }
        }
        if d.join(".git").exists() {
            break;
        }
        dir = d.parent().map(|p| p.to_path_buf());
    }
    let map = match found {
        Some(m) => m,
        None => match name {
            "smoke" => [("fast", "true"), ("budget_ms", "200"), ("engine", "interp")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            "pre-push" => [("changed", "true")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            "full" => BTreeMap::new(),
            other => return Err(format!("no profile `{}` in caiman-test.toml (built-ins: smoke, pre-push, full)", other)),
        },
    };
    for (k, v) in map {
        match k.as_str() {
            "kind" => o.kinds.extend(v.split(',').map(|s| s.trim().to_string())),
            "engine" => {
                o.engine = match v.as_str() {
                    "interp" => Engine::Interp,
                    "c" => Engine::C,
                    _ => Engine::Both,
                }
            }
            "fast" => o.fast = v == "true",
            "changed" => o.changed = v == "true",
            "since" => o.since = Some(v),
            "budget_ms" => o.budget_ms = v.parse().map_err(|_| "profile budget_ms expects a number".to_string())?,
            "jobs" => o.jobs = v.parse().map_err(|_| "profile jobs expects a number".to_string())?,
            "seed" => o.seed = Some(v.parse().map_err(|_| "profile seed expects a number".to_string())?),
            "timeout_ms" => o.timeout_ms = v.parse().map_err(|_| "profile timeout_ms expects a number".to_string())?,
            "leaks" => o.leaks = v == "true",
            other => return Err(format!("profile `{}`: unknown key `{}`", name, other)),
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------
// Discovery.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Test,
    Examples,
    CompileFail,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Test => "test",
            Kind::Examples => "examples",
            Kind::CompileFail => "compile_fail",
        }
    }
}

fn is_compile_fail(text: &str) -> bool {
    text.lines().next().map_or(false, |l| l.trim_start().starts_with("// expect: compile"))
}

fn has_test_items(text: &str) -> bool {
    text.lines().any(|l| {
        let t = l.trim_start();
        (t.starts_with("test \"") && t.contains('{')) || (t.starts_with("examples ") && t.contains('{'))
    })
}

fn collect(path: &Path, explicit: bool, out: &mut Vec<PathBuf>) {
    if path.is_dir() {
        let mut ents: Vec<PathBuf> = match std::fs::read_dir(path) {
            Ok(r) => r.filter_map(|e| e.ok().map(|e| e.path())).collect(),
            Err(_) => return,
        };
        ents.sort();
        for e in ents {
            let n = e.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            if e.is_dir() && matches!(n.as_str(), "target" | "scratch" | ".git" | "node_modules" | ".caiman") {
                continue;
            }
            collect(&e, false, out);
        }
    } else if path.extension().map_or(false, |x| x == "cm") {
        if explicit {
            out.push(path.to_path_buf());
        } else if let Ok(text) = std::fs::read_to_string(path) {
            if is_compile_fail(&text) && path.components().any(|c| c.as_os_str() == "compile") || has_test_items(&text) {
                out.push(path.to_path_buf());
            }
        }
    }
}

pub(crate) fn shown(p: &Path) -> String {
    let s = p.to_string_lossy().to_string();
    s.strip_prefix("./").map(|x| x.to_string()).unwrap_or(s)
}

pub(crate) fn repo_root_of(p: &Path) -> PathBuf {
    let canon = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let mut dir = canon.parent();
    while let Some(d) = dir {
        if d.join(".git").exists() {
            return d.to_path_buf();
        }
        dir = d.parent();
    }
    canon.parent().map(|d| d.to_path_buf()).unwrap_or_default()
}

/// One unit as the selectors see it.
#[derive(Clone, Debug)]
struct UnitInfo {
    kind: Kind,
    file: String,
    line: usize,
    /// First line of the enclosing `examples f {` item (a selector on that line takes every row).
    group_line: usize,
    /// Last line the unit can be reached from by `file:line`.
    end_line: usize,
    name: String,
    /// The function of an `examples` row.
    subject: Option<String>,
    /// Index in the file's tests or rows: (item index, row index).
    at: (usize, usize),
    reached: Vec<String>,
    want_panics: Option<Option<String>>,
    /// The position of the unit among the units that start on its line, set only when that line holds more than one
    /// (lane 144 R2, ref): the id is then `file:line:slot`; a line with one unit keeps `file:line`.
    slot: Option<usize>,
    /// The resource assertions of the item's header comment (lane 144 R4); empty for most units.
    expect: Vec<Expect>,
    /// The header says `// expect: leaks`: `--leaks` does not apply to the unit (a deliberate leak).
    leaks_ok: bool,
    /// Optional per-unit engine preference from `// expect: engine c|interp|both`.
    engine_pref: Option<Engine>,
}

/// A resource assertion of a header comment (lane 144 R4): `allocs<=N`, `bytes<=N`, `peak<=N` or `live==0`.
#[derive(Clone, Debug, PartialEq)]
struct Expect {
    /// The header line of the file (1-based) the assertion is written on.
    line: usize,
    /// The assertion as written, e.g. `allocs<=6`.
    text: String,
    limit: Limit,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Limit {
    Allocs(u64),
    Bytes(u64),
    Peak(u64),
    LiveZero,
}

fn parse_limit(tok: &str) -> Option<Limit> {
    if tok == "live==0" {
        return Some(Limit::LiveZero);
    }
    let (name, n) = tok.split_once("<=")?;
    let n: u64 = n.parse().ok()?;
    match name {
        "allocs" => Some(Limit::Allocs(n)),
        "bytes" => Some(Limit::Bytes(n)),
        "peak" => Some(Limit::Peak(n)),
        _ => None,
    }
}

fn parse_engine_word(word: &str, line: usize) -> Result<Engine, String> {
    match word {
        "c" => Ok(Engine::C),
        "interp" => Ok(Engine::Interp),
        "both" => Ok(Engine::Both),
        _ => Err(format!("line {}: unknown engine `{}` in `expect: engine` (expected `c`, `interp`, or `both`)", line, word)),
    }
}

/// The header of the item that starts on `item_line` (1-based) of `lines`: the contiguous `//` comment lines directly
/// above it, read for `expect:` words. Known resource words become assertions; `leaks` exempts the unit from `--leaks`;
/// `engine c|interp|both` pins the unit's engine (unknown engine words are refused); any other word is ignored, so the
/// existing `// expect: compile E....` headers are not affected.
fn item_header(lines: &[&str], item_line: usize) -> Result<(Vec<Expect>, bool, Option<Engine>), String> {
    let mut out = Vec::new();
    let mut leaks = false;
    let mut eng: Option<Engine> = None;
    let mut n = item_line;
    while n > 1 {
        let l = lines.get(n - 2).map_or("", |x| x.trim_start());
        if !l.starts_with("//") {
            break;
        }
        let line_no = n - 1;
        if let Some(rest) = l.trim_start_matches('/').trim().strip_prefix("expect:") {
            let mut it = rest.split(|c: char| c.is_whitespace() || c == ',').filter(|t| !t.is_empty());
            while let Some(tok) = it.next() {
                if tok == "leaks" {
                    leaks = true;
                } else if tok == "engine" {
                    let word = it.next().ok_or_else(|| {
                        format!("line {}: `expect: engine` requires `c`, `interp`, or `both`", line_no)
                    })?;
                    let parsed = parse_engine_word(word, line_no)?;
                    if let Some(prev) = eng {
                        if prev != parsed {
                            return Err(format!("line {}: conflicting `expect: engine` on the same item", line_no));
                        }
                    }
                    eng = Some(parsed);
                } else if let Some(word) = tok.strip_prefix("engine=") {
                    let parsed = parse_engine_word(word, line_no)?;
                    if let Some(prev) = eng {
                        if prev != parsed {
                            return Err(format!("line {}: conflicting `expect: engine` on the same item", line_no));
                        }
                    }
                    eng = Some(parsed);
                } else if let Some(limit) = parse_limit(tok) {
                    out.push(Expect { line: line_no, text: tok.to_string(), limit });
                }
            }
        }
        n -= 1;
    }
    // the lines were read bottom-up: order by line, keeping the words of one line in their order
    out.sort_by_key(|e| e.line);
    Ok((out, leaks, eng))
}

/// One resource assertion as the engine reported it (lane 144 R4): `ok` is None when the engine did not measure it.
#[derive(Clone, Debug)]
struct ResourceRow {
    line: usize,
    assert: String,
    measured: Option<u64>,
    ok: Option<bool>,
    value: String,
}

impl UnitInfo {
    fn key(&self) -> String {
        canon_id(&self.file, self.line, self.slot)
    }
}

/// The unit id as text: `file:line`, or `file:line:slot` for a line that holds more than one unit.
fn canon_id(file: &str, line: usize, slot: Option<usize>) -> String {
    match slot {
        Some(s) => format!("{}:{}:{}", file, line, s),
        None => format!("{}:{}", file, line),
    }
}

struct FileJob {
    path: PathBuf,
    display: String,
    kind: FileKind,
}

enum FileKind {
    Tests,
    CompileFail,
}

fn glob_match(pat: &str, s: &str) -> bool {
    if !pat.contains('*') && !pat.contains('?') {
        return s.contains(pat);
    }
    fn go(p: &[char], s: &[char]) -> bool {
        match p.split_first() {
            None => s.is_empty(),
            Some(('*', rest)) => (0..=s.len()).any(|i| go(rest, &s[i..])),
            Some(('?', rest)) => !s.is_empty() && go(rest, &s[1..]),
            Some((c, rest)) => s.first() == Some(c) && go(rest, &s[1..]),
        }
    }
    let p: Vec<char> = pat.chars().collect();
    let s: Vec<char> = s.chars().collect();
    go(&p, &s)
}

fn fnv(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// The shard (1-based) that owns the row of a unit key: the partition of `--shard`. One `(unit, engine)` pair belongs to
/// exactly one shard file, or `tools/matrix_gen.py --merge-index` refuses the merge.
fn shard_of_key(key: &str, n: usize) -> usize {
    (fnv(key) % n as u64) as usize + 1
}

/// Whether shard `i` of `n` owns the file-level row of a file that selected no unit: the shard of the file's first
/// unit, or shard 1 when the file has no unit at all. Without an owner every shard that holds no unit of a front-end broken
/// file writes the row, and the merged index is refused.
fn owns_file_row(first_unit_key: Option<&str>, i: usize, n: usize) -> bool {
    match first_unit_key {
        Some(k) => shard_of_key(k, n) == i,
        None => i == 1,
    }
}

// ---------------------------------------------------------------------------------------------------------------
// State kept between runs (`--failed`, `--fast`): a `.caiman/` directory in the current directory, git-ignored.

fn state_dir() -> PathBuf {
    match std::env::var_os("CAIMAN_STATE_DIR") {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(".caiman"),
    }
}

fn read_lines(name: &str) -> Vec<String> {
    std::fs::read_to_string(state_dir().join(name)).map(|t| t.lines().map(|l| l.to_string()).collect()).unwrap_or_default()
}

fn write_state(name: &str, text: &str) {
    let d = state_dir();
    if std::fs::create_dir_all(&d).is_ok() {
        let _ = std::fs::write(d.join(name), text);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Results.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Verdict {
    Pass,
    Fail,
    Todo,
    /// The program did not compile (the file, not the unit, is at fault).
    Error,
    /// The two engines disagree.
    Diff,
    /// The unit ran longer than `--timeout-ms` (its process was killed, or its interpreter run was stopped).
    Timeout,
}

impl Verdict {
    fn name(self) -> &'static str {
        match self {
            Verdict::Pass => "pass",
            Verdict::Fail => "fail",
            Verdict::Todo => "todo",
            Verdict::Error => "error",
            Verdict::Diff => "diff",
            Verdict::Timeout => "timeout",
        }
    }
    fn ok(self) -> bool {
        self == Verdict::Pass
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Failure {
    line: usize,
    src: String,
    values: Vec<(String, String)>,
}

#[derive(Clone, Debug)]
struct Outcome {
    engine: &'static str,
    verdict: Verdict,
    failures: Vec<Failure>,
    /// A one-line reason for non-check failures (a stop, an Err, an exit status, build diagnostics).
    reason: Option<String>,
    stdout: String,
    wall_us: u64,
    stats: BTreeMap<String, u64>,
    rss_kb: Option<u64>,
    ops: Option<u64>,
    perf: Option<(u64, u64)>,
    /// The unit records the run reported (`__unit`, lane 144 R3); the engines must agree on them.
    units: Vec<UnitRecord>,
    /// The verdict of the checks and the run, before the resource assertions (lane 144 R4): the engines are compared on it.
    base: Verdict,
    /// The resource assertions of the unit and what the engine measured for each (lane 144 R4).
    resource: Vec<ResourceRow>,
    /// The C build failed for a program with `@foreign` functions: an ERROR verdict, not a NOTE (lane 302, D1).
    hard: bool,
}

fn blank(engine: &'static str, verdict: Verdict, reason: &str) -> Outcome {
    Outcome {
        engine,
        verdict,
        failures: vec![],
        reason: Some(reason.to_string()),
        stdout: String::new(),
        wall_us: 0,
        stats: BTreeMap::new(),
        rss_kb: None,
        ops: None,
        perf: None,
        units: Vec::new(),
        base: verdict,
        resource: Vec::new(),
        hard: false,
    }
}

/// The libraries named by the `@foreign` functions of a program, sorted, each once (lane 302, D1).
fn foreign_lib_names(prog: &Program) -> Vec<String> {
    let mut v: Vec<String> = prog.fns.iter().filter(|f| f.foreign_attr().is_some()).map(|f| f.foreign_lib().unwrap_or("?").to_string()).collect();
    v.sort();
    v.dedup();
    v
}

/// What one unit run produced before it is judged. `timed_out` is the limit (ms) when the run was stopped by it.
pub(crate) struct Raw {
    pub(crate) code: i32,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
    pub(crate) wall_us: u64,
    pub(crate) rss_kb: Option<u64>,
    ops: Option<u64>,
    timed_out: Option<u64>,
    /// The unit records `__unit` reported, in order (the typed channel of lane 144 R3).
    pub(crate) units: Vec<UnitRecord>,
}

fn after<'a>(line: &'a str, marker: &str) -> Option<&'a str> {
    line.find(marker).map(|i| &line[i + marker.len()..])
}

/// The unit record encoding (lane 144 R3; cgen.rs `UNIT_BLOCK` writes the same bytes): the fields kind, name, status and
/// line, then each (label, value) pair, every field as `<decimal byte length>:<bytes>`, and one `\n` after the last field
/// of a record. The length delimits a field, so any byte (a `:`, a newline) is safe inside one.
#[cfg(test)]
pub(crate) fn encode_unit(r: &UnitRecord) -> Vec<u8> {
    fn field(out: &mut Vec<u8>, b: &[u8]) {
        out.extend_from_slice(format!("{}:", b.len()).as_bytes());
        out.extend_from_slice(b);
    }
    let mut out = Vec::new();
    for f in [r.kind.as_bytes(), r.name.as_bytes(), r.status.as_bytes(), r.line.to_string().as_bytes()] {
        field(&mut out, f);
    }
    for (l, v) in &r.values {
        field(&mut out, l.as_bytes());
        field(&mut out, v.as_bytes());
    }
    out.push(b'\n');
    out
}

/// Reads one field of the record encoding at `*i`, advancing past it.
fn unit_field(bytes: &[u8], i: &mut usize) -> Result<String, String> {
    let start = *i;
    while *i < bytes.len() && bytes[*i].is_ascii_digit() {
        *i += 1;
    }
    let n: usize = match std::str::from_utf8(&bytes[start..*i]).ok().and_then(|d| d.parse().ok()) {
        Some(n) if *i < bytes.len() && bytes[*i] == b':' => n,
        _ => return Err(format!("unit record: a length is expected at byte {}", start)),
    };
    *i += 1;
    if bytes.len() - *i < n {
        return Err(format!("unit record: a field of {} bytes runs past the end at byte {}", n, *i));
    }
    let s = String::from_utf8_lossy(&bytes[*i..*i + n]).into_owned();
    *i += n;
    Ok(s)
}

/// The unit records of one run's file (`encode_unit` each, back to back). An empty file holds none.
pub(crate) fn decode_units(bytes: &[u8]) -> Result<Vec<UnitRecord>, String> {
    let mut recs = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let kind = unit_field(bytes, &mut i)?;
        let name = unit_field(bytes, &mut i)?;
        let status = unit_field(bytes, &mut i)?;
        let line_text = unit_field(bytes, &mut i)?;
        let line = line_text.parse().map_err(|_| format!("unit record: the line `{}` is not a number", line_text))?;
        let mut values = Vec::new();
        loop {
            if i >= bytes.len() {
                return Err("unit record: the record is not ended by a newline".to_string());
            }
            if bytes[i] == b'\n' {
                i += 1;
                break;
            }
            let label = unit_field(bytes, &mut i)?;
            let value = unit_field(bytes, &mut i)?;
            values.push((label, value));
        }
        recs.push(UnitRecord { kind, name, status, line, values });
    }
    Ok(recs)
}

fn escape_controls_inner(s: &str, keep_newlines: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\0' => out.push_str("\\0"),
            '\n' if keep_newlines => out.push('\n'),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\x7f' => out.push_str(&format!("\\x{:02x}", c as u32)),
            c if c.is_control() => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Escape NUL and control characters for human-readable test output and unit-record normalization (`ref`).
pub(crate) fn escape_controls(s: &str) -> String {
    escape_controls_inner(s, false)
}

/// Escape NUL and control characters while keeping `\n` line breaks intact for multi-line diagnostics (`ref`).
fn escape_controls_keep_newlines(s: &str) -> String {
    escape_controls_inner(s, true)
}

fn normalize_unit_records(mut recs: Vec<UnitRecord>) -> Vec<UnitRecord> {
    for r in &mut recs {
        r.name = escape_controls(&r.name);
        r.status = escape_controls(&r.status);
        for (l, v) in &mut r.values {
            *l = escape_controls(l);
            *v = escape_controls(v);
        }
    }
    recs
}

/// The unit records a run wrote to its `CAIMAN_UNIT_OUT` file (none when it wrote nothing).
pub(crate) fn read_units(path: &Path) -> Result<Vec<UnitRecord>, String> {
    match std::fs::read(path) {
        Ok(bytes) => decode_units(&bytes).map(normalize_unit_records),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("cannot read the unit records {}: {}", path.display(), e)),
    }
}

/// A check record as one line (`line | check source | label = value | ...`), for messages.
pub(crate) fn failure_line(u: &UnitRecord) -> String {
    let mut s = format!("{} | {}", u.line, escape_controls(&u.name));
    for (l, v) in &u.values {
        s.push_str(&format!(" | {} = {}", escape_controls(l), escape_controls(v)));
    }
    s
}

/// The message both engines end the program with when every unfinished riverflow is blocked (interp.rs, runtime/rt_main.h).
/// A row `=> panics "deadlock"` is judged against it (lane 359, ref). The interpreter's error text reaches `stderr` as
/// `error: <message>` (`run_interp`), and the C runtime prints the same line there; stdout is not read, a program can print
/// any text.
const DEADLOCK_MESSAGE: &str = "deadlock: every unfinished riverflow is blocked";

/// The run ended on the deadlock halt: a non-zero status and the halt line on stderr.
fn deadlocked(raw: &Raw) -> bool {
    raw.code != 0 && raw.stderr.lines().any(|l| l.trim_end().strip_prefix("error: ") == Some(DEADLOCK_MESSAGE))
}

fn judge(engine: &'static str, u: &UnitInfo, mut raw: Raw) -> Outcome {
    raw.units = normalize_unit_records(raw.units);
    let mut failures = Vec::new();
    let (mut todo, mut err, mut stop, mut ret) = (None, None, None, false);
    for r in &raw.units {
        match r.kind.as_str() {
            "check" => failures.push(Failure { line: r.line, src: r.name.clone(), values: r.values.clone() }),
            "todo" => todo = Some(r.name.clone()),
            "err" => err = Some(r.values.first().map(|v| v.1.clone()).unwrap_or_default()),
            "ret" => ret = true,
            _ => {}
        }
    }
    for l in raw.stdout.lines() {
        if let Some(r) = after(l, " fails: ") {
            stop = Some(r.to_string());
        }
    }
    let (verdict, reason) = if let Some(ms) = raw.timed_out {
        (Verdict::Timeout, Some(format!("the unit ran longer than {} ms (--timeout-ms); it was stopped", ms)))
    } else if let Some(want) = &u.want_panics {
        match (&stop, ret) {
            (Some(msg), false) => match want {
                Some(t) if !msg.contains(t.as_str()) => (Verdict::Fail, Some(format!("stopped with `{}`, expected text `{}`", msg, t))),
                _ => (Verdict::Pass, None),
            },
            // A deadlock halts the process with no ` fails: ` line and no unit record: it is the stop of a row whose text the
            // halt message contains. A bare `panics`, or other text, must not pass on a hang the author did not mean.
            (None, false) if deadlocked(&raw) => match want {
                Some(t) if !t.trim().is_empty() && DEADLOCK_MESSAGE.contains(t.as_str()) => (Verdict::Pass, None),
                Some(t) if t.trim().is_empty() => (Verdict::Fail, Some("deadlocked, not a stop: empty `panics \"\"` does not accept a deadlock; give the text deadlock to expect one".to_string())),
                Some(t) => (Verdict::Fail, Some(format!("deadlocked, not a stop: the row expects text `{}`, the halt says `{}`", t, DEADLOCK_MESSAGE))),
                None => (Verdict::Fail, Some("deadlocked, not a stop: a bare `panics` row does not accept a deadlock; give the text deadlock to expect one".to_string())),
            },
            _ => (Verdict::Fail, Some("the call returned; the row expects it to stop".to_string())),
        }
    } else if let Some(t) = todo {
        (Verdict::Todo, Some(t))
    } else if !failures.is_empty() {
        (Verdict::Fail, None)
    } else if let Some(e) = err {
        (Verdict::Fail, Some(format!("the test ended on `?` with Err({})", e)))
    } else if let Some(m) = stop {
        (Verdict::Fail, Some(format!("stopped: {}", m)))
    } else if deadlocked(&raw) {
        (Verdict::Fail, Some(DEADLOCK_MESSAGE.to_string()))
    } else if raw.code != 0 {
        let tail = raw.stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").to_string();
        (Verdict::Fail, Some(format!("exit status {}{}", raw.code, if tail.is_empty() { String::new() } else { format!(": {}", tail) })))
    } else {
        (Verdict::Pass, None)
    };
    // The runtime prints its counters on `stats:` lines at exit (the stats line, then the perf counters of CAIMAN_PERF).
    let mut stats = BTreeMap::new();
    for line in raw.stderr.lines().filter(|l| l.starts_with("stats: ")) {
        for kv in line["stats: ".len()..].split_whitespace() {
            if let Some((k, v)) = kv.split_once('=') {
                if let Ok(n) = v.parse::<u64>() {
                    stats.insert(k.to_string(), n);
                }
            }
        }
    }
    // `--perf`: the runtime's own counters, from the first user instruction to the end of the program; null when the
    // kernel refused them (the runtime then prints no counters).
    let perf = match (stats.get("instructions"), stats.get("cycles")) {
        (Some(i), Some(c)) => Some((*i, *c)),
        _ => None,
    };
    Outcome { engine, verdict, failures, reason, stdout: raw.stdout, wall_us: raw.wall_us, stats, rss_kb: raw.rss_kb, ops: raw.ops, perf, units: raw.units, base: verdict, resource: Vec::new(), hard: false }
}

/// The resource assertions of a unit and `--leaks` (lane 144 R4), applied to the outcome of one engine after `remap`.
/// The C engine measures them: an assertion that does not hold, or live allocations at exit under `--leaks` (unless the
/// header says `expect: leaks`), fails the unit with a failure entry at the header line. The interpreter has no counters:
/// its rows say `not measured` and it does not fail on them. The engines are compared on `base`, which leaves these out.
fn with_resource(mut o: Outcome, u: &UnitInfo, leaks: bool) -> Outcome {
    let measure = o.engine == "c" && matches!(o.verdict, Verdict::Pass | Verdict::Fail);
    let st = |k: &str| o.stats.get(k).copied();
    let mut rows = Vec::new();
    for e in &u.expect {
        let (measured, ok, value) = match (measure, e.limit) {
            (false, _) => (None, None, String::new()),
            (true, Limit::Allocs(n)) => check_limit("allocs", st("allocs"), n),
            (true, Limit::Bytes(n)) => check_limit("bytes_new", st("bytes_new"), n),
            (true, Limit::Peak(n)) => check_limit("peak_live_bytes", st("peak_live_bytes"), n),
            (true, Limit::LiveZero) => check_limit("live", st("live"), 0),
        };
        rows.push(ResourceRow { line: e.line, assert: e.text.clone(), measured, ok, value });
    }
    if measure && leaks && !u.leaks_ok {
        if let Some(live) = st("live").filter(|l| *l != 0) {
            if u.want_panics.is_some() {
                // Lane 329 (ref, DECISIONS 117.329): the trap path of an expected panic ends the process without freeing, so
                // the count at exit cannot tell a leak from the deliberate stop. The number stays visible; the row is not failed.
                rows.push(ResourceRow { line: u.line, assert: "--leaks".to_string(), measured: Some(live), ok: None, value: "not counted: the row expects a panic".to_string() });
            } else {
                rows.push(ResourceRow { line: u.line, assert: "--leaks".to_string(), measured: Some(live), ok: Some(false), value: format!("leak: {} allocations still live", live) });
            }
        }
    }
    if measure {
        let failed: Vec<&ResourceRow> = rows.iter().filter(|r| r.ok == Some(false)).collect();
        for r in &failed {
            o.failures.push(Failure { line: r.line, src: r.assert.clone(), values: vec![("value".to_string(), r.value.clone())] });
        }
        if !failed.is_empty() {
            o.verdict = Verdict::Fail;
        }
    }
    o.resource = rows;
    o
}

/// One counter against its limit: the measured value (None when the runtime printed no such counter) and the message.
fn check_limit(name: &str, measured: Option<u64>, limit: u64) -> (Option<u64>, Option<bool>, String) {
    match measured {
        None => (None, Some(false), format!("{} not measured (no stats line)", name)),
        Some(m) => {
            let ok = m <= limit;
            let rel = if ok { "<=" } else { ">" };
            (Some(m), Some(ok), format!("{} {} {} {}", name, m, rel, limit))
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Running units.

#[repr(C)]
struct Timeval {
    sec: i64,
    usec: i64,
}
#[repr(C)]
struct Rusage {
    utime: Timeval,
    stime: Timeval,
    maxrss: i64,
    rest: [i64; 13],
}
extern "C" {
    fn wait4(pid: i32, status: *mut i32, options: i32, ru: *mut Rusage) -> i32;
    fn kill(pid: i32, sig: i32) -> i32;
    #[cfg(not(target_os = "linux"))]
    fn getuid() -> u32;
}

/// Runs one process in `dir` and waits for it. With `timeout_ms`, a process still running at the limit is killed
/// (SIGKILL) and reported as `timed_out`. The watchdog thread kills only while the main thread is still in `wait4`
/// (the child is not yet reaped), so the pid cannot have been reused by then.
pub(crate) fn run_process(mut cmd: Command, dir: &Path, timeout_ms: Option<u64>) -> Result<Raw, String> {
    cmd.current_dir(dir).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let t = Instant::now();
    let mut child = cmd.spawn().map_err(|e| format!("cannot run: {}", e))?;
    let mut so = child.stdout.take().ok_or("no stdout")?;
    let mut se = child.stderr.take().ok_or("no stderr")?;
    let pid = child.id() as i32;
    // Dropping `done` (after wait4) tells the watchdog the child has ended.
    let (done, done_rx) = std::sync::mpsc::channel::<()>();
    let watchdog = timeout_ms.map(|ms| {
        std::thread::spawn(move || match done_rx.recv_timeout(std::time::Duration::from_millis(ms)) {
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                unsafe { kill(pid, 9) };
                true
            }
            _ => false,
        })
    });
    let h_out = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = std::io::Read::read_to_end(&mut so, &mut b);
        b
    });
    let h_err = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = std::io::Read::read_to_end(&mut se, &mut b);
        b
    });
    let mut status: i32 = 0;
    let mut ru = Rusage { utime: Timeval { sec: 0, usec: 0 }, stime: Timeval { sec: 0, usec: 0 }, maxrss: 0, rest: [0; 13] };
    // The child is reaped here, not through `Child::wait`, to get its own resource usage.
    let r = unsafe { wait4(pid, &mut status, 0, &mut ru) };
    let wall_us = t.elapsed().as_micros() as u64;
    drop(done);
    let killed = watchdog.map_or(false, |h| h.join().unwrap_or(false));
    let out = h_out.join().unwrap_or_default();
    let err = h_err.join().unwrap_or_default();
    if r < 0 {
        return Err("wait4 failed".to_string());
    }
    let code = if status & 0x7f == 0 { (status >> 8) & 0xff } else { 128 + (status & 0x7f) };
    Ok(Raw {
        code,
        stdout: String::from_utf8_lossy(&out).to_string(),
        stderr: String::from_utf8_lossy(&err).to_string(),
        wall_us,
        // ru_maxrss is kilobytes on Linux and bytes on macOS
        rss_kb: Some(if cfg!(target_os = "macos") { ru.maxrss.max(0) as u64 / 1024 } else { ru.maxrss.max(0) as u64 }),
        ops: None,
        timed_out: if killed { timeout_ms } else { None },
        units: Vec::new(),
    })
}

/// A private scratch directory of the runner (`caiman-test-<pid>-<nanos>`), removed when this value is dropped: on the normal end, on an
/// early return through `?` and on a panic (the profile sets no `panic = "abort"`). A SIGKILL, an abort or an OOM kill skips destructors;
/// `sweep_dead` of the next start removes what such a run left (lane 478, ref, DECISIONS 117.478). It derefs to the path.
pub(crate) struct TempRoot {
    path: PathBuf,
    _lock: Option<std::fs::File>,
}

impl std::ops::Deref for TempRoot {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for TempRoot {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        if let Some(lf) = self._lock.take() {
            let _ = lf.unlock();
        }
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A private scratch directory: a fresh name, created in one step with mode 0700 (it fails rather than reuse a path),
/// guarded by an advisory `flock` on `.lock` so a reused pid or another pid namespace never breaks liveness.
/// The directories of runs that no longer exist are swept first.
pub(crate) fn temp_root() -> Result<TempRoot, String> {
    let base = std::env::var_os("TMPDIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp"));
    temp_root_in(&base)
}

/// `temp_root` under an explicit base directory (the unit tests of lane 478 use one of their own).
pub(crate) fn temp_root_in(base: &Path) -> Result<TempRoot, String> {
    use std::io::Write;
    use std::os::unix::fs::DirBuilderExt;
    sweep_dead(base);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let dir = base.join(format!("caiman-test-{}-{}", std::process::id(), nanos));
    std::fs::DirBuilder::new().mode(0o700).create(&dir).map_err(|e| format!("cannot create {}: {}", dir.display(), e))?;
    let mut tmp = TempRoot { path: dir, _lock: None };
    let lock_path = tmp.path.join(".lock");
    let mut lock_file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&lock_path)
        .map_err(|e| format!("cannot create {}: {}", lock_path.display(), e))?;
    lock_file.try_lock().map_err(|e| format!("cannot lock {}: {}", lock_path.display(), e))?;
    let _ = lock_file.write_all(b"1");
    tmp._lock = Some(lock_file);
    Ok(tmp)
}

/// The pid of a directory name `caiman-test-<digits>-<digits>`, nothing else (lane 478, D2).
fn scratch_name_pid(name: &str) -> Option<u64> {
    let (pid, nanos) = name.strip_prefix("caiman-test-")?.split_once('-')?;
    let digits = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
    if !digits(pid) || !digits(nanos) {
        return None;
    }
    pid.parse::<u64>().ok().filter(|p| *p > 0)
}

/// Removes the `caiman-test-<pid>-<nanos>` directories of `base` whose run is dead (lane 478, D2, ref, ref).
/// When `<dir>/.lock` is an initialized regular file owned by the current user, advisory `try_lock()` decides liveness:
/// a held lock keeps the directory even across pid namespaces (`pid_alive` false), and an unlocked file is swept even
/// if the pid was reused (`pid_alive` true). Legacy lockless directories fall back to `pid_alive(pid)`.
fn sweep_dead(base: &Path) {
    use std::os::unix::fs::MetadataExt;
    let Some(me) = current_uid() else { return };
    let Ok(rd) = std::fs::read_dir(base) else { return };
    for e in rd.flatten() {
        let name = e.file_name();
        let Some(pid) = name.to_str().and_then(scratch_name_pid) else { continue };
        let path = e.path();
        let Ok(m) = std::fs::symlink_metadata(&path) else { continue };
        if !m.file_type().is_dir() || m.uid() != me {
            continue;
        }
        let lock_path = path.join(".lock");
        let held_lock = match std::fs::symlink_metadata(&lock_path) {
            Ok(lm) if lm.file_type().is_file() && lm.uid() == me && lm.len() > 0 => {
                let Ok(lf) = std::fs::OpenOptions::new().read(true).open(&lock_path) else { continue };
                match lf.try_lock() {
                    Ok(()) => Some(lf),
                    Err(_) => continue,
                }
            }
            _ => {
                if pid_alive(pid) {
                    continue;
                }
                None
            }
        };
        let _ = std::fs::remove_dir_all(&path);
        if let Some(lf) = held_lock {
            let _ = lf.unlock();
        }
    }
}

/// The uid of this process, read from `/proc/self` (None without `/proc`: nothing is removed).
#[cfg(target_os = "linux")]
fn current_uid() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self").map(|m| m.uid()).ok()
}

/// Whether `/proc/<pid>` exists.
#[cfg(target_os = "linux")]
fn pid_alive(pid: u64) -> bool {
    Path::new("/proc").join(pid.to_string()).exists()
}

/// Outside Linux there is no `/proc`: the uid comes from `getuid`.
#[cfg(not(target_os = "linux"))]
fn current_uid() -> Option<u32> {
    Some(unsafe { getuid() })
}

/// Outside Linux a pid is alive when `kill(pid, 0)` succeeds or fails with EPERM (it exists, owned by someone else).
#[cfg(not(target_os = "linux"))]
fn pid_alive(pid: u64) -> bool {
    let Ok(p) = i32::try_from(pid) else { return true };
    unsafe { kill(p, 0) == 0 || std::io::Error::last_os_error().raw_os_error() == Some(1) }
}

fn run_interp(prog: &Program, id: usize, seed: Option<u64>, timeout_ms: u64) -> Raw {
    let t = Instant::now();
    let deadline = t + std::time::Duration::from_millis(timeout_ms);
    let out = crate::interp::run_unit_until(prog, seed.map(SimConfig::new), vec![id.to_string()], Some(deadline));
    let wall_us = t.elapsed().as_micros() as u64;
    // the private eprint entries of the trace are the C engine's stderr, not its stdout (lane 478, ref, D3)
    let mut stdout = out.trace.iter().filter(|l| !l.starts_with(crate::interp::EPRINT_MARK)).map(String::as_str).collect::<Vec<_>>().join("\n");
    stdout.push('\n');
    let mut stderr = String::new();
    let code = match (&out.error, out.exit_status) {
        (Some(e), _) => {
            stderr = format!("error: {}\n", e);
            1
        }
        (None, Some(c)) => (c & 0xff) as i32,
        (None, None) => 0,
    };
    let timed_out = if out.timed_out { Some(timeout_ms) } else { None };
    Raw { code, stdout, stderr, wall_us, rss_kb: None, ops: Some(out.ops), timed_out, units: out.units }
}

/// The optimisation level of the runner's C builds: `-O0`, or `CAIMAN_TEST_OPT` (`-O1`, `-O2`, `-O3`; lane 131 runs its
/// `each` rows under gcc -O2 with it).
fn cc_opt() -> String {
    match std::env::var("CAIMAN_TEST_OPT") {
        Ok(v) if matches!(v.as_str(), "-O0" | "-O1" | "-O2" | "-O3") => v,
        _ => "-O0".to_string(),
    }
}

fn compile_c_args_from(sanitize: bool, caller_cflags: Option<&str>, default_opt: &str) -> Result<Vec<String>, String> {
    let base = caller_cflags
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or(default_opt);
    let mut args = crate::split_cflags(base)?;
    crate::with_fp_pin_args(&mut args, include_str!("../../tools/fp_cflags.txt").trim());
    if sanitize {
        args.extend(["-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=undefined"].map(str::to_string));
    } else {
        args.push("-w".to_string());
    }
    Ok(args)
}

/// `link` is `pkg::link_args` of the file's packages (lane 302, ref): the `c_sources` and `-l` flags of its `[foreign.X]` sections, then `-lm`.
fn compile_c(c_text: &str, dir: &Path, tag: &str, sanitize: bool, link: &[String]) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {}", dir.display(), e))?;
    let c_path = dir.join(format!("{}.c", tag));
    let bin = dir.join(tag);
    std::fs::write(&c_path, c_text).map_err(|e| format!("cannot write {}: {}", c_path.display(), e))?;
    let mut cc = Command::new("cc");
    let opt = cc_opt();
    let caller = std::env::var("CAIMAN_CFLAGS").ok();
    cc.args(compile_c_args_from(sanitize, caller.as_deref(), &opt)?);
    cc.arg("-o").arg(&bin).arg(&c_path).args(link);
    let out = cc.output().map_err(|e| format!("cannot run cc: {}", e))?;
    if out.status.success() {
        Ok(bin)
    } else {
        Err(format!("cc failed: {}", String::from_utf8_lossy(&out.stderr).lines().take(5).collect::<Vec<_>>().join(" / ")))
    }
}

/// Runs the units of one C binary, `jobs` at a time, each in its own process with a `timeout_ms` limit. With `perf`
/// the runtime counts instructions and cycles itself (CAIMAN_PERF=1; no `perf stat` wrapper, lane 144 R2). The runner's `seed`
/// reaches every child as CAIMAN_SEED (lane 364, DECISIONS 117.364 D1); without one the variable is removed, so a CAIMAN_SEED in
/// the caller's shell never seeds a run that did not ask for it.
fn run_c_units_seeded(bin: &Path, ids: &[usize], jobs: usize, perf: bool, seed: Option<u64>, timeout_ms: u64, work: &Path) -> Vec<Result<Raw, String>> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<Result<Raw, String>>>> = Mutex::new((0..ids.len()).map(|_| None).collect());
    std::thread::scope(|s| {
        for _ in 0..jobs.min(ids.len().max(1)) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                if i >= ids.len() {
                    break;
                }
                let dir = work.join(format!("u{}", ids[i]));
                let _ = std::fs::create_dir_all(&dir);
                let mut cmd = Command::new(bin);
                cmd.arg(ids[i].to_string());
                cmd.env("CAIMAN_STATS", "1");
                match seed {
                    Some(n) => cmd.env("CAIMAN_SEED", n.to_string()),
                    None => cmd.env_remove("CAIMAN_SEED"),
                };
                if perf {
                    cmd.env("CAIMAN_PERF", "1");
                }
                // the unit records go to a file of the unit's directory (`__unit`, lane 144 R3); the trace (CAIMAN_TRACE=on, the
                // quiet default of lane 044 would hide the stop text on stderr) carries the `fails: msg` stop line
                cmd.env("CAIMAN_TRACE", "on");
                let units_path = dir.join("units.rec");
                cmd.env("CAIMAN_UNIT_OUT", &units_path);
                let r = run_process(cmd, &dir, Some(timeout_ms)).and_then(|mut raw| {
                    raw.units = read_units(&units_path)?;
                    Ok(raw)
                });
                let _ = std::fs::remove_dir_all(&dir);
                results.lock().unwrap()[i] = Some(r);
            });
        }
    });
    results.into_inner().unwrap().into_iter().map(|r| r.unwrap_or_else(|| Err("not run".to_string()))).collect()
}

// ---------------------------------------------------------------------------------------------------------------
// Output.

pub(crate) fn json_str(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn opt_num(v: Option<u64>) -> String {
    v.map_or("null".to_string(), |n| n.to_string())
}

/// The codes a compile-fail file asserts: the header code and the carets' codes, sorted and deduplicated (lane 040: the
/// matrix attributes a passing record to the rules those codes enforce).
fn compile_fail_codes(file: &str) -> BTreeSet<String> {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let mut out = BTreeSet::new();
    if let Some(c) = text.lines().next().and_then(|h| h.trim_start().strip_prefix("// expect: compile")).map(|s| s.trim()) {
        if !c.is_empty() {
            out.insert(c.to_string());
        }
    }
    for l in text.lines() {
        if let Some(r) = l.trim_start().strip_prefix("//").map(|r| r.trim_start()) {
            if r.starts_with('^') {
                if let Some(c) = r.trim_start_matches('^').split_whitespace().next() {
                    out.insert(c.to_string());
                }
            }
        }
    }
    out
}

/// The JSON line of one unit and engine. Field names and units are the interface of DECISIONS 103.46: `wall_us` is
/// microseconds, sizes are bytes, `peak_rss_kb` is kilobytes; a field the engine cannot measure is `null`.
fn json_line(u: &UnitInfo, o: &Outcome, seed: u64, agree: Option<bool>) -> String {
    let st = |k: &str| o.stats.get(k).copied();
    let frames = match (st("frames_spawn"), st("frames_call")) {
        (Some(a), Some(b)) => Some(a + b),
        _ => None,
    };
    let reached = u.reached.iter().map(|s| json_str(s)).collect::<Vec<_>>().join(",");
    let codes = if u.kind == Kind::CompileFail { compile_fail_codes(&u.file).iter().map(|c| json_str(c)).collect::<Vec<_>>().join(",") } else { String::new() };
    let failures = o
        .failures
        .iter()
        .map(|f| {
            let vals = f.values.iter().map(|(l, v)| format!("[{},{}]", json_str(l), json_str(v))).collect::<Vec<_>>().join(",");
            format!("{{\"line\":{},\"check\":{},\"values\":[{}]}}", f.line, json_str(&f.src), vals)
        })
        .collect::<Vec<_>>()
        .join(",");
    // the resource assertions (lane 144 R4): `not measured` on the interpreter, pass or fail on the C engine
    let expect = o
        .resource
        .iter()
        .map(|r| {
            let result = match r.ok {
                None if !r.value.is_empty() => "not counted",
                None => "not measured",
                Some(true) => "pass",
                Some(false) => "fail",
            };
            format!("{{\"assert\":{},\"result\":\"{}\",\"measured\":{}}}", json_str(&r.assert), result, opt_num(r.measured))
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{{\"schema\":\"caiman-test/1\",\"unit\":{},\"file\":{},\"line\":{},\"name\":{},\"kind\":\"{}\",\"engine\":\"{}\",\"verdict\":\"{}\",\"seed\":{},\"reason\":{},\"reached\":[{}],\"codes\":[{}],\"agree\":{},\"failures\":[{}],\"expect\":[{}],\"wall_us\":{},\"allocs\":{},\"frees\":{},\"live\":{},\"bytes_new\":{},\"peak_live_bytes\":{},\"bytes_copied\":{},\"bytes_zeroed\":{},\"frames\":{},\"peak_rss_kb\":{},\"instructions\":{},\"cycles\":{},\"ops\":{}}}",
        json_str(&u.key()),
        json_str(&u.file),
        u.line,
        json_str(&u.name),
        u.kind.name(),
        o.engine,
        o.verdict.name(),
        seed,
        o.reason.as_deref().map_or("null".to_string(), json_str),
        reached,
        codes,
        agree.map_or("null".to_string(), |a| a.to_string()),
        failures,
        expect,
        o.wall_us,
        opt_num(st("allocs")),
        opt_num(st("frees")),
        opt_num(st("live")),
        opt_num(st("bytes_new")),
        opt_num(st("peak_live_bytes")),
        opt_num(st("bytes_copied")),
        opt_num(st("bytes_zeroed")),
        opt_num(frames),
        opt_num(o.rss_kb),
        opt_num(o.perf.map(|p| p.0)),
        opt_num(o.perf.map(|p| p.1)),
        opt_num(o.ops),
    )
}

fn failure_text(u: &UnitInfo, o: &Outcome, seed: Option<u64>) -> String {
    let name = escape_controls(&u.name);
    let head = match u.kind {
        Kind::Examples => format!("FAIL {}  {} examples", u.key(), u.subject.clone().unwrap_or_default()),
        _ => format!("FAIL {}  {}", u.key(), name),
    };
    let mut s = String::new();
    if o.verdict == Verdict::Todo {
        s.push_str(&format!("TODO {}  {}\n    {}\n", u.key(), name, escape_controls(&o.reason.clone().unwrap_or_default())));
    } else {
        s.push_str(head.trim_end());
        s.push('\n');
        if u.kind == Kind::Examples {
            s.push_str(&format!("    {}\n", name));
        }
        for f in &o.failures {
            if u.kind != Kind::Examples {
                s.push_str(&format!("    check {}   (line {})\n", escape_controls(&f.src), f.line));
            }
            let vals: Vec<(String, String)> = f.values.iter().map(|(l, v)| (escape_controls(l), escape_controls(v))).collect();
            let w = vals.iter().map(|(l, _)| l.chars().count()).max().unwrap_or(0);
            for (l, v) in &vals {
                s.push_str(&format!("      {:<w$} = {}\n", l, v, w = w));
            }
        }
        if let Some(r) = &o.reason {
            s.push_str(&format!("    {}\n", escape_controls_keep_newlines(r)));
        }
    }
    // the replay line selects this unit alone: `file:line`, or `file:line:index` on a line that holds several units
    let sel = match u.slot {
        Some(s) => format!("{}:{}:{}", u.file, u.line, s),
        None => format!("{}:{}", u.file, u.line),
    };
    let replay = format!("caiman test {}{}", sel, seed.map_or(String::new(), |s| format!(" --seed {}", s)));
    s.push_str(&format!("  replay: {}\n", replay));
    s
}

// ---------------------------------------------------------------------------------------------------------------
// Compile-fail files.

fn diag_code(d: &str) -> Option<String> {
    let first = d.lines().next()?;
    let i = first.find("error[")?;
    let rest = &first[i + 6..];
    Some(rest[..rest.find(']')?].to_string())
}

/// The number after the last `at line ` of the first line of a diagnostic: the digits, up to the first character that is not one,
/// so `... at line 7` and `... at line 7 of path/to/file.cm` (a package diagnostic, lane 560, ref) both give 7.
fn diag_line(d: &str) -> Option<usize> {
    let first = d.lines().next()?;
    let i = first.rfind("at line ")?;
    let rest = first[i + 8..].trim_start();
    let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// Whether the path a package diagnostic names is the checked file: the same file when both resolve on disk (against
/// cwd, `repo_root_of(checked)`, or ancestor directories of `checked` / cwd for repo-relative paths shown by `loader::shown_pkg_err`),
/// never matching bare `file_name()` across distinct directories or files.
fn same_file(named: &str, checked: &Path) -> bool {
    let named_path = Path::new(named);
    if let (Ok(a), Ok(b)) = (std::fs::canonicalize(named_path), std::fs::canonicalize(checked)) {
        return a == b;
    }
    if let Ok(checked_canon) = std::fs::canonicalize(checked) {
        if named_path.is_relative() {
            let repo_root = repo_root_of(checked);
            if let Ok(a) = std::fs::canonicalize(repo_root.join(named_path)) {
                return a == checked_canon;
            }
            for anc in checked_canon.ancestors().skip(1) {
                if let Ok(a) = std::fs::canonicalize(anc.join(named_path)) {
                    return a == checked_canon;
                }
            }
            if let Ok(cwd) = std::env::current_dir() {
                for anc in cwd.ancestors().skip(1) {
                    if let Ok(a) = std::fs::canonicalize(anc.join(named_path)) {
                        return a == checked_canon;
                    }
                }
            }
        }
        return named_path.components().count() > 1 && checked_canon.ends_with(named_path);
    }
    named_path == checked
}

/// The file a package diagnostic names: the text after `at line N of ` on its first line (`None` for a diagnostic that ends
/// at the number, as the front end's do). Its number is that file's own line, not a line of the joined program.
fn diag_file(d: &str) -> Option<&str> {
    let first = d.lines().next()?;
    let i = first.rfind("at line ")?;
    let rest = first[i + 8..].trim_start();
    let rest = rest.trim_start_matches(|c: char| c.is_ascii_digit());
    rest.strip_prefix(" of ").map(str::trim).filter(|f| !f.is_empty())
}

/// `// expect: compile E1413` on the first line, and optional caret lines (`//   ^ E1413`) that name the code expected on
/// the source line above. The column of a caret is recorded but not checked: diagnostics carry lines only.
fn run_compile_fail(path: &Path) -> (Outcome, Vec<(usize, String)>) {
    let t = Instant::now();
    // A parse or name-resolution diagnostic of the loader is the program's compile error, as a front-end one is; only a
    // file or package problem (`Fatal`) without an error code is an error of the unit.
    let (loaded, early) = match crate::loader::load_program(&path.to_string_lossy()) {
        Ok(x) => (Some(x), None),
        Err(crate::loader::LoadError::Diags(d)) => (None, Some(d)),
        // A package rule that carries an error code (`error[E1606]: ...`, one line each) is a compile error too (lane 359).
        Err(crate::loader::LoadError::Fatal(m)) if m.lines().next().is_some_and(|l| diag_code(l).is_some()) => (None, Some(m.lines().map(str::to_string).collect())),
        Err(e) => return (blank("front-end", Verdict::Error, &crate::diag::human_lines(&e.message())), vec![]),
    };
    let map = loaded.as_ref().map_or_else(crate::loader::display_map, |l| l.map.clone());
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let header = text.lines().next().unwrap_or("");
    let want_code = header.trim_start().strip_prefix("// expect: compile").map(|s| s.trim().to_string()).unwrap_or_default();
    // caret expectations: (source line, code)
    let mut carets: Vec<(usize, String)> = Vec::new();
    let mut last_src_line = 0usize;
    for (i, l) in text.lines().enumerate() {
        let t = l.trim_start();
        if let Some(rest) = t.strip_prefix("//") {
            let r = rest.trim_start();
            if r.starts_with('^') {
                let code = r.trim_start_matches('^').trim().to_string();
                if last_src_line > 0 && !code.is_empty() {
                    carets.push((last_src_line, code));
                }
                continue;
            }
        }
        if !t.is_empty() && !t.starts_with("//") {
            last_src_line = i + 1;
        }
    }
    let diags = match (loaded, early) {
        (_, Some(d)) => d,
        (Some(l), None) => crate::front_end_loaded(l.prog, &l.typed).err().unwrap_or_default(),
        (None, None) => Vec::new(),
    };
    let mut o = blank("front-end", Verdict::Pass, "");
    o.reason = None;
    o.wall_us = t.elapsed().as_micros() as u64;
    if diags.is_empty() {
        o.verdict = Verdict::Fail;
        o.reason = Some(format!("the program compiled; expected {}", want_code));
        return (o, carets);
    }
    let codes: BTreeSet<String> = diags.iter().filter_map(|d| diag_code(d)).collect();
    if !want_code.is_empty() && !codes.contains(&want_code) {
        o.verdict = Verdict::Fail;
        o.reason = Some(format!("expected {}, got: {}", want_code, diags.iter().map(|d| d.lines().next().unwrap_or("").to_string()).collect::<Vec<_>>().join(" / ")));
    }
    for (sline, code) in &carets {
        let exp = map.iter().position(|(f, l)| *l == *sline && f.ends_with(&*path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default())).map(|i| i + 1);
        // `^ E1413 text`: the code, then optionally text the message must contain
        let (code, text) = match code.split_once(char::is_whitespace) {
            Some((c, t)) => (c, t.trim()),
            None => (code.as_str(), ""),
        };
        // A package diagnostic (`at line N of <file>`) carries the file's own line and the file's path: the caret matches when
        // its source line is N and the path is this file's. Any other diagnostic carries a line of the joined program,
        // which the loader's map gives for the caret's line.
        let hit = diags.iter().any(|d| {
            if diag_code(d).as_deref() != Some(code) || !d.contains(text) {
                return false;
            }
            match diag_file(d) {
                Some(f) => diag_line(d) == Some(*sline) && same_file(f, path),
                None => exp.is_some() && diag_line(d) == exp,
            }
        });
        if !hit {
            o.verdict = Verdict::Fail;
            let got = diags.iter().map(|d| d.lines().next().unwrap_or("").to_string()).collect::<Vec<_>>().join(" / ");
            let prev = o.reason.take().map(|r| format!("{}; ", r)).unwrap_or_default();
            o.reason = Some(format!("{}caret at line {} expected {}; got: {}", prev, sline, code, got));
        }
    }
    (o, carets)
}

// ---------------------------------------------------------------------------------------------------------------
// The run.

struct FileRun {
    units: Vec<(UnitInfo, Vec<Outcome>)>,
}

struct Selected {
    job_index: usize,
    units: Vec<UnitInfo>,
}

/// What `--changed` reaches: whole files (`files`, reached by their tests as before) and runner units (`units`, canonical
/// `file:line` keys) of the core pieces and rules that a change touches. A changed file that maps to a piece or rule
/// gives units only; a changed file that maps to none gives a whole-file reach.
#[derive(Default)]
struct ChangedSet {
    files: BTreeSet<PathBuf>,
    units: BTreeSet<String>,
    /// The changed lines of each `.cm` file: the runner's own reach through calls (lane 186, `changed_reach.rs`) adds
    /// the units that reach a changed function through other functions, and drops the whole-file reach of a file
    /// whose changed lines all lie in functions.
    hunks: crate::changed_reach::Hunks,
}

/// The selectors of one run: `--changed` (when given) and the units of `--piece/--rule/--code` (intersected).
struct Filter {
    changed: Option<ChangedSet>,
    select: Option<BTreeSet<String>>,
}

/// The repository root of the matrix helper: the nearest directory above the current one that has tools/matrix_gen.py.
fn matrix_root() -> Option<PathBuf> {
    let mut dir = std::env::current_dir().ok()?;
    loop {
        if dir.join("tools/matrix_gen.py").is_file() {
            return Some(dir);
        }
        dir = dir.parent()?.to_path_buf();
    }
}

/// `python3 tools/matrix_gen.py ARGS` run in the repository; stdout, or stderr as the error.
fn run_matrix(root: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("python3")
        .arg(root.join("tools/matrix_gen.py"))
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run python3 tools/matrix_gen.py: {}", e))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim_end().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// A path as the selectors compare it: canonical when it exists, as given otherwise.
fn canonical(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// The canonical selector key of a unit (`UnitInfo::key` with the file made canonical).
fn canon_key(file: &Path, line: usize, slot: Option<usize>) -> String {
    canon_id(&canonical(file).to_string_lossy(), line, slot)
}

/// Unit keys (`file:line` or `file:line:index`, repository-relative as the index writes them) of matrix helper output, as
/// canonical keys.
fn parse_keys(root: &Path, text: &str) -> BTreeSet<String> {
    text.lines().filter_map(|l| unit_key(root, l.trim())).collect()
}

/// A unit id split into its file, line and index. The index is the last number when the id has two numbers after the
/// file (`file:line:index`); a file name with no digits after its colon is `file:line`.
fn split_id(key: &str) -> Option<(&str, usize, Option<usize>)> {
    let (rest, last) = key.rsplit_once(':')?;
    let last: usize = last.parse().ok()?;
    if let Some((file, line)) = rest.rsplit_once(':') {
        if let Ok(line) = line.parse::<usize>() {
            return Some((file, line, Some(last)));
        }
    }
    Some((rest, last, None))
}

fn unit_key(root: &Path, key: &str) -> Option<String> {
    let (file, line, slot) = split_id(key)?;
    Some(canon_key(&root.join(file), line, slot))
}

/// Matrix helper `--changed-units` output (`unit KEY` and `file PATH` lines) as a ChangedSet.
fn parse_changed(root: &Path, text: &str) -> ChangedSet {
    let mut set = ChangedSet::default();
    for l in text.lines() {
        if let Some(k) = l.strip_prefix("unit ") {
            set.units.extend(unit_key(root, k));
        } else if let Some(f) = l.strip_prefix("file ") {
            set.files.insert(root.join(f));
        }
    }
    set
}

fn dir_is_git_ignored(top: &Path, dir: &Path) -> bool {
    let top_can = std::fs::canonicalize(top).unwrap_or_else(|_| top.to_path_buf());
    let dir_can = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    Command::new("git")
        .current_dir(&top_can)
        .args(["check-ignore", "-q"])
        .arg(&dir_can)
        .status()
        .is_ok_and(|s| s.success())
}

fn collect_cm_under(dir: &Path, out: &mut BTreeSet<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            let name = e.file_name();
            let s = name.to_string_lossy();
            if matches!(s.as_ref(), "target" | "scratch" | ".git" | ".caiman") {
                continue;
            }
            collect_cm_under(&p, out);
        } else if p.extension().is_some_and(|x| x == "cm") {
            out.insert(p);
        }
    }
}

fn ignored_scan_root(top: &Path) -> Option<PathBuf> {
    let cwd = std::env::current_dir().ok()?;
    if !dir_is_git_ignored(top, &cwd) {
        return None;
    }
    if let Some(mroot) = matrix_root() {
        if dir_is_git_ignored(top, &mroot) {
            return Some(mroot);
        }
    }
    Some(cwd)
}

/// The changed set of `--changed`: by piece and rule through the matrix helper; the whole-file reach of every changed file
/// when the helper is unavailable or fails.
fn changed_set(since: Option<&str>) -> Result<ChangedSet, String> {
    let all = changed_files(since)?;
    let top = git_top();
    if let Some(ref t) = top {
        if ignored_scan_root(t).is_some() {
            return Ok(ChangedSet { files: all, units: BTreeSet::new(), hunks: Default::default() });
        }
    }
    let hunks = match top {
        Some(top) => crate::changed_reach::changed_hunks(&top, since.unwrap_or("HEAD")).unwrap_or_default(),
        None => Default::default(),
    };
    let fallback = ChangedSet { files: all, units: BTreeSet::new(), hunks: Default::default() };
    let Some(root) = matrix_root() else { return Ok(fallback) };
    match run_matrix(&root, &["--changed-units", "--since", since.unwrap_or("HEAD")]) {
        Ok(text) => Ok(ChangedSet { hunks, ..parse_changed(&root, &text) }),
        Err(_) => Ok(fallback),
    }
}

fn git_top() -> Option<PathBuf> {
    let out = Command::new("git").args(["rev-parse", "--show-toplevel"]).output().ok()?;
    out.status.success().then(|| PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()))
}

/// `--changed` reach through calls in one loaded file (lane 186, ref): the canonical keys of its units that reach a
/// changed function directly or through other functions, and the files whose changed lines all lie in functions (those
/// are reached by unit, not as a whole). Nothing when no `.cm` line changed.
fn reach_by_calls(prog: &Program, map: &crate::allocs::LineMap, root: &Path, hunks: &crate::changed_reach::Hunks, infos: &[UnitInfo], job: &Path) -> (BTreeSet<String>, BTreeSet<PathBuf>) {
    use crate::changed_reach::prog_reach;
    if hunks.is_empty() {
        return (BTreeSet::new(), BTreeSet::new());
    }
    let pr = prog_reach(prog, map, root, hunks);
    let mut keys = BTreeSet::new();
    for u in infos {
        let Some(roots) = unit_roots(prog, u) else { continue };
        if pr.hits(&roots) {
            keys.insert(canon_key(job, u.line, u.slot));
        }
    }
    (keys, pr.mapped)
}

/// The names a unit's body uses that may be functions (calls, spawns, method names, plain names): a test's body, or the subject
/// of an examples row with its cells and expected value. None for a compile_fail file (its own job, not loaded here).
fn unit_roots(prog: &Program, u: &UnitInfo) -> Option<BTreeSet<String>> {
    use crate::changed_reach::{names_of_block, names_of_expr};
    Some(match u.kind {
        Kind::Test => prog.tests.get(u.at.0).map(|t| names_of_block(&t.body)).unwrap_or_default(),
        Kind::Examples => {
            let mut r: BTreeSet<String> = u.subject.iter().cloned().collect();
            if let Some(row) = prog.examples.get(u.at.0).and_then(|d| d.rows.get(u.at.1)) {
                for c in &row.cells {
                    r.extend(names_of_expr(c));
                }
                if let parser::Want::Value(w) = &row.want {
                    r.extend(names_of_expr(w));
                }
            }
            r
        }
        Kind::CompileFail => return None,
    })
}

/// ref (lane 315 D6): the first `@foreign` function without a stand-in body that a unit reaches, by name, directly or through the
/// functions it calls (the same name walk as `--changed`, over `changed_reach::names_of_block`). The interpreter stops at such a
/// call, so the default run puts the unit on the C engine alone (`c-only`) instead of reporting an engine diff. A call the walk
/// cannot see (a trait method, a function value that is not named) leaves the unit as it was: both engines, and an engine diff.
fn stand_in_less_reached(roots: &BTreeSet<String>, calls: &BTreeMap<&str, BTreeSet<String>>, bare: &BTreeSet<&str>) -> Option<String> {
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut todo: Vec<&str> = roots.iter().map(String::as_str).collect();
    let mut found: Option<&str> = None;
    while let Some(n) = todo.pop() {
        if !seen.insert(n) {
            continue;
        }
        if bare.contains(n) && found.map_or(true, |f| n < f) {
            found = Some(n);
        }
        if let Some(next) = calls.get(n) {
            todo.extend(next.iter().map(String::as_str));
        }
    }
    found.map(str::to_string)
}

/// The units of `--piece/--rule/--code`, intersected; None when none was given. An unknown value is an error whose text is
/// the helper's stderr (the run does not start).
fn selector_units(sel: &[(String, String)]) -> Result<Option<BTreeSet<String>>, String> {
    if sel.is_empty() {
        return Ok(None);
    }
    let root = matrix_root().ok_or_else(|| "--piece, --rule and --code need tools/matrix_gen.py (run inside the repository)".to_string())?;
    let mut acc: Option<BTreeSet<String>> = None;
    for (kind, value) in sel {
        let text = run_matrix(&root, &["--select", kind, value])?;
        let keys = parse_keys(&root, &text);
        acc = Some(match acc {
            None => keys,
            Some(a) => a.intersection(&keys).cloned().collect(),
        });
    }
    Ok(acc)
}

fn changed_files(since: Option<&str>) -> Result<BTreeSet<PathBuf>, String> {
    let top = Command::new("git").args(["rev-parse", "--show-toplevel"]).output().map_err(|e| format!("git: {}", e))?;
    if !top.status.success() {
        return Err("--changed needs a git checkout".to_string());
    }
    let top = PathBuf::from(String::from_utf8_lossy(&top.stdout).trim());
    let mut set = BTreeSet::new();
    let base = since.unwrap_or("HEAD");
    if base.starts_with('-') {
        return Err(format!("--since expects a commit, got `{}`", base));
    }
    if let Some(scan_root) = ignored_scan_root(&top) {
        collect_cm_under(&scan_root, &mut set);
        return Ok(set);
    }
    for args in [vec!["diff", "--name-only", base], vec!["ls-files", "--others", "--exclude-standard"]] {
        let out = Command::new("git").current_dir(&top).args(&args).output().map_err(|e| format!("git: {}", e))?;
        if !out.status.success() {
            return Err(format!("git {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()));
        }
        for l in String::from_utf8_lossy(&out.stdout).lines() {
            if !l.is_empty() {
                set.insert(top.join(l));
            }
        }
    }
    Ok(set)
}

fn run_once(o: &Opts, watch_files: &mut BTreeSet<PathBuf>) -> Result<bool, String> {
    let start = Instant::now();
    // 1. files
    let mut files: Vec<PathBuf> = Vec::new();
    for (p, _) in &o.paths {
        if !p.exists() {
            return Err(format!("no such path: {}", p.display()));
        }
        collect(p, p.is_file(), &mut files);
    }
    files.sort();
    files.dedup();
    let jobs: Vec<FileJob> = files
        .into_iter()
        .map(|p| {
            let text = std::fs::read_to_string(&p).unwrap_or_default();
            let kind = if is_compile_fail(&text) { FileKind::CompileFail } else { FileKind::Tests };
            FileJob { display: shown(&p), path: p, kind }
        })
        .collect();
    let line_sel: Option<usize> = o.paths.iter().find_map(|(_, l)| *l);
    let path_sel_file: Option<PathBuf> = o.paths.iter().find(|(_, l)| l.is_some()).map(|(p, _)| p.clone());

    let mut filter = Filter {
        changed: if o.changed { Some(changed_set(o.since.as_deref())?) } else { None },
        select: selector_units(&o.select)?,
    };
    let failed_keys: BTreeSet<String> = if o.failed { read_lines("failed.txt").into_iter().collect() } else { BTreeSet::new() };
    let times: BTreeMap<String, u64> = read_lines("times.tsv")
        .into_iter()
        .filter_map(|l| {
            let (k, v) = l.rsplit_once('\t')?;
            Some((k.to_string(), v.parse().ok()?))
        })
        .collect();

    // 2. enumerate and select
    struct Parsed {
        prog: Program,
        /// The foreign libraries of the file's packages, filtered per unit after pruning.
        libs: Vec<crate::pkg::ForeignLib>,
        /// The entry package's manifest `stack_mb` of this file: the loads of all files come before the builds, so each build sets it again (lane 560, ref).
        stack_mb: Option<u32>,
        infos: Vec<UnitInfo>,
        build_error: Option<String>,
        /// The expanded-text line map and this file's name in it (check lines are mapped back to the file's own lines).
        map: crate::allocs::LineMap,
        me: Rc<str>,
        /// The written `each` rows and the concrete rows they became (lane 131).
        groups: Vec<crate::each::Group>,
        /// What the package rules that need the types read (lane 499): the rewritten program of a job is checked with it.
        typed: crate::pkg::TypedCtx,
    }
    let mut parsed: Vec<Option<Parsed>> = Vec::new();
    let mut selected: Vec<Selected> = Vec::new();
    let mut cf_results: Vec<(UnitInfo, Outcome)> = Vec::new();
    let mut file_errors: Vec<(UnitInfo, Outcome)> = Vec::new();
    let want_kind = |k: Kind| o.kinds.is_empty() || o.kinds.iter().any(|x| x == k.name());
    for (ji, job) in jobs.iter().enumerate() {
        match job.kind {
            FileKind::CompileFail => {
                parsed.push(None);
                if !want_kind(Kind::CompileFail) {
                    continue;
                }
                watch_files.insert(job.path.clone());
                let name = job.path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                let info = UnitInfo { kind: Kind::CompileFail, file: job.display.clone(), line: 1, group_line: 1, end_line: usize::MAX, name, subject: None, at: (0, 0), reached: vec![], want_panics: None, slot: None, expect: vec![], leaks_ok: false, engine_pref: None };
                if !unit_selected(o, &info, line_sel, path_sel_file.as_deref(), &failed_keys, &times, &filter, &[job.path.clone()], &job.path) {
                    continue;
                }
                let (out, _) = run_compile_fail(&job.path);
                cf_results.push((info, out));
            }
            FileKind::Tests => {
                let loaded = match crate::loader::load_program(&job.path.to_string_lossy()) {
                    Ok(x) => x,
                    Err(e) => {
                        let parse = matches!(e, crate::loader::LoadError::Diags(_));
                        let info = UnitInfo { kind: Kind::Test, file: job.display.clone(), line: 1, group_line: 1, end_line: 1, name: if parse { "(parse)" } else { "(load)" }.to_string(), subject: None, at: (0, 0), reached: vec![], want_panics: None, slot: None, expect: vec![], leaks_ok: false, engine_pref: None };
                        file_errors.push((info, blank("front-end", Verdict::Error, &crate::diag::human_lines(&e.message()))));
                        parsed.push(None);
                        continue;
                    }
                };
                let map = loaded.map;
                let typed = loaded.typed;
                let libs = crate::pkg::foreign_libs(&loaded.world);
                let stack_mb = crate::pkg::entry_stack_mb(&loaded.world);
                let root = repo_root_of(&job.path);
                let mut reach: Vec<PathBuf> = map.iter().map(|(f, _)| root.join(&**f)).collect();
                reach.sort();
                reach.dedup();
                for r in &reach {
                    watch_files.insert(r.clone());
                }
                let mut prog = loaded.prog;
                // units defined in this file itself (not in files it includes)
                let canon = std::fs::canonicalize(&job.path).unwrap_or_else(|_| job.path.clone());
                let me: Rc<str> = canon.strip_prefix(&root).unwrap_or(&canon).to_string_lossy().replace('\\', "/").into();
                let own = |expanded_line: usize| map.get(expanded_line.saturating_sub(1)).map_or(false, |(f, _)| *f == me);
                let orig = |expanded_line: usize| map.get(expanded_line.saturating_sub(1)).map_or(expanded_line, |(_, l)| *l);
                // `each` rows become concrete rows (lane 131); a row that cannot be expanded is an error unit of its own
                let (groups, each_errs) = crate::each::expand(&mut prog, &me, o.seed.unwrap_or(0));
                for (_, r, msg) in each_errs.iter().filter(|(_, r, _)| own(r.line)) {
                    let name = each_run::template_text(r);
                    let info = UnitInfo { kind: Kind::Examples, file: job.display.clone(), line: orig(r.line), group_line: orig(r.line), end_line: orig(r.line), name, subject: None, at: (0, 0), reached: vec![], want_panics: None, slot: None, expect: vec![], leaks_ok: false, engine_pref: None };
                    if want_kind(Kind::Examples) && unit_selected(o, &info, line_sel, path_sel_file.as_deref(), &failed_keys, &times, &filter, &[job.path.clone()], &job.path) {
                        cf_results.push((info, blank("front-end", Verdict::Error, &crate::diag::human_lines(msg))));
                    }
                }
                let mut infos = Vec::new();
                // the file's own text: the header comments above its items (lane 144 R4)
                let file_text = std::fs::read_to_string(&job.path).unwrap_or_default();
                let file_lines: Vec<&str> = file_text.lines().collect();
                for (ti, t) in prog.tests.iter().enumerate() {
                    if !own(t.line) {
                        continue;
                    }
                    let header = match item_header(&file_lines, orig(t.line)) {
                        Ok(h) => h,
                        Err(msg) => {
                            let info = UnitInfo {
                                kind: Kind::Test,
                                file: job.display.clone(),
                                line: orig(t.line),
                                group_line: orig(t.line),
                                end_line: orig(t.line),
                                name: t.name.clone(),
                                subject: None,
                                at: (ti, 0),
                                reached: vec![],
                                want_panics: None,
                                slot: None,
                                expect: vec![],
                                leaks_ok: false,
                                engine_pref: None,
                            };
                            file_errors.push((info, blank("front-end", Verdict::Error, &msg)));
                            continue;
                        }
                    };
                    infos.push(UnitInfo {
                        kind: Kind::Test,
                        file: job.display.clone(),
                        line: orig(t.line),
                        group_line: orig(t.line),
                        end_line: orig(t.line),
                        name: t.name.clone(),
                        subject: None,
                        at: (ti, 0),
                        reached: testlower::reached_of_test(t),
                        want_panics: None,
                        slot: None,
                        expect: header.0.clone(),
                        leaks_ok: header.1,
                        engine_pref: header.2,
                    });
                }
                for (ei, d) in prog.examples.iter().enumerate() {
                    // an `examples` header applies to each of its rows
                    let header = match item_header(&file_lines, orig(d.line)) {
                        Ok(h) => h,
                        Err(msg) => {
                            let info = UnitInfo {
                                kind: Kind::Examples,
                                file: job.display.clone(),
                                line: orig(d.line),
                                group_line: orig(d.line),
                                end_line: orig(d.line),
                                name: d.func.clone(),
                                subject: Some(d.func.clone()),
                                at: (ei, 0),
                                reached: vec![],
                                want_panics: None,
                                slot: None,
                                expect: vec![],
                                leaks_ok: false,
                                engine_pref: None,
                            };
                            file_errors.push((info, blank("front-end", Verdict::Error, &msg)));
                            continue;
                        }
                    };
                    for (ri, r) in d.rows.iter().enumerate() {
                        if !own(r.line) {
                            continue;
                        }
                        infos.push(UnitInfo {
                            kind: Kind::Examples,
                            file: job.display.clone(),
                            line: orig(r.line),
                            group_line: orig(d.line),
                            end_line: orig(r.line),
                            name: testlower::row_text(r),
                            subject: Some(d.func.clone()),
                            at: (ei, ri),
                            reached: vec![d.func.clone()],
                            want_panics: match &r.want {
                                parser::Want::Panics(t) => Some(t.clone()),
                                _ => None,
                            },
                            slot: None,
                            expect: header.0.clone(),
                            leaks_ok: header.1,
                            engine_pref: header.2,
                        });
                    }
                }
                infos.sort_by_key(|i| i.line);
                // A line that holds more than one unit: each unit gets its position on the line (the id is file:line:index).
                let mut per_line: BTreeMap<usize, usize> = BTreeMap::new();
                for i in &infos {
                    *per_line.entry(i.line).or_insert(0) += 1;
                }
                let mut seen: BTreeMap<usize, usize> = BTreeMap::new();
                for info in infos.iter_mut() {
                    if per_line.get(&info.line).copied().unwrap_or(0) > 1 {
                        let n = seen.entry(info.line).or_insert(0);
                        info.slot = Some(*n);
                        *n += 1;
                    }
                }
                // A test is reachable from its first line to its last: up to the line before the next item (a test, or an
                // `examples` header), without the blank and comment lines that trail it.
                let src_lines: Vec<String> = std::fs::read_to_string(&job.path).map(|t| t.lines().map(|l| l.trim().to_string()).collect()).unwrap_or_default();
                let mut starts: Vec<usize> = infos.iter().map(|i| i.line.min(i.group_line)).collect();
                starts.sort();
                for info in infos.iter_mut() {
                    if info.kind == Kind::Test {
                        let next = starts.iter().find(|&&s| s > info.line).copied();
                        let mut end = next.map_or(src_lines.len(), |n| n - 1);
                        while end > info.line && src_lines.get(end - 1).map_or(false, |l| l.is_empty() || l.starts_with("//")) {
                            end -= 1;
                        }
                        info.end_line = end;
                    }
                }
                // `--changed`: the units that reach a changed function through calls, and the files that are no longer
                // reached as a whole (lane 186, ref)
                let mut file_reach = reach.clone();
                if let Some(ch) = filter.changed.as_mut() {
                    let (extra, mapped) = reach_by_calls(&prog, &map, &root, &ch.hunks, &infos, &job.path);
                    ch.units.extend(extra);
                    file_reach.retain(|r| !mapped.contains(&canonical(r)));
                }
                let sel: Vec<UnitInfo> = infos
                    .iter()
                    .filter(|i| want_kind(i.kind))
                    .filter(|i| unit_selected(o, i, line_sel, path_sel_file.as_deref(), &failed_keys, &times, &filter, &file_reach, &job.path))
                    .cloned()
                    .collect();
                parsed.push(Some(Parsed { prog, libs, stack_mb, infos, build_error: None, map: map.clone(), me: me.clone(), groups, typed }));
                if !sel.is_empty() {
                    selected.push(Selected { job_index: ji, units: sel });
                }
            }
        }
    }
    // shard over every selected unit, by a stable hash of the key
    if let Some((i, n)) = o.shard {
        for s in selected.iter_mut() {
            s.units.retain(|u| shard_of_key(&u.key(), n) == i);
        }
        selected.retain(|s| !s.units.is_empty());
        cf_results.retain(|(u, _)| shard_of_key(&u.key(), n) == i);
        // a parse, load or header error is a row of its own unit: it goes to the shard of that unit, like the rows above
        file_errors.retain(|(u, _)| shard_of_key(&u.key(), n) == i);
    }
    let _ = parsed.iter().map(|p| p.as_ref().map(|p| (&p.infos, &p.build_error)));

    if o.list {
        if let Some((u, out)) = file_errors.first() {
            return Err(format!("{}: {}", u.key(), out.reason.clone().unwrap_or_default()));
        }
        for s in &selected {
            for u in &s.units {
                println!("{}  {}  {}", u.kind.name(), u.key(), escape_controls(&u.name));
                for e in &u.expect {
                    println!("      expect {}: not measured (the interpreter has no counters; the C engine checks it)", e.text);
                }
            }
        }
        for (u, _) in &cf_results {
            println!("{}  {}  {}", u.kind.name(), u.key(), escape_controls(&u.name));
        }
        return Ok(true);
    }

    // 3. run
    // ref: a file that selected zero units (for example via `--shard 2/2`, `--kind examples`, or no units at all)
    // still runs the front-end checks (`typed_rules_of_main` + `front_end_loaded`) before being reported empty.
    let selected_jobs: BTreeSet<usize> = selected.iter().map(|s| s.job_index).collect();
    for (ji, job) in jobs.iter().enumerate() {
        if selected_jobs.contains(&ji) {
            continue;
        }
        let Some(Parsed { prog, infos, typed, .. }) = parsed[ji].as_ref() else { continue };
        // The file-level row is written by exactly one shard file: the one that owns the file's first unit (shard 1 when it
        // has none), so the merged index of N shard files equals the index of one unsharded run.
        if let Some((i, n)) = o.shard {
            if !owns_file_row(infos.first().map(|u| u.key()).as_deref(), i, n) {
                continue;
            }
        }
        let own = crate::typed_rules_of_main(prog, typed);
        let check = if own.is_empty() {
            let all_specs: Vec<UnitSpec> = infos
                .iter()
                .enumerate()
                .map(|(id, u)| UnitSpec {
                    id,
                    src: if u.kind == Kind::Test { Source::Test(&prog.tests[u.at.0]) } else { Source::Row(&prog.examples[u.at.0], &prog.examples[u.at.0].rows[u.at.1]) },
                })
                .collect();
            testlower::build(prog, &all_specs).and_then(|p| crate::front_end_loaded(p, typed).map(|_| ()).map_err(|d| d.join("\n")))
        } else {
            Err(own.join("\n"))
        };
        if let Err(msg) = check {
            let info = UnitInfo { kind: Kind::Test, file: job.display.clone(), line: 1, group_line: 1, end_line: 1, name: "(front-end)".to_string(), subject: None, at: (0, 0), reached: vec![], want_panics: None, slot: None, expect: vec![], leaks_ok: false, engine_pref: None };
            file_errors.push((info, blank("front-end", Verdict::Error, &crate::diag::human_lines(&msg))));
        }
    }
    let tmp = temp_root()?;
    // a test seam of lane 478 (C2, ref): fires in any build when given a non-empty value
    if panic_seam_enabled(std::env::var_os("CAIMAN_TEST_RUNNER_PANIC_AFTER_SCRATCH").as_deref()) {
        panic!("CAIMAN_TEST_RUNNER_PANIC_AFTER_SCRATCH is set");
    }
    let mut all: Vec<FileRun> = Vec::new();
    let mut each_rep = each_run::EachReport::default();
    let mut c_note: Option<String> = None;
    let mut c_only_notes: BTreeMap<String, String> = BTreeMap::new();
    for s in &selected {
        let job = &jobs[s.job_index];
        let Some(Parsed { prog, map, me, groups, libs, typed, stack_mb, infos, .. }) = parsed[s.job_index].as_ref() else { continue };
        crate::cgen::set_stack_mb(*stack_mb);
        let specs: Vec<UnitSpec> = s
            .units
            .iter()
            .enumerate()
            .map(|(id, u)| UnitSpec {
                id,
                src: if u.kind == Kind::Test { Source::Test(&prog.tests[u.at.0]) } else { Source::Row(&prog.examples[u.at.0], &prog.examples[u.at.0].rows[u.at.1]) },
            })
            .collect();
        // the written `main` is not in the built program: its package rules are checked first, on the file's own program (lane 499)
        let own = crate::typed_rules_of_main(prog, typed);
        let unselected_err = if own.is_empty() && s.units.len() < infos.len() {
            let sel_keys: BTreeSet<(u8, (usize, usize))> = s.units.iter().map(|u| (u.kind as u8, u.at)).collect();
            let rest: Vec<UnitSpec> = infos
                .iter()
                .filter(|u| !sel_keys.contains(&(u.kind as u8, u.at)))
                .enumerate()
                .map(|(id, u)| UnitSpec {
                    id,
                    src: if u.kind == Kind::Test { Source::Test(&prog.tests[u.at.0]) } else { Source::Row(&prog.examples[u.at.0], &prog.examples[u.at.0].rows[u.at.1]) },
                })
                .collect();
            if rest.is_empty() {
                None
            } else {
                testlower::build(prog, &rest)
                    .and_then(|mut p| crate::front_end_checks(&mut p, Some(typed)).map(|_| ()).map_err(|d| d.join("\n")))
                    .err()
            }
        } else {
            None
        };
        let built = if !own.is_empty() {
            Err(own.join("\n"))
        } else if let Some(err) = unselected_err {
            Err(err)
        } else {
            testlower::build(prog, &specs).and_then(|p| crate::front_end_loaded(p, typed).map(|(p, _)| p).map_err(|d| d.join("\n")))
        };
        let mut fr = FileRun { units: vec![] };
        // ref (lane 315 D6): units that reach a stand-in-less `@foreign` function run on the C engine alone in a default run
        let c_only: Vec<Option<String>> = if o.engine == Engine::Both {
            let bare: BTreeSet<&str> = prog.fns.iter().filter(|f| f.foreign_attr().is_some() && f.bodyless).map(|f| f.name.as_str()).collect();
            if bare.is_empty() {
                s.units.iter().map(|_| None).collect()
            } else {
                let mut calls: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
                for f in &prog.fns {
                    calls.entry(f.name.as_str()).or_default().extend(crate::changed_reach::names_of_block(&f.body));
                }
                s.units.iter().map(|u| unit_roots(prog, u).and_then(|r| stand_in_less_reached(&r, &calls, &bare))).collect()
            }
        } else {
            s.units.iter().map(|_| None).collect()
        };
        for (u, why) in s.units.iter().zip(&c_only) {
            if let Some(f) = why {
                c_only_notes.insert(u.key(), f.clone());
            }
        }
        match built {
            Err(msg) => {
                let msg = crate::diag::human_lines(&msg);
                for u in &s.units {
                    fr.units.push((u.clone(), vec![blank("front-end", Verdict::Error, &msg)]));
                }
            }
            Ok(checked) => {
                let pruned_checked = crate::cgen::prune_unreached(&checked);
                let eff_checked = pruned_checked.as_ref().unwrap_or(&checked);
                let unit_libs = crate::pkg::used_foreign_libs(libs, eff_checked);
                let unit_link = crate::pkg::link_args(&unit_libs);
                let unit_foreign_libs = foreign_lib_names(eff_checked);
                let mut per: Vec<Vec<Outcome>> = s.units.iter().map(|_| Vec::new()).collect();
                let run_any_interp = (0..s.units.len()).any(|id| c_only[id].is_none() && s.units[id].engine_pref != Some(Engine::C));
                if matches!(o.engine, Engine::Interp | Engine::Both) && run_any_interp {
                    let slim = if groups.is_empty() { None } else { Some(each_run::Slim::new(&checked)) };
                    for (id, u) in s.units.iter().enumerate() {
                        if c_only[id].is_some() || u.engine_pref == Some(Engine::C) {
                            continue;
                        }
                        let raw = match &slim {
                            Some(sl) => run_interp(&sl.unit(&checked, id), id, o.seed, o.timeout_ms),
                            None => run_interp(&checked, id, o.seed, o.timeout_ms),
                        };
                        per[id].push(with_resource(remap(judge("interp", u, raw), map, me), u, o.leaks));
                    }
                }
                let c_ids: Vec<usize> = (0..s.units.len())
                    .filter(|&id| o.engine == Engine::C || s.units[id].engine_pref != Some(Engine::Interp))
                    .collect();
                if matches!(o.engine, Engine::C | Engine::Both) && !c_ids.is_empty() {
                    match crate::cgen::emit_for_runner(&checked) {
                        Err(msg) => {
                            let msg = crate::diag::human_lines(&msg);
                            c_note = Some(format!("C engine skipped for {}: {}", job.display, msg));
                            for &id in &c_ids {
                                if o.engine == Engine::C || c_only[id].is_some() || s.units[id].engine_pref == Some(Engine::C) {
                                    per[id].push(blank("c", Verdict::Error, &msg));
                                }
                            }
                        }
                        Ok(text) => {
                            let dir = tmp.join(format!("f{}", s.job_index));
                            match compile_c(&text, &dir, "units", o.sanitize, &unit_link) {
                                Err(msg) => {
                                    // a program with a `@foreign` function cannot be tested in C without its link step, so a failed
                                    // build there is an ERROR naming the libraries, not a NOTE (lane 302, D1)
                                    let msg = if unit_foreign_libs.is_empty() { msg } else { format!("{} (the program declares @foreign functions of {}: check the manifest's [foreign.X] link and c_sources)", msg, unit_foreign_libs.join(", ")) };
                                    for &id in &c_ids {
                                        let mut out = blank("c", Verdict::Error, &msg);
                                        out.hard = !unit_foreign_libs.is_empty();
                                        per[id].push(out);
                                    }
                                }
                                Ok(bin) => {
                                    let raws = run_c_units_seeded(&bin, &c_ids, o.jobs, o.perf, o.seed, o.timeout_ms, &dir);
                                    for (id, r) in c_ids.into_iter().zip(raws) {
                                        match r {
                                            Ok(raw) => per[id].push(with_resource(remap(judge("c", &s.units[id], raw), map, me), &s.units[id], o.leaks)),
                                            Err(e) => per[id].push(blank("c", Verdict::Error, &e)),
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                for (u, outs) in s.units.iter().zip(per) {
                    fr.units.push((u.clone(), outs));
                }
                if !groups.is_empty() {
                    each_run::report(o, &job.path, prog, typed, groups, &fr.units, map, me, &tmp.join(format!("e{}", s.job_index)), &unit_link, &mut each_rep);
                }
            }
        }
        all.push(fr);
    }
    let _ = std::fs::remove_dir_all(&tmp);

    // 4. combine engines, report
    let mut json_out = String::new();
    let mut failing: Vec<String> = Vec::new();
    let (mut npass, mut nfail, mut ntodo, mut nerr, mut ndiff, mut ntimeout) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    let mut human = String::new();
    let (mut nconly, mut c_only_text) = (0usize, String::new());
    let mut wide = String::new();
    let seed = o.seed.unwrap_or(0);
    let mut total_allocs = 0u64;
    let mut times_new: BTreeMap<String, u64> = times.clone();
    let mut handle = |u: &UnitInfo, outs: &[Outcome]| {
        let mut verdict = outs.first().map_or(Verdict::Error, |x| x.verdict);
        let mut diff_note = String::new();
        if each_rep.diff.contains(&u.key()) {
            // the engines shrank a failing `each` row to different rows (lane 131)
            verdict = Verdict::Diff;
        } else if outs.iter().any(|x| x.verdict == Verdict::Timeout) {
            // a limit that one engine ran into is the unit's verdict (its output is cut off, so no engine diff is shown)
            verdict = Verdict::Timeout;
        } else if outs.len() == 2 && outs[0].verdict != Verdict::Error && outs[1].verdict != Verdict::Error {
            // the resource assertions are the C engine's alone: the engines are compared before them (`base`)
            let same = outs[0].base == outs[1].base && outs[0].stdout.trim_end() == outs[1].stdout.trim_end() && outs[0].units == outs[1].units;
            if !same {
                verdict = Verdict::Diff;
                diff_note = format!(
                    "    the engines disagree\n      interp: {} {}\n      c:      {} {}\n",
                    outs[0].verdict.name(),
                    first_line(&outs[0]),
                    outs[1].verdict.name(),
                    first_line(&outs[1])
                );
            }
        } else if outs.iter().any(|x| x.hard) {
            // the C build of a program with `@foreign` functions failed: the unit is an ERROR, never a half-test (lane 302, D1)
            verdict = Verdict::Error;
            diff_note = format!("    error: the C engine could not build this unit: {}\n", outs.iter().find(|x| x.hard).and_then(|x| x.reason.clone()).unwrap_or_default());
        } else if outs.len() == 2 && outs[1].verdict == Verdict::Error && outs[0].verdict != Verdict::Error {
            // the C side did not build; the interpreter's verdict stands and the reason is shown
            diff_note = format!("    note: the C engine did not run this unit: {}\n", outs[1].reason.clone().unwrap_or_default());
        }
        // a resource assertion or a leak that the C engine found fails the unit (its failure entries are shown)
        if verdict == Verdict::Pass && outs.iter().any(|x| x.verdict != x.base) {
            verdict = Verdict::Fail;
        }
        // both engines ran and neither errored: did their verdicts and output agree? (null when one engine ran)
        let agree = if outs.len() == 2 && outs[0].verdict != Verdict::Error && outs[1].verdict != Verdict::Error { Some(verdict != Verdict::Diff) } else { None };
        for out in outs {
            if let Some(c) = out.stats.get("allocs") {
                total_allocs += c;
            }
            json_out.push_str(&json_line(u, out, seed, agree));
            json_out.push('\n');
        }
        if let Some(f) = c_only_notes.get(&u.key()) {
            nconly += 1;
            c_only_text.push_str(&format!("NOTE {}  {}\n    c-only: the unit reaches the foreign function `{}`, which has no stand-in body, so it ran on the C engine alone\n", u.key(), escape_controls(&u.name), f));
        }
        match verdict {
            Verdict::Pass => npass += 1,
            Verdict::Fail => nfail += 1,
            Verdict::Todo => ntodo += 1,
            Verdict::Error => nerr += 1,
            Verdict::Diff => ndiff += 1,
            Verdict::Timeout => ntimeout += 1,
        }
        if !verdict.ok() {
            failing.push(u.key());
        }
        let wall = outs.iter().map(|x| x.wall_us).max().unwrap_or(0);
        times_new.insert(u.key(), wall / 1000);
        let first = &outs[0];
        let cs = outs.iter().find(|x| x.engine == "c");
        let src = cs.unwrap_or(first);
        wide.push_str(&format!(
            "{:<5} {:<28} {:>8} {:>7} {:>7} {:>6} {:>10} {:>10} {:>8}  {}\n",
            verdict.name().to_uppercase(),
            u.key(),
            format!("{:.1}ms", wall as f64 / 1000.0),
            src.stats.get("allocs").map_or("-".to_string(), |v| v.to_string()),
            src.stats.get("frees").map_or("-".to_string(), |v| v.to_string()),
            src.stats.get("live").map_or("-".to_string(), |v| v.to_string()),
            src.stats.get("peak_live_bytes").map_or("-".to_string(), |v| v.to_string()),
            src.stats.get("bytes_zeroed").map_or("-".to_string(), |v| v.to_string()),
            src.rss_kb.map_or("-".to_string(), |v| format!("{}K", v)),
            escape_controls(&u.name)
        ));
        // the resource assertions under the row: `not measured` when the C engine did not run the unit (lane 144 R4)
        for r in &src.resource {
            let result = match r.ok {
                None if !r.value.is_empty() => format!("{} (live {})", r.value, r.measured.map_or("-".to_string(), |m| m.to_string())),
                None => "not measured".to_string(),
                Some(ok) => format!("{} (measured {})", if ok { "pass" } else { "FAIL" }, r.measured.map_or("-".to_string(), |m| m.to_string())),
            };
            wide.push_str(&format!("      expect {}: {}\n", r.assert, result));
        }
        if !verdict.ok() && each_rep.suppress.contains(&u.key()) {
            // another failing row of the same `each` row carries the report
        } else if !verdict.ok() {
            let bad = outs.iter().find(|x| x.verdict == verdict).or_else(|| outs.iter().find(|x| !x.verdict.ok())).unwrap_or(first);
            let mut shown = bad.clone();
            shown.verdict = if verdict == Verdict::Diff { Verdict::Fail } else { verdict };
            let mut text = failure_text(u, &shown, o.seed);
            if verdict == Verdict::Diff {
                text = text.replacen("\n", &format!("\n{}", diff_note), 1);
            }
            human.push_str(&text);
            if let Some(t) = each_rep.extra.get(&u.key()) {
                human.push_str(t);
            }
        } else if !diff_note.is_empty() {
            human.push_str(&format!("NOTE {}  {}\n{}", u.key(), escape_controls(&u.name), diff_note));
        }
    };
    for fr in &all {
        for (u, outs) in &fr.units {
            handle(u, outs);
        }
    }
    for (u, out) in &cf_results {
        handle(u, std::slice::from_ref(out));
    }
    for (u, out) in &file_errors {
        handle(u, std::slice::from_ref(out));
    }
    human.push_str(&c_only_text);
    if let Some(n) = &c_note {
        human.push_str(&format!("NOTE {}\n", n));
    }
    let total = npass + nfail + ntodo + nerr + ndiff + ntimeout;
    // lane 484: a named file that holds no test, check or example block ran nothing, and a run that only did that says so
    let held: Vec<bool> = jobs
        .iter()
        .zip(&parsed)
        .map(|(job, p)| match (&job.kind, p) {
            (FileKind::Tests, Some(p)) => !p.infos.is_empty() || cf_results.iter().any(|(u, _)| u.file == job.display) || file_errors.iter().any(|(u, _)| u.file == job.display),
            _ => true,
        })
        .collect();
    let (unit_notes, no_units) = no_unit_notes(o, &jobs, &held, total);
    if o.json {
        for n in &unit_notes {
            eprintln!("{}", n);
        }
    } else {
        for n in &unit_notes {
            human.push_str(&format!("{}\n", n));
        }
    }
    let san = if o.sanitize { ", ASan+UBSan" } else { "" };
    let engines = match o.engine {
        Engine::Interp => "interp".to_string(),
        Engine::C => format!("c (cc {}{})", cc_opt(), san),
        Engine::Both => format!("interp+c (cc {}{})", cc_opt(), san),
    };
    let ok = nfail + nerr + ndiff + ntodo + ntimeout == 0;
    let summary = format!(
        "test result: {}. {} passed; {} failed; {} todo; {} errors; {} engine diffs; {}{} units, engines {}, {:.2}s{}{}",
        if no_units {
            "NO UNITS"
        } else if ok {
            "ok"
        } else {
            "FAILED"
        },
        npass,
        nfail,
        ntodo,
        nerr,
        ndiff,
        if nconly > 0 { format!("{} c-only; ", nconly) } else { String::new() },
        total,
        engines,
        start.elapsed().as_secs_f64(),
        if ntimeout > 0 { format!(", {} timeouts", ntimeout) } else { String::new() },
        if total_allocs > 0 { format!(", {} allocs (C)", total_allocs) } else { String::new() }
    );
    if o.json {
        print!("{}", json_out);
    } else {
        if o.wide {
            println!("{:<5} {:<28} {:>8} {:>7} {:>7} {:>6} {:>10} {:>10} {:>8}  {}", "", "unit", "wall", "allocs", "frees", "live", "peak_live", "zeroed", "rss", "name");
            print!("{}", wide);
        }
        print!("{}", human);
        print!("{}", each_rep.lines);
        println!("{}", summary);
    }
    if !each_rep.promote.is_empty() {
        print!("{}", each_run::promote(&each_rep.promote)?);
    }
    if let Some(f) = &o.out {
        std::fs::write(f, &json_out).map_err(|e| format!("cannot write {}: {}", f, e))?;
    }
    if total > 0 {
        write_state("failed.txt", &failing.join("\n"));
        let tt: String = times_new.iter().map(|(k, v)| format!("{}\t{}\n", k, v)).collect();
        write_state("times.tsv", &tt);
    }
    Ok(ok && !no_units)
}

/// Lane 484 (DECISIONS 117.484): the NOTE lines of the empty paths of a run, and whether the run is `NO UNITS`.
/// A named file that holds no unit gets a NOTE in every mode; a directory that found no unit gets one in an unfiltered run.
/// The verdict is `NO UNITS` only when the run is unfiltered, names at least one file and found no unit in total.
fn no_unit_notes(o: &Opts, jobs: &[FileJob], held: &[bool], total: usize) -> (Vec<String>, bool) {
    let mut notes = Vec::new();
    let named = |job: &FileJob| o.paths.iter().any(|(p, _)| p.is_file() && *p == job.path);
    for (job, h) in jobs.iter().zip(held) {
        if !h && named(job) {
            notes.push(format!("NOTE {}  no test, check or example block in this file; nothing ran", job.display));
        }
    }
    let unfiltered = o.names.is_empty()
        && o.kinds.is_empty()
        && o.select.is_empty()
        && !o.failed
        && !o.changed
        && o.shard.is_none()
        && !o.fast
        && !o.list
        && !o.watch
        && o.paths.iter().all(|(_, l)| l.is_none());
    if unfiltered && total == 0 {
        for (p, _) in o.paths.iter().filter(|(p, _)| p.is_dir()) {
            notes.push(format!("NOTE {}  0 units found under this path", shown(p)));
        }
    }
    let no_units = unfiltered && total == 0 && o.paths.iter().any(|(p, _)| p.is_file());
    (notes, no_units)
}

/// Check lines come from the joined program text (the loader's line map); show the file's own lines.
fn remap(mut o: Outcome, map: &crate::allocs::LineMap, me: &Rc<str>) -> Outcome {
    for f in o.failures.iter_mut() {
        if let Some((file, l)) = map.get(f.line.saturating_sub(1)) {
            if file == me {
                f.line = *l;
            }
        }
    }
    o
}

fn first_line(o: &Outcome) -> String {
    o.reason.clone().or_else(|| o.failures.first().map(|f| f.src.clone())).unwrap_or_default()
}

/// Whether a unit passes the path, line, name, `--failed`, `--changed`, `--piece/--rule/--code` and `--fast` selectors.
fn unit_selected(
    o: &Opts,
    u: &UnitInfo,
    line_sel: Option<usize>,
    line_file: Option<&Path>,
    failed: &BTreeSet<String>,
    times: &BTreeMap<String, u64>,
    f: &Filter,
    reach: &[PathBuf],
    job_path: &Path,
) -> bool {
    if (o.engine == Engine::Interp && u.engine_pref == Some(Engine::C))
        || (o.engine == Engine::C && u.engine_pref == Some(Engine::Interp))
    {
        return false;
    }
    if let (Some(l), Some(f)) = (line_sel, line_file) {
        // `file:line` selects within that file only; other files in the same run are not selected
        let same = std::fs::canonicalize(f).ok() == std::fs::canonicalize(job_path).ok();
        if !same || !(l == u.group_line || (l >= u.line && l <= u.end_line)) {
            return false;
        }
    }
    if !o.names.is_empty() && !o.names.iter().any(|n| glob_match(n, &u.name)) {
        return false;
    }
    if o.failed && !failed.contains(&u.key()) {
        return false;
    }
    if let Some(sl) = o.slot {
        // `path:line:index` selects one unit of a line that holds several (a unit with no index is index 0)
        if u.slot.unwrap_or(0) != sl {
            return false;
        }
    }
    if f.select.is_some() || f.changed.is_some() {
        let key = canon_key(job_path, u.line, u.slot);
        if let Some(sel) = &f.select {
            if !sel.contains(&key) {
                return false;
            }
        }
        if let Some(ch) = &f.changed {
            // a unit the matrix attributes a changed piece or rule to, or a unit whose reach holds a changed whole file
            let hit_unit = ch.units.contains(&key);
            let canon: Vec<PathBuf> = ch.files.iter().map(|p| canonical(p)).collect();
            let hit_file = reach.iter().any(|r| canon.contains(&canonical(r)));
            if !hit_unit && !hit_file {
                return false;
            }
        }
    }
    if o.fast {
        if let Some(ms) = times.get(&u.key()) {
            if *ms > o.budget_ms {
                return false;
            }
        }
    }
    true
}

// ---------------------------------------------------------------------------------------------------------------
// --watch: block on inotify, rerun the affected tests when a source file changes.

#[cfg(target_os = "linux")]
mod watch {
    use std::collections::BTreeSet;
    use std::path::PathBuf;
    extern "C" {
        fn inotify_init1(flags: i32) -> i32;
        fn inotify_add_watch(fd: i32, path: *const std::os::raw::c_char, mask: u32) -> i32;
        fn read(fd: i32, buf: *mut u8, n: usize) -> isize;
        fn poll(fds: *mut PollFd, n: u64, timeout: i32) -> i32;
    }
    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }
    const IN_CLOSE_WRITE: u32 = 0x8;
    const IN_MOVED_TO: u32 = 0x80;
    const IN_CREATE: u32 = 0x100;

    pub struct Watcher {
        fd: i32,
    }
    impl Watcher {
        pub fn new(files: &BTreeSet<PathBuf>) -> Result<Watcher, String> {
            let fd = unsafe { inotify_init1(0) };
            if fd < 0 {
                return Err("inotify_init1 failed".to_string());
            }
            let dirs: BTreeSet<PathBuf> = files.iter().filter_map(|f| f.parent().map(|p| p.to_path_buf())).collect();
            for d in dirs {
                let c = std::ffi::CString::new(d.to_string_lossy().as_bytes()).map_err(|_| "bad path".to_string())?;
                unsafe { inotify_add_watch(fd, c.as_ptr(), IN_CLOSE_WRITE | IN_MOVED_TO | IN_CREATE) };
            }
            Ok(Watcher { fd })
        }
        /// Blocks until something changes, then waits for 150 ms of quiet so that one save is one rerun.
        pub fn wait(&self) {
            let mut buf = [0u8; 4096];
            unsafe { read(self.fd, buf.as_mut_ptr(), buf.len()) };
            loop {
                let mut p = PollFd { fd: self.fd, events: 1, revents: 0 };
                if unsafe { poll(&mut p, 1, 150) } <= 0 {
                    break;
                }
                unsafe { read(self.fd, buf.as_mut_ptr(), buf.len()) };
            }
        }
    }
}

pub fn main(args: &[String]) -> ExitCode {
    let opts = match parse_args(args) {
        Ok(o) => o,
        Err(e) => {
            // authored text: never starts with error[: option message of parse_args
            eprintln!("error: {}", e);
            eprintln!("{}", USAGE);
            return ExitCode::from(2);
        }
    };
    if opts.watch {
        #[cfg(target_os = "linux")]
        {
            loop {
                let mut files = BTreeSet::new();
                match run_once(&opts, &mut files) {
                    Ok(_) => {}
                    // authored text: never starts with error[: run_once message (path, --changed, selector)
                    Err(e) => eprintln!("error: {}", e),
                }
                // The watch is armed BEFORE the line is printed: a change made right after "watching" must not be lost.
                match watch::Watcher::new(&files) {
                    Ok(w) => {
                        println!("watching {} files (ctrl-c to stop)", files.len());
                        w.wait()
                    }
                    Err(e) => {
                        // authored text: never starts with error[: watcher message
                        eprintln!("error: {}", e);
                        return ExitCode::from(2);
                    }
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            eprintln!("error: --watch needs Linux in the prototype");
            return ExitCode::from(2);
        }
    }
    let mut files = BTreeSet::new();
    match run_once(&opts, &mut files) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            // authored text: never starts with error[: run_once message (path, --changed, selector)
            eprintln!("error: {}", e);
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn unit(file: &str, line: usize, name: &str) -> UnitInfo {
        UnitInfo {
            kind: Kind::Test,
            file: file.to_string(),
            line,
            group_line: line,
            end_line: line,
            name: name.to_string(),
            subject: None,
            at: (0, 0),
            reached: vec![],
            want_panics: None,
            slot: None,
            expect: vec![],
            leaks_ok: false,
            engine_pref: None,
        }
    }

    fn halted(code: i32, stderr: &str) -> Raw {
        Raw { code, stdout: String::new(), stderr: stderr.to_string(), wall_us: 0, rss_kb: None, ops: None, timed_out: None, units: Vec::new() }
    }

    /// The merge of the shard files (`tools/matrix_gen.py --merge-index`) refuses a `(unit, engine)` pair that is in two
    /// shard files: every unit row goes to the shard of its key, and the file-level row of a file that selected no unit to
    /// the shard of the file's first unit (shard 1 when the file has none).
    #[test]
    fn a_row_is_in_exactly_one_shard_file() {
        let keys = ["a.cm:1", "a.cm:4", "b.cm:12", "c.cm:7:1"];
        for n in 1..=5usize {
            for k in keys {
                let owners: Vec<usize> = (1..=n).filter(|&i| shard_of_key(k, n) == i).collect();
                assert_eq!(owners, vec![(fnv(k) % n as u64) as usize + 1], "{} with {} shards", k, n);
            }
            let with_units: Vec<usize> = (1..=n).filter(|&i| owns_file_row(Some("a.cm:1"), i, n)).collect();
            assert_eq!(with_units, vec![shard_of_key("a.cm:1", n)]);
            let without_units: Vec<usize> = (1..=n).filter(|&i| owns_file_row(None, i, n)).collect();
            assert_eq!(without_units, vec![1]);
        }
    }

    /// Lane 359: the deadlock halt is a stop for `panics "deadlock"` (and for a part of the message) only.
    #[test]
    fn a_deadlock_halt_passes_only_a_row_that_names_it() {
        let dl = format!("stats: allocs=1\nerror: {}\nstats: live=0\n", DEADLOCK_MESSAGE);
        let mut u = unit("f.cm", 1, "row");
        let judged = |u: &UnitInfo, raw: Raw| judge("c", u, raw);
        u.want_panics = Some(Some("deadlock".to_string()));
        assert_eq!(judged(&u, halted(1, &dl)).verdict, Verdict::Pass);
        u.want_panics = Some(Some("riverflow is blocked".to_string()));
        assert_eq!(judged(&u, halted(1, &dl)).verdict, Verdict::Pass);
        u.want_panics = Some(Some("boom".to_string()));
        let o = judged(&u, halted(1, &dl));
        assert_eq!(o.verdict, Verdict::Fail);
        assert!(o.reason.unwrap().starts_with("deadlocked, not a stop: the row expects text `boom`"));
        u.want_panics = Some(None);
        assert!(judged(&u, halted(1, &dl)).reason.unwrap().starts_with("deadlocked, not a stop: a bare `panics`"));
        // ref / ref: empty or whitespace-only `panics ""` must also fail on a deadlock
        for blank in ["", "   "] {
            u.want_panics = Some(Some(blank.to_string()));
            let empty_panics = judged(&u, halted(1, &dl));
            assert_eq!(empty_panics.verdict, Verdict::Fail);
            assert!(empty_panics.reason.unwrap().starts_with("deadlocked, not a stop: empty `panics \"\"`"));
        }
        // a call that returns, or a halt of another kind, is not a deadlock
        u.want_panics = Some(Some("deadlock".to_string()));
        assert_eq!(judged(&u, halted(0, "")).reason.as_deref(), Some("the call returned; the row expects it to stop"));
        assert_eq!(judged(&u, halted(1, "error: out of memory\n")).reason.as_deref(), Some("the call returned; the row expects it to stop"));
        // the text on stdout, or with a status of 0, is not the halt
        let mut printed = halted(0, &dl);
        printed.stdout = dl.clone();
        assert_eq!(judged(&u, printed).verdict, Verdict::Fail);
        // a unit with no `panics` row names the deadlock instead of a bare exit status
        u.want_panics = None;
        let o = judged(&u, halted(1, &dl));
        assert_eq!((o.verdict, o.reason.as_deref()), (Verdict::Fail, Some(DEADLOCK_MESSAGE)));
        assert_eq!(judged(&u, halted(1, "error: other\n")).reason.as_deref(), Some("exit status 1: error: other"));
    }

    #[test]
    fn selectors_parse_into_kind_and_value() {
        let o = parse_args(&args(&["--piece", "tx_parse_int", "--rule", "R-MAT-5", "--code", "E1402"])).unwrap();
        assert_eq!(
            o.select,
            vec![
                ("piece".to_string(), "tx_parse_int".to_string()),
                ("rule".to_string(), "R-MAT-5".to_string()),
                ("code".to_string(), "E1402".to_string()),
            ]
        );
    }

    #[test]
    fn selector_without_a_value_is_an_error() {
        let e = parse_args(&args(&["--rule"])).unwrap_err();
        assert!(e.contains("--rule needs a value"), "{}", e);
    }

    #[test]
    fn no_selector_means_no_filter() {
        assert!(selector_units(&[]).unwrap().is_none());
        assert!(parse_args(&args(&["--changed"])).unwrap().select.is_empty());
    }

    #[test]
    fn helper_output_splits_into_units_and_whole_files() {
        let root = Path::new("/nonexistent-root");
        let c = parse_changed(root, "unit prototype/tests/a.cm:3\nunit prototype/tests/a.cm:9\nfile docs/x.md\n");
        assert!(c.units.contains("/nonexistent-root/prototype/tests/a.cm:3"), "{:?}", c.units);
        assert_eq!(c.units.len(), 2);
        assert_eq!(c.files.len(), 1);
        assert!(c.files.contains(&root.join("docs/x.md")));
        assert!(parse_keys(root, "prototype/tests/a.cm:3\n").contains("/nonexistent-root/prototype/tests/a.cm:3"));
    }

    #[test]
    fn changed_units_reach_by_unit_and_whole_files_only_by_file() {
        let root = Path::new("/nonexistent-root");
        let reach = [root.join("prototype/tests/b.cm")];
        let u = unit("prototype/tests/a.cm", 3, "a");
        let mut units = BTreeSet::new();
        units.insert(canon_key(Path::new("prototype/tests/a.cm"), 3, None));
        let by_unit = Filter { changed: Some(ChangedSet { files: BTreeSet::new(), units, hunks: Default::default() }), select: None };
        let o = Opts::default();
        let job = Path::new("prototype/tests/a.cm");
        assert!(unit_selected(&o, &u, None, None, &BTreeSet::new(), &BTreeMap::new(), &by_unit, &reach, job));
        // another unit of the same file is not reached by the unit set, and its file is not a whole-file hit
        let other = unit("prototype/tests/a.cm", 30, "z");
        assert!(!unit_selected(&o, &other, None, None, &BTreeSet::new(), &BTreeMap::new(), &by_unit, &reach, job));
        // a whole changed file reaches every unit that reaches it
        let mut files = BTreeSet::new();
        files.insert(root.join("prototype/tests/b.cm"));
        let by_file = Filter { changed: Some(ChangedSet { files, units: BTreeSet::new(), hunks: Default::default() }), select: None };
        assert!(unit_selected(&o, &other, None, None, &BTreeSet::new(), &BTreeMap::new(), &by_file, &reach, job));
    }

    /// Lane 186: unit T calls h, h calls f, unit U does not reach f. A change inside f selects T and not U; a change
    /// outside every function keeps whole-file reach (both).
    #[test]
    fn changed_reaches_through_calls() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/changed_reach_c4");
        std::fs::create_dir_all(&dir).unwrap();
        let lib = dir.join("lib.cm");
        std::fs::write(&lib, "fn f(x: Int): Int {\n    x + 1\n}\n\nfn h(x: Int): Int {\n    f(x) * 2\n}\n\nfn other(x: Int): Int {\n    x - 1\n}\n// a comment line\n").unwrap();
        let t = dir.join("t.cm");
        std::fs::write(&t, "import lib;\n\ntest \"T\" {\n    check h(1) == 4;\n}\n\ntest \"U\" {\n    check other(3) == 2;\n}\n").unwrap();
        let loaded = crate::loader::load_program(&t.to_string_lossy()).ok().unwrap();
        let (map, prog) = (loaded.map, loaded.prog);
        let root = repo_root_of(&t);
        let mut units = vec![unit(&t.to_string_lossy(), 3, "T"), unit(&t.to_string_lossy(), 7, "U")];
        units[1].at = (1, 0);
        let reach: Vec<PathBuf> = vec![canonical(&t), canonical(&lib)];
        let o = Opts::default();
        let lib_key = canonical(&lib);
        let picked = |hunk: (usize, usize)| -> Vec<bool> {
            let mut hunks = crate::changed_reach::Hunks::new();
            hunks.insert(lib_key.clone(), vec![(hunk.0, hunk.1, false)]);
            // f is no core piece: the matrix helper gives the changed file as a whole-file reach
            let mut files = BTreeSet::new();
            files.insert(lib.clone());
            let mut ch = ChangedSet { files, units: BTreeSet::new(), hunks };
            let (extra, mapped) = reach_by_calls(&prog, &map, &root, &ch.hunks, &units, &t);
            ch.units.extend(extra);
            let file_reach: Vec<PathBuf> = reach.iter().filter(|r| !mapped.contains(&canonical(r))).cloned().collect();
            let f = Filter { changed: Some(ch), select: None };
            units.iter().map(|u| unit_selected(&o, u, None, None, &BTreeSet::new(), &BTreeMap::new(), &f, &file_reach, &t)).collect()
        };
        assert_eq!(picked((2, 2)), vec![true, false], "a change inside f selects T (through h) and not U");
        assert_eq!(picked((10, 10)), vec![false, true], "a change inside other selects U only");
        assert_eq!(picked((12, 12)), vec![true, true], "a change outside every function keeps whole-file reach");
        assert_eq!(picked((3, 3)), vec![true, true], "a change on a closing line keeps whole-file reach");
    }

    /// Review findings on lane 186: a helper reached only through a trait method, or through an examples row's expected
    /// value, is reached; a deletion between two functions keeps whole-file reach.
    #[test]
    fn changed_reaches_through_trait_methods_and_wants() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/changed_reach_c4b");
        std::fs::create_dir_all(&dir).unwrap();
        let t = dir.join("t.cm");
        let src = "struct C {\n    r: Int,\n}\n\ntrait Area {\n    fn area(self): Int;\n}\n\nimpl Area for C {\n    fn area(self): Int {\n        helper(self.r)\n    }\n}\n\nfn helper(x: Int): Int {\n    x * 3\n}\n\nfn g(x: Int): Int {\n    x + 1\n}\nfn id(x: Int): Int {\n    x\n}\n\ntest \"T\" {\n    let c = C { r: 1 };\n    check c.area() == 3;\n}\n\nexamples id {\n    2 => g(1);\n}\n";
        std::fs::write(&t, src).unwrap();
        let loaded = crate::loader::load_program(&t.to_string_lossy()).ok().unwrap();
        let (map, prog) = (loaded.map, loaded.prog);
        let root = repo_root_of(&t);
        let mut units = vec![unit(&t.to_string_lossy(), 27, "T"), unit(&t.to_string_lossy(), 33, "2 => g(1)")];
        units[1].kind = Kind::Examples;
        units[1].subject = Some("id".to_string());
        let reached = |hunk: (usize, usize, bool)| {
            let mut hunks = crate::changed_reach::Hunks::new();
            hunks.insert(canonical(&t), vec![hunk]);
            let (keys, mapped) = reach_by_calls(&prog, &map, &root, &hunks, &units, &t);
            (units.iter().map(|u| keys.contains(&canon_key(&t, u.line, u.slot))).collect::<Vec<_>>(), mapped.contains(&canonical(&t)))
        };
        // a trait method runs without a call by its name, so it counts as reached by every unit (over-approximation)
        assert_eq!(reached((16, 16, false)), (vec![true, true], true), "helper is reached through the trait method area");
        assert_eq!(reached((20, 20, false)), (vec![false, true], true), "g is reached through the row's expected value");
        assert!(!reached((21, 22, true)).1, "a deletion between g and id keeps whole-file reach");
    }

    #[test]
    fn selection_and_changed_intersect() {
        let o = Opts::default();
        let job = Path::new("prototype/tests/a.cm");
        let u = unit("prototype/tests/a.cm", 3, "a");
        let mut units = BTreeSet::new();
        units.insert(canon_key(job, 3, None));
        let mut select = BTreeSet::new();
        select.insert(canon_key(job, 4, None));
        let f = Filter { changed: Some(ChangedSet { files: BTreeSet::new(), units, hunks: Default::default() }), select: Some(select) };
        assert!(!unit_selected(&o, &u, None, None, &BTreeSet::new(), &BTreeMap::new(), &f, &[], job));
    }

    #[test]
    fn unit_ids_carry_the_index_only_on_a_shared_line() {
        // file:line for a line with one unit, file:line:index for each unit of a line with several
        assert_eq!(canon_id("a.cm", 7, None), "a.cm:7");
        assert_eq!(canon_id("a.cm", 7, Some(1)), "a.cm:7:1");
        assert_eq!(split_id("a.cm:7:1"), Some(("a.cm", 7, Some(1))));
        assert_eq!(split_id("a.cm:7"), Some(("a.cm", 7, None)));
        assert_eq!(split_id("dir/a.cm:12:0"), Some(("dir/a.cm", 12, Some(0))));
        assert_eq!(split_selector("a.cm:7:1"), ("a.cm", Some(7), Some(1)));
        assert_eq!(split_selector("a.cm:7"), ("a.cm", Some(7), None));
        assert_eq!(split_selector("a.cm"), ("a.cm", None, None));
        assert_eq!(split_selector("name:x"), ("name:x", None, None));
        // the matrix key of a shared-line unit is the same string as the runner's id
        let root = Path::new("/nonexistent-root");
        assert!(parse_keys(root, "prototype/tests/a.cm:7:1\n").contains(&canon_key(&root.join("prototype/tests/a.cm"), 7, Some(1))));
    }

    #[test]
    fn a_unit_record_round_trips_with_colons_and_newlines_in_the_values() {
        let rec = UnitRecord {
            kind: "check".to_string(),
            name: "f(\"a:1\\n\") == \"x\"".to_string(),
            status: "fail".to_string(),
            line: 42,
            values: vec![("f(\"a:1\")".to_string(), "\"x\ny:9:\u{0}\"".to_string()), ("empty".to_string(), String::new())],
        };
        let bytes = encode_unit(&rec);
        // the length prefix delimits: the newline inside the value is data, the record ends with one newline byte
        // one newline inside the value (data) and the record's own newline at the end
        assert_eq!(bytes.iter().filter(|b| **b == b'\n').count(), 2);
        assert_eq!(bytes.last(), Some(&b'\n'));
        assert!(bytes.starts_with(b"5:check"));
        let back = decode_units(&bytes).expect("decode");
        assert_eq!(back, vec![rec.clone()]);
        // two records back to back, and an empty file holds none
        let mut two = bytes.clone();
        two.extend_from_slice(&encode_unit(&UnitRecord { kind: "ret".to_string(), name: "row".to_string(), status: "ret".to_string(), line: 7, values: vec![] }));
        let got = decode_units(&two).expect("decode two");
        assert_eq!(got.len(), 2);
        assert_eq!(got[1].kind, "ret");
        assert_eq!(decode_units(b"").expect("empty"), Vec::<UnitRecord>::new());
    }

    #[test]
    fn a_damaged_unit_record_is_an_error_not_a_guess() {
        assert!(decode_units(b"5:chec").is_err(), "a field runs past the end");
        assert!(decode_units(b"x:abc").is_err(), "no length");
        // a complete record without its newline
        assert!(decode_units(b"1:a1:b1:c1:1").is_err(), "not ended by a newline");
    }

    /// Lane 478: a scratch directory for the unit tests, under the git-ignored scratch/ of the repository (never /tmp).
    fn unit_base(tag: &str) -> PathBuf {
        let d = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("scratch").join(format!("lane478-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_scratch_directory_is_removed_when_the_run_panics() {
        let base = unit_base("panic");
        let seen = std::sync::Mutex::new(PathBuf::new());
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let tmp = temp_root_in(&base).unwrap();
            std::fs::write(tmp.join("f0"), "x").unwrap();
            *seen.lock().unwrap() = tmp.to_path_buf();
            panic!("the run panics while it holds the scratch directory");
        }));
        assert!(r.is_err());
        let path = seen.lock().unwrap().clone();
        assert!(path.starts_with(&base) && !path.as_os_str().is_empty());
        assert!(!path.exists(), "the panic left {}", path.display());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_scratch_directory_is_removed_on_an_early_error_return() {
        let base = unit_base("early");
        let seen = std::sync::Mutex::new(PathBuf::new());
        let run = || -> Result<(), String> {
            let tmp = temp_root_in(&base)?;
            *seen.lock().unwrap() = tmp.to_path_buf();
            Err("an early return through `?`".to_string())
        };
        assert!(run().is_err());
        let path = seen.lock().unwrap().clone();
        assert!(path.starts_with(&base) && !path.as_os_str().is_empty());
        assert!(!path.exists(), "the early return left {}", path.display());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn only_the_runners_own_directory_names_are_swept() {
        assert_eq!(scratch_name_pid("caiman-test-123-456"), Some(123));
        assert_eq!(scratch_name_pid("caiman-test-007-1"), Some(7));
        for bad in ["caiman-test-abc-1", "caiman-test-1-x", "caiman-test-1-", "caiman-test--1", "caiman-test-1", "caiman-test-0-1", "caiman-test-1-2-3", "caiman-test-99999999999999999999999-1", "xcaiman-test-1-2", "caiman-test-1-2x", "bench-against-1-2", ""] {
            assert_eq!(scratch_name_pid(bad), None, "{}", bad);
        }
    }

    #[test]
    fn the_sweep_keeps_a_live_pid_and_a_missing_base_is_ignored() {
        let base = unit_base("sweep");
        let live = base.join(format!("caiman-test-{}-5", std::process::id()));
        std::fs::create_dir_all(&live).unwrap();
        sweep_dead(&base);
        assert!(live.is_dir());
        sweep_dead(&base.join("does-not-exist"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn run_compile_fail_fails_when_a_different_coded_rule_fires() {
        let base = unit_base("cf_diff_code");
        let f = base.join("wrong_rule.cm");
        std::fs::write(&f, "// expect: compile E1413\npub fn main() { let x: Int = true; print(x); }\n").unwrap();
        let (out, _) = run_compile_fail(&f);
        assert_eq!(out.verdict, Verdict::Fail, "{:?}", out);
        let reason = out.reason.unwrap_or_default();
        assert!(reason.contains("expected E1413") && reason.contains("E1401"), "{reason}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn run_compile_fail_asserts_exact_coded_package_rule() {
        let base = unit_base("cf_pkg_code");
        // Matching coded package rule (E1606 via LoadError::Fatal) passes.
        let ok = base.join("ok_e1606.cm");
        std::fs::write(&ok, "// expect: compile E1606\n// allow: too_long\npub fn main() { print(1); }\n").unwrap();
        let (out_ok, _) = run_compile_fail(&ok);
        assert_eq!(out_ok.verdict, Verdict::Pass, "{:?}", out_ok);

        // Expecting E1501 when E1606 (a different coded package rule) fires fails, not passes.
        let diff = base.join("want_e1501_got_e1606.cm");
        std::fs::write(&diff, "// expect: compile E1501\n// allow: too_long\npub fn main() { print(1); }\n").unwrap();
        let (out_diff, _) = run_compile_fail(&diff);
        assert_eq!(out_diff.verdict, Verdict::Fail, "{:?}", out_diff);
        let reason = out_diff.reason.unwrap_or_default();
        assert!(reason.contains("expected E1501") && reason.contains("E1606"), "{reason}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn b1735_empty_panic_seam_value_does_not_trigger() {
        use std::ffi::OsStr;
        assert!(!panic_seam_enabled(None));
        assert!(!panic_seam_enabled(Some(OsStr::new(""))));
        assert!(panic_seam_enabled(Some(OsStr::new("1"))));
    }

    #[test]
    fn b1625_failure_text_keeps_multiline_diagnostic_newlines_while_escaping_other_controls() {
        let u = unit("f.cm", 3, "t");
        let mut o = blank("front-end", Verdict::Error, "error[E1502]: first\0line\nerror[E1502]: second\rline\x01");
        o.verdict = Verdict::Error;
        let out = failure_text(&u, &o, None);
        assert!(out.contains("error[E1502]: first\\0line\nerror[E1502]: second\\rline\\x01\n"), "{out}");
    }

    #[test]
    fn b1736_sweep_removes_unlocked_dir_even_when_pid_is_reused_and_keeps_locked_dir() {
        use std::io::Write;
        let base = unit_base("b1736_lock_sweep");
        // 1. Reused pid: `<live_pid>` exists, but its `.lock` is unlocked because the prior runner died.
        let reused = base.join(format!("caiman-test-{}-99", std::process::id()));
        std::fs::create_dir_all(&reused).unwrap();
        std::fs::write(reused.join(".lock"), b"1").unwrap();

        // 2. Shared TMPDIR across pid namespaces: dead/foreign pid, but `.lock` is actively held.
        let foreign_live = base.join("caiman-test-999999999-100");
        std::fs::create_dir_all(&foreign_live).unwrap();
        let mut lf = std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(foreign_live.join(".lock")).unwrap();
        lf.try_lock().unwrap();
        lf.write_all(b"1").unwrap();

        sweep_dead(&base);
        assert!(!reused.exists(), "unlocked directory with reused pid must be swept");
        assert!(foreign_live.is_dir(), "actively locked directory must be kept regardless of pid");

        // Explicit `unlock()` avoids a multi-threaded `cargo test` `fork()`/`execve()`
        // window where a sibling thread's freshly-forked child briefly holds a reference
        // to `lf`'s open file description (`struct file`) before `O_CLOEXEC` fires.
        lf.unlock().unwrap();
        drop(lf);
        sweep_dead(&base);
        assert!(!foreign_live.exists(), "directory whose lock was released must be swept");

        // 3. A live `TempRoot` holds `.lock` exclusively, so a concurrent `temp_root_in` sweep preserves it.
        let t1 = temp_root_in(&base).unwrap();
        let t2 = temp_root_in(&base).unwrap();
        assert!(t1.is_dir() && t2.is_dir(), "concurrent TempRoots must preserve each other");
        drop(t1);
        drop(t2);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn b1828_compile_c_args_applies_fp_pin_unless_caller_sets_fp_contract() {
        assert_eq!(compile_c_args_from(false, None, "-O0"), Ok(vec!["-O0".into(), "-ffp-contract=off".into(), "-w".into()]));
        assert_eq!(
            compile_c_args_from(false, Some("-O2 -march=native"), "-O0"),
            Ok(vec!["-O2".into(), "-march=native".into(), "-ffp-contract=off".into(), "-w".into()])
        );
        assert_eq!(
            compile_c_args_from(false, Some("-O2 -ffp-contract=fast"), "-O0"),
            Ok(vec!["-O2".into(), "-ffp-contract=fast".into(), "-w".into()])
        );
        assert_eq!(
            compile_c_args_from(true, Some("-O2 -march=native"), "-O0"),
            Ok(vec![
                "-O2".into(),
                "-march=native".into(),
                "-ffp-contract=off".into(),
                "-g".into(),
                "-fsanitize=address,undefined".into(),
                "-fno-sanitize-recover=undefined".into()
            ])
        );
        assert_eq!(
            compile_c_args_from(false, Some("-O2 \"-march=native\""), "-O0"),
            Ok(vec!["-O2".into(), "-march=native".into(), "-ffp-contract=off".into(), "-w".into()])
        );
        assert_eq!(
            compile_c_args_from(false, Some("-O2 \"-ffp-contract=fast\""), "-O0"),
            Ok(vec!["-O2".into(), "-ffp-contract=fast".into(), "-w".into()])
        );
        assert!(compile_c_args_from(false, Some("-O2 'unterminated"), "-O0").is_err());
    }
}

fn panic_seam_enabled(val: Option<&std::ffi::OsStr>) -> bool {
    val.is_some_and(|v| !v.is_empty())
}
