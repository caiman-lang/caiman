//! The `--unqualify` mode (lane 158, piece E; DECISIONS 116.157 V4 and V5; B-450). A variant pattern is written without
//! its enum when the enum is local (defined in the file's own package; the default package `main` is one package) or a
//! prelude enum (`Option`, `Result`). A variant of a foreign enum (defined in another package) is written with its enum.
//! An unqualified variant pattern is valid everywhere (docs/spec/LANGUAGE_GUIDE.md section 4b: the scrutinee's type names
//! the enum), so the rewrite never changes meaning. The check is a report: it has no warning code.
//!
//! - `--unqualify <file|dir>...` deletes the `E::` of each qualified local or prelude variant pattern, and writes a file
//!   only when it changes. A foreign variant written without its enum is not written by the tool (it would have to choose
//!   the qualifier): it is a note on stderr.
//! - `--unqualify --check <file|dir>...` writes nothing. It lists, grouped by package, each pattern the rewrite would change
//!   and each foreign variant written without its enum; it exits 1 when there is one, else 0.
//!
//! A pattern position is an arm (`E::V(..)` or `V(..)` followed by `=>`) or the pattern after `is` or `is not`. Since lane
//! 153 a pattern may hold others: every alternative of an or-pattern (`E::A | E::B =>`) and every variant pattern inside
//! the argument group of a pattern (`Outer::W(Why::NoUnit | Why::Bad) =>`, to any depth) is a pattern position too, and
//! the rewrite takes them all (lane 434, B-935). An alternative of the chain that is not a variant (`_`, a literal, a
//! lowercase name) is left alone and does not hide the variants beside it, whatever its place (lane 563, B-1716). The rows of
//! an `examples` item hold expressions, so no pattern is read inside one (lane 563, B-1715). A variant in an expression, in a
//! call argument, or inside the group of a variant that is not a pattern is not touched. `E` is an enum when the resolver binds it to a module that defines an enum
//! of that name (a struct or a trait of that name is not one); when no module binds it, the prelude list decides. So a
//! sealed-trait type arm (`Shape::Circle(c) =>`, lane 180) names a trait and is not touched. Each file is checked as the
//! entry of its own world (`loader::load_world`, `resolve::resolve_world`): it sees its own enums and those of the modules
//! it imports directly.

use crate::lexer::{self, Tok, Token};
use crate::loader;
use crate::pkg::World;
use crate::resolve::{self, Resolution};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "usage: caiman-proto --unqualify [--check] <file|dir>...";

/// The directories the walk does not enter (and any directory whose name starts with `.`), as `rewrite_imports` skips.
const SKIP_DIRS: &[&str] = &["target", "scratch", "node_modules"];

/// The prelude enums: the builtin enums the checker knows without a definition (types.rs: `Ty::Option`, `Ty::Result`).
const PRELUDE: &[(&str, &[&str])] = &[("Option", &["Some", "None"]), ("Result", &["Ok", "Err"])];

/// A token of a file with its byte span `start..end`.
type Span = (Token, usize, usize);

/// A variant pattern: the token index of its enum qualifier (when written) and of its variant name, and the token index
/// after the pattern (after its arguments, if it has any).
#[derive(Clone, Copy)]
struct Site {
    qual: Option<usize>,
    var: usize,
    end: usize,
}

/// An enum a pattern of the file may name: the enum of a module the file sees (`module` is Some), or a prelude enum.
struct Enum {
    name: String,
    module: Option<usize>,
    /// The package of the module; None for a prelude enum.
    pkg: Option<String>,
    variants: Vec<String>,
}

/// A finding of the check. `cut` is true when the rewrite changes the pattern (a local or prelude qualifier); false is a
/// foreign variant written without its enum, which only the report lists.
struct Finding {
    line: usize,
    msg: String,
    cut: bool,
}

/// One checked file: its path and package, its text, the findings, and the byte ranges the rewrite deletes.
struct Checked {
    path: PathBuf,
    pkg: String,
    src: String,
    cuts: Vec<(usize, usize)>,
    findings: Vec<Finding>,
}

/// The path a message shows: relative to the nearest ancestor with a `.git` (the repository root), else as given.
fn shown_path(p: &Path) -> String {
    let root = p.ancestors().find(|d| d.join(".git").exists());
    root.and_then(|r| p.strip_prefix(r).ok()).unwrap_or(p).display().to_string()
}

/// The text of token `i` when it is an identifier.
fn ident(toks: &[Span], i: usize) -> Option<&str> {
    match toks.get(i) {
        Some((Token { tok: Tok::Ident(s), .. }, _, _)) => Some(s.as_str()),
        _ => None,
    }
}

fn is_tok(toks: &[Span], i: usize, t: &Tok) -> bool {
    toks.get(i).is_some_and(|x| x.0.tok == *t)
}

/// The index after the `)` that closes the `(` at `open`, or None when the group is not closed.
fn group_end(toks: &[Span], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (k, x) in toks.iter().enumerate().skip(open) {
        match x.0.tok {
            Tok::LParen => depth += 1,
            Tok::RParen => {
                // The scan starts at the `(` at `open`, so the depth is at least 1 before any `)` lowers it.
                depth -= 1;
                if depth == 0 {
                    return Some(k + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// The variant pattern that starts at token `i`: `E::V`, or an uppercase `V`, not after `::` or `.`, with its arguments.
fn site_at(toks: &[Span], i: usize) -> Option<Site> {
    if i > 0 && matches!(toks[i - 1].0.tok, Tok::ColonColon | Tok::Dot) {
        return None;
    }
    let first = ident(toks, i)?;
    let (qual, var) = if is_tok(toks, i + 1, &Tok::ColonColon) && ident(toks, i + 2).is_some() {
        (Some(i), i + 2)
    } else if first.starts_with(|c: char| c.is_ascii_uppercase()) {
        (None, i)
    } else {
        return None;
    };
    let end = if is_tok(toks, var + 1, &Tok::LParen) { group_end(toks, var + 1)? } else { var + 1 };
    Some(Site { qual, var, end })
}

/// Whether the site that starts at token `i` follows `is` or `is not`.
fn after_is(toks: &[Span], i: usize) -> bool {
    let word = |k: usize, w: &str| ident(toks, k) == Some(w);
    (i >= 1 && word(i - 1, "is")) || (i >= 2 && word(i - 1, "not") && word(i - 2, "is"))
}

/// The alternative of an or-chain that starts at token `i` (the token after a `|`): a variant pattern, or one non-variant
/// alternative of one token (`_`, a lowercase identifier, a literal) or two (a minus sign and a number). Returns the index
/// after it, and the site when it is a variant pattern. Anything else (a call, an operator, a comma) is no alternative
/// (lane 563, B-1716, DECISIONS 117.563 D2).
fn alt_at(toks: &[Span], i: usize) -> Option<(usize, Option<Site>)> {
    if let Some(s) = site_at(toks, i) {
        return Some((s.end, Some(s)));
    }
    match toks.get(i).map(|t| &t.0.tok)? {
        Tok::Ident(_) | Tok::Int(_) | Tok::Float(_) | Tok::Str(_) => Some((i + 1, None)),
        Tok::Minus if matches!(toks.get(i + 1).map(|t| &t.0.tok), Some(Tok::Int(_) | Tok::Float(_))) => Some((i + 2, None)),
        _ => None,
    }
}

/// The alternative that follows the end `end` of the previous one: `| <alternative>`, as `alt_at` reads it.
fn next_alt(toks: &[Span], end: usize) -> Option<(usize, Option<Site>)> {
    if is_tok(toks, end, &Tok::Pipe) {
        alt_at(toks, end + 1)
    } else {
        None
    }
}

/// Whether the alternatives that start with the site `s` end in an arm: the site is followed by `=>`, or by `|` and another
/// alternative (a site, `_`, a literal or an identifier) whose chain ends in an arm (an or-pattern, lanes 153 and 563).
fn ends_in_arm(toks: &[Span], s: Site) -> bool {
    let mut end = s.end;
    loop {
        if is_tok(toks, end, &Tok::FatArrow) {
            return true;
        }
        match next_alt(toks, end) {
            Some((after, _)) => end = after,
            None => return false,
        }
    }
}

/// Takes the site `s` and every variant pattern inside its argument group, to any depth (a group in a group, and the
/// alternatives of an or-pattern inside a group). Everything inside the group of a taken site is a pattern, so each site
/// found there is taken; the parser accepts only patterns there.
fn take(toks: &[Span], s: Site, out: &mut Vec<Site>) {
    out.push(s);
    if !is_tok(toks, s.var + 1, &Tok::LParen) {
        return;
    }
    // The group is `(` at `s.var + 1` .. `)` at `s.end - 1`.
    let mut k = s.var + 2;
    while k < s.end - 1 {
        match site_at(toks, k) {
            Some(inner) => {
                take(toks, inner, out);
                k = inner.end;
            }
            None => k += 1,
        }
    }
}

/// The token range `start..end` of each top-level `examples` item: the identifier `examples`, a name, then the braces up to
/// the matching close (the parser's shape: `examples f { rows }`). The cells and results of its rows are expressions, so no
/// pattern is read there (lane 563, B-1715, DECISIONS 117.563 D1). An item whose braces are not closed runs to the end.
fn examples_ranges(toks: &[Span]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut i = 0;
    while i < toks.len() {
        match toks[i].0.tok {
            Tok::LBrace => depth += 1,
            Tok::RBrace => depth = depth.saturating_sub(1),
            _ => {}
        }
        if depth == 0 && ident(toks, i) == Some("examples") && ident(toks, i + 1).is_some() && is_tok(toks, i + 2, &Tok::LBrace) {
            let mut inner = 0usize;
            let mut k = i + 2;
            while k < toks.len() {
                match toks[k].0.tok {
                    Tok::LBrace => inner += 1,
                    Tok::RBrace => {
                        inner -= 1;
                        if inner == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                k += 1;
            }
            let end = (k + 1).min(toks.len());
            out.push((i, end));
            i = end;
            continue;
        }
        i += 1;
    }
    out
}

/// Every variant pattern the rewrite takes, in source order (lane 434, DECISIONS 117.434 D1): each one after `is` or
/// `is not`; each alternative of an or-pattern whose last alternative is followed by `=>`; each one followed by `=>`; and
/// every variant pattern inside the argument group of one that is taken. A variant in an expression, in a call argument,
/// in an `examples` item (its rows are expressions, lane 563) or inside the group of one that is not taken is never taken. An or-pattern after `is` is an error of the front end, so
/// only the first pattern after `is` is taken.
fn sites(toks: &[Span]) -> Vec<Site> {
    let mut out = Vec::new();
    let skip = examples_ranges(toks);
    let mut i = 0;
    let mut paren_stack: Vec<usize> = vec![0];
    while i < toks.len() {
        if let Some(&(_, end)) = skip.iter().find(|r| r.0 == i) {
            i = end;
            continue;
        }
        let in_call_parens = *paren_stack.last().unwrap_or(&0) > 0;
        let advance_tok = |toks: &[Span], idx: usize, stack: &mut Vec<usize>| match toks[idx].0.tok {
            Tok::LBrace => stack.push(0),
            Tok::RBrace => {
                if stack.len() > 1 {
                    stack.pop();
                }
            }
            Tok::LParen => {
                if let Some(top) = stack.last_mut() {
                    *top += 1;
                }
            }
            Tok::RParen => {
                if let Some(top) = stack.last_mut() {
                    *top = top.saturating_sub(1);
                }
            }
            _ => {}
        };
        let Some(s) = site_at(toks, i) else {
            advance_tok(toks, i, &mut paren_stack);
            i += 1;
            continue;
        };
        if after_is(toks, i) {
            take(toks, s, &mut out);
            for k in i..s.end {
                advance_tok(toks, k, &mut paren_stack);
            }
            i = s.end;
        } else if !in_call_parens && ends_in_arm(toks, s) {
            // every variant alternative of the chain, up to the end that is followed by `=>`
            take(toks, s, &mut out);
            let mut end = s.end;
            while let Some((after, alt)) = next_alt(toks, end) {
                if let Some(v) = alt {
                    take(toks, v, &mut out);
                }
                end = after;
            }
            for k in i..end {
                advance_tok(toks, k, &mut paren_stack);
            }
            i = end;
        } else {
            advance_tok(toks, i, &mut paren_stack);
            i += 1;
        }
    }
    out
}

/// The enums a pattern of the file may name: those of its own module and its direct imports, then the prelude.
fn scope(world: &World, res: &Resolution) -> Vec<Enum> {
    let mut mods: BTreeSet<usize> = BTreeSet::from([0]);
    mods.extend(world.files[0].imports.iter().map(|i| i.file));
    let mut out = Vec::new();
    for m in mods {
        let Some(Some(p)) = res.progs.get(m) else { continue };
        for e in &p.enums {
            out.push(Enum {
                name: res.plain(&e.name).to_string(),
                module: Some(m),
                pkg: Some(world.files[m].pkg.clone()),
                variants: e.variants.iter().map(|v| v.0.clone()).collect(),
            });
        }
    }
    for (name, vs) in PRELUDE {
        out.push(Enum { name: name.to_string(), module: None, pkg: None, variants: vs.iter().map(|v| v.to_string()).collect() });
    }
    out
}

/// The enum a qualifier names, as the resolver binds it: the enum of the module that defines the name (none when the name is
/// a struct or a trait), or the prelude enum when no visible module defines it.
fn qualifier<'a>(world: &World, res: &Resolution, scope: &'a [Enum], name: &str) -> Option<&'a Enum> {
    match res.lookup(world, 0, name) {
        Some(m) => scope.iter().find(|e| e.module == Some(m) && e.name == name),
        None => scope.iter().find(|e| e.module.is_none() && e.name == name),
    }
}

/// `a`, `b` and `c` (the conjunction `conj` before the last one).
fn join(items: &[String], conj: &str) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [init @ .., last] => format!("{} {} {}", init.join(", "), conj, last),
    }
}

/// Checks the file `path` as the entry of its own world. Err when the file cannot be checked (it does not load or parse).
fn check_file(path: &Path) -> Result<Checked, String> {
    let src = std::fs::read_to_string(path).map_err(|e| format!("cannot read: {}", e))?;
    let (world, _) = loader::load_world(&path.display().to_string())?;
    let res = resolve::resolve_world(&world);
    if let Some((_, e)) = res.parse_errors.first() {
        return Err(format!("does not parse: {}", e));
    }
    let toks = lexer::lex_spans(&src)?;
    let scope = scope(&world, &res);
    let pkg = world.files[0].pkg.clone();
    let mut out = Checked { path: path.to_path_buf(), pkg: pkg.clone(), src: String::new(), cuts: Vec::new(), findings: Vec::new() };
    for s in sites(&toks) {
        let var = ident(&toks, s.var).unwrap_or("").to_string();
        match s.qual {
            Some(q) => {
                let qual = ident(&toks, q).unwrap_or("").to_string();
                let Some(e) = qualifier(&world, &res, &scope, &qual) else { continue };
                if !e.variants.contains(&var) || e.pkg.as_deref().is_some_and(|p| p != pkg.as_str()) {
                    continue;
                }
                let what = if e.module.is_none() { "the prelude enum" } else { "the local enum" };
                let msg = format!("`{}::{}` is a variant of {} `{}`: write `{}`", qual, var, what, qual, var);
                out.findings.push(Finding { line: toks[q].0.line, msg, cut: true });
                out.cuts.push((toks[q].1, toks[s.var].1));
            }
            None => {
                let mut owners: Vec<&Enum> = scope.iter().filter(|e| e.variants.contains(&var)).collect();
                if owners.is_empty() || owners.iter().any(|e| e.pkg.as_deref().map_or(true, |p| p == pkg.as_str())) {
                    continue;
                }
                owners.sort_by(|a, b| a.name.cmp(&b.name));
                let kind = if owners.len() == 1 { "enum" } else { "enums" };
                let described: Vec<String> =
                    owners.iter().map(|e| format!("`{}` (package `{}`)", e.name, e.pkg.as_deref().unwrap_or(""))).collect();
                let writes: Vec<String> = owners.iter().map(|e| format!("`{}::{}`", e.name, var)).collect();
                let msg = format!("`{}` is a variant of the foreign {} {}: write {}", var, kind, join(&described, "and"), join(&writes, "or"));
                out.findings.push(Finding { line: toks[s.var].0.line, msg, cut: false });
            }
        }
    }
    out.src = src;
    Ok(out)
}

/// The report of `--check`: the findings grouped by package (sorted by package, path and line), or the clean line.
fn report(checked: &[Checked]) -> String {
    let mut rows: Vec<(String, String, usize, String)> = checked
        .iter()
        .flat_map(|c| c.findings.iter().map(move |f| (c.pkg.clone(), shown_path(&c.path), f.line, f.msg.clone())))
        .collect();
    if rows.is_empty() {
        return format!("unqualify: clean ({} files)\n", checked.len());
    }
    rows.sort();
    let mut out = String::new();
    let mut last: Option<String> = None;
    for (pkg, shown, line, msg) in rows {
        if last.as_ref() != Some(&pkg) {
            out.push_str(&format!("package {}:\n", pkg));
            last = Some(pkg);
        }
        out.push_str(&format!("  {}:{}: {}\n", shown, line, msg));
    }
    out
}

/// The text with each byte range of `cuts` removed (the ranges do not overlap).
fn apply_cuts(src: &str, cuts: &[(usize, usize)]) -> String {
    let mut cuts = cuts.to_vec();
    cuts.sort();
    let mut out = String::with_capacity(src.len());
    let mut at = 0;
    for (s, e) in cuts {
        out.push_str(&src[at..s]);
        at = e;
    }
    out.push_str(&src[at..]);
    out
}

/// Adds the `.cm` files under `dir`, not entering a directory named in `SKIP_DIRS` or starting with `.`. A symbolic link to
/// a directory is not followed.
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
        } else if p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("cm") {
            out.insert(std::fs::canonicalize(&p).map_err(|e| format!("cannot read {}: {}", p.display(), e))?);
        }
    }
    Ok(())
}

/// The `.cm` files of the arguments: each file, and each directory walked for `.cm` files, canonical and sorted.
fn targets(roots: &[&str], notes: &mut Vec<String>) -> Result<Vec<PathBuf>, String> {
    let mut out = BTreeSet::new();
    for r in roots {
        let p = std::fs::canonicalize(Path::new(r)).map_err(|e| format!("cannot read {}: {}", r, e))?;
        if p.is_dir() {
            walk(&p, &mut out)?;
        } else if p.extension().and_then(|e| e.to_str()) == Some("cm") {
            out.insert(p);
        } else {
            notes.push(format!("{}: not a .cm file, skipped", r));
        }
    }
    Ok(out.into_iter().collect())
}

/// Runs the mode on its arguments (those after `--unqualify`) and returns the exit code: 0 when the files are rewritten or
/// clean, 1 when `--check` finds a pattern, 2 on a usage or I/O error.
fn execute(args: &[String]) -> u8 {
    let check = args.iter().any(|a| a == "--check");
    let roots: Vec<&str> = args.iter().filter(|a| a.as_str() != "--check").map(String::as_str).collect();
    if roots.is_empty() || roots.iter().any(|a| a.starts_with("--")) {
        eprintln!("{}", USAGE);
        return 2;
    }
    let mut notes = Vec::new();
    let paths = match targets(&roots, &mut notes) {
        Ok(p) => p,
        Err(e) => {
            // authored text: never starts with error[ (B-1072): path message of targets
            eprintln!("error: {}", e);
            return 2;
        }
    };
    let mut checked = Vec::new();
    for p in &paths {
        match check_file(p) {
            Ok(c) => checked.push(c),
            Err(e) => notes.push(format!("{}: skipped: {}", shown_path(p), e)),
        }
    }
    for n in &notes {
        eprintln!("unqualify: {}", n);
    }
    if check {
        print!("{}", report(&checked));
        return if checked.iter().any(|c| !c.findings.is_empty()) { 1 } else { 0 };
    }
    let (mut files, mut total) = (0usize, 0usize);
    for c in &checked {
        for f in c.findings.iter().filter(|f| !f.cut) {
            eprintln!("unqualify: left by hand: {}:{}: {}", shown_path(&c.path), f.line, f.msg);
        }
        if c.cuts.is_empty() {
            continue;
        }
        if let Err(e) = std::fs::write(&c.path, apply_cuts(&c.src, &c.cuts)) {
            eprintln!("error: cannot write {}: {}", shown_path(&c.path), e);
            return 2;
        }
        println!("unqualified {}: {} pattern(s)", shown_path(&c.path), c.cuts.len());
        files += 1;
        total += c.cuts.len();
    }
    if files == 0 {
        println!("unqualify: nothing to change ({} files)", checked.len());
    } else {
        println!("total: {} files, {} pattern(s)", files, total);
    }
    0
}

/// `caiman-proto --unqualify [--check] <file|dir>...` (the arguments after the mode flag).
pub fn run(args: &[String]) -> ExitCode {
    ExitCode::from(execute(args))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh directory for one test, with `files` (relative name, text) written under it.
    fn tree(test: &str, files: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("caiman_l158_e_{}_{}", test, std::process::id()));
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

    /// The `--check` report of the files `rels` of `dir`, each checked as its own entry.
    fn report_of(dir: &Path, rels: &[&str]) -> String {
        let checked: Vec<Checked> = rels.iter().map(|r| check_file(&dir.join(r)).unwrap()).collect();
        report(&checked)
    }

    const COLORS_MANIFEST: &str = "package = \"colors\"\nlayer = 1\nexposes = [\"Color\"]\n";
    const APP_MANIFEST: &str = "package = \"app\"\nlayer = 2\ndepends = [\"colors\"]\n";
    const COLORS: &str = "enum Color {\n    Red,\n    Blue,\n}\n";
    const APP: &str = "import colors.color;\n\nenum Mode { On, Off }\n\nfn pick(m: Mode): Int {\n    match m {\n        Mode::On => 1,\n        Mode::Off => 0,\n    }\n}\n\nfn paint(c: Color): Int {\n    match c {\n        Red => 1,\n        Blue => 0,\n    }\n}\n";

    /// The two-package fixture of the spec: `colors` exposes `Color`; `app` depends on it, has a local `Mode` (matched
    /// qualified) and matches a `Color` unqualified.
    fn two_packages(test: &str, app: &str) -> PathBuf {
        tree(
            test,
            &[("colors/caiman.toml", COLORS_MANIFEST), ("colors/color.cm", COLORS), ("app/caiman.toml", APP_MANIFEST), ("app/main.cm", app)],
        )
    }

    #[test]
    fn check_lists_the_local_qualified_and_the_foreign_unqualified_under_app() {
        let dir = two_packages("check", APP);
        let out = report_of(&dir, &["colors/color.cm", "app/main.cm"]);
        assert!(out.starts_with("package app:\n"), "{}", out);
        assert!(!out.contains("package colors:"), "{}", out);
        assert!(out.contains("`Mode::On` is a variant of the local enum `Mode`: write `On`"), "{}", out);
        assert!(out.contains("`Mode::Off` is a variant of the local enum `Mode`: write `Off`"), "{}", out);
        assert!(out.contains("`Red` is a variant of the foreign enum `Color` (package `colors`): write `Color::Red`"), "{}", out);
        assert!(out.contains("`Blue` is a variant of the foreign enum `Color` (package `colors`): write `Color::Blue`"), "{}", out);
        assert_eq!(exec(&["--check", dir.join("app").to_str().unwrap()]), 1);
    }

    #[test]
    fn unqualify_writes_the_local_pattern_and_leaves_the_foreign_one() {
        let dir = two_packages("rewrite", APP);
        let app = dir.join("app");
        let app_s = app.to_str().unwrap();
        assert_eq!(exec(&[app_s]), 0);
        let text = read(&dir, "app/main.cm");
        assert!(text.contains("        On => 1,\n        Off => 0,\n"), "{}", text);
        assert!(text.contains("        Red => 1,\n        Blue => 0,\n"), "a foreign variant is not written: {}", text);
        assert_eq!(exec(&["--check", app_s]), 1, "only the foreign variants are left");
        assert_eq!(exec(&[app_s]), 0);
        assert_eq!(read(&dir, "app/main.cm"), text, "a second run changes no byte");
    }

    #[test]
    fn a_clean_fixture_exits_0() {
        let dir = two_packages("clean", "import colors.color;\n\nenum Mode { On, Off }\n\nfn pick(m: Mode): Int {\n    match m {\n        On => 1,\n        Off => 0,\n    }\n}\n");
        assert_eq!(exec(&["--check", dir.to_str().unwrap()]), 0);
        assert_eq!(report_of(&dir, &["app/main.cm"]), "unqualify: clean (1 files)\n");
    }

    #[test]
    fn prelude_variants_written_with_their_enum_are_unqualified() {
        let src = "fn pick(o: Option[Int]): Int {\n    match o {\n        Option::Some(x) => x,\n        Option::None => 0,\n    }\n}\n\nfn both(r: Result[Int, Int]): Int {\n    match r {\n        Result::Ok(v) => v,\n        Result::Err(e) => e,\n    }\n}\n";
        let dir = tree("prelude", &[("main.cm", src)]);
        let p = dir.join("main.cm");
        assert_eq!(exec(&[p.to_str().unwrap()]), 0);
        let text = read(&dir, "main.cm");
        assert!(text.contains("        Some(x) => x,\n        None => 0,\n"), "{}", text);
        assert!(text.contains("        Ok(v) => v,\n        Err(e) => e,\n"), "{}", text);
    }

    #[test]
    fn files_without_a_manifest_are_one_package() {
        let dir = tree(
            "main_pkg",
            &[
                ("a.cm", "import b;\n\nfn pick(m: Mode): Int {\n    match m {\n        Mode::On => 1,\n        Mode::Off => 0,\n    }\n}\n"),
                ("b.cm", "enum Mode { On, Off }\n"),
            ],
        );
        assert_eq!(exec(&[dir.join("a.cm").to_str().unwrap()]), 0);
        assert!(read(&dir, "a.cm").contains("        On => 1,\n        Off => 0,\n"));
    }

    #[test]
    fn a_sealed_trait_type_arm_is_not_an_enum_pattern() {
        let src = "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nstruct Circle { r: Int }\nimpl Shape for Circle {\n    fn area(borrow self): Int { self.r }\n}\nfn size(x: Int): Int {\n    match x {\n        Shape::Circle(c) => c,\n        _ => 0,\n    }\n}\n";
        let dir = tree("sealed", &[("main.cm", src)]);
        let p = dir.join("main.cm");
        assert!(check_file(&p).is_ok(), "the fixture must parse");
        assert_eq!(exec(&["--check", p.to_str().unwrap()]), 0);
        assert_eq!(exec(&[p.to_str().unwrap()]), 0);
        assert_eq!(read(&dir, "main.cm"), src);
    }

    #[test]
    fn is_patterns_are_found() {
        let src = "enum Mode { On, Off }\n\nfn flip(m: Mode): Bool {\n    m is Mode::Off\n}\n\nfn plain(m: Mode): Bool {\n    m is not Mode::On\n}\n";
        let dir = tree("is_patterns", &[("main.cm", src)]);
        let p = dir.join("main.cm");
        assert!(check_file(&p).is_ok(), "the fixture must parse");
        assert_eq!(exec(&[p.to_str().unwrap()]), 0);
        let text = read(&dir, "main.cm");
        assert!(text.contains("    m is Off\n"), "{}", text);
        assert!(text.contains("    m is not On\n"), "{}", text);
    }

    #[test]
    fn lex_spans_gives_byte_spans_that_hold_the_token_text() {
        let src = "// \u{e9}\nfn f(s: Str): Int { Color::Red }\nlet t = \"\u{f1}\";\n";
        let toks = lexer::lex_spans(src).unwrap();
        assert_eq!(toks[0].0.line, 2);
        let mut idents = 0;
        for (t, s, e) in &toks {
            match &t.tok {
                Tok::Ident(w) => {
                    assert_eq!(&src[*s..*e], w.as_str());
                    idents += 1;
                }
                Tok::Str(_) => assert_eq!(&src[*s..*e], "\"\u{f1}\""),
                Tok::Eof => assert_eq!(s, e),
                _ => {}
            }
        }
        assert!(idents >= 6);
    }

    // ----- Lane 434 (B-935): or-pattern alternatives and variants inside a payload slot (DECISIONS 117.434 D1) -----

    /// The program text is accepted by the front end.
    fn accepted(src: &str) {
        if let Err(e) = crate::front_end(src) {
            panic!("the front end rejects the program: {:?}\n{}", e, src);
        }
    }

    /// The text of each pattern on a line of the corpus: what is left of the first `=>` and what follows `is` or `is not`
    /// (a path with its balanced parenthesised arguments).
    fn pattern_texts(line: &str) -> Vec<String> {
        let mut out = Vec::new();
        if let Some((head, _)) = line.split_once("=>") {
            out.push(head.to_string());
        }
        let mut rest = line;
        while let Some(i) = rest.find(" is ") {
            let tail = rest[i + 4..].trim_start_matches("not ");
            let mut depth = 0usize;
            let mut end = tail.len();
            for (k, ch) in tail.char_indices() {
                match ch {
                    '(' => depth += 1,
                    ')' if depth == 0 => {
                        end = k;
                        break;
                    }
                    ')' => depth -= 1,
                    c if depth == 0 && !(c.is_alphanumeric() || c == '_' || c == ':') => {
                        end = k;
                        break;
                    }
                    _ => {}
                }
            }
            out.push(tail[..end].to_string());
            rest = tail;
        }
        out
    }

    #[test]
    fn or_pattern_alternatives_are_all_rewritten() {
        let src = "enum E { A, B, C, D }\n\nfn f(e: E): Int {\n    match e {\n        E::A | E::B => 1,\n        E::C | E::D | E::A => 2,\n    }\n}\n\nfn g(e: E): Int {\n    match e {\n        E::A => 1,\n        _ => 0,\n    }\n}\n";
        accepted(src);
        let dir = tree("or_alts", &[("main.cm", src)]);
        let p = dir.join("main.cm");
        let ps = p.to_str().unwrap();
        let out = report_of(&dir, &["main.cm"]);
        for v in ["A", "B", "C", "D"] {
            assert!(out.contains(&format!("`E::{}` is a variant of the local enum `E`: write `{}`", v, v)), "{}", out);
        }
        assert_eq!(out.matches("`E::A`").count(), 3, "{}", out);
        assert_eq!(exec(&[ps]), 0);
        let text = read(&dir, "main.cm");
        assert!(text.contains("        A | B => 1,\n        C | D | A => 2,\n"), "{}", text);
        assert!(text.contains("        A => 1,\n"), "{}", text);
        assert!(!text.contains("E::"), "{}", text);
        accepted(&text);
        assert_eq!(exec(&["--check", ps]), 0);
    }

    #[test]
    fn variants_inside_a_payload_slot_are_rewritten() {
        let src = "enum Why { NoUnit, Bad }\nimpl Error for Why { code: \"E_WHY\", retryable: false, personal: false }\nenum Mid { M(Why), K }\nenum Outer { W(Mid), V(Why), N(Int) }\n\nfn pick(o: Outer): Int {\n    match o {\n        Outer::V(Why::NoUnit | Why::Bad) => 5,\n        Outer::W(Mid::M(Why::NoUnit | Why::Bad)) => 1,\n        Outer::W(Mid::K) => 2,\n        Outer::N(n) => n,\n    }\n}\n\nfn flag(o: Outer): Bool {\n    o is Outer::W(Mid::K)\n}\n\nfn not_flag(o: Outer): Bool {\n    o is not Outer::V(Why::Bad)\n}\n\nfn lib(r: Option[Result[Why, Int]]): Int {\n    match r {\n        Option::Some(Result::Ok(n)) => n,\n        Option::Some(Result::Err(Why::Bad)) => 7,\n        Option::Some(Result::Err(Why::NoUnit)) => 8,\n        Option::None => 0,\n    }\n}\n\nfn make(w: Why): Outer {\n    let a = Outer::W(Mid::M(Why::Bad));\n    let b = Outer::V(w);\n    use_it(Why::Bad);\n    use_it(w);\n    a\n}\n\nfn use_it(w: Why): Int {\n    match w {\n        Why::NoUnit => 0,\n        Why::Bad => 1,\n    }\n}\n";
        accepted(src);
        let dir = tree("slots", &[("main.cm", src)]);
        let p = dir.join("main.cm");
        let ps = p.to_str().unwrap();
        assert_eq!(exec(&[ps]), 0);
        let text = read(&dir, "main.cm");
        assert!(text.contains("        V(NoUnit | Bad) => 5,\n"), "{}", text);
        assert!(text.contains("        W(M(NoUnit | Bad)) => 1,\n"), "two groups deep: {}", text);
        assert!(text.contains("        W(K) => 2,\n"), "{}", text);
        assert!(text.contains("    o is W(K)\n"), "{}", text);
        assert!(text.contains("    o is not V(Bad)\n"), "{}", text);
        assert!(text.contains("        Some(Ok(n)) => n,\n        Some(Err(Bad)) => 7,\n        Some(Err(NoUnit)) => 8,\n        None => 0,\n"), "{}", text);
        // an expression is never rewritten: a constructor with a qualified variant inside, and a call argument
        assert!(text.contains("    let a = Outer::W(Mid::M(Why::Bad));\n    let b = Outer::V(w);\n    use_it(Why::Bad);\n"), "{}", text);
        // the rest of the arms: a unit variant pattern as before
        assert!(text.contains("        NoUnit => 0,\n        Bad => 1,\n"), "{}", text);
        accepted(&text);
        assert_eq!(exec(&["--check", ps]), 0);
        assert_eq!(exec(&[ps]), 0);
        assert_eq!(read(&dir, "main.cm"), text, "a second run changes no byte");
    }

    #[test]
    fn foreign_variant_inside_a_slot_is_reported() {
        let app = "import colors.color;\n\nenum Wrap { W(Color), N }\n\nfn f(w: Wrap): Int {\n    match w {\n        Wrap::W(Red | Blue) => 1,\n        Wrap::W(Color::Red) => 2,\n        Wrap::N => 0,\n    }\n}\n";
        let dir = two_packages("foreign_slot", app);
        let out = report_of(&dir, &["colors/color.cm", "app/main.cm"]);
        assert!(out.contains("`Red` is a variant of the foreign enum `Color` (package `colors`): write `Color::Red`"), "{}", out);
        assert!(out.contains("`Blue` is a variant of the foreign enum `Color` (package `colors`): write `Color::Blue`"), "{}", out);
        assert_eq!(out.matches("`Wrap::W` is a variant of the local enum `Wrap`").count(), 2, "{}", out);
        assert_eq!(out.matches("`Wrap::N` is a variant of the local enum `Wrap`").count(), 1, "{}", out);
        assert!(!out.contains("`Color::Red` is"), "a qualified foreign variant is right as written: {}", out);
        let app_dir = dir.join("app");
        assert_eq!(exec(&[app_dir.to_str().unwrap()]), 0);
        let text = read(&dir, "app/main.cm");
        // the local qualifiers go; the foreign variants are left for the author
        assert!(text.contains("        W(Red | Blue) => 1,\n        W(Color::Red) => 2,\n        N => 0,\n"), "{}", text);
        assert_eq!(exec(&["--check", app_dir.to_str().unwrap()]), 1, "the two foreign variants are still reported");
    }

    #[test]
    fn rewritten_corpus_file_runs_with_the_same_output() {
        let programs = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/programs");
        let mut files: Vec<PathBuf> = std::fs::read_dir(&programs)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("pat153_") && n.ends_with(".cm")))
            .collect();
        files.sort();
        assert_eq!(files.len(), 16, "the lane 153 corpus: {:?}", files);
        let mut changed = 0;
        for f in &files {
            let name = f.file_name().unwrap().to_str().unwrap().to_string();
            let src = std::fs::read_to_string(f).unwrap();
            let dir = tree(&format!("corpus_{}", &name[7..9]), &[(name.as_str(), src.as_str())]);
            let copy = dir.join(&name);
            let cs = copy.to_str().unwrap();
            assert_eq!(exec(&[cs]), 0, "{}", name);
            assert_eq!(exec(&["--check", cs]), 0, "{}: a pattern is left after the rewrite", name);
            let after = read(&dir, &name);
            if after != src {
                changed += 1;
            }
            // the corpus has one package: no pattern is left with its enum (`--check` alone does not see the alternatives
            // and slots it never took, so the text of every pattern is read here)
            for (n, line) in after.lines().enumerate().filter(|(_, l)| !l.trim_start().starts_with("//")) {
                for pat in pattern_texts(line) {
                    assert!(!pat.contains("::"), "{}:{}: the pattern `{}` keeps a qualifier after the rewrite", name, n + 1, pat);
                }
            }
            let (a, b) = (crate::run_source(&src), crate::run_source(&after));
            let (a, b) = (a.unwrap_or_else(|e| panic!("{} original: {:?}", name, e)), b.unwrap_or_else(|e| panic!("{} rewritten: {:?}\n{}", name, e, after)));
            assert_eq!(a.trace, b.trace, "{}: the output differs", name);
            assert_eq!(a.error, b.error, "{}", name);
        }
        eprintln!("corpus: {} of {} files compared, {} rewritten", files.len(), files.len(), changed);
        assert!(changed >= 10, "only {} of 16 files have a qualified local pattern", changed);
    }

    // ----- Lane 563 (B-1715, B-1716): an `examples` item is no pattern; an or-chain may hold a non-variant alternative -----

    /// The variants `sites` takes in `src`, as written (`E::A` or `A`), in source order (token based: no type check).
    fn taken(src: &str) -> Vec<String> {
        let toks = lexer::lex_spans(src).unwrap();
        sites(&toks)
            .iter()
            .map(|s| {
                let v = ident(&toks, s.var).unwrap();
                match s.qual {
                    Some(q) => format!("{}::{}", ident(&toks, q).unwrap(), v),
                    None => v.to_string(),
                }
            })
            .collect()
    }

    /// The lines of a `--check` report that name `<file>.cm:<line>:`.
    fn lines_at(report: &str, line: usize) -> usize {
        report.lines().filter(|l| l.contains(&format!(".cm:{}:", line))).count()
    }

    const EXAMPLES_PROGRAM: &str = "enum Color { Red, Blue }\nenum Wrap { W(Color), N }\n\nfn f(w: Wrap): Int {\n    match w {\n        Wrap::W(Color::Red) => 1,\n        Wrap::W(Color::Blue) => 2,\n        Wrap::N => 0,\n    }\n}\n\nexamples f {\n    Wrap::W(Color::Red) => 1;\n    Wrap::N => 0;\n}\n";

    #[test]
    fn examples_rows_are_never_rewritten_and_the_arms_of_the_file_still_are() {
        accepted(EXAMPLES_PROGRAM);
        let dir = tree("ex_rows", &[("main.cm", EXAMPLES_PROGRAM)]);
        let ps = dir.join("main.cm").display().to_string();
        let out = report_of(&dir, &["main.cm"]);
        // the three arms (lines 6, 7, 8) are listed, the two rows (lines 13, 14) are not
        assert_eq!(lines_at(&out, 6), 2, "{}", out);
        assert_eq!(lines_at(&out, 7), 2, "{}", out);
        assert_eq!(lines_at(&out, 8), 1, "{}", out);
        assert_eq!(lines_at(&out, 13), 0, "an examples row is listed: {}", out);
        assert_eq!(lines_at(&out, 14), 0, "an examples row is listed: {}", out);
        assert_eq!(exec(&["--check", &ps]), 1);
        assert_eq!(exec(&[&ps]), 0);
        let text = read(&dir, "main.cm");
        assert!(text.contains("        W(Red) => 1,\n        W(Blue) => 2,\n        N => 0,\n"), "{}", text);
        assert!(text.ends_with("examples f {\n    Wrap::W(Color::Red) => 1;\n    Wrap::N => 0;\n}\n"), "the rows changed: {}", text);
        accepted(&text);
        assert_eq!(exec(&["--check", &ps]), 0);
    }

    #[test]
    fn an_examples_item_is_skipped_wherever_it_stands_and_other_items_are_not() {
        // an examples item before a function with an arm, one after it, and a test block with an arm beside them
        let src = "examples f {\n    E::A => 1;\n    E::B | E::A => 2;\n}\n\nfn f(e: E): Int {\n    match e {\n        E::A => 1,\n        E::B => 2,\n    }\n}\n\ntest \"t\" {\n    let r = match E::A {\n        E::A => 1,\n        E::B => 2,\n    };\n}\n\nexamples g {\n    (E::A, E::B) is E::A => 3;\n}\n";
        assert_eq!(taken(src), ["E::A", "E::B", "E::A", "E::B"], "arms of the function and of the test block only");
        // braces inside the item (a block cell, a match in a row result) do not end the skip early
        let nested = "examples f {\n    E::A => match x { E::A => 1, E::B => 2 };\n    E::B => { 3 };\n}\nfn g(e: E): Int { match e { E::A => 1, E::B => 2 } }\n";
        assert_eq!(taken(nested), ["E::A", "E::B"], "only the arms of g");
        // `examples` as the name of something else is no item
        let other = "fn examples(e: E): Int { match e { E::A => 1, E::B => 2 } }\n";
        assert_eq!(taken(other), ["E::A", "E::B"]);
    }

    #[test]
    fn an_or_chain_with_a_wildcard_is_taken_in_both_orders() {
        let src = "enum E { A, B, C }\n\nfn f(e: E): Int {\n    match e {\n        E::C => 2,\n        E::A | _ => 1,\n    }\n}\n\nfn g(e: E): Int {\n    match e {\n        E::C => 2,\n        _ | E::A => 1,\n    }\n}\n";
        accepted(src);
        let dir = tree("or_wild", &[("main.cm", src)]);
        let ps = dir.join("main.cm").display().to_string();
        let out = report_of(&dir, &["main.cm"]);
        for line in [5, 6, 12, 13] {
            assert_eq!(lines_at(&out, line), 1, "line {} is not listed once: {}", line, out);
        }
        assert_eq!(exec(&[&ps]), 0);
        let text = read(&dir, "main.cm");
        assert!(text.contains("        C => 2,\n        A | _ => 1,\n"), "{}", text);
        assert!(text.contains("        C => 2,\n        _ | A => 1,\n"), "{}", text);
        assert!(!text.contains("E::"), "{}", text);
        accepted(&text);
        assert_eq!(exec(&["--check", &ps]), 0);
    }

    #[test]
    fn an_or_chain_takes_the_variants_between_wildcards_literals_and_bindings() {
        // token based: the shapes need not be well typed together (a literal beside a variant is not valid Caiman; the
        // tool only has to read the chain). An alternative is a site, `_`, a literal (a minus sign allowed) or an identifier.
        for (chain, want) in [
            ("E::A | 0", vec!["E::A"]),
            ("0 | E::A", vec!["E::A"]),
            ("E::A | -1", vec!["E::A"]),
            ("-1 | E::A | 2.5", vec!["E::A"]),
            ("E::A | \"s\" | E::B", vec!["E::A", "E::B"]),
            ("E::A | true", vec!["E::A"]),
            ("E::A | x | E::B", vec!["E::A", "E::B"]),
            ("_ | E::A | _ | E::B | _", vec!["E::A", "E::B"]),
            ("E::A(_) | _", vec!["E::A"]),
            ("1 | 2 | 3", vec![]),
        ] {
            let src = format!("fn f(e: E): Int {{\n    match e {{\n        {} => 1,\n    }}\n}}\n", chain);
            assert_eq!(taken(&src), want, "the chain `{}`", chain);
        }
    }

    #[test]
    fn a_bar_in_an_arm_body_or_a_broken_chain_takes_nothing() {
        // an expression with a bar after `=>` is no pattern, whatever stands at its ends
        for (src, why) in [
            ("fn f(a: Int, e: E): Int {\n    match e {\n        _ => a | E::B,\n    }\n}\n", "a | E::B in a body"),
            ("fn f(a: Int, e: E): Int {\n    match e {\n        _ => E::B | a,\n    }\n}\n", "E::B | a in a body"),
            ("fn f(e: E): Int {\n    match e {\n        E::A | 1 + 2 => 1,\n    }\n}\n", "an operator inside a chain"),
            ("fn f(e: E): Int {\n    match e {\n        E::A | f(x) => 1,\n    }\n}\n", "a call inside a chain"),
            ("fn f(e: E): Int {\n    let x = E::A | b;\n    x\n}\n", "a let"),
            ("fn f(e: E): Int {\n    foo(E::A | _, 1)\n}\n", "a comma ends the scan"),
        ] {
            assert_eq!(taken(src), Vec::<String>::new(), "{}", why);
        }
    }

    #[test]
    fn usage_errors_exit_2() {
        assert_eq!(exec(&[]), 2);
        assert_eq!(exec(&["--check"]), 2);
        assert_eq!(exec(&["--bogus", "x"]), 2);
    }
}
