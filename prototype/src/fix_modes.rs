//! `caiman-proto fix --modes` (lane 119): a dry run that rewrites the parameter modes of an old-surface program into the
//! new spelling (`own x: T`, `var x: T`, and unmarked unique-kind parameters that read under `// modes: new`), keeping
//! the internal mode of every parameter. Each rewrite is checked against the internal view (`types::internal_view`)
//! and the front end; what a person must still review is listed. Nothing is written unless `--write-to DIR` is given.
//!
//! PM-3 (lane 322, DECISIONS 117.38): the tool also writes the new surface of the read defaults. A `borrow` of a `dyn`, of a
//! bare type parameter, of a receiver or of the parameter the return's `borrow[p]` names is dropped (G1, G4, G7, K1, K4);
//! `borrow unique dyn T` becomes `dyn T` (G2); a plain `dyn` or bare type parameter parameter gets `own`; `unique dyn T`
//! gets `own` with no type-change line (it is a type); `unique self` is `own self` (K3). A plain `self` of a counted
//! type keeps its text and reads under the marker; when that breaks the front end, the trait method group (the declaration
//! and every impl, in every file of the run that has it) takes `own self`. A `: unique dyn T` return stays as written.
//!
//! A file is planned as the compiler reads it, with the files it imports (task C-b): its program is its expansion (the
//! `import a.b;` lines of the loader, each replaced by the text of the file it names), each imported file is planned
//! first, once, for context, and only the lines of the file itself are rewritten. Each file keeps its own `// modes: new`
//! marker in the expansion. The test snippets of `.rs` files are read in memory by `fix_snippets.rs` (task D).

use crate::lexer::{lex, Tok};
use crate::parser::{self, ParamSite, Program, RetSite, SigSite, Type, Word};
use crate::types::{internal_view, Kinds};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;

/// A replacement of the parsed text: the char offsets `start..end` (end exclusive) become the text; `start == end`
/// inserts.
type Edit = (usize, usize, String);

/// The rounds of reverting unexpected changes before a file is kept as written (lane 119, step 6).
const MAX_ROUNDS: usize = 5;
/// The marker line the rewrite puts on a file (lane 119; the D1 marker): line 1, or line 2 under a `//` header (A5).
const MARKER: &str = "// modes: new\n";

/// The char offset in `text` where the marker goes (lane 300, A5): the start of line 2 when line 1 is a `//` comment, so
/// that a header the tests read from line 1 (`// expect: `, `expect=`) stays on line 1; else 0. The parser accepts the
/// marker anywhere among the leading comment lines. A one-line comment without a newline gives its length (the marker
/// then needs a newline before it, see `marker_edit`).
pub(crate) fn marker_offset(text: &str) -> usize {
    let first = text.split('\n').next().unwrap_or("");
    if !first.trim_start().starts_with("//") {
        return 0;
    }
    text.chars().take_while(|c| *c != '\n').count() + usize::from(text.contains('\n'))
}

/// The 1-based line of `text` the marker goes on (lane 300, A5).
pub(crate) fn marker_line(text: &str) -> usize {
    if marker_offset(text) == 0 {
        1
    } else {
        2
    }
}

/// The edit that puts the marker in `text` (lane 300, A5): an insertion at `marker_offset`.
pub(crate) fn marker_edit(text: &str) -> Edit {
    let at = marker_offset(text);
    let lead = if at > 0 && !text.contains('\n') { "\n" } else { "" };
    (at, at, format!("{}{}", lead, MARKER))
}

/// `text` with the marker, where `marker_edit` puts it (lane 300, A5).
pub(crate) fn with_marker(text: &str) -> String {
    apply(text, &[marker_edit(text)])
}
/// The review kinds, in the order of the summary line.
const REVIEW_KINDS: [&str; 6] = ["counted-borrow", "type-change", "kept", "kept-file", "unresolved", "marker-sensitive"];
const USAGE: &str = "usage: caiman-proto fix --modes [--write-to DIR] [--pass4] [--keep-counted-borrow] [--files-from LIST] [PATH...]";

/// The options that change a plan (lane 119).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Flags {
    /// `--pass4`: the `own` words that can be dropped are listed.
    pub pass4: bool,
    /// `--keep-counted-borrow`: a counted borrow keeps its old spelling `borrow T`.
    pub keep_counted: bool,
}

/// The spelling a change makes (lane 119), by its pass in the rewrite table.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Pass {
    /// `x: borrow T` (read under the marker, or a copy when `T` is counted), `x: var T` and `x: unique T`.
    Borrow,
    Var,
    Unique,
    /// An unmarked unique-kind parameter gets `own` (pass 2).
    Own,
    /// A return `: unique T` loses its `unique` (pass 2).
    Ret,
}

impl Pass {
    /// The label of an `edit` line.
    fn label(self) -> &'static str {
        match self {
            Pass::Borrow => "pass1 borrow",
            Pass::Var => "pass1 var",
            Pass::Unique => "pass1 unique",
            Pass::Own => "pass2 own",
            Pass::Ret => "pass2 ret",
        }
    }
}

/// Which part of a signature a change is about (lane 119).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Slot {
    Param(usize),
    Ret,
}

/// A review item of one site (lane 119): its kind (one of `REVIEW_KINDS`) and its text after the kind.
#[derive(Clone, Debug, PartialEq)]
struct Note {
    kind: &'static str,
    text: String,
}

fn note(kind: &'static str, text: String) -> Note {
    Note { kind, text }
}

/// What one parameter or return gets (lane 119, the decide table): its pass, its edits in char offsets of the parsed
/// text, whether its type is unique-kind, and its review items.
#[derive(Default)]
struct Decision {
    pass: Option<Pass>,
    ukind: bool,
    /// The parameter reads under the marker whatever its kind (PM-3: a `self`, a `dyn`, a bare type parameter, the
    /// parameter the return's `borrow[p]` names): dropping its `borrow` is no counted copy.
    read: bool,
    edits: Vec<Edit>,
    notes: Vec<Note>,
    /// A plain `self` of a counted type that keeps its text and reads under the marker (G7): the key of its method
    /// group (the trait method with its impls, or one inherent method). A break of the front end can switch the group
    /// to `own self`.
    cand: Option<String>,
    /// The plain counted receiver of `cand` takes `own self` because its group is forced.
    forced: bool,
    /// A `borrow unique dyn T` read as `dyn T` (G2): the old spelling moved the argument in a failing program, so the
    /// edit is the first to go when it changes how a failing program reports, or breaks the front end.
    fragile: bool,
}

/// One decided site of a file (lane 119): a parameter or a return of one signature. Its offsets are those of the
/// expansion it was decided in until `localise` moves them to the offsets of the file's own text.
struct Item {
    /// Index into the signatures of the expansion.
    sig: usize,
    slot: Slot,
    /// The line of the site (in the expansion, then in the file).
    line: usize,
    d: Decision,
    /// The whole site (`x: borrow T`, `: unique T`) as char offsets.
    span: (usize, usize),
    /// Where the type starts, its mode word included.
    ty_from: usize,
    /// The parameter name (empty for a return) and the signature's name, as written.
    name: String,
    fn_name: String,
}

/// One output line (lane 119): its prefix, its line in the original file and the text after the path and line.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Out {
    pub prefix: &'static str,
    pub line: usize,
    pub text: String,
}

/// The counts of a file, or of a run, for the summary line (lane 119).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Tally {
    pub borrow_unique: usize,
    pub borrow_counted: usize,
    pub var: usize,
    pub unique: usize,
    pub own: usize,
    pub ret: usize,
    pub markers: usize,
    /// The review lines by kind, in `REVIEW_KINDS` order.
    pub reviews: [usize; 6],
    pub pass4: usize,
    pub broken: usize,
}

impl Tally {
    /// Every `edit` line: the passes and the marker.
    fn edits(&self) -> usize {
        self.borrow_unique + self.borrow_counted + self.var + self.unique + self.own + self.ret + self.markers
    }

    fn count_edit(&mut self, pass: Pass, ukind: bool) {
        match pass {
            Pass::Borrow if ukind => self.borrow_unique += 1,
            Pass::Borrow => self.borrow_counted += 1,
            Pass::Var => self.var += 1,
            Pass::Unique => self.unique += 1,
            Pass::Own => self.own += 1,
            Pass::Ret => self.ret += 1,
        }
    }

    fn count_review(&mut self, kind: &str) {
        if let Some(i) = REVIEW_KINDS.iter().position(|k| *k == kind) {
            self.reviews[i] += 1;
        }
    }

    fn add(&mut self, o: &Tally) {
        self.borrow_unique += o.borrow_unique;
        self.borrow_counted += o.borrow_counted;
        self.var += o.var;
        self.unique += o.unique;
        self.own += o.own;
        self.ret += o.ret;
        self.markers += o.markers;
        for (a, b) in self.reviews.iter_mut().zip(o.reviews) {
            *a += b;
        }
        self.pass4 += o.pass4;
        self.broken += o.broken;
    }
}

/// The plan of one `.cm` file (lane 119): its output lines in order, its counts, and its rewritten text.
#[derive(Default)]
pub(crate) struct FilePlan {
    /// The file cannot be read as a program: it is skipped.
    pub error: Option<String>,
    pub outs: Vec<Out>,
    pub tally: Tally,
    /// The rewritten text of the file: its raw text when no edit is kept.
    pub text: String,
    /// Some edit of the file is kept.
    pub changed: bool,
    /// A tool failure (lane 119): a key mismatch between two views that both build. Nothing is written.
    pub failure: Option<String>,
}

impl FilePlan {
    fn push(&mut self, prefix: &'static str, line: usize, text: String) {
        self.outs.push(Out { prefix, line, text });
    }

    fn review(&mut self, kind: &str, line: usize, text: &str) {
        self.tally.count_review(kind);
        self.push("review", line, format!("{} {}", kind, text));
    }
}

/// How one difference of the internal views is classified (lane 119, step 6).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Class {
    /// A plain parameter that the rewrite marked `unique` (pass 2): the same type, now with the mode.
    Merge,
    /// A `borrow` that became a plain counted parameter: a copy, listed for review.
    CountedBorrow,
    /// A plain `self` of a counted type that reads under the marker (G7, DECISIONS 117.38): accepted, the front end checks it.
    ReadSelf,
    /// A `unique self` of a counted type that became `own self` (K3): a copy there, accepted.
    OwnSelf,
    /// A read written `borrow unique dyn T` that became `dyn T` (G2): the same read, accepted.
    ReadUniqueDyn,
    /// Anything else: the change is reverted.
    Unexpected,
}

/// One difference between the views of a program and its rewrite (lane 119): its class, the key of the old view and
/// the line of that key in the old program.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Diff {
    pub class: Class,
    pub key: String,
    pub line: usize,
}

/// A text built from one file and the files it imports (lane 119, C-b), as the loader builds the program it compiles.
/// `lines[i]` names the file (an index of `World::files`) and the line of that file's text which line `i + 1` of `text`
/// comes from; `starts` are the char offsets where the lines of `text` start. `reads` holds, for each file of the text,
/// whether its own text has the `// modes: new` marker (lane 158: each file reads under its own marker).
struct Expanded {
    text: String,
    lines: Vec<(usize, usize)>,
    starts: Vec<usize>,
    reads: HashMap<usize, bool>,
}

impl Expanded {
    /// The file and its line of line `line` (1-based) of the text.
    fn at_line(&self, line: usize) -> Option<(usize, usize)> {
        self.lines.get(line.checked_sub(1)?).copied()
    }

    /// The marker of the file that owns line `line` (1-based) of the text; false when no file owns it.
    fn read_at(&self, line: usize) -> bool {
        self.at_line(line).and_then(|(file, _)| self.reads.get(&file)).copied().unwrap_or(false)
    }

    /// Sets each function and registry (and each trait declaration's method) to the marker of the file it is written in,
    /// since the parser reads the marker of the first lines of the joined text only.
    fn set_reads(&self, prog: &mut Program) {
        for f in prog.fns.iter_mut().chain(prog.traits.iter_mut().flat_map(|t| t.methods.iter_mut())) {
            f.read_default = self.read_at(f.line);
        }
        for r in prog.registries.iter_mut() {
            r.read_default = self.read_at(r.line);
        }
    }

    /// Whether line `line` of the text is a line of file `me`.
    fn is_own(&self, line: usize, me: usize) -> bool {
        self.at_line(line).is_some_and(|(file, _)| file == me)
    }

    /// The char offset in the text of file `me` of char offset `o` of this text, when `o` lies on a line of `me`. The
    /// lines of a file are copied verbatim, so the column is the same; `raw_starts` are the line starts of `me`.
    fn own_offset(&self, o: usize, me: usize, raw_starts: &[usize]) -> Option<usize> {
        let li = self.starts.partition_point(|&s| s <= o).checked_sub(1)?;
        let (file, line) = *self.lines.get(li)?;
        if file != me {
            return None;
        }
        Some(raw_starts.get(line - 1)? + (o - self.starts[li]))
    }
}

/// The char offsets where the lines of `text` start (one per line, as `str::lines` counts them).
fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        starts.push(at);
        at += line.chars().count();
    }
    starts
}

/// The import path an `import a.b;` line names, by the loader's `directive` (lane 119, C-b). `None` for any other line; a
/// leftover `include "x";` line is an error with the loader's message.
fn import_path(line: &str) -> Result<Option<Vec<String>>, String> {
    match crate::loader::directive(line)? {
        Some(crate::loader::Directive::Import(segs)) => Ok(Some(segs)),
        None => Ok(None),
    }
}

/// The relative file name an import path names: `a.b` is `a/b.cm` (the search of `loader::find_file`).
fn import_name(segs: &[String]) -> String {
    format!("{}.cm", segs.join("/"))
}

/// The parsed text of an expansion, with each function and registry read under the marker of its own file (lane 158).
fn parse_exp(exp: &Expanded, text: &str) -> Result<(Program, Vec<SigSite>), String> {
    let (mut prog, sites) = parser::parse_sites(text)?;
    exp.set_reads(&mut prog);
    Ok((prog, sites))
}

/// The front end of an expansion's text, read as `parse_exp` reads it (lane 158).
fn front_end_exp(exp: &Expanded, text: &str) -> Result<(Program, Vec<String>), Vec<String>> {
    let (prog, _) = parse_exp(exp, text).map_err(|e| vec![e])?;
    crate::front_end_prog(prog)
}

/// The files of one run (lane 119, C-b), each read once and planned once: `raw` is the text as read and `done` the
/// plan once made. `busy` marks the files whose imports are being planned: an import that reaches one is a cycle.
/// `pinned` holds the files kept as written because a file that imports them breaks with their rewrite (lane 296a,
/// `keep_imports`), with the review text that says which.
#[derive(Default)]
struct World {
    files: Vec<PathBuf>,
    raw: Vec<String>,
    index: HashMap<PathBuf, usize>,
    busy: Vec<bool>,
    done: Vec<Option<Planned>>,
    pinned: HashMap<usize, String>,
    /// The trait method groups (`group_key`) that take `own self` in every file of the run (lane 322, G7): a group that one
    /// file had to switch is switched in the file that declares the trait and in every other file that has it.
    forced: HashSet<String>,
}

/// What the planning of one file leaves for its parents and for its output (lane 119, C-b).
struct Planned {
    plan: FilePlan,
    /// The marker is put on top of the file: an edit is kept.
    added: bool,
    /// The import cycle reached from the file, when there is one.
    cycle: Option<String>,
    /// The method groups with a receiver in the file's expansion, and those the file switched to `own self` that the run
    /// has not (lane 322, G7).
    groups: Vec<String>,
    escalate: Vec<String>,
}

impl Planned {
    /// A file that is skipped (a parse or import error): its text is its raw text.
    fn skipped(raw: &str, msg: String) -> Planned {
        Planned { plan: FilePlan { error: Some(msg), text: raw.to_string(), ..FilePlan::default() }, added: false, cycle: None, groups: Vec::new(), escalate: Vec::new() }
    }

    /// A file that fails on a tool failure (a key mismatch, or an import cycle): nothing is written.
    fn failed(raw: &str, msg: String) -> Planned {
        Planned { plan: FilePlan { failure: Some(msg), text: raw.to_string(), ..FilePlan::default() }, added: false, cycle: None, groups: Vec::new(), escalate: Vec::new() }
    }

    fn cyclic(raw: &str, msg: String) -> Planned {
        Planned { cycle: Some(msg.clone()), ..Planned::failed(raw, msg) }
    }
}

impl World {
    /// The index of the file at `path`, read on first use.
    fn load(&mut self, path: &Path) -> std::io::Result<usize> {
        let canon = std::fs::canonicalize(path)?;
        if let Some(&i) = self.index.get(&canon) {
            return Ok(i);
        }
        let text = std::fs::read_to_string(&canon)?;
        self.files.push(canon.clone());
        self.raw.push(text);
        self.busy.push(false);
        self.done.push(None);
        let i = self.files.len() - 1;
        self.index.insert(canon, i);
        Ok(i)
    }

    /// The loaded file that the import `segs` of file `from` names (the search of `loader::find_file`).
    fn resolve(&self, from: usize, segs: &[String]) -> Option<usize> {
        let found = crate::loader::find_file(&self.files[from], &import_name(segs))?;
        self.index.get(&std::fs::canonicalize(found).ok()?).copied()
    }

    fn name(&self, file: usize) -> String {
        self.files[file].display().to_string()
    }

    /// The path of a file as a review line shows it (lane 119c): relative to the current directory when it lies below
    /// it, so a report names no home directory.
    fn shown(&self, file: usize) -> String {
        let path = &self.files[file];
        let cwd = std::env::current_dir().and_then(std::fs::canonicalize);
        match cwd.as_ref().ok().and_then(|d| path.strip_prefix(d).ok()) {
            Some(rel) => rel.display().to_string(),
            None => path.display().to_string(),
        }
    }

    /// The text of a file as an expansion reads it: its new text (its plan) or its raw text.
    fn text(&self, file: usize, new: bool) -> &str {
        match &self.done[file] {
            Some(p) if new => &p.plan.text,
            _ => &self.raw[file],
        }
    }

    fn added(&self, file: usize) -> bool {
        self.done[file].as_ref().is_some_and(|p| p.added)
    }

    /// The file is rewritten (lane 119c): planned, changed, and neither broken, skipped nor failed (what `run_one`
    /// writes).
    fn rewritten(&self, file: usize) -> bool {
        self.done[file].as_ref().is_some_and(|p| {
            let plan = &p.plan;
            plan.changed && plan.tally.broken == 0 && plan.error.is_none() && plan.failure.is_none()
        })
    }

    /// The file is planned and does not hold with the rewrite of its imports (lane 296a): the front end breaks on it, or
    /// the tool failed on it. A file that is only kept as written reads its imports under their own markers and holds.
    fn unsound(&self, file: usize) -> bool {
        self.done[file].as_ref().is_some_and(|p| p.plan.error.is_none() && (p.plan.tally.broken > 0 || p.plan.failure.is_some()))
    }

    /// The loaded files that file `me` imports, directly or through other files (lane 119c), each once.
    fn closure(&self, me: usize) -> Vec<usize> {
        let mut out: Vec<usize> = Vec::new();
        let mut todo = vec![me];
        while let Some(f) = todo.pop() {
            for segs in self.raw[f].lines().filter_map(|l| import_path(l).ok().flatten()) {
                if let Some(c) = self.resolve(f, &segs).filter(|&c| c != me && !out.contains(&c)) {
                    out.push(c);
                    todo.push(c);
                }
            }
        }
        out
    }
}

/// The traits that a text writes as a counted `dyn` (lane 119, C-b): `dyn <Trait>` where the word before `dyn` is not
/// `unique` (`borrow dyn S`, `x: dyn S`). Read from the lexer's tokens, so comments and strings do not count; a text that
/// does not lex has none. `internal_view` gives such a trait its `dyn counted` entry.
fn counted_dyn_of(text: &str) -> HashSet<String> {
    let Ok(toks) = lex(text) else {
        return HashSet::new();
    };
    let word = |i: usize| match toks.get(i).map(|t| &t.tok) {
        Some(Tok::Ident(w)) => Some(w.as_str()),
        _ => None,
    };
    let mut out = HashSet::new();
    for i in 0..toks.len() {
        let after_unique = i > 0 && word(i - 1) == Some("unique");
        if word(i) == Some("dyn") && !after_unique {
            if let Some(name) = word(i + 1) {
                out.insert(name.to_string());
            }
        }
    }
    out
}

/// Builds the expansion of file `me` whose text is `own` (its raw text, or its new text when `new`), reading each
/// import line as the loader does: the imported file's text in its place, each file once (the first import wins).
fn expand(world: &World, me: usize, own: &str, new: bool) -> Result<Expanded, String> {
    let mut out = Expanded { text: String::new(), lines: Vec::new(), starts: Vec::new(), reads: HashMap::new() };
    let mut seen = HashSet::new();
    seen.insert(me);
    expand_into(world, me, own, new, &mut seen, &mut out, 0)?;
    out.starts = line_starts(&out.text);
    Ok(out)
}

fn expand_into(
    world: &World,
    file: usize,
    text: &str,
    new: bool,
    seen: &mut HashSet<usize>,
    out: &mut Expanded,
    depth: usize,
) -> Result<(), String> {
    if depth > 16 {
        return Err(format!("import nesting too deep at {}", world.name(file)));
    }
    out.reads.insert(file, parser::modes_new(text));
    for (n, line) in text.lines().enumerate() {
        let segs = import_path(line).map_err(|e| format!("{}: line {}: {}", world.name(file), n + 1, e))?;
        if let Some(segs) = segs {
            let child = world.resolve(file, &segs).ok_or_else(|| format!("{}: import {} not found", world.name(file), segs.join(".")))?;
            if seen.insert(child) {
                expand_into(world, child, world.text(child, new), new, seen, out, depth + 1)?;
            }
            continue;
        }
        out.text.push_str(line);
        out.text.push('\n');
        out.lines.push((file, n + 1));
    }
    Ok(())
}

/// Plans file `me` (lane 119, C-b): its imports first, each once. A cycle through a file fails that file.
fn plan_file(world: &mut World, me: usize, flags: Flags) {
    if world.done[me].is_some() {
        return;
    }
    world.busy[me] = true;
    let raw = world.raw[me].clone();
    let mut resolve_err: Option<String> = None;
    let mut cycle: Option<String> = None;
    for (n, line) in raw.lines().enumerate() {
        let segs = match import_path(line) {
            Ok(Some(segs)) => segs,
            Ok(None) => continue,
            Err(e) => {
                resolve_err = Some(format!("{}: line {}: {}", world.name(me), n + 1, e));
                break;
            }
        };
        let Some(found) = crate::loader::find_file(&world.files[me], &import_name(&segs)) else {
            resolve_err = Some(format!("{}: import {} not found", world.name(me), segs.join(".")));
            break;
        };
        let child = match world.load(&found) {
            Ok(c) => c,
            Err(e) => {
                resolve_err = Some(format!("cannot read {}: {}", found.display(), e));
                break;
            }
        };
        if world.busy[child] {
            cycle.get_or_insert_with(|| format!("import cycle through {}", world.name(child)));
            continue;
        }
        plan_file(world, child, flags);
        if let Some(c) = world.done[child].as_ref().and_then(|p| p.cycle.clone()) {
            cycle.get_or_insert(c);
        }
    }
    world.busy[me] = false;
    let planned = match (resolve_err, cycle) {
        (Some(msg), _) => Planned::skipped(&world.raw[me], msg),
        (None, Some(msg)) => Planned::cyclic(&world.raw[me], msg),
        (None, None) => plan_own(world, me, flags),
    };
    world.done[me] = Some(planned);
}

/// Why a planned file that is not skipped does not hold (lane 296a), for the review line of the files it pins: its tool
/// failure, or the reason of its kept-file line.
fn not_rewritten(p: &Planned) -> String {
    if let Some(msg) = &p.plan.failure {
        return format!("a tool failure: {}", msg);
    }
    let kept = p.plan.outs.iter().find_map(|o| o.text.strip_prefix("kept-file ").filter(|_| o.prefix == "review"));
    kept.unwrap_or("the rewrite breaks the front end").to_string()
}

/// The import rule of a run (lane 296a, narrowed from lane 119c's include rule): each file reads under its own marker, so a
/// file that is merely kept as written holds. A file that does not hold (`World::unsound`: a trait declared in an
/// imported file whose rewrite no longer matches an impl the file keeps, for one) must read every file it imports as
/// written: each rewritten file it imports is kept as written too (`World::pinned`), and every planned file that imports a
/// newly kept one is planned again from `roots` (the planned inputs), until no file is added. Returns the roots whose
/// planning panicked.
fn keep_imports(world: &mut World, roots: &[usize], flags: Flags) -> Vec<usize> {
    let closures: Vec<Vec<usize>> = (0..world.files.len()).map(|f| world.closure(f)).collect();
    let mut panicked = Vec::new();
    loop {
        // G7 (lane 322): a trait method group that a file switched to `own self` is switched in every file that has it, the
        // one that declares the trait first (the declaration and its impls must agree, R-TRT-8); those files are planned again.
        let mut new: Vec<String> = Vec::new();
        for f in 0..closures.len() {
            for g in world.done[f].iter().flat_map(|p| p.escalate.iter()) {
                if !world.forced.contains(g) && !new.contains(g) {
                    new.push(g.clone());
                }
            }
        }
        if !new.is_empty() {
            world.forced.extend(new.iter().cloned());
            for f in 0..closures.len() {
                if world.done[f].as_ref().is_some_and(|p| p.groups.iter().any(|g| new.contains(g))) {
                    world.done[f] = None;
                }
            }
            for &r in roots {
                if world.done[r].is_none()
                    && !panicked.contains(&r)
                    && catch_unwind(AssertUnwindSafe(|| plan_file(world, r, flags))).is_err()
                {
                    world.busy.iter_mut().for_each(|b| *b = false);
                    panicked.push(r);
                }
            }
            continue;
        }
        let mut added: Vec<usize> = Vec::new();
        for f in 0..closures.len() {
            if !world.unsound(f) {
                continue;
            }
            for &g in &closures[f] {
                if world.rewritten(g) && !world.pinned.contains_key(&g) {
                    let why = world.done[f].as_ref().map(not_rewritten).unwrap_or_default();
                    world.pinned.insert(g, format!("imported by {}, which does not hold with its rewrite ({})", world.shown(f), why));
                    added.push(g);
                }
            }
        }
        if added.is_empty() {
            return panicked;
        }
        for f in 0..closures.len() {
            if added.contains(&f) || closures[f].iter().any(|g| added.contains(g)) {
                world.done[f] = None;
            }
        }
        for &r in roots {
            if world.done[r].is_none()
                && !panicked.contains(&r)
                && catch_unwind(AssertUnwindSafe(|| plan_file(world, r, flags))).is_err()
            {
                world.busy.iter_mut().for_each(|b| *b = false);
                panicked.push(r);
            }
        }
    }
}

/// Plans one in-memory source as the only file of a run (lane 119, task D: the snippets of a `.rs` file). It has no
/// imports that resolve, so an import line in it is a skipped plan.
pub(crate) fn plan_text(src: &str, flags: Flags) -> FilePlan {
    let mut world = World::default();
    world.files.push(PathBuf::from("<text>"));
    world.raw.push(src.to_string());
    world.busy.push(false);
    world.done.push(None);
    plan_file(&mut world, 0, flags);
    world.done[0].take().expect("planned").plan
}

/// The text with `edits` applied (lane 119, step 5). The edits are sorted by their start; they must not overlap.
pub(crate) fn apply(text: &str, edits: &[Edit]) -> String {
    let chars: Vec<char> = text.chars().collect();
    apply_range(&chars, 0, chars.len(), edits)
}

/// `chars[from..to]` with the edits applied. The edits lie inside the range; an overlap is a bug and panics.
fn apply_range(chars: &[char], from: usize, to: usize, edits: &[Edit]) -> String {
    let mut sorted: Vec<&Edit> = edits.iter().collect();
    sorted.sort_by_key(|e| (e.0, e.1));
    let mut out = String::new();
    let mut at = from;
    for (start, end, text) in sorted {
        debug_assert!(at <= *start && start <= end && *end <= to, "overlapping edits");
        out.extend(&chars[at..*start]);
        out.push_str(text);
        at = *end;
    }
    out.extend(&chars[at..to]);
    out
}

/// The text of a span before and after its edits; a return shows its `: ` too (lane 119).
fn shows(chars: &[char], it: &Item) -> (String, String) {
    let (s, e) = it.span;
    let before: String = chars[s..e].iter().collect();
    let after = apply_range(chars, s, e, &it.d.edits);
    if it.slot == Slot::Ret {
        (format!(": {}", before), format!(": {}", after))
    } else {
        (before, after)
    }
}

/// The type part of an item before and after its edits (lane 119), for a counted-borrow line.
fn type_shows(chars: &[char], it: &Item) -> (String, String) {
    let (_, e) = it.span;
    let inside: Vec<Edit> = it.d.edits.iter().filter(|x| x.0 >= it.ty_from).cloned().collect();
    let before: String = chars[it.ty_from..e].iter().collect();
    (before, apply_range(chars, it.ty_from, e, &inside))
}

/// The Self types a signature's `Self` stands for (lane 119): its impl type, or each implementor of its trait for a
/// trait signature. Empty for a free function or a registry.
fn selves_of(prog: &Program, sig: &SigSite) -> Vec<String> {
    if !sig.sig_only {
        return sig.self_ty.iter().filter(|t| *t != "Self").cloned().collect();
    }
    let Some(tr) = prog.traits.iter().find(|t| t.methods.iter().any(|m| m.name == sig.name && m.line == sig.line)) else {
        return Vec::new();
    };
    prog.trait_impls.iter().filter(|ti| ti.trait_name == tr.name).map(|ti| ti.type_name.clone()).collect()
}

/// `t` with every `Self` replaced by `me` (lane 119).
fn subst_self(t: &Type, me: &str) -> Type {
    let name = if t.name == "Self" { me.to_string() } else { t.name.clone() };
    Type { name, args: t.args.iter().map(|a| subst_self(a, me)).collect(), source: t.source.clone(), region: t.region.clone() }
}

fn mentions_self(t: &Type) -> bool {
    t.name == "Self" || t.args.iter().any(mentions_self)
}

/// The kind of `t` where `Self` stands for each of `selves` (lane 119): unique-kind when any of them is; counted when
/// `Self` has no implementor; `None` when a kind is unresolved and none is unique.
fn kind_of(kinds: &mut Kinds, t: &Type, tparams: &[String], line: usize, selves: &[String]) -> Option<bool> {
    if !mentions_self(t) {
        return kinds.unique_kind(t, tparams, line);
    }
    if selves.is_empty() {
        return Some(false);
    }
    let mut unresolved = false;
    for me in selves {
        match kinds.unique_kind(&subst_self(t, me), tparams, line) {
            Some(true) => return Some(true),
            Some(false) => {}
            None => unresolved = true,
        }
    }
    if unresolved {
        None
    } else {
        Some(false)
    }
}

/// Whether `t` is already a `unique` type (lane 119), with `Self` as in `kind_of`.
fn unique_ty_of(kinds: &mut Kinds, t: &Type, tparams: &[String], line: usize, selves: &[String]) -> bool {
    if !mentions_self(t) {
        return kinds.is_unique_ty(t, tparams, line);
    }
    selves.iter().any(|me| kinds.is_unique_ty(&subst_self(t, me), tparams, line))
}

/// The type inside its mode wrapper (`own`, `borrow`, `unique`, `var`): `T`; any other type as it is (lane 119).
fn unwrap_mode(ty: &Type) -> Type {
    match (ty.name.as_str(), ty.args.as_slice()) {
        ("own" | "borrow" | "unique" | "var", [inner]) => inner.clone(),
        _ => ty.clone(),
    }
}

/// A type as a short message shows it: `T`, `dyn S`, `Name[A, B]`.
fn show_type(t: &Type) -> String {
    if t.args.is_empty() {
        return t.name.clone();
    }
    let args: Vec<String> = t.args.iter().map(show_type).collect();
    match t.name.as_str() {
        "dyn" | "unique" | "borrow" | "own" | "var" => format!("{} {}", t.name, args.join(" ")),
        _ => format!("{}[{}]", t.name, args.join(", ")),
    }
}

fn who(sig: &SigSite, p: &ParamSite) -> String {
    format!("`{}` of `{}`", p.name, sig.name)
}

/// Whether the return names parameter `name` as its borrow source (`borrow[name] T`, lane 119, C-a). Under PM-3 (K4) such
/// a parameter reads whatever its kind, so its `borrow` is dropped like any other.
fn named_by_return(sig: &SigSite, name: &str) -> bool {
    sig.ret.as_ref().is_some_and(|r| r.ty.source.as_deref() == Some(name))
}

/// Whether `t` is a bare type parameter of the signature (G4).
fn is_bare_tparam(sig: &SigSite, t: &Type) -> bool {
    t.args.is_empty() && sig.tparams.iter().any(|n| *n == t.name)
}

/// Whether `t` is the type `unique dyn T` (G2).
fn is_unique_dyn(t: &Type) -> bool {
    t.name == "unique" && t.args.len() == 1 && t.args[0].name == "dyn"
}

/// Whether an unmarked parameter `p` of type `t` reads under the marker whatever its kind (PM-3: G1 a `dyn`, G2 a
/// `unique dyn`, G4 a bare type parameter, G7 a receiver, K4 the parameter the return's `borrow[p]` names). Dropping the
/// `borrow` of such a parameter is no counted copy.
fn reads_by_default(sig: &SigSite, p: &ParamSite, t: &Type) -> bool {
    p.receiver || named_by_return(sig, &p.name) || t.name == "dyn" || is_unique_dyn(t) || is_bare_tparam(sig, t)
}

/// The method group of a signature (G7): the trait method with its declaration and every impl, or one inherent method.
/// A group takes `own self` or reads together (R-TRT-8 compares the normalised receivers). A trait group is keyed by the
/// file that declares the trait, so that it means the same in every file of a run that has it.
fn group_key(prog: &Program, orig: &Expanded, sig: &SigSite) -> String {
    let keyed = |tr: &str, m: &str| {
        let line = prog.traits.iter().find(|t| t.name == tr).and_then(|t| t.methods.iter().find(|x| x.name == m)).map(|x| x.line);
        let file = line.and_then(|l| orig.at_line(l)).map_or("-".to_string(), |(f, _)| f.to_string());
        format!("{}#{}::{}", file, tr, m)
    };
    if sig.sig_only {
        let tr = prog.traits.iter().find(|t| t.methods.iter().any(|m| m.name == sig.name && m.line == sig.line)).map(|t| t.name.clone());
        return keyed(&tr.unwrap_or_default(), &sig.name);
    }
    match &sig.impl_trait {
        Some(tr) => keyed(tr, &sig.name),
        None => format!("{}.{}@{}", sig.self_ty.clone().unwrap_or_default(), sig.name, sig.line),
    }
}

/// The method groups whose plain counted receivers take `own self` (G7 fallback), or all of them.
#[derive(Clone, Debug, Default)]
struct Forced {
    all: bool,
    groups: HashSet<String>,
}

impl Forced {
    fn has(&self, group: &str) -> bool {
        self.all || self.groups.contains(group)
    }
}

/// What a planning of a file tells the run beyond its plan (lane 322, G7): the trait method groups of its expansion that
/// have a receiver, and those that take `own self` for a reason of their own (a unique implementor, an `own self` written).
#[derive(Default)]
struct Meta {
    groups: Vec<String>,
    own_groups: Vec<String>,
    /// The groups whose plain counted receivers of the file take `own self` because the group is forced.
    forced_groups: Vec<String>,
}

/// What the decide table reads beyond one signature (lane 322).
struct Rules<'a> {
    /// The chars of the expansion's text, for edits that need the words after a mode word.
    text: &'a [char],
    /// The groups with a unique implementor or an explicit `own self`: their plain receivers take `own self` (G7).
    own_groups: HashSet<String>,
    forced: &'a Forced,
    /// The expansion's own text has the marker: `unique dyn T` is a type there already (G2).
    marker: bool,
}

/// The decision for one parameter (lane 119, the decide table). `marker` is true when the expansion already carries
/// `// modes: new`; `selves` are the Self types of its signature; `group` is its method group.
fn decide_param(kinds: &mut Kinds, selves: &[String], sig: &SigSite, p: &ParamSite, marker: bool, group: &str, rules: &Rules<'_>) -> Decision {
    let mut d = Decision::default();
    let written_new = p.prefix.is_some() || p.mode.as_ref().is_some_and(|w| w.text == "own") || (p.mode.is_none() && p.ty.name == "own");
    if written_new {
        return d;
    }
    let t = unwrap_mode(&p.ty);
    match &p.mode {
        None if !marker => decide_plain(kinds, selves, sig, p, &t, group, rules, &mut d),
        None => {}
        Some(w) => decide_moded(kinds, selves, sig, p, w, &t, rules, &mut d),
    }
    d
}

/// The `own ` insertion of an unmarked parameter (pass 2).
fn own_edit(p: &ParamSite, ukind: bool, d: &mut Decision) {
    d.pass = Some(Pass::Own);
    d.ukind = ukind;
    d.edits = vec![(p.name_at, p.name_at, "own ".to_string())];
}

/// An unmarked parameter of a file without the marker: pass 2 gives `own` to a unique-kind type, and (PM-3) to a `dyn`
/// and a bare type parameter (G1, G4: unmarked they would read), to a plain `self` of a counted type that cannot read
/// (G7), never to a plain `self` that can: it reads under the marker.
fn decide_plain(kinds: &mut Kinds, selves: &[String], sig: &SigSite, p: &ParamSite, t: &Type, group: &str, rules: &Rules<'_>, d: &mut Decision) {
    match kind_of(kinds, t, &sig.tparams, sig.line, selves) {
        None if t.name == "dyn" || is_bare_tparam(sig, t) => own_edit(p, false, d),
        None => d.notes.push(note("unresolved", format!("{}: kind not known", who(sig, p)))),
        Some(true) => own_edit(p, true, d),
        Some(false) if p.receiver => {
            d.cand = Some(group.to_string());
            if rules.own_groups.contains(group) || rules.forced.has(group) {
                own_edit(p, false, d);
                d.forced = true;
            }
        }
        Some(false) if t.name == "dyn" || is_bare_tparam(sig, t) => own_edit(p, false, d),
        Some(false) => {}
    }
}

/// A parameter with a mode word (`x: borrow T`, `x: var T`, `x: unique T`, a receiver's or a registry's mode).
fn decide_moded(kinds: &mut Kinds, selves: &[String], sig: &SigSite, p: &ParamSite, w: &Word, t: &Type, rules: &Rules<'_>, d: &mut Decision) {
    if let Some(src) = &p.source {
        // K1: `p: borrow[p] T` names itself; the return's `borrow[p]` stays, the parameter reads (K4).
        let ukind = kind_of(kinds, t, &sig.tparams, sig.line, selves);
        if w.text == "borrow" && *src == p.name && (named_by_return(sig, &p.name) || ukind == Some(true)) {
            d.pass = Some(Pass::Borrow);
            d.ukind = ukind == Some(true);
            d.read = true;
            d.edits = vec![(w.start, p.inner_at, String::new())];
        } else {
            d.notes.push(note("kept", format!("{}: `{}[{}]` kept as written", who(sig, p), w.text, src)));
        }
        return;
    }
    match w.text.as_str() {
        "var" if !p.receiver => {
            d.pass = Some(Pass::Var);
            d.edits = vec![(p.name_at, p.name_at, "var ".to_string()), (w.start, p.inner_at, String::new())];
        }
        "borrow" if is_unique_dyn(t) => decide_borrow_unique_dyn(p, w, rules, d),
        "borrow" if reads_by_default(sig, p, t) => {
            d.pass = Some(Pass::Borrow);
            d.ukind = kind_of(kinds, t, &sig.tparams, sig.line, selves) == Some(true);
            d.read = true;
            d.edits = vec![(w.start, p.inner_at, String::new())];
        }
        "borrow" => match kind_of(kinds, t, &sig.tparams, sig.line, selves) {
            None => d.notes.push(note("unresolved", format!("{}: kind not known", who(sig, p)))),
            Some(ukind) => {
                d.pass = Some(Pass::Borrow);
                d.ukind = ukind;
                d.edits = vec![(w.start, p.inner_at, String::new())];
            }
        },
        // G2: under the marker `x: unique dyn T` is the type read as `dyn T`, not the old mode: it is the new surface already.
        "unique" if rules.marker && t.name == "dyn" => {}
        "unique" => decide_unique(kinds, selves, sig, p, w, t, d),
        _ => {}
    }
}

/// `x: borrow unique dyn T` (G2): a read written `unique dyn T` means the same as `dyn T`, which the tool writes. Both
/// words go (`borrow `, `unique `); a spelling the tool cannot place is kept.
fn decide_borrow_unique_dyn(p: &ParamSite, w: &Word, rules: &Rules<'_>, d: &mut Decision) {
    let word = |at: usize, s: &str| s.chars().enumerate().all(|(i, c)| rules.text.get(at + i) == Some(&c));
    if !word(p.inner_at, "unique") {
        return;
    }
    let mut at = p.inner_at + "unique".len();
    while rules.text.get(at).is_some_and(|c| c.is_whitespace()) {
        at += 1;
    }
    if !word(at, "dyn") {
        return;
    }
    d.pass = Some(Pass::Borrow);
    d.read = true;
    d.fragile = true;
    d.edits = vec![(w.start, at, String::new())];
}

/// `x: unique T` (lane 119): `own` when `T` is unique already; otherwise `own` keeps the type. A receiver is always
/// `own self` (K3: a copy of a counted type, a move of a unique one); `unique dyn T` is a type, so its `own` is no type
/// change (G2).
fn decide_unique(kinds: &mut Kinds, selves: &[String], sig: &SigSite, p: &ParamSite, w: &Word, t: &Type, d: &mut Decision) {
    let unique_ty = unique_ty_of(kinds, t, &sig.tparams, sig.line, selves);
    if p.receiver {
        d.pass = Some(Pass::Unique);
        d.ukind = unique_ty;
        d.edits = vec![(w.start, w.end, "own".to_string())];
    } else if unique_ty {
        d.pass = Some(Pass::Unique);
        d.ukind = true;
        d.edits = if sig.registry {
            vec![(w.start, w.end, "own".to_string())]
        } else {
            vec![(p.name_at, p.name_at, "own ".to_string()), (w.start, p.inner_at, String::new())]
        };
    } else {
        d.pass = Some(Pass::Unique);
        d.edits = vec![(p.name_at, p.name_at, "own ".to_string())];
        if t.name != "dyn" {
            d.notes.push(note("type-change", format!("{}: own keeps the type `unique {}`", who(sig, p), show_type(t))));
        }
    }
}

/// The decision for a return `: unique T` (lane 119): pass 2 drops the `unique` when `T` is unique already, otherwise
/// the return is kept and listed. A `: unique dyn T` stays as written without a line: it is a type (G2).
fn decide_ret(kinds: &mut Kinds, selves: &[String], sig: &SigSite, r: &RetSite) -> Decision {
    let mut d = Decision::default();
    let Some(w) = r.mode.as_ref().filter(|w| w.text == "unique") else {
        return d;
    };
    let t = unwrap_mode(&r.ty);
    if unique_ty_of(kinds, &t, &sig.tparams, r.line, selves) {
        d.pass = Some(Pass::Ret);
        d.edits.push((w.start, r.inner_at, String::new()));
    } else if t.name != "dyn" {
        d.notes.push(note("kept", format!("unique return of `{}` of `{}` kept", show_type(&t), sig.name)));
    }
    d
}

/// Every parameter and return of every signature of an expansion, decided (lane 119). `forced` are the method groups
/// whose plain counted receivers take `own self` (G7).
fn decide_all(kinds: &mut Kinds, prog: &Program, sites: &[SigSite], groups: &[String], marker: bool, text: &[char], forced: &Forced, meta: &mut Meta) -> Vec<Item> {
    // G7: a method group with a unique implementor, or a member written `own self`, takes `own self` in every member.
    let mut own_groups: HashSet<String> = HashSet::new();
    if !marker {
        for (sig, g) in sites.iter().zip(groups) {
            let Some(r) = sig.params.first().filter(|p| p.receiver) else {
                continue;
            };
            let own_word = r.mode.as_ref().is_some_and(|w| w.text == "own");
            let plain_unique = r.mode.is_none() && r.prefix.is_none() && {
                let selves = selves_of(prog, sig);
                kind_of(kinds, &unwrap_mode(&r.ty), &sig.tparams, sig.line, &selves) == Some(true)
            };
            if own_word || plain_unique {
                own_groups.insert(g.clone());
            }
        }
    }
    meta.own_groups = own_groups.iter().filter(|g| g.contains('#')).cloned().collect();
    let rules = Rules { text, own_groups, forced, marker };
    let mut items = Vec::new();
    for (si, sig) in sites.iter().enumerate() {
        let selves = selves_of(prog, sig);
        // lane 296a, A8: a foreign parameter's ABI class comes from its spelled mode word (types::foreign_param_abi), so
        // the parameters of a `@foreign` function are left as written; its return is decided as usual.
        let foreign = !sig.registry && prog.fns.iter().any(|f| f.line == sig.line && f.foreign_attr().is_some());
        for (pi, p) in sig.params.iter().enumerate() {
            let d = if foreign { Decision::default() } else { decide_param(kinds, &selves, sig, p, marker, &groups[si], &rules) };
            items.push(Item {
                sig: si,
                slot: Slot::Param(pi),
                line: p.line,
                d,
                span: (p.start, p.end),
                ty_from: p.mode.as_ref().map_or(p.start, |w| w.start),
                name: p.name.clone(),
                fn_name: sig.name.clone(),
            });
        }
        if let Some(r) = &sig.ret {
            items.push(Item {
                sig: si,
                slot: Slot::Ret,
                line: r.line,
                d: decide_ret(kinds, &selves, sig, r),
                span: (r.start, r.end),
                ty_from: r.start,
                name: String::new(),
                fn_name: sig.name.clone(),
            });
        }
    }
    items
}

/// The item of a decided site when its line is a line of file `me`, moved to the offsets of the file's own text (lane
/// 119, C-b). `None` for a site of another file, or when an offset of the site is not on a line of `me`.
fn localise(mut it: Item, orig: &Expanded, me: usize, raw_starts: &[usize]) -> Option<Item> {
    let (file, line) = orig.at_line(it.line)?;
    if file != me {
        return None;
    }
    let at = |o: usize| orig.own_offset(o, me, raw_starts);
    let span = (at(it.span.0)?, at(it.span.1)?);
    let ty_from = at(it.ty_from)?;
    let mut edits = Vec::with_capacity(it.d.edits.len());
    for (s, e, text) in &it.d.edits {
        edits.push((at(*s)?, at(*e)?, text.clone()));
    }
    it.line = line;
    it.span = span;
    it.ty_from = ty_from;
    it.d.edits = edits;
    Some(it)
}

/// The text of `raw` with the active edits, and the marker on top when `added` (lane 119, step 5).
fn render(raw: &str, items: &[Item], active: &[bool], added: bool) -> String {
    let mut edits: Vec<Edit> = items.iter().zip(active).filter(|(_, on)| **on).flat_map(|(it, _)| it.d.edits.clone()).collect();
    if added {
        // First, so that an insertion of an item at the same offset follows the marker line.
        edits.insert(0, marker_edit(raw));
    }
    apply(raw, &edits)
}

/// What the verify loop of one file settles (lane 119, steps 4-6), in the offsets of the file's own text.
struct Settled {
    /// The items whose edits are kept.
    active: Vec<bool>,
    /// The items reverted for an unexpected change.
    reverted: Vec<usize>,
    /// The items whose counted borrow keeps its spelling (`--keep-counted-borrow`, or the broken fallback), with the
    /// labels of their implementors and `dyn` entries.
    kept_counted: BTreeMap<usize, Vec<String>>,
    /// The rewritten text of the file (its raw text when no edit is kept), with the marker when `added`.
    text: String,
    /// The marker is put on top of the file.
    added: bool,
    /// The counted-borrow differences of the last verify (the kept ones are not in it).
    counted: Vec<Diff>,
    /// The file is kept as written: its line and the reason.
    kept: Option<(usize, String)>,
    /// A tool failure: a key mismatch between two views that both build.
    failure: Option<String>,
}

/// What the planning of one file reads (lane 119, C-b).
struct Ctx<'a> {
    world: &'a World,
    /// The file planned.
    me: usize,
    /// Its raw text.
    raw: &'a str,
    /// Its expansion as it is (the old program), and the program and its sites parsed from that expansion.
    orig: &'a Expanded,
    prog: &'a Program,
    sites: &'a [SigSite],
    /// Its own sites, with their edits in the offsets of its raw text.
    items: &'a [Item],
    /// The file itself has the marker (its own text, lane 158).
    marker_orig: bool,
    /// The traits the old expansion writes as a counted `dyn` (`counted_dyn_of`).
    dyn_orig: HashSet<String>,
    flags: Flags,
}

impl Ctx<'_> {
    fn line0(&self) -> usize {
        self.items.first().map_or(1, |it| it.line)
    }

    /// The file kept as written, for `reason` at `line`: no edit and no marker (lane 119, kept-file).
    fn kept(&self, line: usize, reason: String) -> Settled {
        Settled {
            active: vec![false; self.items.len()],
            reverted: Vec::new(),
            kept_counted: BTreeMap::new(),
            text: self.raw.to_string(),
            added: false,
            counted: Vec::new(),
            kept: Some((line, reason)),
            failure: None,
        }
    }

    /// The view entries the verify compares (lane 119, step 6): those of the file's own lines, and (lane 119c) those of an
    /// imported file that is not rewritten (kept, pinned or unchanged: its text is read as written by the rewrite). A
    /// rewritten imported file is checked by its own plan, under its own marker.
    fn keep_line(&self, line: usize) -> bool {
        self.orig.at_line(line).is_some_and(|(file, _)| file == self.me || self.world.text(file, true) == self.world.raw[file])
    }

    /// Whether the rewrite carries the marker: the file has none, and an edit is kept.
    fn wants_marker(&self, active: &[bool]) -> bool {
        !self.marker_orig && self.items.iter().zip(active).any(|(it, on)| *on && !it.d.edits.is_empty())
    }
}

/// Steps 4-6 of lane 119 on the expansion of the file: renders the active edits, checks the rewritten expansion against
/// the internal view, and reverts the unexpected changes (and, with `--keep-counted-borrow`, the counted borrows) for at
/// most `MAX_ROUNDS` rounds.
fn settle(cx: &Ctx<'_>) -> Settled {
    let line0 = cx.line0();
    if let Err(e) = internal_view(cx.prog, &cx.dyn_orig) {
        return cx.kept(line0, format!("normalise-error: {}", head(&e)));
    }
    let mut s = Settled {
        active: cx.items.iter().map(|it| it.d.pass.is_some()).collect(),
        reverted: Vec::new(),
        kept_counted: BTreeMap::new(),
        text: cx.raw.to_string(),
        added: false,
        counted: Vec::new(),
        kept: None,
        failure: None,
    };
    for _ in 0..=MAX_ROUNDS {
        s.added = cx.wants_marker(&s.active);
        s.text = render(cx.raw, cx.items, &s.active, s.added);
        let new_exp = match expand(cx.world, cx.me, &s.text, true) {
            Ok(e) => e,
            Err(msg) => {
                s.failure = Some(msg);
                return s;
            }
        };
        let Ok((new_prog, _)) = parse_exp(&new_exp, &new_exp.text) else {
            // A rewrite that does not parse is reported by the front-end check as `broken`.
            return s;
        };
        // The counted `dyn` entries are those of the old text: `borrow unique dyn T` becomes `dyn T` (G2), which the
        // scan would take for a counted `dyn`, and a key that appears only in the new view is a key mismatch.
        let new_dyn = cx.dyn_orig.clone();
        if let Err(e) = internal_view(&new_prog, &new_dyn) {
            // The new program does not normalise: it is accepted when the old and the new program fail the front end at
            // the same place (the notes of C-a), else the file is kept as written.
            let same = match (front_end_exp(cx.orig, &cx.orig.text).err(), front_end_exp(&new_exp, &new_exp.text).err()) {
                (Some(o), Some(nw)) => {
                    first_place(cx.world, cx.orig, &o, cx.me, 0, false) == first_place(cx.world, &new_exp, &nw, cx.me, s.added as usize, true)
                }
                _ => false,
            };
            if same {
                return s;
            }
            return cx.kept(line0, format!("normalise-error: {}", head(&e)));
        }
        let diffs = match verify_keep(cx.prog, &cx.dyn_orig, &new_prog, &new_dyn, &|l: usize| cx.keep_line(l)) {
            Ok(d) => d,
            Err(msg) => {
                s.failure = Some(msg);
                return s;
            }
        };
        let mut unexpected: Vec<usize> = Vec::new();
        let mut counted_revert: Vec<(usize, String)> = Vec::new();
        for d in &diffs {
            if matches!(d.class, Class::Merge | Class::ReadSelf | Class::OwnSelf | Class::ReadUniqueDyn) || (d.class == Class::CountedBorrow && !cx.flags.keep_counted) {
                continue;
            }
            let item = item_of(cx.sites, cx.items, &d.key).filter(|&i| s.active[i] && cx.items[i].d.pass.is_some());
            match (d.class, item) {
                (Class::CountedBorrow, Some(i)) => counted_revert.push((i, via(&d.key))),
                (Class::Unexpected, Some(i)) => unexpected.push(i),
                _ => {
                    // A change on a line of an imported file read as written (lane 119c) is named with that file.
                    let (at, whr) = match cx.orig.at_line(d.line) {
                        Some((file, l)) if file == cx.me => (l, String::new()),
                        Some((file, _)) => (line0, format!(" in {}, read as written", cx.world.shown(file))),
                        None => (line0, String::new()),
                    };
                    return cx.kept(at, format!("unexpected change at `{}`{}", split_key(&d.key).0, whr));
                }
            }
        }
        if unexpected.is_empty() && counted_revert.is_empty() {
            s.counted = diffs.into_iter().filter(|d| d.class == Class::CountedBorrow).collect();
            return s;
        }
        for i in unexpected {
            s.active[i] = false;
            if !s.reverted.contains(&i) {
                s.reverted.push(i);
            }
        }
        for (i, label) in counted_revert {
            s.active[i] = false;
            let labels = s.kept_counted.entry(i).or_default();
            if !label.is_empty() && !labels.contains(&label) {
                labels.push(label);
            }
        }
    }
    cx.kept(line0, format!("unexpected changes after {} rounds", MAX_ROUNDS))
}

/// Compares the internal views of `old` and `new` entry by entry (lane 119, step 6). Keys are compared without their
/// `@<line>` for every entry; the differences are listed for the entries whose old line `keep` accepts. `old_dyn` and
/// `new_dyn` are the counted `dyn` trait names of each text (`counted_dyn_of`). A key mismatch, or a view that does not
/// build, is an `Err`.
pub(crate) fn verify_keep(
    old: &Program,
    old_dyn: &HashSet<String>,
    new: &Program,
    new_dyn: &HashSet<String>,
    keep: &dyn Fn(usize) -> bool,
) -> Result<Vec<Diff>, String> {
    let a = internal_view(old, old_dyn).map_err(|e| head(&e))?;
    let b = internal_view(new, new_dyn).map_err(|e| head(&e))?;
    if a.len() != b.len() {
        return Err(format!("key mismatch between the views: {} and {} entries", a.len(), b.len()));
    }
    let mut diffs = Vec::new();
    for ((ka, ma, ta), (kb, mb, tb)) in a.iter().zip(&b) {
        if split_key(ka).0 != split_key(kb).0 {
            return Err(format!("key mismatch between the views: `{}` against `{}`", ka, kb));
        }
        if (ma == mb && ta == tb) || !keep(split_key(ka).1) {
            continue;
        }
        let class = match (ma.as_str(), mb.as_str()) {
            ("", "unique") if ta == tb => Class::Merge,
            ("borrow", "") if copies_counted(old, ka) => Class::CountedBorrow,
            ("", "borrow") if is_self_key(ka) && read_of_counted(old, ka, ta, tb) => Class::ReadSelf,
            ("unique", "") if is_self_key(ka) && own_of_counted(ka, ta, tb) => Class::OwnSelf,
            ("borrow", "borrow") if is_unique_dyn_read(ta, tb) => Class::ReadUniqueDyn,
            _ => Class::Unexpected,
        };
        diffs.push(Diff { class, key: ka.clone(), line: split_key(ka).1 });
    }
    Ok(diffs)
}

/// Whether a borrow that becomes a plain receiver under `key` copies a counted value (lane 119, C-b). Every entry does,
/// except a `dyn counted` entry of a trait with no counted implementor: a counted `dyn` the program writes over unique
/// implementors only, where a copy would copy a unique value (the front end rejects it), so that change is unexpected.
fn copies_counted(prog: &Program, key: &str) -> bool {
    let words: Vec<&str> = key.split(' ').collect();
    let n = words.len();
    if n < 3 || words[0] != "trait" || words[n - 2] != "dyn" || words[n - 1] != "counted" {
        return true;
    }
    let mut kinds = Kinds::new(prog);
    prog.trait_impls.iter().filter(|ti| ti.trait_name == words[1]).any(|ti| {
        let named = Type { name: ti.type_name.clone(), args: Vec::new(), source: None, region: None };
        kinds.unique_kind(&named, &[], 0) == Some(false)
    })
}

/// Whether a view key is a receiver's: `.. #1 self` or a `dyn` entry (lane 322).
fn is_self_key(key: &str) -> bool {
    let words: Vec<&str> = key.split(' ').collect();
    let n = words.len();
    words.last() == Some(&"self") || (n >= 3 && words[0] == "trait" && words[n - 2] == "dyn")
}

/// Whether the change `("", ta)` -> `("borrow", tb)` of the receiver `key` is a counted receiver that reads (G7): its type
/// is the same, wrapped in a borrow, and it is counted (a unique-kind receiver that stays plain would be a real change).
fn read_of_counted(old: &Program, key: &str, ta: &str, tb: &str) -> bool {
    let counted_dyn = key.ends_with(" dyn counted");
    if counted_dyn {
        return ta.is_empty() && tb.is_empty() || ta == tb;
    }
    if key.ends_with(" dyn unique") || tb != format!("Borrow({})", ta) {
        return false;
    }
    !type_is_unique_kind(old, ta)
}

/// Whether a converted type (as `format!("{:?}")` prints it) is a unique-kind type of `prog`.
fn type_is_unique_kind(prog: &Program, ty: &str) -> bool {
    if ty.starts_with("Unique(") {
        return true;
    }
    let Some(name) = ty.strip_prefix("Named(\"").and_then(|r| r.split('"').next()) else {
        return false;
    };
    let named = Type { name: name.to_string(), args: Vec::new(), source: None, region: None };
    Kinds::new(prog).unique_kind(&named, &[], 0) != Some(false)
}

/// Whether the change `("unique", ta)` -> `("", tb)` of the receiver `key` is a `unique self` that became `own self` of a
/// counted type (K3): the same type without its `unique` wrapper.
fn own_of_counted(key: &str, ta: &str, tb: &str) -> bool {
    key.ends_with(" dyn counted") || ta == format!("Unique({})", tb)
}

/// Whether `("borrow", ta)` -> `("borrow", tb)` is `borrow unique dyn T` read as `borrow dyn T` (G2).
fn is_unique_dyn_read(ta: &str, tb: &str) -> bool {
    let inner = ta.strip_prefix("Borrow(Unique(").and_then(|r| r.strip_suffix("))"));
    inner.is_some_and(|x| x.starts_with("Dyn(") && tb == format!("Borrow({})", x))
}

/// A view key without its `@<line>` part, and that line (lane 119).
fn split_key(key: &str) -> (String, usize) {
    let Some(at) = key.find(" @") else {
        return (key.to_string(), 0);
    };
    let rest = &key[at + 2..];
    let digits = rest.find(' ').unwrap_or(rest.len());
    let line = rest[..digits].parse().unwrap_or(0);
    (format!("{}{}", &key[..at], &rest[digits..]), line)
}

/// The signature and slot a view key names, by its old line (lane 119). `None` for keys with no site: `on_unwind`,
/// `convert`, and the `error` entry of an implementor that does not normalise.
fn site_of_key(sites: &[SigSite], key: &str) -> Option<(usize, Slot)> {
    let words: Vec<&str> = key.split(' ').collect();
    let word = |i: usize| words.get(i).copied().unwrap_or("");
    let line = split_key(key).1;
    let (pos, slot_word) = match word(0) {
        "fn" => (sites.iter().position(|s| !s.registry && !s.sig_only && s.line == line && (s.name == word(1) || impl_name(s) == word(1))), word(3)),
        "registry" => (sites.iter().position(|s| s.registry && s.line == line && s.name == word(1)), word(3)),
        "trait" => {
            let pos = sites.iter().position(|s| s.sig_only && s.line == line && s.name == word(2));
            (pos, if word(4) == "dyn" { "dyn" } else { word(6) })
        }
        _ => return None,
    };
    let slot = match slot_word {
        "ret" => Slot::Ret,
        "dyn" => Slot::Param(0),
        w => Slot::Param(w.strip_prefix('#')?.parse::<usize>().ok()?.checked_sub(1)?),
    };
    Some((pos?, slot))
}

/// The name a function has in `Program::fns`: `Trait::m[Type]` for an impl method (lane 119).
fn impl_name(s: &SigSite) -> String {
    match (&s.impl_trait, &s.self_ty) {
        (Some(tr), Some(ty)) if !s.sig_only => format!("{}::{}[{}]", tr, s.name, ty),
        _ => s.name.clone(),
    }
}

/// The item a view key belongs to (lane 119).
fn item_of(sites: &[SigSite], items: &[Item], key: &str) -> Option<usize> {
    let (sig, slot) = site_of_key(sites, key)?;
    items.iter().position(|it| it.sig == sig && it.slot == slot)
}

/// The implementor or `dyn` a trait entry of the view names, for a counted-borrow line (lane 119).
fn via(key: &str) -> String {
    let words: Vec<&str> = key.split(' ').collect();
    match words.iter().position(|w| *w == "for" || *w == "dyn") {
        Some(i) if words[i] == "dyn" => "dyn".to_string(),
        Some(i) => words.get(i + 1).map(|w| w.to_string()).unwrap_or_default(),
        None => String::new(),
    }
}

/// The labels (implementors or `dyn`) of the counted-borrow differences of item `i`, each once (lane 119).
fn labels_for(counted: &[Diff], sites: &[SigSite], items: &[Item], i: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for d in counted.iter().filter(|d| item_of(sites, items, &d.key) == Some(i)) {
        let label = via(&d.key);
        if !out.contains(&label) {
            out.push(label);
        }
    }
    out
}

fn labels_text(labels: &[String]) -> String {
    let named: Vec<&str> = labels.iter().filter(|l| !l.is_empty()).map(|l| l.as_str()).collect();
    if named.is_empty() {
        String::new()
    } else {
        format!(" (via {})", named.join(", "))
    }
}

/// Whether an item is a counted borrow: a `borrow` of a type that is counted (lane 119), that does not read under the
/// marker anyway (PM-3).
fn is_counted(it: &Item) -> bool {
    it.d.pass == Some(Pass::Borrow) && !it.d.ukind && !it.d.read
}

/// Whether the fallbacks may revert an item first: a counted borrow, or a fragile read (G2).
fn revertible(it: &Item) -> bool {
    is_counted(it) || it.d.fragile
}

/// The `edit` lines of the kept items (lane 119, step 4).
fn edit_outs(plan: &mut FilePlan, items: &[Item], chars: &[char], active: &[bool]) {
    for (i, it) in items.iter().enumerate() {
        let Some(pass) = it.d.pass.filter(|_| active[i]) else {
            continue;
        };
        let (before, after) = shows(chars, it);
        plan.push("edit", it.line, format!("{} `{}` -> `{}`", pass.label(), before, after));
        plan.tally.count_edit(pass, it.d.ukind || it.d.read);
    }
}

/// The implementing type of a receiver of an impl method (lane 119, review lines), `None` for any other item and for a
/// trait declaration, whose receiver lists its implementors instead.
fn receiver_type(sites: &[SigSite], it: &Item) -> Option<String> {
    let sig = &sites[it.sig];
    match it.slot {
        Slot::Param(pi) if !sig.sig_only && sig.params.get(pi).is_some_and(|p| p.receiver) => sig.self_ty.clone(),
        _ => None,
    }
}

/// The review lines of the items (lane 119): counted borrows (a kept one says `(kept)`), the reverted changes and the
/// notes of each site.
fn review_outs(plan: &mut FilePlan, items: &[Item], sites: &[SigSite], chars: &[char], s: &Settled) {
    for (i, it) in items.iter().enumerate() {
        let kept = s.kept_counted.get(&i);
        if it.d.fragile {
            if kept.is_some() {
                plan.review("kept", it.line, &format!("`{}` of `{}`: `borrow unique dyn` kept as written: reading it breaks the front end or changes how the failing program reports", it.name, it.fn_name));
            }
        } else if kept.is_some() || (s.active[i] && is_counted(it)) {
            let names = match kept {
                Some(v) => v.clone(),
                None => labels_for(&s.counted, sites, items, i),
            };
            let (before, after) = type_shows(chars, it);
            let (before, after) = match receiver_type(sites, it) {
                Some(me) => (format!("{} ({})", before, me), format!("{} ({})", after, me)),
                None => (before, after),
            };
            let text = format!(
                "`{}` of `{}`{}: {} -> {} (a copy){}",
                it.name,
                it.fn_name,
                labels_text(&names),
                before,
                after,
                if kept.is_some() { " (kept)" } else { "" }
            );
            plan.review("counted-borrow", it.line, &text);
        }
        if s.reverted.contains(&i) {
            plan.review("kept", it.line, &format!("`{}` of `{}`: an unexpected change, left as written", it.name, it.fn_name));
        }
        for n in &it.d.notes {
            if it.d.pass.is_none() || s.active[i] {
                plan.review(n.kind, it.line, &n.text);
            }
        }
    }
}

/// The outcome of the marker-sensitive check (lane 119): nothing changes, the internal view changes under the marker (its
/// line and text), or the marked text does not normalise (its first line: the old text cannot be verified).
enum Marker {
    Clean,
    Sensitive(usize, String),
    NoNormalise(String),
}

/// The marker-sensitive check (lane 119): a file with no edit and no marker whose internal view changes when the marker
/// is put on top of its expansion. A view that does not normalise in the old text is the kept-file of its settle.
fn marker_sensitive(world: &World, me: usize, orig: &Expanded, prog: &Program) -> Result<Marker, String> {
    let orig_dyn = counted_dyn_of(&orig.text);
    if internal_view(prog, &orig_dyn).is_err() {
        return Ok(Marker::Clean);
    }
    let Ok(marked) = expand(world, me, &with_marker(&world.raw[me]), false) else {
        return Ok(Marker::Clean);
    };
    let Ok((marked_prog, _)) = parse_exp(&marked, &marked.text) else {
        return Ok(Marker::Clean);
    };
    let marked_dyn = counted_dyn_of(&marked.text);
    if let Err(e) = internal_view(&marked_prog, &marked_dyn) {
        return Ok(Marker::NoNormalise(head(&e)));
    }
    let diffs = verify_keep(prog, &orig_dyn, &marked_prog, &marked_dyn, &|l: usize| orig.is_own(l, me))?;
    let Some(d) = diffs.first() else {
        return Ok(Marker::Clean);
    };
    Ok(match orig.at_line(d.line) {
        Some((_, l)) => Marker::Sensitive(l, format!("a `// modes: new` line would change `{}`", split_key(&d.key).0)),
        None => Marker::Clean,
    })
}

/// The first line of the first entry of a diagnostic list (or of an error), or "" (lane 119).
fn head(lines: &[String]) -> String {
    lines.first().and_then(|s| s.lines().next()).unwrap_or("").to_string()
}

/// The number after the last `at line ` of a diagnostic's first line.
fn line_in(text: &str) -> Option<usize> {
    let at = text.rfind("at line ")? + "at line ".len();
    text[at..].split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

/// The E-code (empty for a parse error) and the line of the first diagnostic of a front-end run (lane 119). Only the first
/// line of an entry is read, so a one-entry list reads one diagnostic.
fn first_diag<S: AsRef<str>>(diags: &[S]) -> (String, usize) {
    let first = diags.first().and_then(|d| d.as_ref().lines().next()).unwrap_or("");
    let code = first.strip_prefix("error[").and_then(|r| r.split(']').next()).unwrap_or("").to_string();
    (code, line_in(first).unwrap_or(0))
}

/// The place of a diagnostic: a file of the run and its line in that file's text (lane 119, C-b).
type Place = Option<(usize, usize)>;

/// The E-code and the place of one diagnostic of a front-end run on `exp` (lane 119, C2). A rewritten text (`new`) is one
/// line longer than the original file below its marker, so its line is taken back by `shift` (for `me`) or by the file's
/// own marker (for an imported file).
fn diag_place(world: &World, exp: &Expanded, diag: &str, me: usize, shift: usize, new: bool) -> (String, Place) {
    let (code, line) = first_diag(&[diag]);
    let place = exp.at_line(line).map(|(file, l)| {
        let back = match (new, file == me) {
            (false, _) => 0,
            (true, true) => shift,
            (true, false) => world.added(file) as usize,
        };
        (file, l.saturating_sub(back).max(1))
    });
    (code, place)
}

/// The E-code and the place of the first diagnostic of a front-end run on `exp`: `diag_place` of the first entry, or an
/// empty code and no place when there is none.
fn first_place(world: &World, exp: &Expanded, diags: &[String], me: usize, shift: usize, new: bool) -> (String, Place) {
    diag_place(world, exp, diags.first().map_or("", |d| d.as_str()), me, shift, new)
}

/// The E-code and the place of every diagnostic of a front-end run on `exp`, in order (lane 119, C2).
fn all_places(world: &World, exp: &Expanded, diags: &[String], me: usize, shift: usize, new: bool) -> Vec<(String, Place)> {
    diags.iter().map(|d| diag_place(world, exp, d, me, shift, new)).collect()
}

/// `line N` for a place in the file itself, `<file> line N` for an imported file (lane 119, C-b).
fn place_text(world: &World, me: usize, place: Place) -> String {
    match place {
        Some((file, l)) if file == me => format!("line {}", l),
        Some((file, l)) => format!("{} line {}", world.name(file), l),
        None => "no line".to_string(),
    }
}

/// The line of a diagnostic in the file itself, or `fallback` when it lies in an imported file (lane 119, C-b).
fn place_line(me: usize, place: Place, fallback: usize) -> usize {
    match place {
        Some((file, l)) if file == me => l,
        _ => fallback,
    }
}

fn code_name(code: &str) -> &str {
    if code.is_empty() {
        "parse"
    } else {
        code
    }
}

/// The `compile-fail` text of a file that fails in both texts (lane 119, step 7; C2). `old` and `new` are the places of
/// all the diagnostics of each side, in order: `same` when every diagnostic keeps its code and place, `differs after the
/// first diagnostic` when the first is the same and a later one changes, else `differs` with the first one of each side.
fn compile_fail_text(world: &World, me: usize, old: &[(String, Place)], new: &[(String, Place)]) -> String {
    let old_first = old.first().cloned().unwrap_or_default();
    let new_first = new.first().cloned().unwrap_or_default();
    if old == new {
        format!("same ({} at {})", code_name(&old_first.0), place_text(world, me, old_first.1))
    } else if old_first == new_first {
        let (code, place) = (code_name(&old_first.0), place_text(world, me, old_first.1));
        format!("differs after the first diagnostic ({} at {}; old {}, new {} diagnostics)", code, place, old.len(), new.len())
    } else {
        format!(
            "differs (old {} at {}, new {} at {})",
            code_name(&old_first.0),
            place_text(world, me, old_first.1),
            code_name(&new_first.0),
            place_text(world, me, new_first.1)
        )
    }
}

/// `diagnostic k: old CODE at PLACE, new CODE at PLACE` for the first diagnostic (1-based) where the two lists of places
/// differ, `none` for a side that has no k-th diagnostic; empty when the lists are the same (lane 119, C2).
fn first_diff_text(world: &World, me: usize, old: &[(String, Place)], new: &[(String, Place)]) -> String {
    let side = |d: Option<&(String, Place)>| match d {
        Some((code, place)) => format!("{} at {}", code_name(code), place_text(world, me, *place)),
        None => "none".to_string(),
    };
    match (0..old.len().max(new.len())).find(|&k| old.get(k) != new.get(k)) {
        Some(k) => format!("diagnostic {}: old {}, new {}", k + 1, side(old.get(k)), side(new.get(k))),
        None => String::new(),
    }
}

/// The span of the `own` word of a parameter, and the char after it (lane 119, pass 4): a prefix, a receiver's mode
/// word, or the `own` of a registry function type.
fn own_span(p: &ParamSite) -> Option<(usize, usize)> {
    match (&p.prefix, &p.mode) {
        (Some(w), _) if w.text == "own" => Some((w.start, p.name_at)),
        (None, Some(w)) if w.text == "own" => Some((w.start, p.inner_at)),
        (None, None) if p.ty.name == "own" && p.ty.args.len() == 1 => Some((p.start, p.inner_at)),
        _ => None,
    }
}

/// The line in the original file of a line of the rewritten text (lane 119): one less below the marker line.
fn orig_line(line: usize, shift: usize) -> usize {
    line.saturating_sub(shift).max(1)
}

/// Pass 4 (lane 119, step 8): each `own` parameter of file `me` of unique-kind whose `own` can be dropped while the
/// program still passes the front end is a drop candidate. `exp` is the rewritten expansion; `shift` is 1 when the file
/// has the marker added.
fn pass4_outs(me: usize, exp: &Expanded, shift: usize, kinds: &mut Kinds) -> Vec<Out> {
    let Ok((prog, sites)) = parse_exp(exp, &exp.text) else {
        return Vec::new();
    };
    let mut outs = Vec::new();
    for sig in &sites {
        let selves = selves_of(&prog, sig);
        for p in &sig.params {
            let Some((start, end)) = own_span(p) else {
                continue;
            };
            let Some((file, line)) = exp.at_line(p.line) else {
                continue;
            };
            if file != me {
                continue;
            }
            // The `own` of a unique-kind type, and (PM-3) of a `dyn`, a `unique dyn` and a bare type parameter: the tool
            // writes those `own` words, and without one the parameter would read.
            let t = unwrap_mode(&p.ty);
            if kind_of(kinds, &t, &sig.tparams, sig.line, &selves) != Some(true) && !(t.name == "dyn" || is_unique_dyn(&t) || is_bare_tparam(sig, &t)) {
                continue;
            }
            // The edit removes an `own` word within one line, so the lines of `exp` keep their marks.
            if front_end_exp(exp, &apply(&exp.text, &[(start, end, String::new())])).is_ok() {
                let text = format!("own {} of {} is never moved or mutated (drop candidate)", p.name, sig.name);
                outs.push(Out { prefix: "pass4", line: orig_line(line, shift), text });
            }
        }
    }
    outs
}

/// Plans file `me` once its imports are planned (lane 119, steps 1-8 on its expansion, C-b): decides every site of the
/// file, settles the rewrite against the internal view, runs the front end on the old and the new expansion (with the
/// broken fallback and the compile-fail fallback), and with `pass4` lists the `own` words that can be dropped.
fn plan_own(world: &World, me: usize, flags: Flags) -> Planned {
    // G7 (lane 322): a plain `self` of a counted type reads under the marker. When that breaks the front end, the method
    // groups the diagnostics point into take `own self` (the finest granularity: a trait method with its impls, or one
    // inherent method) and the file is planned again; when none is named, every group does.
    let mut forced = Forced::default();
    loop {
        let mut retry: Option<Vec<String>> = None;
        let mut meta = Meta::default();
        let mut planned = plan_own_with(world, me, flags, &forced, &mut retry, &mut meta);
        match retry {
            None => {
                planned.groups = meta.groups;
                let mut esc = meta.own_groups;
                esc.extend(meta.forced_groups);
                esc.sort();
                esc.dedup();
                esc.retain(|g| g.contains('#') && !world.forced.contains(g));
                planned.escalate = esc;
                return planned;
            }
            Some(groups) => {
                if groups.is_empty() {
                    forced.all = true;
                } else {
                    forced.groups.extend(groups);
                }
            }
        }
    }
}

/// The method groups of the plain counted receivers (`Item::d.cand`) that the diagnostics `diags` of the rewritten
/// expansion `new_exp` point into (lane 322, G7): the group of the signature that encloses each diagnostic's line.
fn blamed_groups(world: &World, orig: &Expanded, new_exp: &Expanded, diags: &[String], me: usize, shift: usize, sites: &[SigSite], items: &[Item]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (_, place) in all_places(world, new_exp, diags, me, shift, true) {
        let Some((file, l)) = place else {
            continue;
        };
        if file != me {
            continue;
        }
        let enclosing = sites
            .iter()
            .enumerate()
            .filter_map(|(i, s)| {
                let (f, sl) = orig.at_line(s.line)?;
                (f == me && sl <= l && !s.registry).then_some((sl, i))
            })
            .max();
        let Some((_, si)) = enclosing else {
            continue;
        };
        if let Some(g) = items.iter().find(|it| it.sig == si && it.d.cand.is_some() && !it.d.forced).and_then(|it| it.d.cand.clone()) {
            if !out.contains(&g) {
                out.push(g);
            }
        }
    }
    out
}

/// `plan_own` with the method groups in `forced` taking `own self` (lane 322). `retry` is set to the groups to force
/// next (empty: all) when the rewrite breaks the front end through a plain counted receiver that reads.
fn plan_own_with(world: &World, me: usize, flags: Flags, forced: &Forced, retry: &mut Option<Vec<String>>, meta: &mut Meta) -> Planned {
    let raw = world.raw[me].as_str();
    let orig = match expand(world, me, raw, false) {
        Ok(e) => e,
        Err(msg) => return Planned::skipped(raw, msg),
    };
    let (prog, sites) = match parse_exp(&orig, &orig.text) {
        Ok(p) => p,
        Err(e) => return Planned::skipped(raw, e),
    };
    let marker_orig = orig.reads[&me];
    let raw_starts = line_starts(raw);
    let mut kinds = Kinds::new(&prog);
    let old_err = front_end_exp(&orig, &orig.text).err();
    // A program that fails the front end cannot say whether a read receiver holds: its counted receivers take `own self`,
    // which keeps their internal view exactly.
    let mut forced = forced.clone();
    forced.all |= old_err.is_some();
    forced.groups.extend(world.forced.iter().cloned());
    let orig_chars: Vec<char> = orig.text.chars().collect();
    let groups: Vec<String> = sites.iter().map(|sig| group_key(&prog, &orig, sig)).collect();
    meta.groups = {
        let mut g: Vec<String> = sites.iter().zip(&groups).filter(|(sig, _)| sig.params.first().is_some_and(|p| p.receiver)).map(|(_, g)| g.clone()).collect();
        g.sort();
        g.dedup();
        g.retain(|k| k.contains('#'));
        g
    };
    let items: Vec<Item> = decide_all(&mut kinds, &prog, &sites, &groups, marker_orig, &orig_chars, &forced, meta)
        .into_iter()
        .filter_map(|it| localise(it, &orig, me, &raw_starts))
        .collect();
    meta.forced_groups = items.iter().filter(|it| it.d.forced).filter_map(|it| it.d.cand.clone()).collect();
    let cx = Ctx {
        world,
        me,
        raw,
        orig: &orig,
        prog: &prog,
        sites: &sites,
        items: &items,
        marker_orig,
        dyn_orig: counted_dyn_of(&orig.text),
        flags,
    };
    let line0 = cx.line0();
    // A file kept by the import rule (lane 296a, `keep_imports`) is not settled: it keeps its text and says why.
    let mut s = match world.pinned.get(&me) {
        Some(why) => cx.kept(line0, why.clone()),
        None => settle(&cx),
    };
    if let Some(msg) = s.failure.take() {
        return Planned::failed(raw, msg);
    }
    let mut new_exp = match expand(world, me, &s.text, true) {
        Ok(e) => e,
        Err(msg) => return Planned::failed(raw, msg),
    };
    let check = |exp: &Expanded| if exp.text == orig.text { old_err.clone() } else { front_end_exp(exp, &exp.text).err() };
    let changed_exp = new_exp.text != orig.text;
    let mut new_err = check(&new_exp);
    // A file the verify already keeps as written has no change of its own to drop: its expansion differs only through
    // the rewrites of the files it imports, which the import rule (lane 296a, `keep_imports`) keeps as written when they
    // break it. The two fallbacks below leave it, so its reason stays the verify's.
    let own_change = changed_exp && s.kept.is_none();
    if own_change && old_err.is_none() && new_err.is_some() && items.iter().any(|it| it.d.cand.is_some() && !it.d.forced) {
        let ne = new_err.as_deref().unwrap_or_default();
        let mut groups = blamed_groups(world, &orig, &new_exp, ne, me, s.added as usize, &sites, &items);
        groups.retain(|g| !forced.groups.contains(g));
        *retry = Some(groups);
        return Planned::skipped(raw, String::new());
    }
    if own_change && old_err.is_none() && new_err.is_some() {
        // The broken fallback (lane 119): the counted borrows of the file are kept first; if the rewrite still breaks
        // the front end, every change of the file is dropped and the file is kept as written.
        let counted: Vec<usize> = (0..items.len()).filter(|&i| s.active[i] && revertible(&items[i])).collect();
        if !counted.is_empty() {
            for &i in &counted {
                let labels = labels_for(&s.counted, &sites, &items, i);
                s.active[i] = false;
                s.kept_counted.entry(i).or_insert(labels);
            }
            s.added = cx.wants_marker(&s.active);
            s.text = render(raw, &items, &s.active, s.added);
            new_exp = match expand(world, me, &s.text, true) {
                Ok(e) => e,
                Err(msg) => return Planned::failed(raw, msg),
            };
            new_err = check(&new_exp);
        }
        if new_err.is_some() {
            let first = new_err.as_ref().map(|ne| head(ne)).unwrap_or_default();
            s.active.iter_mut().for_each(|a| *a = false);
            s.added = false;
            s.text = raw.to_string();
            s.kept = Some((line0, format!("the rewrite broke the front end: {}", first)));
            new_exp = match expand(world, me, raw, true) {
                Ok(e) => e,
                Err(msg) => return Planned::failed(raw, msg),
            };
            new_err = check(&new_exp);
        }
    }
    // The compile-fail fallback (lane 119): a program that fails the front end keeps its diagnostics (every code and
    // place, in order) after the rewrite, unless its counted borrows explain the change (they become copies; listed for
    // review). Otherwise every change of the file is dropped and the file is kept as written.
    if own_change && old_err.is_some() {
        let old_all = all_places(world, &orig, old_err.as_deref().unwrap_or_default(), me, 0, false);
        let mut new_all = new_err.as_ref().map(|ne| all_places(world, &new_exp, ne, me, s.added as usize, true));
        if new_all.as_ref() != Some(&old_all) {
            // A fragile read (G2) goes first: a failing program keeps its diagnostics, the old spelling stays.
            let fragile: Vec<usize> = (0..items.len()).filter(|&i| s.active[i] && items[i].d.fragile).collect();
            if !fragile.is_empty() {
                for &i in &fragile {
                    s.active[i] = false;
                    s.kept_counted.entry(i).or_default();
                }
                s.added = cx.wants_marker(&s.active);
                s.text = render(raw, &items, &s.active, s.added);
                new_exp = match expand(world, me, &s.text, true) {
                    Ok(e) => e,
                    Err(msg) => return Planned::failed(raw, msg),
                };
                new_err = check(&new_exp);
                new_all = new_err.as_ref().map(|ne| all_places(world, &new_exp, ne, me, s.added as usize, true));
            }
        }
        if new_all.as_ref() != Some(&old_all) {
            let counted: Vec<usize> = (0..items.len()).filter(|&i| s.active[i] && revertible(&items[i])).collect();
            let mut explained = false;
            if !counted.is_empty() {
                let mut active_v = s.active.clone();
                for &i in &counted {
                    active_v[i] = false;
                }
                let added_v = cx.wants_marker(&active_v);
                let text_v = render(raw, &items, &active_v, added_v);
                let exp_v = match expand(world, me, &text_v, true) {
                    Ok(e) => e,
                    Err(msg) => return Planned::failed(raw, msg),
                };
                if let Some(err_v) = check(&exp_v) {
                    explained = all_places(world, &exp_v, &err_v, me, added_v as usize, true) == old_all;
                }
            }
            if !explained {
                let old_first = old_all.first().cloned().unwrap_or_default();
                let reason = match &new_all {
                    Some(na) if na.first() == old_all.first() => {
                        format!("the rewrite changes a later diagnostic of a failing program: {}", first_diff_text(world, me, &old_all, na))
                    }
                    Some(na) => format!(
                        "the rewrite changes the first diagnostic of a failing program: {}",
                        compile_fail_text(world, me, &old_all, na)
                    ),
                    None => format!(
                        "the rewrite changes the first diagnostic of a failing program: old {} at {}, new accepted",
                        code_name(&old_first.0),
                        place_text(world, me, old_first.1)
                    ),
                };
                s.active.iter_mut().for_each(|a| *a = false);
                s.added = false;
                s.text = raw.to_string();
                s.kept = Some((line0, reason));
                new_exp = match expand(world, me, raw, true) {
                    Ok(e) => e,
                    Err(msg) => return Planned::failed(raw, msg),
                };
                new_err = check(&new_exp);
            }
        }
    }
    let added = s.added;
    let shift = added as usize;
    let chars: Vec<char> = raw.chars().collect();
    let mut plan = FilePlan { changed: s.text != raw, text: s.text.clone(), ..FilePlan::default() };
    edit_outs(&mut plan, &items, &chars, &s.active);
    if added {
        plan.tally.markers += 1;
        plan.push("edit", marker_line(raw), "marker `// modes: new`".to_string());
    }
    review_outs(&mut plan, &items, &sites, &chars, &s);
    if let Some((line, reason)) = &s.kept {
        plan.review("kept-file", *line, reason);
    }
    if !plan.changed && !marker_orig {
        match marker_sensitive(world, me, &orig, &prog) {
            Ok(Marker::Sensitive(line, text)) => plan.review("marker-sensitive", line, &text),
            Ok(Marker::NoNormalise(msg)) if s.kept.is_none() => {
                plan.review("kept-file", line0, &format!("normalise-error: {}", msg));
            }
            Ok(_) => {}
            Err(msg) => return Planned::failed(raw, msg),
        }
    }
    if new_exp.text != orig.text {
        match (&old_err, &new_err) {
            (None, Some(ne)) => {
                let (_, place) = first_place(world, &new_exp, ne, me, shift, true);
                let text = match place {
                    Some((file, _)) if file != me => format!("{} (in {})", head(ne), place_text(world, me, place)),
                    _ => head(ne),
                };
                plan.tally.broken += 1;
                plan.push("broken", place_line(me, place, line0), text);
            }
            (Some(oe), Some(ne)) => {
                let old = all_places(world, &orig, oe, me, 0, false);
                let new = all_places(world, &new_exp, ne, me, shift, true);
                let place = new.first().and_then(|p| p.1);
                plan.push("compile-fail", place_line(me, place, line0), compile_fail_text(world, me, &old, &new));
            }
            (Some(oe), None) => {
                let old = first_place(world, &orig, oe, me, 0, false);
                let text = format!("differs (old {} at {}, new accepted)", code_name(&old.0), place_text(world, me, old.1));
                plan.push("compile-fail", place_line(me, old.1, line0), text);
            }
            _ => {}
        }
    }
    if flags.pass4 && new_err.is_none() {
        let outs = pass4_outs(me, &new_exp, shift, &mut kinds);
        plan.tally.pass4 += outs.len();
        plan.outs.extend(outs);
    }
    Planned { plan, added, cycle: None, groups: Vec::new(), escalate: Vec::new() }
}

/// The options of `fix --modes` (lane 119).
#[derive(Default)]
struct Options {
    modes: bool,
    pass4: bool,
    keep_counted: bool,
    write_to: Option<PathBuf>,
    files_from: Option<String>,
    paths: Vec<String>,
}

impl Options {
    fn flags(&self) -> Flags {
        Flags { pass4: self.pass4, keep_counted: self.keep_counted }
    }
}

fn parse_args(args: &[String]) -> Result<Options, String> {
    let mut o = Options::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--modes" => o.modes = true,
            "--pass4" => o.pass4 = true,
            "--keep-counted-borrow" => o.keep_counted = true,
            "--write-to" => o.write_to = Some(PathBuf::from(it.next().ok_or("--write-to needs a directory")?)),
            "--files-from" => o.files_from = Some(it.next().ok_or("--files-from needs a list file")?.clone()),
            s if s.starts_with("--") => return Err(format!("unknown option `{}`", s)),
            _ => o.paths.push(a.clone()),
        }
    }
    if !o.modes || (o.paths.is_empty() && o.files_from.is_none()) {
        return Err(USAGE.to_string());
    }
    Ok(o)
}

/// The `.cm` and `.rs` files under `dir`, sorted, recursively; `target`, `scratch` and `.git` are skipped (lane 119).
fn walk(dir: &Path, out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for e in entries {
        let name = e.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let is_dir = std::fs::symlink_metadata(&e).map(|m| m.is_dir()).unwrap_or(false);
        if is_dir {
            if !matches!(name.as_str(), "target" | "scratch" | ".git") {
                walk(&e, out);
            }
        } else if name.ends_with(".cm") || name.ends_with(".rs") {
            out.push(e.to_string_lossy().into_owned());
        }
    }
}

/// The files to plan: the paths given, the lines of `--files-from`, and the files under each directory given.
fn collect_inputs(opts: &Options) -> Result<Vec<String>, String> {
    let mut given = opts.paths.clone();
    if let Some(list) = &opts.files_from {
        let text = std::fs::read_to_string(list).map_err(|e| format!("cannot read {}: {}", list, e))?;
        given.extend(text.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from));
    }
    let mut out = Vec::new();
    for p in given {
        if Path::new(&p).is_dir() {
            walk(Path::new(&p), &mut out);
        } else {
            out.push(p);
        }
    }
    Ok(out)
}

/// `--write-to DIR` must not exist or be empty (lane 119); it is created when missing.
fn prepare_dir(dir: &Path) -> Result<(), String> {
    if !dir.exists() {
        return std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {}", dir.display(), e));
    }
    let mut entries = std::fs::read_dir(dir).map_err(|e| format!("cannot read {}: {}", dir.display(), e))?;
    if entries.next().is_some() {
        return Err(format!("--write-to {} must not exist or be empty", dir.display()));
    }
    Ok(())
}

/// The path as given, without its root and any `.` or `..` part, so that it stays under the output directory.
fn relative(path: &str) -> PathBuf {
    Path::new(path).components().filter_map(|c| if let Component::Normal(n) = c { Some(n) } else { None }).collect()
}

fn write_rewrite(dir: &Path, path: &str, text: &str) -> Result<(), String> {
    let target = dir.join(relative(path));
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("cannot create {}: {}", parent.display(), e))?;
    }
    std::fs::write(&target, text).map_err(|e| format!("cannot write {}: {}", target.display(), e))
}

/// The counts of a run, for the summary line (lane 119).
#[derive(Default)]
struct Totals {
    files: usize,
    parsed: usize,
    changed: usize,
    tally: Tally,
    failed: bool,
}

/// What the planning phase of a run leaves for one input (lane 119c): every `.cm` input is planned before any is
/// reported, so that `keep_imports` sees every file of the run.
enum Input {
    /// A `.rs` file: its snippets are planned and printed by `fix_snippets` when it is reported.
    Rust,
    /// The file cannot be read: the error.
    Unreadable(String),
    /// The planner panicked on the file.
    Panicked,
    /// The file, planned.
    Loaded(usize),
}

/// Loads and plans one `.cm` input (lane 119); a `.rs` input is left to the report.
fn plan_input(path: &str, flags: Flags, world: &mut World) -> Input {
    if path.ends_with(".rs") {
        return Input::Rust;
    }
    let idx = match world.load(Path::new(path)) {
        Ok(i) => i,
        Err(e) => return Input::Unreadable(e.to_string()),
    };
    if world.done[idx].is_none() && catch_unwind(AssertUnwindSafe(|| plan_file(world, idx, flags))).is_err() {
        world.busy.iter_mut().for_each(|b| *b = false);
        return Input::Panicked;
    }
    Input::Loaded(idx)
}

/// Prints the lines of one planned input; writes the rewrite when `--write-to` is given (lane 119). Imported files are
/// planned for their context and are neither printed nor written unless they are inputs too.
fn report_input(path: &str, input: &Input, opts: &Options, world: &World, totals: &mut Totals) {
    let idx = match input {
        Input::Rust => {
            let snip = crate::fix_snippets::run(path, opts.flags(), opts.write_to.as_deref());
            totals.files += 1;
            totals.parsed += snip.parsed as usize;
            totals.changed += snip.changed as usize;
            totals.failed |= snip.failed;
            totals.tally.add(&snip.tally);
            return;
        }
        Input::Unreadable(e) => {
            println!("skip {}: cannot read: {}", path, e);
            totals.failed = true;
            return;
        }
        Input::Panicked => {
            totals.files += 1;
            println!("error {}: the planner failed", path);
            totals.failed = true;
            return;
        }
        Input::Loaded(idx) => *idx,
    };
    totals.files += 1;
    let Some(done) = world.done[idx].as_ref() else {
        return;
    };
    let plan = &done.plan;
    if let Some(e) = &plan.error {
        println!("skip {}: {}", path, head(std::slice::from_ref(e)));
        totals.failed = true;
        return;
    }
    totals.parsed += 1;
    if let Some(msg) = &plan.failure {
        println!("error {}: {}", path, msg);
        totals.failed = true;
        return;
    }
    for o in &plan.outs {
        println!("{} {}:{}: {}", o.prefix, path, o.line, o.text);
    }
    totals.tally.add(&plan.tally);
    if plan.changed {
        totals.changed += 1;
    }
    if let Some(dir) = &opts.write_to {
        if plan.changed && plan.tally.broken == 0 {
            if let Err(e) = write_rewrite(dir, path, &plan.text) {
                println!("error {}: {}", path, e);
                totals.failed = true;
            }
        }
    }
}

/// The summary line (lane 119).
fn summary(t: &Totals) -> String {
    let e = &t.tally;
    let r = e.reviews;
    format!(
        "summary: files {}, parsed {}, changed {}, edits {} (pass1 borrow {} [unique-kind {}, counted {}], var {}, unique {}; pass2 own {}, ret {}; markers {}), review {} (counted-borrow {}, type-change {}, kept {}, kept-file {}, unresolved {}, marker-sensitive {}), broken {}, pass4 {}",
        t.files,
        t.parsed,
        t.changed,
        e.edits(),
        e.borrow_unique + e.borrow_counted,
        e.borrow_unique,
        e.borrow_counted,
        e.var,
        e.unique,
        e.own,
        e.ret,
        e.markers,
        r.iter().sum::<usize>(),
        r[0],
        r[1],
        r[2],
        r[3],
        r[4],
        r[5],
        e.broken,
        e.pass4
    )
}

/// `caiman-proto fix --modes ...` (lane 119). Exit 0 when every file was planned, 1 when a file failed to parse, a
/// rewrite broke the front end, a tool failure happened or a write failed, 2 on a usage error.
pub fn main(args: &[String]) -> ExitCode {
    crate::diag::set_json(true);
    let opts = match parse_args(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{}", e);
            return ExitCode::from(2);
        }
    };
    if let Some(dir) = &opts.write_to {
        if let Err(e) = prepare_dir(dir) {
            eprintln!("{}", e);
            return ExitCode::from(2);
        }
    }
    let inputs = match collect_inputs(&opts) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{}", e);
            return ExitCode::from(2);
        }
    };
    let mut world = World::default();
    let mut planned: Vec<Input> = inputs.iter().map(|path| plan_input(path, opts.flags(), &mut world)).collect();
    let roots: Vec<usize> = planned.iter().filter_map(|i| if let Input::Loaded(f) = i { Some(*f) } else { None }).collect();
    let panicked = keep_imports(&mut world, &roots, opts.flags());
    for input in planned.iter_mut() {
        if matches!(input, Input::Loaded(f) if panicked.contains(f)) {
            *input = Input::Panicked;
        }
    }
    let mut totals = Totals::default();
    for (path, input) in inputs.iter().zip(&planned) {
        report_input(path, input, &opts, &world, &mut totals);
    }
    println!("{}", summary(&totals));
    if totals.failed || totals.tally.broken > 0 {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// The output lines of a plan as `prefix:line text`.
    fn lines(plan: &FilePlan) -> Vec<String> {
        plan.outs.iter().map(|o| format!("{}:{} {}", o.prefix, o.line, o.text)).collect()
    }

    /// Plans one in-memory source as the only file of a run (it has no includes).
    fn plan_with(src: &str, flags: Flags) -> FilePlan {
        plan_text(src, flags)
    }

    fn plan_source(src: &str, pass4: bool) -> FilePlan {
        plan_with(src, Flags { pass4, keep_counted: false })
    }

    /// A fresh directory under the system temp directory for one test (lane 119, C-b). The test removes it.
    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("caiman-l119-{}-{}", std::process::id(), name));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create the scratch directory");
        dir
    }

    #[test]
    fn apply_replaces_inserts_and_deletes_by_char_offsets() {
        assert_eq!(apply("abcdef", &[(1, 2, "X".to_string()), (3, 3, "Y".to_string()), (4, 6, String::new())]), "aXcYd");
    }

    #[test]
    fn split_key_drops_the_line_and_returns_it() {
        assert_eq!(split_key("fn f @12 #1 b"), ("fn f #1 b".to_string(), 12));
        assert_eq!(split_key("fn g @3 ret"), ("fn g ret".to_string(), 3));
    }

    #[test]
    fn site_of_key_names_the_parameter_or_return_of_a_site() {
        let (_, sites) = parser::parse_sites("fn f(a: Int): Int {\n    a\n}\n").unwrap();
        assert_eq!(site_of_key(&sites, "fn f @1 #1 a"), Some((0, Slot::Param(0))));
        assert_eq!(site_of_key(&sites, "fn f @1 ret"), Some((0, Slot::Ret)));
        assert_eq!(site_of_key(&sites, "fn convert[A,B] @1 #1 self"), None);
    }

    #[test]
    fn first_diag_reads_the_code_and_the_line() {
        assert_eq!(first_diag(&["error[E0202]: bad thing at line 6\nhelp: x".to_string()]), ("E0202".to_string(), 6));
        assert_eq!(first_diag(&["error: unexpected token at line 3".to_string()]), (String::new(), 3));
    }

    #[test]
    fn borrow_of_a_unique_kind_reads_under_the_marker() {
        let src = "fn total(b: borrow Bytes): Int {\n    bytes_len(b)\n}\npub fn main() {\n    let b = bytes_new(2);\n    print(total(b), total(b));\n}\n";
        let plan = plan_source(src, false);
        assert_eq!(plan.text, format!("{}{}", MARKER, src.replace("b: borrow Bytes", "b: Bytes")));
        assert_eq!(lines(&plan), vec!["edit:1 pass1 borrow `b: borrow Bytes` -> `b: Bytes`", "edit:1 marker `// modes: new`"]);
        assert_eq!(plan.tally.broken, 0);
    }

    #[test]
    fn counted_borrow_is_listed_for_review() {
        let src = "struct Link {\n    fd: Int\n}\nfn fd_of(c: borrow Link): Int {\n    c.fd\n}\npub fn main() {\n    let l = Link { fd: 4 };\n    print(fd_of(l));\n}\n";
        let plan = plan_source(src, false);
        assert_eq!(plan.text, format!("{}{}", MARKER, src.replace("c: borrow Link", "c: Link")));
        assert!(lines(&plan).contains(&"review:4 counted-borrow `c` of `fd_of`: borrow Link -> Link (a copy)".to_string()), "{:?}", lines(&plan));
        assert_eq!(plan.tally.reviews[0], 1);
    }

    #[test]
    fn keep_counted_borrow_keeps_the_old_spelling_and_says_so() {
        let src = "struct Link {\n    fd: Int\n}\nfn fd_of(c: borrow Link): Int {\n    c.fd\n}\npub fn main() {\n    let l = Link { fd: 4 };\n    print(fd_of(l));\n}\n";
        let plan = plan_with(src, Flags { pass4: false, keep_counted: true });
        assert!(!plan.changed, "{:?}", lines(&plan));
        assert_eq!(plan.text, src);
        assert_eq!(lines(&plan), vec!["review:4 counted-borrow `c` of `fd_of`: borrow Link -> Link (a copy) (kept)"]);
    }

    #[test]
    fn borrow_of_a_dyn_is_kept_with_its_review_line() {
        let src = "trait Shape {\n    fn area(self): Int;\n}\nstruct Sq {\n    side: Int\n}\nimpl Shape for Sq {\n    fn area(self): Int {\n        self.side\n    }\n}\nfn take(s: borrow dyn Shape): Int {\n    s.area()\n}\npub fn main() {\n    print(take(Sq { side: 3 }));\n}\n";
        // Lane 322 (G1): `borrow dyn` has a spelling now (`s: dyn Shape`), but this trait is unsealed, so the program fails the
        // front end and the rewrite changes a later diagnostic of it: the file is kept as written, with that reason.
        let plan = plan_source(src, false);
        assert!(!lines(&plan).iter().any(|l| l.starts_with("edit")), "{:?}", lines(&plan));
        assert!(
            lines(&plan).iter().any(|l| l.starts_with("review:2 kept-file the rewrite changes a later diagnostic of a failing program:")),
            "{:?}",
            lines(&plan)
        );
        assert!(!lines(&plan).iter().any(|l| l.contains("borrow of a dyn")), "{:?}", lines(&plan));
    }

    #[test]
    fn a_dyn_entry_exists_only_for_a_kind_an_implementor_has() {
        let counted_only = parser::parse("trait T {\n    fn m(borrow self): Int;\n}\nstruct S {\n    n: Int\n}\nimpl T for S {\n    fn m(borrow self): Int {\n        self.n\n    }\n}\n").unwrap();
        let keys: Vec<String> = internal_view(&counted_only, &HashSet::new()).unwrap().into_iter().map(|(k, _, _)| k).collect();
        assert!(keys.iter().any(|k| k.contains(" dyn counted")), "{:?}", keys);
        assert!(!keys.iter().any(|k| k.contains(" dyn unique")), "{:?}", keys);
        let no_impl = parser::parse("trait T {\n    fn m(borrow self): Int;\n}\n").unwrap();
        assert!(internal_view(&no_impl, &HashSet::new()).unwrap().iter().all(|(k, _, _)| !k.contains(" dyn ")));
    }

    #[test]
    fn a_counted_dyn_written_in_the_text_gets_its_entry_even_with_unique_implementors() {
        // Lane 119 (C-b, step 1): `borrow dyn Shape` is a counted dyn; its only implementor is unique-kind, so the trait has
        // no counted implementor, yet a call through the dyn reads the counted receiver mode.
        let src = "trait Shape {\n    fn area(borrow self): Int;\n}\nunique type Sq {\n    side: Int,\n    data: Bytes\n}\nimpl Shape for Sq {\n    fn area(borrow self): Int {\n        self.side\n    }\n}\nfn take(a: borrow dyn Shape): Int {\n    a.area()\n}\npub fn main() {\n    print(take(Sq { side: 3, data: bytes_new(1) }));\n}\n";
        let prog = parser::parse(src).unwrap();
        let dyn_keys = |set: &HashSet<String>| -> Vec<String> {
            internal_view(&prog, set).unwrap().into_iter().map(|(k, _, _)| k).filter(|k| k.contains(" dyn ")).collect()
        };
        assert!(dyn_keys(&HashSet::new()).iter().all(|k| k.ends_with(" dyn unique")), "{:?}", dyn_keys(&HashSet::new()));
        let written = counted_dyn_of(src);
        assert_eq!(written, HashSet::from(["Shape".to_string()]));
        let with_written = dyn_keys(&written);
        assert!(with_written.iter().any(|k| k.starts_with("trait Shape area @2 ") && k.ends_with(" dyn counted")), "{:?}", with_written);
        // `unique dyn S` is a unique dyn, a comment is no text at all, and a `dyn` of a second trait is found.
        assert!(counted_dyn_of("fn f(b: unique dyn Shape) {}\n").is_empty());
        assert!(counted_dyn_of("// borrow dyn Shape\nfn f(b: dyn Other) {}\n").iter().eq(["Other".to_string()].iter()));
    }

    #[test]
    fn a_trait_receiver_named_by_the_return_keeps_its_borrow() {
        // Lane 119 (C-a, step 2): `borrow[self]` in the trait's return. Lane 322 (K4, G3, G7): the receiver and the counted
        // `k` named by the return read, so both lose their `borrow`; the return keeps its `borrow[..]`.
        let src = "trait Pk {\n    fn pk(borrow self): borrow[self] Bytes;\n}\nimpl Pk for Bytes {\n    fn pk(borrow self): borrow[self] Bytes {\n        self\n    }\n}\nfn g[K: Pk](k: borrow K): borrow[k] Bytes {\n    k.pk()\n}\npub fn main() {\n    let n = arena a {\n        let b = bytes_new_in(a, 8);\n        let s = g(b);\n        bytes_len(s)\n    };\n    print(n);\n}\n";
        let plan = plan_source(src, false);
        assert!(plan.failure.is_none() && plan.error.is_none(), "{:?} {:?}", plan.failure, plan.error);
        assert_eq!(plan.tally.broken, 0, "{:?}", lines(&plan));
        assert!(plan.text.contains("    fn pk(self): borrow[self] Bytes;\n}"), "{}", plan.text);
        assert!(plan.text.contains("fn g[K: Pk](k: K): borrow[k] Bytes {"), "{}", plan.text);
        assert!(!lines(&plan).iter().any(|l| l.starts_with("review")), "{:?}", lines(&plan));
        assert!(lines(&plan).contains(&"edit:2 pass1 borrow `borrow self` -> `self`".to_string()), "{:?}", lines(&plan));
        assert!(lines(&plan).contains(&"edit:9 pass1 borrow `k: borrow K` -> `k: K`".to_string()), "{:?}", lines(&plan));
    }

    #[test]
    fn a_counted_receiver_of_an_impl_method_names_its_type() {
        // Lane 119 (review lines, step 3): the impl method names `Key`; the trait declaration lists its implementors.
        let src = "struct Key {\n    a: Int\n}\ntrait Show {\n    fn show(borrow self): Int;\n}\nimpl Show for Key {\n    fn show(borrow self): Int {\n        self.a\n    }\n}\npub fn main() {\n    let k = Key { a: 2 };\n    print(k.show());\n}\n";
        let plan = plan_source(src, false);
        // Lane 322 (G7): a `self` reads under the marker, so `borrow self` -> `self` of a counted type is no copy and no review line.
        assert!(lines(&plan).contains(&"edit:8 pass1 borrow `borrow self` -> `self`".to_string()), "{:?}", lines(&plan));
        assert!(lines(&plan).contains(&"edit:5 pass1 borrow `borrow self` -> `self`".to_string()), "{:?}", lines(&plan));
        assert!(!lines(&plan).iter().any(|l| l.starts_with("review")), "{:?}", lines(&plan));
        assert_eq!(plan.tally.borrow_unique, 2, "{:?}", lines(&plan));
    }

    #[test]
    fn a_dyn_receiver_rewrite_that_changes_the_counted_dyn_is_reverted_and_the_first_error_stays() {
        // Lane 119 (C-b, step 1): the repro of lane 035 (`borrow dyn Shape` with a unique implementor). The trait's
        // `borrow self` is kept, so the rewrite fails the front end at the same place as the original (E0118, shifted by the marker).
        let src = "sealed trait Shape {\n    fn area(borrow self): Int;\n    fn eat(unique self): Int;\n}\nunique type Sq { side: Int, data: Bytes }\nimpl Shape for Sq {\n    fn area(borrow self): Int { self.side }\n    fn eat(unique self): Int { let Sq { side, data } = self; side + bytes_len(data) }\n}\nfn both(a: borrow dyn Shape, b: unique dyn Shape): Int {\n    let x = b.eat();\n    x + a.area()\n}\npub fn main() {\n    let u: unique dyn Shape = Sq{side: 3, data: bytes_new(8)};\n    print(both(u, u));\n}\n";
        let plan = plan_source(src, false);
        assert!(plan.failure.is_none() && plan.error.is_none(), "{:?} {:?}", plan.failure, plan.error);
        // Lane 322: `borrow self` -> `self` (G7), `a: borrow dyn` -> `a: dyn` (G1) and `b: unique dyn` -> `own b: unique dyn` (G2)
        // keep the internal view, so the rewrite is kept and fails at the same place (E0118) as the original.
        assert!(plan.text.contains("    fn area(self): Int;\n") && plan.text.contains("    fn eat(own self): Int;\n"), "{}", plan.text);
        assert!(plan.text.contains("fn both(a: dyn Shape, own b: unique dyn Shape): Int {"), "{}", plan.text);
        assert!(lines(&plan).iter().any(|l| l.starts_with("compile-fail:") && l.contains("same (E0118")), "{:?}", lines(&plan));
        assert_eq!(plan.tally.broken, 0, "{:?}", lines(&plan));
    }

    #[test]
    fn unique_parameter_and_return_get_own_and_the_plain_type() {
        let src = "fn fill(b: unique Bytes): unique Bytes {\n    bytes_set(b, 0, 5);\n    own(b)\n}\npub fn main() {\n    let b = bytes_new(2);\n    print(bytes_len(fill(b)));\n}\n";
        let plan = plan_source(src, false);
        assert_eq!(plan.text, format!("{}{}", MARKER, src.replace("b: unique Bytes): unique Bytes", "own b: Bytes): Bytes")));
        assert_eq!(
            lines(&plan),
            vec![
                "edit:1 pass1 unique `b: unique Bytes` -> `own b: Bytes`",
                "edit:1 pass2 ret `: unique Bytes` -> `: Bytes`",
                "edit:1 marker `// modes: new`",
            ]
        );
    }

    #[test]
    fn unmarked_unique_parameter_gets_own_in_pass_two() {
        let src = "fn keep(b: Bytes): Bytes {\n    b\n}\npub fn main() {\n    let b = bytes_new(1);\n    print(bytes_len(keep(b)));\n}\n";
        let plan = plan_source(src, false);
        assert_eq!(plan.text, format!("{}{}", MARKER, src.replace("fn keep(b: Bytes)", "fn keep(own b: Bytes)")));
        assert!(lines(&plan).contains(&"edit:1 pass2 own `b: Bytes` -> `own b: Bytes`".to_string()), "{:?}", lines(&plan));
    }

    #[test]
    fn a_file_with_the_marker_gets_no_second_marker() {
        let src = "// modes: new\nfn total(b: borrow Bytes): Int {\n    bytes_len(b)\n}\npub fn main() {\n    let b = bytes_new(2);\n    print(total(b));\n}\n";
        let plan = plan_source(src, false);
        assert_eq!(plan.text, src.replace("b: borrow Bytes", "b: Bytes"));
        assert_eq!(lines(&plan), vec!["edit:2 pass1 borrow `b: borrow Bytes` -> `b: Bytes`"]);
    }

    #[test]
    fn fix_marker_goes_on_line_2_below_a_comment_header() {
        // Lane 300, A5: line 1 is a `//` comment (a header that tests read from line 1), so the marker is line 2.
        let src = "// expect: 3\nfn len2(b: borrow Bytes): Int {\n    bytes_len(b)\n}\npub fn main() {\n    print(len2(bytes_new(3)));\n}\n";
        let plan = plan_source(src, false);
        assert_eq!(plan.text, format!("// expect: 3\n{}{}", MARKER, src.split_once('\n').unwrap().1.replace("b: borrow Bytes", "b: Bytes")), "{:?}", lines(&plan));
        assert!(plan.text.starts_with("// expect: 3\n// modes: new\n"));
        assert_eq!(lines(&plan), vec!["edit:2 pass1 borrow `b: borrow Bytes` -> `b: Bytes`", "edit:2 marker `// modes: new`"]);
    }

    #[test]
    fn fix_marker_goes_on_line_1_when_line_1_is_code() {
        let src = "fn len2(b: borrow Bytes): Int {\n    bytes_len(b)\n}\npub fn main() {\n    print(len2(bytes_new(3)));\n}\n";
        let plan = plan_source(src, false);
        assert_eq!(plan.text, format!("{}{}", MARKER, src.replace("b: borrow Bytes", "b: Bytes")), "{:?}", lines(&plan));
        assert!(lines(&plan).contains(&"edit:1 marker `// modes: new`".to_string()), "{:?}", lines(&plan));
        // A blank line 1 is no comment either.
        assert_eq!(marker_offset("\n// c\nfn f() {}\n"), 0);
        assert_eq!(marker_line("import lib;\n"), 1);
    }

    #[test]
    fn fix_marker_a_file_that_has_it_on_line_2_gets_none() {
        let src = "// expect: 3\n// modes: new\nfn len2(b: Bytes): Int {\n    bytes_len(b)\n}\npub fn main() {\n    print(len2(bytes_new(3)));\n}\n";
        let plan = plan_source(src, false);
        assert!(!plan.changed && plan.text == src && plan.tally.markers == 0, "{:?}", lines(&plan));
    }

    #[test]
    fn fix_marker_offset_and_edit_cover_the_corner_cases() {
        assert_eq!(marker_offset("// a\nfn f() {}\n"), 5);
        assert_eq!(marker_offset("  // a\nfn f() {}\n"), 7);
        assert_eq!(with_marker("// a\nfn f() {}\n"), "// a\n// modes: new\nfn f() {}\n");
        assert_eq!(with_marker("// a"), "// a\n// modes: new\n");
        assert_eq!(with_marker("fn f() {}\n"), "// modes: new\nfn f() {}\n");
        // The marker is read where it is put: line 2 under a header is among the leading comment lines.
        assert!(parser::modes_new(&with_marker("// expect: 3\nfn f() {}\n")));
    }

    #[test]
    fn a_file_without_edits_is_unchanged_and_gets_no_marker() {
        let src = "fn f(n: Int): Int {\n    n\n}\npub fn main() {\n    print(f(3));\n}\n";
        let plan = plan_source(src, false);
        assert!(!plan.changed);
        assert_eq!(plan.text, src);
        assert!(plan.outs.is_empty(), "{:?}", lines(&plan));
    }

    #[test]
    fn a_compile_fail_that_stays_the_same_is_reported_as_same() {
        let src = "fn f(b: borrow Bytes): Bytes {\n    b\n}\npub fn main() {\n    let x = bytes_new(1);\n    print(bytes_len(f(x)));\n}\n";
        let plan = plan_source(src, false);
        assert!(lines(&plan).iter().any(|l| l.starts_with("compile-fail:")), "{:?}", lines(&plan));
        assert!(lines(&plan).iter().any(|l| l.starts_with("compile-fail:") && l.contains("same")), "{:?}", lines(&plan));
    }

    #[test]
    fn an_old_text_that_does_not_normalise_is_a_kept_file_not_an_error() {
        // The old text fails to normalise (an Option of an Option of a unique payload): nothing can be verified.
        let src = "fn f(o: Option[Option[Bytes]]) {\n    print(1)\n}\npub fn main() {}\n";
        let plan = plan_source(src, false);
        assert!(plan.failure.is_none() && plan.error.is_none(), "{:?} {:?}", plan.failure, plan.error);
        assert!(!plan.changed, "{:?}", lines(&plan));
        assert!(lines(&plan).iter().any(|l| l.starts_with("review:1 kept-file normalise-error: ")), "{:?}", lines(&plan));
    }

    #[test]
    fn pass_four_lists_an_own_that_can_be_dropped() {
        let src = "fn peek(b: unique Bytes): Int {\n    bytes_len(b)\n}\npub fn main() {\n    let b = bytes_new(2);\n    print(peek(b));\n}\n";
        let plan = plan_source(src, true);
        assert_eq!(plan.tally.pass4, 1, "{:?}", lines(&plan));
        assert!(lines(&plan).contains(&"pass4:1 own b of peek is never moved or mutated (drop candidate)".to_string()), "{:?}", lines(&plan));
    }

    #[test]
    fn parse_args_needs_modes_and_a_path() {
        assert!(parse_args(&["x.cm".to_string()]).is_err());
        let o = parse_args(&["--modes".to_string(), "--pass4".to_string(), "a.cm".to_string()]).unwrap();
        assert!(o.modes && o.pass4 && !o.keep_counted && o.paths == vec!["a.cm".to_string()]);
        let k = parse_args(&["--modes".to_string(), "--keep-counted-borrow".to_string(), "a.cm".to_string()]).unwrap();
        assert!(k.keep_counted && k.flags() == Flags { pass4: false, keep_counted: true });
    }

    #[test]
    fn a_key_mismatch_between_the_views_is_an_error() {
        let old = parser::parse("fn f(a: Int): Int {\n    a\n}\n").unwrap();
        let new = parser::parse("fn f(a: Int): Int {\n    a\n}\nfn g(b: Int): Int {\n    b\n}\n").unwrap();
        let err = verify_keep(&old, &HashSet::new(), &new, &HashSet::new(), &|_: usize| true).unwrap_err();
        assert!(err.starts_with("key mismatch"), "{}", err);
    }

    #[test]
    fn receivers_written_var_or_own_keep_their_spelling() {
        let src = "struct S {\n    n: Int\n}\ntrait T {\n    fn m(var self): Int;\n}\nimpl T for S {\n    fn m(var self): Int {\n        1\n    }\n}\n";
        let plan = plan_source(src, false);
        assert!(plan.outs.iter().all(|o| o.prefix != "edit"), "{:?}", lines(&plan));
        assert!(plan.failure.is_none());
    }

    #[test]
    fn fix_import_lines_are_recognised_as_the_loader_recognises_them() {
        assert_eq!(import_path("  import std.data;"), Ok(Some(vec!["std".to_string(), "data".to_string()])));
        assert_eq!(import_path("fn f() {}"), Ok(None));
        assert!(import_path("import a..b;").is_err());
        let e = import_path("include \"x.cm\";").expect_err("a leftover include line is an error");
        assert!(e.contains("import x"), "{}", e);
    }

    #[test]
    fn fix_import_lines_are_planned_for_their_own_file_and_mapped_back() {
        let dir = scratch_dir("imports_planned");
        let lib_src = "// shared helpers\nfn total(b: borrow Bytes): Int {\n    bytes_len(b)\n}\n";
        fs::write(dir.join("lib.cm"), lib_src).unwrap();
        // The import line is dropped from the expansion, so the sites below it move up: their offsets must map back.
        let main_src = "import lib;\nstruct Link {\n    fd: Int\n}\nfn fd_of(c: borrow Link): Int {\n    c.fd\n}\npub fn main() {\n    let l = Link { fd: 4 };\n    let b = bytes_new(2);\n    print(total(b), fd_of(l));\n}\n";
        fs::write(dir.join("main.cm"), main_src).unwrap();
        let mut world = World::default();
        let main = world.load(&dir.join("main.cm")).unwrap();
        plan_file(&mut world, main, Flags::default());
        let plan = world.done[main].take().expect("planned").plan;
        let lib = world.load(&dir.join("lib.cm")).unwrap();
        let lib_plan = &world.done[lib].as_ref().expect("the included file is planned").plan;
        let _ = fs::remove_dir_all(&dir);
        assert!(plan.failure.is_none() && plan.error.is_none(), "{:?} {:?}", plan.failure, plan.error);
        let outs = lines(&plan);
        assert!(outs.contains(&"edit:5 pass1 borrow `c: borrow Link` -> `c: Link`".to_string()), "{:?}", outs);
        assert!(outs.contains(&"review:5 counted-borrow `c` of `fd_of`: borrow Link -> Link (a copy)".to_string()), "{:?}", outs);
        assert!(outs.contains(&"edit:1 marker `// modes: new`".to_string()), "{:?}", outs);
        assert!(outs.iter().all(|l| !l.contains("total")), "the included file is not reported: {:?}", outs);
        assert_eq!(plan.text, format!("{}{}", MARKER, main_src.replace("c: borrow Link", "c: Link")));
        assert!(lib_plan.changed);
        // `lib.cm` starts with a `//` comment, so its marker goes on line 2 (lane 300, A5).
        let (head, rest) = lib_src.split_once('\n').unwrap();
        assert_eq!(lib_plan.text, format!("{}\n{}{}", head, MARKER, rest.replace("b: borrow Bytes", "b: Bytes")));
    }

    #[test]
    fn fix_import_cycle_is_an_error_for_the_files_on_it() {
        let dir = scratch_dir("import_cycle");
        fs::write(dir.join("a.cm"), "import b;\nfn f(a: Int): Int {\n    a\n}\npub fn main() {\n    print(f(1));\n}\n").unwrap();
        fs::write(dir.join("b.cm"), "import a;\nfn g(): Int {\n    2\n}\n").unwrap();
        let mut world = World::default();
        let a = world.load(&dir.join("a.cm")).unwrap();
        plan_file(&mut world, a, Flags::default());
        let plan = world.done[a].take().expect("planned").plan;
        let _ = fs::remove_dir_all(&dir);
        let msg = plan.failure.expect("a cycle fails the file");
        assert!(msg.starts_with("import cycle"), "{}", msg);
        assert!(!plan.changed && plan.text.starts_with("import b;"));
    }

    #[test]
    fn fix_import_a_kept_file_does_not_pin_its_imports() {
        // `bad.cm` cannot be rewritten (its `borrow dyn Shape` parameter has no spelling under the marker, a kept shape of
        // lane 119c), so it is kept as written, which holds: it pins nothing it imports (only a file that breaks does, see
        // the test below). `lib.cm` is rewritten under its own marker, and `good.cm`, which imports it too, is rewritten
        // as well.
        let dir = scratch_dir("import_not_pinned");
        let lib_src = "fn total(b: borrow Bytes): Int {\n    bytes_len(b)\n}\n";
        let bad_src = "import lib;\ntrait Shape {\n    fn area(self): Int;\n}\nstruct Sq {\n    side: Int\n}\nimpl Shape for Sq {\n    fn area(self): Int {\n        self.side\n    }\n}\nfn take(s: borrow dyn Shape): Int {\n    s.area()\n}\npub fn main() {\n    print(take(Sq { side: 3 }));\n}\n";
        let good_src = "import lib;\nfn use_it(c: borrow Bytes): Int {\n    total(c)\n}\npub fn main() {\n    let b = bytes_new(2);\n    print(use_it(b));\n}\n";
        fs::write(dir.join("lib.cm"), lib_src).unwrap();
        fs::write(dir.join("bad.cm"), bad_src).unwrap();
        fs::write(dir.join("good.cm"), good_src).unwrap();
        let mut world = World::default();
        let bad = world.load(&dir.join("bad.cm")).unwrap();
        let good = world.load(&dir.join("good.cm")).unwrap();
        let lib = world.load(&dir.join("lib.cm")).unwrap();
        plan_file(&mut world, bad, Flags::default());
        plan_file(&mut world, good, Flags::default());
        let _ = fs::remove_dir_all(&dir);
        let plan = |f: usize| &world.done[f].as_ref().expect("planned").plan;
        // `bad.cm` is kept as written: no marker, its `r` is left as written and it is unchanged.
        assert!(!plan(bad).changed && plan(bad).tally.broken == 0 && plan(bad).text == bad_src, "{:?}", lines(plan(bad)));
        // Lane 322 (G1): kept as written because the unsealed trait fails the front end and the rewrite would change a later diagnostic.
        assert!(lines(plan(bad)).iter().any(|l| l.starts_with("review:3 kept-file the rewrite changes a later diagnostic of a failing program:")), "{:?}", lines(plan(bad)));
        // `lib.cm` is not pinned by `bad.cm`: it is rewritten under its own marker.
        assert!(plan(lib).changed && plan(lib).tally.broken == 0, "{:?}", lines(plan(lib)));
        assert_eq!(plan(lib).text, format!("{}{}", MARKER, lib_src.replace("b: borrow Bytes", "b: Bytes")), "{:?}", lines(plan(lib)));
        assert!(plan(good).changed && plan(good).tally.broken == 0, "{:?}", lines(plan(good)));
        assert_eq!(plan(good).text, format!("{}{}", MARKER, good_src.replace("c: borrow Bytes", "c: Bytes")));
    }

    #[test]
    fn fix_import_a_rewrite_does_not_change_how_a_kept_import_is_read() {
        // Lane 119c: `lib.cm` has an unmarked `keep(b: Bytes)` whose plain `b` moves. The rewrite of `main.cm` takes the
        // marker, but that marker belongs to `main.cm` alone: `lib.cm` reads as it does when planned alone, and nothing is
        // pinned.
        let dir = scratch_dir("import_marker_own");
        let lib_src = "fn keep(b: Bytes): Bytes {\n    b\n}\n";
        fs::write(dir.join("lib.cm"), lib_src).unwrap();
        let main_src = "import lib;\nfn bump(n: var Int) {\n    n = n + 1;\n}\npub fn main() {\n    var n = 1;\n    bump(n);\n    print(bytes_len(keep(bytes_new(n))));\n}\n";
        fs::write(dir.join("main.cm"), main_src).unwrap();
        let (world, me) = plan_in(&dir, "main.cm");
        let lib = world.index[&fs::canonicalize(dir.join("lib.cm")).unwrap()];
        let _ = fs::remove_dir_all(&dir);
        let plan = |f: usize| &world.done[f].as_ref().expect("planned").plan;
        assert!(plan(me).error.is_none() && plan(me).failure.is_none() && plan(me).tally.broken == 0, "{:?}", lines(plan(me)));
        assert!(plan(me).changed, "{:?}", lines(plan(me)));
        assert!(!lines(plan(me)).iter().any(|l| l.contains("kept-file")), "{:?}", lines(plan(me)));
        assert_eq!(plan(me).text, format!("{}{}", MARKER, main_src.replace("n: var Int", "var n: Int")), "{:?}", lines(plan(me)));
        assert_eq!(plan(lib).text, plan_source(lib_src, false).text, "{:?}", lines(plan(lib)));
    }

    #[test]
    fn a_rewrite_that_breaks_the_front_end_keeps_its_counted_borrows() {
        // A generic counted borrow: the plain `T` cannot take the unique `U` (E0601) once it is respelled. The old program
        // passes, so the fallback drops the counted borrow, and the rewrite passes: nothing is changed and nothing is broken.
        let src = "struct Key {\n    a: Int\n}\nunique type U {\n    n: Int,\n    b: Bytes\n}\nfn total[T](k: borrow T): Int {\n    1\n}\npub fn main() {\n    let k = Key { a: 2 };\n    let u = U { n: 3, b: bytes_new(1) };\n    print(total(k), total(u));\n}\n";
        let plan = plan_source(src, false);
        // Lane 322 (G4): the bare `T` reads under the marker, so `k: T` takes the unique `U` too: the rewrite no longer breaks
        // the front end, nothing is a copy and nothing is reviewed.
        assert_eq!(plan.tally.broken, 0, "{:?}", lines(&plan));
        assert!(plan.changed, "{:?}", lines(&plan));
        assert_eq!(plan.text, format!("{}{}", MARKER, src.replace("k: borrow T", "k: T")));
        assert_eq!(lines(&plan), vec!["edit:8 pass1 borrow `k: borrow T` -> `k: T`", "edit:1 marker `// modes: new`"]);
    }

    #[test]
    fn a_rewrite_that_still_breaks_after_the_fallback_is_kept_as_written() {
        // The unique `U` is a trait implementor, so the trait's receiver is respelled (its unique case) while the counted
        // implementor `Key` is kept: the front end rejects the mismatch (E0608) even after the counted borrows are dropped.
        // The file is kept as written, with the first diagnostic as its review line; it is not broken.
        let src = "trait Size {\n    fn size(borrow self): Int;\n}\nstruct Key {\n    a: Int\n}\nunique type U {\n    n: Int,\n    b: Bytes\n}\nimpl Size for Key {\n    fn size(borrow self): Int {\n        self.a\n    }\n}\nimpl Size for U {\n    fn size(borrow self): Int {\n        self.n\n    }\n}\nfn total[T: Size](k: borrow T): Int {\n    k.size()\n}\npub fn main() {\n    let k = Key { a: 2 };\n    let u = U { n: 3, b: bytes_new(1) };\n    print(total(k), total(u));\n}\n";
        let plan = plan_source(src, false);
        // Lane 322 (G7, G4): every `borrow self` and the bare `k: borrow T` read, so the whole file is respelled and holds.
        assert_eq!(plan.tally.broken, 0, "{:?}", lines(&plan));
        assert!(plan.changed, "{:?}", lines(&plan));
        assert!(!lines(&plan).iter().any(|l| l.contains("kept-file") || l.starts_with("review")), "{:?}", lines(&plan));
        assert_eq!(plan.text, format!("{}{}", MARKER, src.replace("borrow self", "self").replace("k: borrow T", "k: T")));
    }

    #[test]
    fn a_rewrite_that_changes_the_first_diagnostic_of_a_failing_program_is_dropped() {
        let src = "// repro expect=E0102\nsealed trait Use {\n    fn m(self): Int;\n}\nunique type Sq { side: Int, data: Bytes }\nimpl Use for Sq {\n    fn m(self): Int { let Sq { side, data } = self; side + bytes_len(data) }\n}\npub fn main() {\n    let u: unique dyn Use = Sq{side: 3, data: bytes_new(8)};\n    print(u.m());\n    print(u.m());\n}\n";
        let plan = plan_source(src, false);
        assert_eq!(plan.text, src, "{:?}", lines(&plan));
        assert!(!lines(&plan).iter().any(|l| l.starts_with("edit:")), "{:?}", lines(&plan));
        assert!(
            lines(&plan).iter().any(|l| l.starts_with("review:")
                && l.contains("kept-file the rewrite changes the first diagnostic of a failing program:")
                && l.contains("E0106")
                && l.contains("E0102")),
            "{:?}",
            lines(&plan)
        );
        assert_eq!(plan.tally.broken, 0, "{:?}", lines(&plan));
        assert!(plan.failure.is_none() && plan.error.is_none(), "{:?}", lines(&plan));
    }

    #[test]
    fn a_counted_borrow_that_makes_a_failing_program_pass_is_kept_and_reported() {
        let src = "struct Link { fd: Int }\nfn take(c: borrow Link): Int {\n    let Link{fd} = c;\n    fd\n}\npub fn main() {\n    print(take(Link { fd: 3 }));\n}\n";
        let plan = plan_source(src, false);
        assert_eq!(plan.text, format!("{}{}", MARKER, src.replace("c: borrow Link", "c: Link")), "{:?}", lines(&plan));
        assert!(lines(&plan).iter().any(|l| l.starts_with("edit:2 ")), "{:?}", lines(&plan));
        assert!(lines(&plan).iter().any(|l| l.starts_with("review:") && l.contains("counted-borrow")), "{:?}", lines(&plan));
        assert!(
            lines(&plan).iter().any(|l| l.starts_with("compile-fail:") && l.contains("differs (old E0106 at line 3, new accepted)")),
            "{:?}",
            lines(&plan)
        );
        assert!(!lines(&plan).iter().any(|l| l.contains("kept-file")), "{:?}", lines(&plan));
    }

    #[test]
    fn a_rewrite_that_changes_a_later_diagnostic_of_a_failing_program_is_dropped() {
        // Lane 119 (C2), the text of tests/repros_035/r1_l04_dyn_var_alias.cm: the first diagnostic (E0118) is the same on both
        // sides, but the trait's `b: borrow Bytes` -> `b: Bytes` makes the call through `dyn` move `b` (types.rs reads the trait
        // declaration as written), so the rewrite changes a later diagnostic. The counted borrow does not explain it: the file is kept.
        let src = "// repro (reviews of lane 035, rounds 1 to 3; lane 180, B-650: now as the direct call) expect=E0118\nsealed trait Sink {\n    fn put2(borrow self, a: var Bytes, b: borrow Bytes): Int;\n}\nstruct S { k: Int }\nimpl Sink for S {\n    fn put2(borrow self, a: var Bytes, b: borrow Bytes): Int { bytes_push_copy(a, b, 0, bytes_len(b)); bytes_len(a) }\n}\npub fn main() {\n    let d: dyn Sink = S{k: 7};\n    var b = bytes_new(2);\n    print(d.put2(b, b));\n    print(d.put2(b, b));\n}\n";
        let plan = plan_source(src, false);
        // Lane 322 (G3, G6): a dyn call reads the normalised declaration, so the same rewrite no longer changes a later
        // diagnostic: it is kept and the failing program fails the same way.
        assert_eq!(
            plan.text,
            format!("{}", src.replacen("\n", &format!("\n{}", MARKER), 1).replace("borrow self", "self").replace("a: var Bytes", "var a: Bytes").replace("b: borrow Bytes", "b: Bytes")),
            "{:?}",
            lines(&plan)
        );
        assert!(lines(&plan).iter().any(|l| l.starts_with("compile-fail:") && l.contains("same (E0118")), "{:?}", lines(&plan));
        assert!(!lines(&plan).iter().any(|l| l.contains("kept-file")), "{:?}", lines(&plan));
        assert_eq!(plan.tally.broken, 0, "{:?}", lines(&plan));
        assert!(plan.failure.is_none() && plan.error.is_none(), "{:?}", lines(&plan));
    }

    #[test]
    fn a_counted_borrow_that_changes_a_later_diagnostic_is_kept_and_reported() {
        // Lane 119 (C2), the text of tests/arena_r10_repros/b06.cm: the first diagnostic (E0203 at line 2) is the same on both
        // sides and a later one differs, but the counted borrow `h` of `snd` explains it (it becomes a copy): the edit is kept.
        let src = "// repro R10 (lane 128) expect=E0203\nfn snd(h: borrow arena, ch: Channel[arena]) with Suspend { discard send(ch, own(h)); }\nfn use_it(a: arena) { let b = bytes_new_in(a, 8); bytes_set(b, 0, 42); print(widen(bytes_get(b, 0))); }\npub fn main() with Suspend {\n    let ch = channel(1, Block);\n    arena i { snd(i, ch); };\n    use_it(recv(ch));\n}\n";
        let plan = plan_source(src, false);
        // The marker goes on line 2, below the header the tests read from line 1 (lane 300, A5).
        let (head, rest) = src.split_once('\n').unwrap();
        assert_eq!(plan.text, format!("{}\n{}{}", head, MARKER, rest.replace("h: borrow arena", "h: arena")), "{:?}", lines(&plan));
        assert!(lines(&plan).iter().any(|l| l.starts_with("edit:2 ")), "{:?}", lines(&plan));
        assert!(lines(&plan).iter().any(|l| l.starts_with("review:") && l.contains("counted-borrow")), "{:?}", lines(&plan));
        assert!(!lines(&plan).iter().any(|l| l.contains("kept-file")), "{:?}", lines(&plan));
        assert!(
            lines(&plan).iter().any(|l| l.starts_with("compile-fail:") && l.contains("differs after the first diagnostic")),
            "{:?}",
            lines(&plan)
        );
    }

    /// Plans file `name` of `dir` as the only input of a run; the other files are planned as its imports.
    fn plan_in(dir: &Path, name: &str) -> (World, usize) {
        let mut world = World::default();
        let me = world.load(&dir.join(name)).unwrap();
        plan_file(&mut world, me, Flags::default());
        (world, me)
    }

    #[test]
    fn fix_import_a_missing_import_is_a_skip() {
        let dir = scratch_dir("import_missing");
        fs::write(dir.join("main.cm"), "import nowhere;\npub fn main() {\n    print(1);\n}\n").unwrap();
        let (mut world, me) = plan_in(&dir, "main.cm");
        let plan = world.done[me].take().expect("planned").plan;
        let _ = fs::remove_dir_all(&dir);
        let err = plan.error.expect("a missing import is a skip");
        assert!(err.ends_with("import nowhere not found"), "{}", err);
        assert!(!plan.changed && plan.failure.is_none() && plan.text.starts_with("import nowhere;"));
    }

    #[test]
    fn fix_import_a_rewritten_file_may_import_a_kept_file() {
        // `lib.cm` cannot be rewritten (its `borrow dyn Shape` parameter has no spelling under the marker, a kept shape of
        // lane 119c), so it is kept as written. Each file has its own marker (lane 158), so `main.cm` takes the marker without
        // changing how `lib.cm` is read.
        let dir = scratch_dir("import_kept");
        let lib_src = "trait Shape {\n    fn area(self): Int;\n}\nstruct Sq {\n    side: Int\n}\nimpl Shape for Sq {\n    fn area(self): Int {\n        self.side\n    }\n}\nfn take(s: borrow dyn Shape): Int {\n    s.area()\n}\n";
        let main_src = "import lib;\nfn use_it(c: borrow Bytes): Int {\n    bytes_len(c)\n}\npub fn main() {\n    let b = bytes_new(2);\n    print(use_it(b));\n    print(take(Sq { side: 3 }));\n}\n";
        fs::write(dir.join("lib.cm"), lib_src).unwrap();
        fs::write(dir.join("main.cm"), main_src).unwrap();
        let (world, me) = plan_in(&dir, "main.cm");
        let lib = world.index[&fs::canonicalize(dir.join("lib.cm")).unwrap()];
        let _ = fs::remove_dir_all(&dir);
        let plan = |f: usize| &world.done[f].as_ref().expect("planned").plan;
        assert!(!plan(lib).changed && plan(lib).text == lib_src, "{:?}", lines(plan(lib)));
        assert!(plan(lib).outs.iter().any(|o| o.prefix == "review" && o.text.starts_with("kept-file the rewrite changes a later diagnostic")), "{:?}", lines(plan(lib)));
        assert!(plan(me).changed && plan(me).tally.broken == 0, "{:?}", lines(plan(me)));
        assert_eq!(plan(me).text, format!("{}{}", MARKER, main_src.replace("c: borrow Bytes", "c: Bytes")));
    }

    #[test]
    fn fix_import_each_file_keeps_its_own_marker() {
        // `main.cm` is marked, so its `new_len(b: Bytes)` reads and two calls pass; the unmarked `lib.cm` is first in the
        // joined program, and its `old_len(b: Bytes)` still moves. The program passes the front end as the loader builds it.
        let dir = scratch_dir("import_marker");
        let lib_src = "fn old_len(b: Bytes): Int {\n    bytes_len(b)\n}\n";
        let main_src = "// modes: new\nimport lib;\nfn new_len(b: Bytes): Int {\n    bytes_len(b)\n}\npub fn main() {\n    let a = bytes_new(1);\n    let c = bytes_new(2);\n    print(old_len(a));\n    print(new_len(c), new_len(c));\n}\n";
        fs::write(dir.join("lib.cm"), lib_src).unwrap();
        fs::write(dir.join("main.cm"), main_src).unwrap();
        let (world, me) = plan_in(&dir, "main.cm");
        let lib = world.index[&fs::canonicalize(dir.join("lib.cm")).unwrap()];
        let _ = fs::remove_dir_all(&dir);
        let plan = |f: usize| &world.done[f].as_ref().expect("planned").plan;
        assert!(plan(me).error.is_none() && plan(me).failure.is_none(), "{:?} {:?}", plan(me).error, plan(me).failure);
        assert!(!plan(me).changed && plan(me).text == main_src && plan(me).tally.broken == 0, "{:?}", lines(plan(me)));
        assert!(plan(me).outs.iter().all(|o| o.prefix != "compile-fail"), "the old program passes: {:?}", lines(plan(me)));
        assert_eq!(plan(lib).text, format!("{}{}", MARKER, lib_src.replace("b: Bytes", "own b: Bytes")), "{:?}", lines(plan(lib)));
    }

    #[test]
    fn fix_import_a_file_that_breaks_with_its_imports_rewrite_pins_them() {
        // A trait declared in `lib.cm` reads its `self` under the marker (G7), which a counted `Key` does not match when its
        // impl in `main.cm` is kept as written with a plain `self` (R-TRT-8, E0608). `main.cm` has no edit of its own, but it
        // breaks with the rewrite of `lib.cm`, so the import rule keeps `lib.cm` as written and plans `main.cm` again: it holds.
        let dir = scratch_dir("import_pin");
        let lib_src = "trait Sz {\n    fn sz(self): Int;\n}\nstruct Pt {\n    n: Int\n}\nimpl Sz for Pt {\n    fn sz(self): Int {\n        self.n\n    }\n}\nfn total(b: borrow Bytes): Int {\n    bytes_len(b)\n}\n";
        let main_src = "import lib;\nstruct Key {\n    a: Int\n}\nimpl Sz for Key {\n    fn sz(self): Int {\n        self.a\n    }\n}\npub fn main() {\n    let k = Key { a: 1 };\n    let b = bytes_new(2);\n    print(k.sz(), total(b));\n}\n";
        fs::write(dir.join("lib.cm"), lib_src).unwrap();
        fs::write(dir.join("main.cm"), main_src).unwrap();
        let (mut world, me) = plan_in(&dir, "main.cm");
        let lib = world.index[&fs::canonicalize(dir.join("lib.cm")).unwrap()];
        let before = (world.unsound(me), world.rewritten(lib));
        let panicked = keep_imports(&mut world, &[me], Flags::default());
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(before, (true, true), "without the rule, `lib.cm` is rewritten and `main.cm` breaks");
        assert!(panicked.is_empty());
        let plan = |f: usize| &world.done[f].as_ref().expect("planned again").plan;
        // Lane 322 (G7): `main.cm` has to switch the group to `own self`; the run switches it in `lib.cm`, which declares the
        // trait, and plans both again: `lib.cm` stays rewritten (it is not pinned) and `main.cm` holds.
        assert!(!world.pinned.contains_key(&lib), "{:?}", world.pinned);
        assert!(plan(lib).changed && plan(lib).tally.broken == 0, "{:?}", lines(plan(lib)));
        assert!(plan(lib).text.contains("    fn sz(own self): Int;\n") && plan(lib).text.contains("    fn sz(own self): Int {\n"), "{}", plan(lib).text);
        assert!(!world.unsound(me) && plan(me).tally.broken == 0, "{:?}", lines(plan(me)));
        assert!(plan(me).text.contains("    fn sz(own self): Int {\n"), "{}", plan(me).text);
    }

    const FOREIGN_SRC: &str = "@foreign(lib: Zlib, reason: \"reads buf inside its length only\")\nfn crc(buf: borrow Bytes): Int with Foreign[Zlib] {\n    bytes_len(buf)\n}\nfn total(b: borrow Bytes): Int {\n    bytes_len(b)\n}\npub fn main() with Foreign[Zlib] {\n    let b = bytes_new(2);\n    print(crc(b), total(b));\n}\n";

    #[test]
    fn fix_foreign_parameter_keeps_its_spelling_while_the_rest_of_the_file_is_rewritten() {
        let plan = plan_source(FOREIGN_SRC, false);
        assert!(plan.error.is_none() && plan.failure.is_none() && plan.tally.broken == 0, "{:?} {:?}", plan.error, lines(&plan));
        assert_eq!(plan.text, format!("{}{}", MARKER, FOREIGN_SRC.replace("b: borrow Bytes", "b: Bytes")), "{:?}", lines(&plan));
        assert!(lines(&plan).contains(&"edit:5 pass1 borrow `b: borrow Bytes` -> `b: Bytes`".to_string()), "{:?}", lines(&plan));
        assert!(lines(&plan).contains(&"edit:1 marker `// modes: new`".to_string()), "{:?}", lines(&plan));
        assert!(plan.outs.iter().all(|o| !(o.prefix == "edit" && (2..=3).contains(&o.line))), "{:?}", lines(&plan));
    }

    #[test]
    fn fix_foreign_declarations_of_other_shapes_are_left_as_written() {
        // An `own`, a `var`, a `unique` and a counted `borrow Str` parameter of a body-less `@foreign` function: none is
        // respelled, and the function's own return and the file's other functions are still planned.
        let src = "@foreign(lib: Libc, reason: \"takes ownership of a; writes inside b; reads s\")\nfn mix(own a: Bytes, b: var Bytes, c: unique Bytes, s: borrow Str): Int with Foreign[Libc];\npub fn main() with Foreign[Libc] {\n    print(1);\n}\n";
        let plan = plan_source(src, false);
        assert!(plan.error.is_none() && plan.failure.is_none(), "{:?} {:?}", plan.error, lines(&plan));
        assert!(plan.outs.iter().all(|o| o.prefix != "edit"), "{:?}", lines(&plan));
        assert!(!plan.changed && plan.text == src, "{:?}", lines(&plan));
    }

    #[test]
    fn fix_foreign_var_and_str_parameters_of_a_declaration_keep_their_spelling() {
        // The stable shapes of a body-less `@foreign` function (R-CTX-5): `var Bytes` would become `var buf: Bytes` and
        // `borrow Str` a counted copy `s: Str`; neither is touched, while the next function and the marker are rewritten.
        let src = "@foreign(lib: Libc, reason: \"writes inside buf only; reads s\")\nfn fill(buf: var Bytes, s: borrow Str): Int with Foreign[Libc];\nfn total(b: borrow Bytes): Int {\n    bytes_len(b)\n}\npub fn main() with Foreign[Libc] {\n    let b = bytes_new(2);\n    print(total(b));\n}\n";
        let plan = plan_source(src, false);
        assert!(plan.error.is_none() && plan.failure.is_none() && plan.tally.broken == 0, "{:?} {:?}", plan.error, lines(&plan));
        assert_eq!(plan.text, format!("{}{}", MARKER, src.replace("b: borrow Bytes", "b: Bytes")), "{:?}", lines(&plan));
        assert!(plan.outs.iter().all(|o| o.line != 2), "{:?}", lines(&plan));
    }

    // PM-3 surface rules (lane 322, DECISIONS 117.38): the tool writes the new spellings of G1, G2, G4, G7, K1 and K3.

    /// A sealed `Shape` trait with a counted `Circle` and a unique `Sq`, and `rest` after them.
    fn shape_src(rest: &str) -> String {
        format!(
            "sealed trait Shape {{\n    fn area(borrow self): Int;\n}}\nunique type Sq {{ side: Int, data: Bytes }}\nstruct Circle {{ r: Int }}\nimpl Shape for Sq {{\n    fn area(borrow self): Int {{ self.side }}\n}}\nimpl Shape for Circle {{\n    fn area(borrow self): Int {{ self.r }}\n}}\n{}",
            rest
        )
    }

    /// The plan holds: nothing is broken, kept, reviewed as a type change or a counted borrow, or failed.
    fn clean(plan: &FilePlan) {
        assert!(plan.error.is_none() && plan.failure.is_none(), "{:?} {:?}", plan.error, lines(plan));
        assert_eq!(plan.tally.broken, 0, "{:?}", lines(plan));
        assert!(!lines(plan).iter().any(|l| l.contains(" kept") || l.contains("type-change") || l.contains("counted-borrow")), "{:?}", lines(plan));
    }

    #[test]
    fn fix_g1_borrow_dyn_loses_borrow() {
        let src = shape_src("fn look(d: borrow dyn Shape): Int {\n    d.area()\n}\npub fn main() {\n    let c: dyn Shape = Circle { r: 2 };\n    print(look(c));\n}\n");
        let plan = plan_source(&src, false);
        clean(&plan);
        assert!(plan.text.contains("fn look(d: dyn Shape): Int {"), "{}", plan.text);
        assert!(plan.text.contains("    fn area(self): Int { self.side }"), "{}", plan.text);
        assert!(lines(&plan).contains(&"edit:12 pass1 borrow `d: borrow dyn Shape` -> `d: dyn Shape`".to_string()), "{:?}", lines(&plan));
    }

    #[test]
    fn fix_g1_plain_dyn_gets_own() {
        let src = shape_src("fn copy(d: dyn Shape): Int {\n    d.area()\n}\npub fn main() {\n    let c: dyn Shape = Circle { r: 2 };\n    print(copy(c));\n}\n");
        let plan = plan_source(&src, false);
        clean(&plan);
        assert!(plan.text.contains("fn copy(own d: dyn Shape): Int {"), "{}", plan.text);
    }

    #[test]
    fn fix_g2_unique_dyn_param_gets_own() {
        let src = shape_src("fn take(s: unique dyn Shape): Int {\n    s.area()\n}\npub fn main() {\n    let u: unique dyn Shape = Sq { side: 3, data: bytes_new(8) };\n    print(take(u));\n}\n");
        let plan = plan_source(&src, false);
        clean(&plan);
        assert!(plan.text.contains("fn take(own s: unique dyn Shape): Int {"), "{}", plan.text);
        assert!(lines(&plan).contains(&"edit:12 pass1 unique `s: unique dyn Shape` -> `own s: unique dyn Shape`".to_string()), "{:?}", lines(&plan));
    }

    #[test]
    fn fix_g2_borrow_unique_dyn_reads_as_dyn() {
        let src = shape_src("fn look(s: borrow unique dyn Shape): Int {\n    s.area()\n}\npub fn main() {\n    let c: dyn Shape = Circle { r: 2 };\n    print(look(c));\n}\n");
        let plan = plan_source(&src, false);
        assert!(plan.error.is_none() && plan.failure.is_none() && plan.tally.broken == 0, "{:?} {:?}", plan.error, lines(&plan));
        assert!(plan.text.contains("fn look(s: dyn Shape): Int {"), "{}", plan.text);
        assert!(!lines(&plan).iter().any(|l| l.starts_with("review")), "{:?}", lines(&plan));
    }

    #[test]
    fn fix_g2_unique_dyn_return_stays() {
        let src = shape_src("fn mk(side: Int): unique dyn Shape {\n    Sq { side: side, data: bytes_new(4) }\n}\npub fn main() {\n    let u = mk(5);\n    print(u.area());\n}\n");
        let plan = plan_source(&src, false);
        clean(&plan);
        assert!(plan.text.contains("fn mk(side: Int): unique dyn Shape {"), "{}", plan.text);
        assert!(!lines(&plan).iter().any(|l| l.contains("unique return")), "{:?}", lines(&plan));
    }

    #[test]
    fn fix_g4_borrow_t_loses_borrow() {
        let src = "struct Pt { n: Int }\nfn count[T](a: borrow T): Int {\n    1\n}\npub fn main() {\n    let p = Pt { n: 2 };\n    print(count(p));\n}\n";
        let plan = plan_source(src, false);
        clean(&plan);
        assert!(plan.text.contains("fn count[T](a: T): Int {"), "{}", plan.text);
        assert_eq!(plan.tally.reviews, [0; 6], "{:?}", lines(&plan));
    }

    #[test]
    fn fix_g4_plain_t_gets_own() {
        let src = "struct Pt { n: Int }\nfn pick[T](a: T, b: T): T {\n    b\n}\npub fn main() {\n    let p = Pt { n: 2 };\n    print(pick(p, p).n);\n}\n";
        let plan = plan_source(src, false);
        clean(&plan);
        assert!(plan.text.contains("fn pick[T](own a: T, own b: T): T {"), "{}", plan.text);
    }

    #[test]
    fn fix_g7_borrow_self_becomes_self() {
        let src = "struct Key { a: Int }\ntrait Show {\n    fn show(borrow self): Int;\n}\nimpl Show for Key {\n    fn show(borrow self): Int {\n        self.a\n    }\n}\npub fn main() {\n    let k = Key { a: 2 };\n    print(k.show());\n}\n";
        let plan = plan_source(src, false);
        clean(&plan);
        assert!(plan.text.contains("    fn show(self): Int;\n") && plan.text.contains("    fn show(self): Int {\n"), "{}", plan.text);
        assert!(!lines(&plan).iter().any(|l| l.starts_with("review")), "{:?}", lines(&plan));
    }

    #[test]
    fn fix_g7_unique_self_becomes_own_self() {
        let src = "unique type U { n: Int, b: Bytes }\ntrait Drain {\n    fn drain(unique self): Int;\n}\nimpl Drain for U {\n    fn drain(unique self): Int {\n        let U { n, b } = self;\n        bytes_len(b) + n\n    }\n}\npub fn main() {\n    let u = U { n: 1, b: bytes_new(3) };\n    print(u.drain());\n}\n";
        let plan = plan_source(src, false);
        clean(&plan);
        assert!(plan.text.contains("    fn drain(own self): Int;\n") && plan.text.contains("    fn drain(own self): Int {\n"), "{}", plan.text);
    }

    #[test]
    fn fix_g7_counted_plain_self_reads_and_own_self_when_it_escapes() {
        // `show` only reads self: no edit (the marker makes it read); `dup` returns self: the whole trait method (the
        // declaration and its impl) takes `own self`, which keeps the copy.
        let src = include_str!("../tests/fix_modes/20_g7_counted_receiver.cm.in");
        let plan = plan_source(src, false);
        clean(&plan);
        assert!(plan.text.contains("    fn show(self): Int;\n") && plan.text.contains("    fn show(self): Int { self.a }"), "{}", plan.text);
        assert!(plan.text.contains("    fn dup(own self): Key;\n") && plan.text.contains("    fn dup(own self): Key { self }"), "{}", plan.text);
        assert!(plan.text.contains("    fn size(self): Int;\n"), "{}", plan.text);
    }

    #[test]
    fn fix_g7_convert_receiver_that_is_moved_takes_own_self_and_one_that_is_read_stays_plain() {
        // Fix round 322b (ruling 117.69): a Convert method has a signature site, so the tool writes `own self` on the
        // receiver that goes into the new value (E0106 under the marker otherwise) and leaves a read one alone. The
        // `total` function makes the file change at all: a file with no other edit stays marker-sensitive (FINDING 3).
        let src = "enum ParseError { BadDigit(Int) }\nimpl Error for ParseError { code: \"E_P\", retryable: false, personal: false }\nenum AppError { Parse(ParseError), TooBig(Int) }\nimpl Error for AppError { code: \"E_A\", retryable: false, personal: false }\nenum Other { Failed }\nimpl Error for Other { code: \"E_O\", retryable: false, personal: false }\nimpl Convert[ParseError, AppError] for ParseError {\n    fn convert(self): AppError { AppError::Parse(self) }\n}\nimpl Convert[ParseError, Other] for ParseError {\n    fn convert(self): Other { Other::Failed }\n}\nfn digit(c: Int): Result[ParseError, Int] {\n    if c >= 48 { Ok(c - 48) } else { Err(ParseError::BadDigit(c)) }\n}\nfn two(a: Int): Result[AppError, Int] { let x = digit(a)?; Ok(x + 1) }\nfn three(a: Int): Result[Other, Int] { let x = digit(a)?; Ok(x + 1) }\nfn total(b: borrow Bytes): Int {\n    bytes_len(b)\n}\npub fn main() {\n    let b = bytes_new(2);\n    print(total(b));\n    match two(50) { Ok(v) => print(v), Err(_) => print(0) }\n    match three(50) { Ok(v) => print(v), Err(_) => print(0) }\n}\n";
        let plan = plan_source(src, false);
        clean(&plan);
        assert!(plan.text.contains("fn convert(own self): AppError { AppError::Parse(self) }"), "{}\n{:?}", plan.text, lines(&plan));
        assert!(plan.text.contains("fn convert(self): Other { Other::Failed }"), "{}", plan.text);
        assert_eq!(plan.tally.broken, 0, "{:?}", lines(&plan));
    }

    #[test]
    fn fix_g7_mixed_trait_counted_impl_gets_own_self_with_the_declaration() {
        // A unique implementor makes the declaration `own self`; the counted impl must agree (R-TRT-8), so it takes `own self`.
        let src = include_str!("../tests/fix_modes/13_trait_mixed_self.cm.in");
        let plan = plan_source(src, false);
        clean(&plan);
        assert_eq!(plan.text.matches("fn eat(own self)").count(), 3, "{}", plan.text);
    }

    #[test]
    fn fix_g7_a_failing_program_keeps_its_counted_receivers_as_own_self() {
        // The old program fails the front end: a counted plain `self` takes `own self` (the same internal view), so the
        // diagnostics of the rewrite do not depend on what a read receiver would say.
        let src = "// repro expect=E0102\nstruct Key { a: Int }\ntrait Show {\n    fn show(self): Int;\n}\nimpl Show for Key {\n    fn show(self): Int { self.a }\n}\nfn total(b: borrow Bytes): Int {\n    bytes_len(b)\n}\npub fn main() {\n    let k = Key { a: 2 };\n    let u = bytes_new(1);\n    let v = u;\n    print(total(u));\n    print(k.show());\n}\n";
        let plan = plan_source(src, false);
        assert_eq!(plan.tally.broken, 0, "{:?}", lines(&plan));
        assert!(!lines(&plan).iter().any(|l| l.contains("kept-file")), "{:?}", lines(&plan));
        assert!(plan.text.contains("    fn show(own self): Int;\n") && plan.text.contains("    fn show(own self): Int { self.a }"), "{}", plan.text);
    }

    #[test]
    fn fix_k1_borrow_source_param_loses_borrow() {
        let src = include_str!("../tests/fix_modes/22_k1_borrow_source.cm.in");
        let plan = plan_source(src, false);
        clean(&plan);
        assert!(plan.text.contains("fn head(b: Bytes): borrow[b] Bytes { b }"), "{}", plan.text);
        assert!(plan.text.contains("fn pick(o: Inner): borrow[o] Inner { o }"), "{}", plan.text);
    }

    #[test]
    fn fix_k3_unique_self_counted_becomes_own_self() {
        let src = include_str!("../tests/fix_modes/21_k3_unique_self_counted.cm.in");
        let plan = plan_source(src, false);
        clean(&plan);
        assert_eq!(plan.text.matches("fn grow(own self)").count(), 3, "{}", plan.text);
    }

    #[test]
    fn fix_pass4_lists_the_own_of_a_type_parameter_and_drops_nothing() {
        // `a` is only read, so its `own` is a drop candidate; `b` is returned, so it is not. The tool only lists.
        let src = "struct Pt { n: Int }\nfn pick[T](a: T, b: T): T {\n    b\n}\npub fn main() {\n    let p = Pt { n: 2 };\n    print(pick(p, p).n);\n}\n";
        let plan = plan_source(src, true);
        assert!(plan.text.contains("fn pick[T](own a: T, own b: T): T {"), "{}", plan.text);
        assert!(lines(&plan).contains(&"pass4:2 own a of pick is never moved or mutated (drop candidate)".to_string()), "{:?}", lines(&plan));
        assert_eq!(plan.tally.pass4, 1, "{:?}", lines(&plan));
    }

    #[test]
    fn fix_g2_a_marked_file_keeps_its_unique_dyn_parameter() {
        // Under the marker `x: unique dyn T` is the type read as `dyn T`: it is the new surface, so `own` (a move) would change it.
        let src = format!("// modes: new\n{}", shape_src("fn look(d: unique dyn Shape): Int {\n    d.area()\n}\npub fn main() {\n    let u: unique dyn Shape = Sq { side: 3, data: bytes_new(8) };\n    print(look(u));\n    print(look(u));\n}\n").replace("borrow self", "self"));
        let plan = plan_source(&src, false);
        assert!(!plan.changed && plan.text == src, "{:?}", lines(&plan));
        assert!(!lines(&plan).iter().any(|l| l.contains("unexpected change") || l.starts_with("edit")), "{:?}", lines(&plan));
    }

    #[test]
    fn fix_g2_a_borrow_unique_dyn_that_changes_a_failing_program_is_kept() {
        // The old `borrow unique dyn` parameter moved its argument (E0102 on the second call); `dyn` would read it, so the
        // failing program would lose a diagnostic. The parameter keeps its spelling, with a `kept` line; the rest is rewritten.
        let src = include_str!("../tests/repros_035/r1_p01_borrow_unique_dyn_grow.cm");
        let plan = plan_source(src, false);
        assert_eq!(plan.tally.broken, 0, "{:?}", lines(&plan));
        assert!(plan.text.contains("fn f(d: borrow unique dyn Shape): Int {"), "{}", plan.text);
        assert!(plan.text.contains("    fn area(self): Int;") && plan.text.contains("    fn eat(own self): Int;"), "{}", plan.text);
        assert!(lines(&plan).iter().any(|l| l.starts_with("review:11 kept `d` of `f`: `borrow unique dyn` kept as written")), "{:?}", lines(&plan));
        assert!(lines(&plan).iter().any(|l| l.starts_with("compile-fail:") && l.contains("same (E0106")), "{:?}", lines(&plan));
    }

    #[test]
    fn fix_g7_a_trait_group_is_switched_in_every_file_that_has_it() {
        // `main.cm` impls a trait that `lib.cm` declares, and its `match self` cannot read: the group takes `own self` in both
        // files, and neither is kept as written.
        let dir = scratch_dir("g7_group");
        let lib_src = "trait Role {\n    fn bit(self): Int;\n}\nfn total(b: borrow Bytes): Int {\n    bytes_len(b)\n}\n";
        let main_src = "import lib;\nenum Staff { Teller, Auditor }\nimpl Role for Staff {\n    fn bit(self): Int {\n        match self {\n            Staff::Teller => 0,\n            Staff::Auditor => 1,\n        }\n    }\n}\npub fn main() {\n    let b = bytes_new(2);\n    print(Staff::Auditor.bit(), total(b));\n}\n";
        fs::write(dir.join("lib.cm"), lib_src).unwrap();
        fs::write(dir.join("main.cm"), main_src).unwrap();
        let (mut world, me) = plan_in(&dir, "main.cm");
        let lib = world.index[&fs::canonicalize(dir.join("lib.cm")).unwrap()];
        let panicked = keep_imports(&mut world, &[me], Flags::default());
        let _ = fs::remove_dir_all(&dir);
        assert!(panicked.is_empty());
        let plan = |f: usize| &world.done[f].as_ref().expect("planned").plan;
        assert!(plan(lib).text.contains("    fn bit(own self): Int;\n"), "{}", plan(lib).text);
        assert!(plan(me).text.contains("    fn bit(own self): Int {\n"), "{}", plan(me).text);
        assert!(plan(lib).tally.broken == 0 && plan(me).tally.broken == 0 && !lines(plan(lib)).iter().any(|l| l.contains("kept-file")), "{:?} {:?}", lines(plan(lib)), lines(plan(me)));
    }
}
