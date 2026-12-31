//! The `--rewrite-imports` mode (lane 158, piece D1; DECISIONS 116.157 V1; docs/design/VISIBILITY_IMPORT_DESIGN.md
//! section 8): the migration tool. It rewrites the files it is given, so that each file names what it uses.
//!
//! - R1: `include "a/b.cm";` becomes `import a.b;` with the same leading whitespace. A segment that is not an identifier
//!   leaves the line as it is, and the file is reported.
//! - R2: `pub` leaves the type declarations (`pub struct`, `pub enum`, `pub unique type`, `pub resource type`, `pub type`).
//! - R3: a `.cm` file imports directly each module whose item it uses: a reference the resolver bound, or a use that
//!   fails visibility in a migrated program (`Resolution::missing`). The line written is the path `resolve::import_path`
//!   gives, and only when that path resolves from the file by the loader's search. The needs of every target are united.
//! - Placement: an `import` or an `include` after the first item moves up into the directive block. An added import goes
//!   after the last directive that precedes the first item, or before the first item when there is none.
//!
//! Each target is loaded once as an entry (`loader::load_world`) and resolved (`resolve::resolve_world`). A target that
//! does not load, or whose program has a file that does not parse, gets R1 only, and is reported: the loader refuses
//! `include`, so an old file converts on the first run and takes its direct imports (R3) on the next. A `.txt` target (a
//! child-test program set) gets R1 only. Each skip, and each need left for a hand fix, is a note on stderr.

use crate::loader::{self, Directive};
use crate::pkg::World;
use crate::resolve::{self, Resolution};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "usage: caiman-proto --rewrite-imports [--check] <file|dir>...";

/// The directories the walk does not enter (and any directory whose name starts with `.`).
const SKIP_DIRS: &[&str] = &["target", "scratch", "node_modules"];

/// The type declarations R2 takes `pub` from (matched at the start of the line, after its indentation).
const PUB_TYPES: &[&str] = &["pub struct ", "pub enum ", "pub unique type ", "pub resource type ", "pub type "];

/// The line counts of one rewrite.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Counts {
    includes: usize,
    pubs: usize,
    added: usize,
    moved: usize,
}

impl Counts {
    fn add(&mut self, o: Counts) {
        self.includes += o.includes;
        self.pubs += o.pubs;
        self.added += o.added;
        self.moved += o.moved;
    }

    fn text(&self) -> String {
        format!("{} include, {} pub, {} added import, {} moved", self.includes, self.pubs, self.added, self.moved)
    }
}

/// The class of a line for the placement rule.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    /// Blank, or a `//` comment.
    Other,
    /// Any other line: the first one ends the directive block.
    Item,
    /// A directive. It moves up when it comes after the first item and is `movable`: an `import`, or an `include` that
    /// R1 converted.
    Dir { movable: bool },
}

/// One file after the rewrite: its new text, what changed, and the notes it leaves for a hand fix.
struct Rewritten {
    text: String,
    counts: Counts,
    notes: Vec<String>,
}

/// A target of the run: its canonical path, its text, and whether it is a program file (`.cm`) or a `.txt` set.
struct Target {
    path: PathBuf,
    text: String,
    cm: bool,
}

/// What a run decides: the files that change (with their new text and counts), the notes, and the files checked.
#[derive(Default)]
struct Plan {
    root: PathBuf,
    changes: Vec<(PathBuf, Rewritten)>,
    notes: Vec<String>,
    checked: usize,
}

impl Plan {
    fn note(&mut self, n: String) {
        if !self.notes.contains(&n) {
            self.notes.push(n);
        }
    }

    fn shown(&self, p: &Path) -> String {
        p.strip_prefix(&self.root).unwrap_or(p).display().to_string()
    }
}

/// The mode with its arguments (those after `--rewrite-imports`): 0 when nothing changes or the files are
/// rewritten, 1 when `--check` finds a file that would change, 2 on a usage or I/O error.
fn execute(args: &[String]) -> u8 {
    let check = args.iter().any(|a| a == "--check");
    let roots: Vec<&str> = args.iter().filter(|a| a.as_str() != "--check").map(String::as_str).collect();
    if roots.is_empty() || roots.iter().any(|a| a.starts_with("--")) {
        eprintln!("{}", USAGE);
        return 2;
    }
    let paths = match targets(&roots) {
        Ok(p) => p,
        Err(e) => {
            // authored text: never starts with error[ (B-1072): path message of targets
            eprintln!("error: {}", e);
            return 2;
        }
    };
    let pl = plan_of(&paths);
    for n in &pl.notes {
        eprintln!("rewrite-imports: {}", n);
    }
    if pl.changes.is_empty() {
        println!("rewrite-imports: nothing to change ({} files)", pl.checked);
        return 0;
    }
    let mut total = Counts::default();
    for (path, rw) in &pl.changes {
        let shown = pl.shown(path);
        if check {
            println!("would rewrite {}: {}", shown, rw.counts.text());
        } else {
            if let Err(e) = std::fs::write(path, &rw.text) {
                eprintln!("error: cannot write {}: {}", shown, e);
                return 2;
            }
            println!("rewrote {}: {}", shown, rw.counts.text());
        }
        total.add(rw.counts);
    }
    println!("total: {} files, {}", pl.changes.len(), total.text());
    if check {
        1
    } else {
        0
    }
}

/// `caiman-proto --rewrite-imports [--check] <file|dir>...` (the arguments after the mode flag).
pub fn run(args: &[String]) -> ExitCode {
    ExitCode::from(execute(args))
}

/// The targets of the arguments: each file, and each directory walked for `.cm` and `.txt` files, canonical and sorted.
fn targets(roots: &[&str]) -> Result<Vec<PathBuf>, String> {
    let mut out = BTreeSet::new();
    for r in roots {
        let p = std::fs::canonicalize(Path::new(r)).map_err(|e| format!("cannot read {}: {}", r, e))?;
        if p.is_dir() {
            walk(&p, &mut out)?;
        } else {
            out.insert(p);
        }
    }
    Ok(out.into_iter().collect())
}

/// Adds the `.cm` and `.txt` files under `dir`, not entering a directory named in `SKIP_DIRS` or starting with `.`.
/// A symbolic link to a directory is not followed.
fn walk(dir: &Path, out: &mut BTreeSet<PathBuf>) -> Result<(), String> {
    let rd = std::fs::read_dir(dir).map_err(|e| format!("cannot read {}: {}", dir.display(), e))?;
    for entry in rd.flatten() {
        let p = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if std::fs::symlink_metadata(&p).map_or(false, |m| m.is_dir()) {
            if !(name.starts_with('.') || SKIP_DIRS.contains(&name.as_ref())) {
                walk(&p, out)?;
            }
        } else if p.is_file() && matches!(p.extension().and_then(|e| e.to_str()), Some("cm" | "txt")) {
            out.insert(std::fs::canonicalize(&p).map_err(|e| format!("cannot read {}: {}", p.display(), e))?);
        }
    }
    Ok(())
}

/// The root that the report shows paths relative to: the nearest ancestor of the working directory with a `.git`.
fn repo_root() -> PathBuf {
    let cwd = std::env::current_dir().unwrap_or_default();
    let root = cwd.ancestors().find(|d| d.join(".git").exists()).map(Path::to_path_buf);
    root.unwrap_or(cwd)
}

/// The qualifier an import path gives the file: its last segment.
fn qual_of(path: &str) -> String {
    path.rsplit('.').next().unwrap_or(path).to_string()
}

/// `msg` as the user reads it in `world` (`loader::show_lines` with this world's lines and internal names), on one line.
fn show(world: &World, res: &Resolution, msg: &str) -> String {
    loader::set_display(loader::line_map(world));
    loader::set_names(res.display.clone());
    let out = loader::show_lines(msg);
    loader::set_display(Vec::new());
    loader::set_names(Vec::new());
    out.replace('\n', "; ")
}

/// The text of `include "x";` in the form the loader reads (`x`), or None.
fn include_name(t: &str) -> Option<&str> {
    t.strip_prefix("include \"").and_then(|r| r.strip_suffix("\";"))
}

/// The dotted import path of a relative include name: `std/data.cm` is `std.data`. None unless the name ends in `.cm`
/// and every segment is an identifier.
fn import_of(name: &str) -> Option<String> {
    let segs: Vec<&str> = name.strip_suffix(".cm")?.split('/').collect();
    segs.iter().all(|s| loader::is_ident(s)).then(|| segs.join("."))
}

/// Whether the dotted `path` names the file `to` as seen from `from`: every segment is an identifier and the file the
/// loader's search finds for it (`segs/.../last.cm`, from the directory of `from` up to the root) is `to`.
fn resolves(from: &str, path: &str, to: &str) -> bool {
    let segs: Vec<&str> = path.split('.').collect();
    if !segs.iter().all(|s| loader::is_ident(s)) {
        return false;
    }
    let found = loader::find_file(Path::new(from), &format!("{}.cm", segs.join("/")));
    matches!(found.and_then(|f| std::fs::canonicalize(f).ok()), Some(f) if f == Path::new(to))
}

/// The text of one file after R1 and R2 (R1 for every file, R2 and the placement for a `.cm` file), with the added
/// imports `adds` (dotted paths; `.cm` only). A line that no rule changes keeps its bytes, and the final newline state
/// holds. An `import` that does not parse is an error, as the loader would report it.
fn rewrite_text(text: &str, cm: bool, adds: &[String]) -> Result<Rewritten, String> {
    let had_nl = text.ends_with('\n');
    let body = if had_nl { &text[..text.len() - 1] } else { text };
    let mut lines: Vec<String> = if text.is_empty() { Vec::new() } else { body.split('\n').map(String::from).collect() };
    let mut counts = Counts::default();
    let mut notes = Vec::new();
    let mut kinds = Vec::with_capacity(lines.len());
    for line in lines.iter_mut() {
        let t = line.trim().to_string();
        let lead = line[..line.len() - line.trim_start().len()].to_string();
        let cr = if line.ends_with('\r') { "\r" } else { "" };
        let kind = if t.is_empty() || t.starts_with("//") { Kind::Other } else { Kind::Item };
        if let Some(name) = include_name(&t) {
            match import_of(name) {
                Some(p) => {
                    *line = format!("{}import {};{}", lead, p, cr);
                    counts.includes += 1;
                    kinds.push(Kind::Dir { movable: true });
                }
                None => {
                    notes.push(format!("include \"{}\" is left as it is: a name segment is not an identifier", name));
                    kinds.push(Kind::Dir { movable: false });
                }
            }
            continue;
        }
        if !cm {
            kinds.push(kind);
            continue;
        }
        if let Some(Directive::Import(_)) = loader::directive(&t)? {
            kinds.push(Kind::Dir { movable: true });
            continue;
        }
        let rest = line.trim_start();
        if PUB_TYPES.iter().any(|p| rest.starts_with(p)) {
            let new = format!("{}{}", lead, &rest[4..]);
            *line = new;
            counts.pubs += 1;
        }
        kinds.push(kind);
    }
    let mut added = 0;
    if cm {
        // The placement: a directive after the first item moves up, to the end of the directive block.
        let first = kinds.iter().position(|k| *k == Kind::Item);
        let mut keep: Vec<String> = Vec::new();
        let mut keep_kinds: Vec<Kind> = Vec::new();
        let mut moved: Vec<String> = Vec::new();
        for (i, (line, kind)) in lines.into_iter().zip(kinds).enumerate() {
            if matches!(kind, Kind::Dir { movable: true }) && first.is_some_and(|f| i > f) {
                moved.push(line);
            } else {
                keep.push(line);
                keep_kinds.push(kind);
            }
        }
        counts.moved = moved.len();
        // The insertion point: after the last directive before the first item, else before the first item, else the end.
        let stop = first.unwrap_or(keep.len());
        let at = keep_kinds[..stop].iter().rposition(|k| matches!(k, Kind::Dir { .. })).map_or(stop, |i| i + 1);
        let mut tail = keep.split_off(at);
        keep.append(&mut moved);
        keep.extend(adds.iter().map(|p| format!("import {};", p)));
        added = adds.len();
        keep.append(&mut tail);
        lines = keep;
    }
    counts.added = added;
    let mut out = lines.join("\n");
    if had_nl {
        out.push('\n');
    }
    Ok(Rewritten { text: out, counts, notes })
}

/// Adds the needs of one world (R3, design 8) to the union `needs` (module to the modules it needs, each with the import
/// path to write for it) and records the direct imports of each module. A use of an item of module D from file M needs D
/// when D is not M and not a direct import of M. The uses that fail visibility in a migrated program are `missing`.
fn collect(world: &World, res: &Resolution, needs: &mut BTreeMap<PathBuf, BTreeMap<PathBuf, String>>, direct: &mut BTreeMap<PathBuf, Vec<(String, PathBuf)>>, plan: &mut Plan) {
    for f in &world.files {
        direct
            .entry(PathBuf::from(&f.path))
            .or_insert_with(|| f.imports.iter().map(|i| (i.qual.clone(), PathBuf::from(&world.files[i.file].path))).collect());
    }
    for r in res.refs.iter().chain(res.missing.iter()) {
        if r.def_file == r.file || world.files[r.file].imports.iter().any(|i| i.file == r.def_file) {
            continue;
        }
        let from = &world.files[r.file].path;
        let to = &world.files[r.def_file].path;
        let p = resolve::import_path(world, r.file, r.def_file);
        if resolves(from, &p, to) {
            needs.entry(PathBuf::from(from)).or_default().entry(PathBuf::from(to)).or_insert(p);
        } else {
            plan.note(format!("{} uses `{}` from {}, but no import path resolves from it (`{}`): write its import by hand", plan.shown(Path::new(from)), r.item, plan.shown(Path::new(to)), p));
        }
    }
}

/// The import lines to add to `m`: its needs in path order. A need whose qualifier (the last segment of its path) is
/// one the file already uses, or that another need uses, is not added (`import` has no `as`, design 5).
fn adds_for(m: &Path, needs: &BTreeMap<PathBuf, BTreeMap<PathBuf, String>>, direct: &BTreeMap<PathBuf, Vec<(String, PathBuf)>>, plan: &mut Plan) -> Vec<String> {
    let Some(wanted) = needs.get(m) else { return Vec::new() };
    let mut by_qual: BTreeMap<String, Vec<&String>> = BTreeMap::new();
    for p in wanted.values() {
        by_qual.entry(qual_of(p)).or_default().push(p);
    }
    let have: Vec<String> = direct.get(m).map(|v| v.iter().map(|(q, _)| q.clone()).collect()).unwrap_or_default();
    let mut out = Vec::new();
    for (q, paths) in by_qual {
        if paths.len() == 1 && !have.contains(&q) {
            out.push(paths[0].clone());
        } else {
            for p in paths {
                plan.note(format!("{}: `import {};` is not added: its qualifier `{}` is used by another import (rename one of the module files)", plan.shown(m), p, q));
            }
        }
    }
    out.sort();
    out
}

/// Plans the rewrite of `paths` (canonical, sorted). Each `.cm` target is loaded once as an entry and resolved; its needs
/// join the union; then each target that can be handled is rewritten in memory. Nothing is written.
fn plan_of(paths: &[PathBuf]) -> Plan {
    let mut plan = Plan { root: repo_root(), checked: paths.len(), ..Default::default() };
    let mut targets: Vec<Target> = Vec::new();
    for p in paths {
        let cm = match p.extension().and_then(|e| e.to_str()) {
            Some("cm") => true,
            Some("txt") => false,
            _ => {
                plan.note(format!("{}: not a .cm or .txt file, skipped", plan.shown(p)));
                continue;
            }
        };
        match std::fs::read_to_string(p) {
            Ok(text) => targets.push(Target { path: p.clone(), text, cm }),
            Err(e) => plan.note(format!("{}: skipped, cannot read: {}", plan.shown(p), e)),
        }
    }
    let mut needs: BTreeMap<PathBuf, BTreeMap<PathBuf, String>> = BTreeMap::new();
    let mut direct: BTreeMap<PathBuf, Vec<(String, PathBuf)>> = BTreeMap::new();
    let mut handled: BTreeSet<PathBuf> = BTreeSet::new();
    for t in targets.iter().filter(|t| t.cm) {
        let world = match loader::load_world(&t.path.display().to_string()) {
            Ok((w, _)) => w,
            Err(e) => {
                plan.note(format!("{}: R2 and R3 skipped, does not load: {}", plan.shown(&t.path), e));
                continue;
            }
        };
        let res = resolve::resolve_world(&world);
        if let Some((f, e)) = res.parse_errors.first() {
            // File 0 is the target itself; another file is named, since its line is in its own file.
            let which = if *f == 0 { String::new() } else { format!(" {}", plan.shown(Path::new(&world.files[*f].path))) };
            plan.note(format!("{}: R2 and R3 skipped, file{} does not parse: {}", plan.shown(&t.path), which, show(&world, &res, e)));
            continue;
        }
        // The uses that fail visibility are the imports R3 adds, so only the other resolver errors are reported here.
        for e in res.errors.iter().filter(|e| !e.contains("which this file does not import")) {
            let first = e.lines().next().unwrap_or(e);
            plan.note(format!("{}: resolver error, not fixed by this tool: {}", plan.shown(&t.path), show(&world, &res, first)));
        }
        handled.insert(t.path.clone());
        collect(&world, &res, &mut needs, &mut direct, &mut plan);
    }
    let cm_targets: BTreeSet<&PathBuf> = targets.iter().filter(|t| t.cm).map(|t| &t.path).collect();
    for (m, wanted) in &needs {
        if !cm_targets.contains(m) {
            for p in wanted.values() {
                plan.note(format!("{} is not a target, so `import {};` is not written to it", plan.shown(m), p));
            }
        }
    }
    for t in &targets {
        // A `.cm` file the loader does not take gets R1 only (see the module doc).
        let full = t.cm && handled.contains(&t.path);
        let adds = if full { adds_for(&t.path, &needs, &direct, &mut plan) } else { Vec::new() };
        match rewrite_text(&t.text, full, &adds) {
            Ok(rw) => {
                for n in &rw.notes {
                    plan.note(format!("{}: {}", plan.shown(&t.path), n));
                }
                if rw.text != t.text {
                    plan.changes.push((t.path.clone(), rw));
                }
            }
            Err(e) => plan.note(format!("{}: skipped: {}", plan.shown(&t.path), e)),
        }
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh directory for one test, with `files` (relative name, text) written under it.
    fn tree(test: &str, files: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("caiman_l158_d1_{}_{}", test, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (rel, text) in files {
            let p = dir.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, text).unwrap();
        }
        dir
    }

    fn read(dir: &Path, rel: &str) -> String {
        std::fs::read_to_string(dir.join(rel)).unwrap()
    }

    /// `execute` on the mode's own arguments.
    fn exec(args: &[&str]) -> u8 {
        execute(&args.iter().map(|a| a.to_string()).collect::<Vec<String>>())
    }

    fn text(t: &str, cm: bool, adds: &[&str]) -> Rewritten {
        rewrite_text(t, cm, &adds.iter().map(|a| a.to_string()).collect::<Vec<String>>()).unwrap()
    }

    fn canon(p: PathBuf) -> PathBuf {
        std::fs::canonicalize(p).unwrap()
    }

    #[test]
    fn r1_turns_an_include_into_an_import_and_keeps_the_indentation() {
        let r = text("include \"std/data.cm\";\nfn main() {}\n", true, &[]);
        assert_eq!(r.text, "import std.data;\nfn main() {}\n");
        assert_eq!(r.counts, Counts { includes: 1, ..Counts::default() });
        let r = text("import b;\n  include \"a/b.cm\";\nfn main() {}", true, &[]);
        assert_eq!(r.text, "import b;\n  import a.b;\nfn main() {}");
        let r = text("include \"a-b/c.cm\";\n", true, &[]);
        assert_eq!(r.text, "include \"a-b/c.cm\";\n", "a segment that is not an identifier is left as it is");
        assert_eq!(r.notes.len(), 1);
    }

    #[test]
    fn r2_takes_pub_off_the_type_declarations_only() {
        let r = text("pub struct Point { x: Int }\n  pub type Id = Int;\npub fn f(): Int { 1 }\n", true, &[]);
        assert_eq!(r.text, "struct Point { x: Int }\n  type Id = Int;\npub fn f(): Int { 1 }\n");
        assert_eq!(r.counts, Counts { pubs: 2, ..Counts::default() });
    }

    #[test]
    fn placement_moves_a_late_directive_up_and_adds_after_the_directives() {
        let r = text("// about a\nfn a() {}\n  include \"b.cm\";\n", true, &[]);
        assert_eq!(r.text, "// about a\n  import b;\nfn a() {}\n");
        assert_eq!(r.counts, Counts { includes: 1, moved: 1, ..Counts::default() });
        let r = text("import b;\nfn main() {}\n", true, &["c"]);
        assert_eq!(r.text, "import b;\nimport c;\nfn main() {}\n");
        assert_eq!(r.counts.added, 1);
        let r = text("// head\n\nfn main() {}", true, &["std.data"]);
        assert_eq!(r.text, "// head\n\nimport std.data;\nfn main() {}", "no final newline is added");
    }

    #[test]
    fn a_txt_file_gets_the_include_rule_only() {
        let r = text("pub struct X {}\ninclude \"std/io.cm\";\nfn f() {}\n", false, &[]);
        assert_eq!(r.text, "pub struct X {}\nimport std.io;\nfn f() {}\n");
        assert_eq!(r.counts, Counts { includes: 1, ..Counts::default() });
    }

    #[test]
    fn a_legacy_chain_converts_then_takes_the_direct_import_on_a_second_run() {
        let dir = tree(
            "legacy",
            &[
                ("a.cm", "include \"b.cm\";\nfn main(): Int { cee() }\n"),
                ("b.cm", "include \"c.cm\";\n"),
                ("c.cm", "fn cee(): Int { 3 }\n"),
            ],
        );
        let d = dir.to_str().unwrap();
        assert_eq!(exec(&["--check", d]), 1, "a.cm and b.cm would change");
        assert_eq!(read(&dir, "a.cm"), "include \"b.cm\";\nfn main(): Int { cee() }\n", "--check writes nothing");
        assert_eq!(exec(&[d]), 0);
        assert_eq!(read(&dir, "a.cm"), "import b;\nfn main(): Int { cee() }\n", "R1 only: a.cm does not load yet");
        assert_eq!(read(&dir, "b.cm"), "import c;\n");
        assert_eq!(read(&dir, "c.cm"), "fn cee(): Int { 3 }\n");
        assert_eq!(exec(&[d]), 0);
        assert_eq!(read(&dir, "a.cm"), "import b;\nimport c;\nfn main(): Int { cee() }\n", "R3 on the second run");
        assert_eq!(exec(&["--check", d]), 0, "idempotent");
        assert_eq!(read(&dir, "b.cm"), "import c;\n");
        assert_eq!(read(&dir, "c.cm"), "fn cee(): Int { 3 }\n");
    }

    #[test]
    fn a_migrated_use_that_fails_visibility_adds_the_import() {
        let dir = tree(
            "missing",
            &[
                ("a.cm", "import b;\nfn main(): Int { cee() }\n"),
                ("b.cm", "import c;\n"),
                ("c.cm", "fn cee(): Int { 3 }\n"),
            ],
        );
        let d = dir.to_str().unwrap();
        assert_eq!(exec(&["--check", d]), 1);
        assert_eq!(exec(&[d]), 0);
        assert_eq!(read(&dir, "a.cm"), "import b;\nimport c;\nfn main(): Int { cee() }\n");
        assert_eq!(read(&dir, "b.cm"), "import c;\n");
    }

    #[test]
    fn an_item_of_the_file_itself_needs_no_import() {
        let text = "fn helper(): Int { 1 }\nfn main(): Int { helper() }\n";
        let dir = tree("own", &[("a.cm", text)]);
        assert_eq!(exec(&["--check", dir.to_str().unwrap()]), 0);
        assert_eq!(read(&dir, "a.cm"), text);
    }

    #[test]
    fn a_file_that_does_not_parse_is_reported_and_left_alone() {
        let bad = "import ok;\nfn main( {\n";
        let dir = tree("noparse", &[("bad.cm", bad), ("ok.cm", "fn f(): Int { 1 }\n")]);
        let pl = plan_of(&[canon(dir.join("bad.cm"))]);
        assert!(pl.notes.iter().any(|n| n.contains("does not parse")), "{:?}", pl.notes);
        assert!(pl.changes.is_empty());
        assert_eq!(read(&dir, "bad.cm"), bad, "a plan writes nothing");
    }

    #[test]
    fn a_target_that_does_not_load_is_reported_and_its_include_line_converts() {
        let dir = tree("noload", &[("a.cm", "include \"missing.cm\";\nfn main(): Int { 1 }\n")]);
        let pl = plan_of(&[canon(dir.join("a.cm"))]);
        assert!(pl.notes.iter().any(|n| n.contains("does not load")), "{:?}", pl.notes);
        assert_eq!(pl.changes.len(), 1);
        assert_eq!(pl.changes[0].1.text, "import missing;\nfn main(): Int { 1 }\n");
    }

    #[test]
    fn usage_errors_exit_2() {
        assert_eq!(exec(&[]), 2);
        assert_eq!(exec(&["--check"]), 2);
        assert_eq!(exec(&["--bogus", "x"]), 2);
    }
}
