//! `caiman-proto doc <file.cm>` (lane 175, DECISIONS 116.173 B-508): the exposed functions of the file's package, each
//! with its signature, its `///` doc comment lines and the rows of its `examples` blocks, in source order.
//!
//! The entry shape is `main(args) -> ExitCode`, the same as `testrun::main` and `benchrun::main`, so the later `caiman`
//! binary maps `caiman doc` to it in-process without change (116.173 B-457). The front end runs first: a file that does
//! not pass it prints the front end's own diagnostics and exits 1. A package with a manifest prints the functions its
//! `exposes` list names (`"*"` means all); the default package has no boundary (116.157 V2) and prints every top-level
//! function. The doc comment lines are read from the source lines above the function, so the lexer's token output is
//! unchanged for every other pass (the STOP RULE choice of the lane goal).
//!
//! Lane 433 (DECISIONS 117.433): the `examples` blocks of the file `<stem>_test.cm` next to a documented `<stem>.cm` are
//! shown under their functions (B-929); a package file whose entry does not import its siblings is documented from the
//! siblings when the front end's only complaint is E1506 for names they define (B-930); the compile's H1607 hint is not
//! printed on stderr, because the doc prints it itself (B-941).

use crate::lexer::{self, Tok, Token};
use crate::lint_size::{self, Rule};
use crate::pkg::{self, World};
use std::collections::BTreeSet;
use std::path::Path;
use std::process::ExitCode;

const USAGE: &str = "usage: caiman-proto doc <file.cm>";

/// A top-level function of one file.
#[derive(Debug, PartialEq)]
struct FnItem {
    name: String,
    line: usize,
    sig: String,
    doc: Vec<String>,
}

/// An `examples <name> { ... }` block of one file: its rows as written, trimmed.
#[derive(Debug, PartialEq)]
struct ExItem {
    name: String,
    line: usize,
    rows: Vec<String>,
}

pub fn main(args: &[String]) -> ExitCode {
    run_with_err(args, &mut std::io::stderr())
}

fn run_with_err(args: &[String], err: &mut dyn std::io::Write) -> ExitCode {
    let [path] = args else {
        eprintln!("{}", USAGE);
        return ExitCode::from(2);
    };
    // B-941: the doc prints the H1607 hint itself, under the block, so the compile's stderr copy is dropped
    crate::loader::drop_h1607_warnings(true);
    let loaded = crate::loader::load_program(path);
    crate::loader::drop_h1607_warnings(false);
    let loaded = match loaded {
        Ok(l) => l,
        Err(crate::loader::LoadError::Fatal(msg)) => {
            if let Some(code) = from_siblings(path, &msg, err) {
                return code;
            }
            crate::diag::emit_fatal(&msg, path);
            return ExitCode::from(1);
        }
        Err(crate::loader::LoadError::Diags(diags)) => {
            crate::diag::emit(&diags, path);
            return ExitCode::from(1);
        }
    };
    let (world, limits) = (loaded.world, loaded.limits);
    if let Err(diags) = crate::front_end_loaded(loaded.prog, &loaded.typed) {
        crate::diag::emit(&diags, path);
        return ExitCode::from(1);
    }
    print_render(&world, &limits, &[])
}

fn print_render(world: &World, limits: &crate::pkg::Limits, extra: &[DocFile]) -> ExitCode {
    match render(world, &|p| pkg::size_limits_of(world, limits, p), extra) {
        Ok(text) => {
            print!("{}", text);
            ExitCode::SUCCESS
        }
        Err(e) => {
            // authored text: never starts with error[ (B-1072): doc render message
            eprintln!("error: {}", e);
            ExitCode::from(1)
        }
    }
}

/// A file to document: its shown name, its path on disk and its text with the loader directives blanked.
#[derive(Debug, Clone)]
struct DocFile {
    shown: String,
    path: String,
    text: String,
}

/// The text as the loader hands it to the lexer: each `import` line becomes an empty line. A malformed directive is an
/// error.
fn without_directives(text: &str) -> Result<String, String> {
    let mut out = String::new();
    for (n, line) in text.lines().enumerate() {
        match crate::loader::directive(line).map_err(|e| format!("line {}: {}", n + 1, e))? {
            Some(_) => out.push('\n'),
            None => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    Ok(out)
}

/// The packages and names of the lines of an E1506 message (`error[E1506]: package `P` exposes `N`, which ...`), or None
/// when some line is not an E1506 line.
fn e1506_names(msg: &str) -> Option<Vec<(String, String)>> {
    msg.lines()
        .map(|l| {
            let rest = l.strip_prefix("error[E1506]: package `")?;
            let (pkg, rest) = rest.split_once("` exposes `")?;
            let (name, _) = rest.split_once("`, which")?;
            Some((pkg.to_string(), name.to_string()))
        })
        .collect()
}

/// The plain top-level names of a parsed file, as the package rule E1506 counts them (a copy of `resolve::plain_items`,
/// which is private to the resolver).
fn defined_names(p: &crate::parser::Program) -> BTreeSet<String> {
    let plain = |n: &str| !n.contains(|c: char| matches!(c, '[' | ':' | '#' | '$'));
    let mut out: BTreeSet<String> = p.fns.iter().filter(|f| plain(&f.name)).map(|f| f.name.clone()).collect();
    out.extend(p.structs.iter().map(|s| s.name.clone()));
    out.extend(p.enums.iter().map(|e| e.name.clone()));
    out.extend(p.statics.iter().map(|s| s.name.clone()));
    out.extend(p.traits.iter().map(|t| t.name.clone()));
    out.extend(p.registries.iter().map(|r| r.name.clone()));
    out
}

fn check_world_front_end(world: &World, limits: &crate::pkg::Limits) -> Result<(), Vec<String>> {
    let mut res = crate::loader::resolve_world(world);
    let map = crate::loader::line_map(world);
    crate::loader::set_display(map);
    crate::loader::set_names(res.display.clone());
    if let Some((_, e)) = res.parse_errors.first() {
        return Err(vec![e.clone()]);
    }
    if !res.errors.is_empty() {
        return Err(std::mem::take(&mut res.errors));
    }
    let a = pkg::analyze_resolved(world, &res, limits);
    let mut prog = crate::parser::Program {
        fns: vec![],
        impls: vec![],
        converts: vec![],
        traits: vec![],
        trait_impls: vec![],
        structs: vec![],
        enums: vec![],
        statics: vec![],
        tests: vec![],
        examples: vec![],
        benches: vec![],
        registries: vec![],
        imported_from: world.files.get(1).map_or(0, |f| f.base + 1),
    };
    for i in crate::loader::join_order(world) {
        let Some(p) = res.progs[i].take() else {
            return Err(vec![format!("{}: internal error: the file did not parse", world.files[i].shown)]);
        };
        prog.fns.extend(p.fns);
        prog.impls.extend(p.impls);
        prog.converts.extend(p.converts);
        prog.traits.extend(p.traits);
        prog.trait_impls.extend(p.trait_impls);
        prog.structs.extend(p.structs);
        prog.enums.extend(p.enums);
        prog.statics.extend(p.statics);
        prog.tests.extend(p.tests);
        prog.examples.extend(p.examples);
        prog.benches.extend(p.benches);
        prog.registries.extend(p.registries);
    }
    crate::front_end_loaded(prog, &a.typed).map(|_| ())
}

/// B-930 (D2): the front end stopped with E1506 only, for names the other files of the entry's directory may define.
/// Reads those files without the front end; when every missing name is defined by one of them, documents the package from
/// the entry and them and returns the exit code. None keeps the caller's behaviour (the E1506 lines, exit 1).
fn from_siblings(path: &str, msg: &str, err: &mut dyn std::io::Write) -> Option<ExitCode> {
    let missing = e1506_names(msg)?;
    let (world, limits) = crate::loader::load_world(path).ok()?;
    let entry = world.files.first()?;
    if missing.iter().any(|(p, _)| *p != entry.pkg) {
        return None;
    }
    let dir = Path::new(&entry.path).parent()?;
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.ends_with(".cm") && !n.ends_with("_test.cm"))
        .filter(|n| !world.files.iter().any(|f| Path::new(&f.path) == dir.join(n)))
        .collect();
    names.sort();
    let (mut siblings, mut ignored, mut defined) = (Vec::new(), Vec::new(), BTreeSet::new());
    for n in names {
        let file = dir.join(&n);
        let parsed = std::fs::read_to_string(&file)
            .map_err(|e| e.to_string())
            .and_then(|t| without_directives(&t))
            .and_then(|t| crate::parser::parse_from(&t, 1, 0).map(|(p, _)| (t, p)));
        match parsed {
            Ok((text, prog)) => {
                defined.extend(defined_names(&prog));
                let shown = match entry.shown.rfind('/') {
                    Some(i) => format!("{}{}", &entry.shown[..=i], n),
                    None => n.clone(),
                };
                siblings.push(DocFile { shown, path: file.display().to_string(), text });
            }
            Err(_) => ignored.push(n),
        }
    }
    if !missing.iter().all(|(_, n)| defined.contains(n)) {
        for n in &ignored {
            let _ = writeln!(err, "note: ignored {}: it does not parse", n);
        }
        return None;
    }
    if let Err(diags) = check_world_front_end(&world, &limits) {
        crate::diag::emit(&diags, path);
        return Some(ExitCode::from(1));
    }
    for sib in &siblings {
        match crate::loader::load_world(&sib.path) {
            Ok((sw, sl)) => {
                if let Err(diags) = check_world_front_end(&sw, &sl) {
                    crate::diag::emit(&diags, &sib.path);
                    return Some(ExitCode::from(1));
                }
            }
            Err(e) => {
                crate::diag::emit_fatal(&e, &sib.path);
                return Some(ExitCode::from(1));
            }
        }
    }
    let list: Vec<&str> = siblings.iter().map(|s| s.shown.rsplit('/').next().unwrap_or("")).collect();
    let _ = writeln!(err, "note: the files next to {} were read without the front end: {}", path, list.join(", "));
    for n in &ignored {
        let _ = writeln!(err, "note: ignored {}: it does not parse", n);
    }
    Some(print_render(&world, &limits, &siblings))
}

/// The documentation of the package of the entry file (`files[0]`): one block per exposed function. `extra` holds the
/// sibling files that were read without the front end (B-930), documented after the files of the world.
fn render(
    world: &World,
    limits_of: &dyn Fn(&str) -> lint_size::SizeLimits,
    extra: &[DocFile],
) -> Result<String, String> {
    let Some(entry) = world.files.first() else {
        return Ok(String::new());
    };
    let exposes = world
        .manifests
        .iter()
        .find(|m| m.name == entry.pkg)
        .map(|m| m.exposes.clone());
    let mut out = format!("package {}\n", entry.pkg);
    let mut docs: Vec<DocFile> = world
        .files
        .iter()
        .filter(|f| f.pkg == entry.pkg && !f.path.ends_with("_test.cm"))
        .map(|f| DocFile { shown: f.shown.clone(), path: f.path.clone(), text: f.text.clone() })
        .collect();
    docs.extend(extra.iter().cloned());
    let mut seen_fns: BTreeSet<String> = BTreeSet::new();
    for f in &docs {
        let tokens = lexer::lex(&f.text).map_err(|e| format!("{}: {}", f.shown, e))?;
        let (fns, exs) = scan(&f.text, &tokens);
        let tests = test_examples(f);
        let hints = lint_size::measure(&f.shown, &entry.pkg, &f.text)
            .map(|m| lint_size::violations(&[m], limits_of))
            .unwrap_or_default();
        for item in fns.iter().filter(|i| is_exposed(&exposes, &i.name) && seen_fns.insert(i.name.clone())) {
            out.push('\n');
            out.push_str(&item_text(item, &exs, &tests, &hints));
        }
    }
    Ok(out)
}

/// B-929 (D1): the `examples` blocks of `<stem>_test.cm` next to the documented `<stem>.cm`. A missing file gives none;
/// one that cannot be read or lexed gives a warning on stderr and none (it is not part of the program the front end checks).
fn test_examples(f: &DocFile) -> Vec<ExItem> {
    let Some(stem) = f.path.strip_suffix(".cm") else {
        return Vec::new();
    };
    let test = format!("{}_test.cm", stem);
    if !Path::new(&test).exists() {
        return Vec::new();
    }
    let shown = format!("{}_test.cm", f.shown.strip_suffix(".cm").unwrap_or(&f.shown));
    let read = std::fs::read_to_string(&test)
        .map_err(|e| e.to_string())
        .and_then(|t| without_directives(&t))
        .and_then(|t| lexer::lex(&t).map(|tokens| scan(&t, &tokens).1).map_err(|e| e.to_string()));
    read.unwrap_or_else(|why| {
        eprintln!("warning: cannot read examples from {}: {}", shown, why);
        Vec::new()
    })
}

fn is_exposed(exposes: &Option<Vec<String>>, name: &str) -> bool {
    exposes
        .as_ref()
        .is_none_or(|l| l.iter().any(|e| e == "*" || e == name))
}

/// One function: signature, doc lines, then each examples block of the function with the H1607 hint when it is long,
/// then the blocks of its test file (no hint: the hint sends the user there, and the test file has its own length rule).
fn item_text(item: &FnItem, exs: &[ExItem], tests: &[ExItem], hints: &[lint_size::Violation]) -> String {
    let mut s = format!("{}\n", item.sig);
    for d in &item.doc {
        s.push_str(&format!("    {}\n", d));
    }
    for ex in exs.iter().filter(|e| e.name == item.name) {
        s.push_str("    examples:\n");
        for r in &ex.rows {
            s.push_str(&format!("        {}\n", r));
        }
        let hint = hints.iter().find(|v| {
            v.rule == Rule::ExamplesLong
                && v.item == ex.name
                && v.line == ex.line
                && v.reason.is_none()
        });
        if let Some(v) = hint {
            s.push_str(&format!("    {}\n", v.message()));
        }
    }
    for ex in tests.iter().filter(|e| e.name == item.name) {
        s.push_str("    examples:\n");
        for r in &ex.rows {
            s.push_str(&format!("        {}\n", r));
        }
    }
    s
}

/// The top-level functions and `examples` blocks of a lexed file, in source order.
fn scan(text: &str, t: &[Token]) -> (Vec<FnItem>, Vec<ExItem>) {
    let chars: Vec<char> = text.chars().collect();
    let lines: Vec<&str> = text.lines().collect();
    let (mut fns, mut exs) = (Vec::new(), Vec::new());
    let mut depth = 0usize;
    let mut i = 0;
    while i + 1 < t.len() {
        match &t[i].tok {
            Tok::LBrace => depth += 1,
            Tok::RBrace => depth = depth.saturating_sub(1),
            _ => {}
        }
        if depth == 0 && is_word(&t[i], "examples") {
            if let Some((ex, end)) = examples_at(&chars, t, i) {
                exs.push(ex);
                i = end + 1;
                continue;
            }
        }
        if depth == 0 && is_word(&t[i], "fn") {
            if let Some(item) = fn_at(&chars, &lines, t, i) {
                fns.push(item);
            }
        }
        i += 1;
    }
    (fns, exs)
}

fn is_word(t: &Token, w: &str) -> bool {
    matches!(&t.tok, Tok::Ident(n) if n == w)
}

/// Index of the token that closes the brace opened at `open`.
fn close_of(t: &[Token], open: usize) -> usize {
    let mut depth = 0usize;
    for (j, tk) in t.iter().enumerate().skip(open) {
        match tk.tok {
            Tok::LBrace => depth += 1,
            Tok::RBrace => {
                depth -= 1;
                if depth == 0 {
                    return j;
                }
            }
            _ => {}
        }
    }
    t.len() - 1
}

/// `examples <name> { rows }` whose `examples` token is at `i`; the block's last token is the second result.
fn examples_at(chars: &[char], t: &[Token], i: usize) -> Option<(ExItem, usize)> {
    let (Tok::Ident(name) | Tok::Str(name)) = &t[i + 1].tok else {
        return None;
    };
    if t.get(i + 2)?.tok != Tok::LBrace {
        return None;
    }
    let end = close_of(t, i + 2);
    let body: String = chars[t[i + 2].end..t[end].start].iter().collect();
    let rows = body
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("//"))
        .map(str::to_string)
        .collect();
    Some((
        ExItem {
            name: name.clone(),
            line: t[i].line,
            rows,
        },
        end,
    ))
}

/// The function whose `fn` token is at `i`: signature text up to its body, and the `///` lines above it.
fn fn_at(chars: &[char], lines: &[&str], t: &[Token], i: usize) -> Option<FnItem> {
    let Tok::Ident(name) = &t.get(i + 1)?.tok else {
        return None;
    };
    let first = if i > 0 && is_word(&t[i - 1], "pub") {
        i - 1
    } else {
        i
    };
    let body = body_start(t, i + 2)?;
    let sig: String = chars[t[first].start..t[body].start].iter().collect();
    Some(FnItem {
        name: name.clone(),
        line: t[first].line,
        sig: sig
            .lines()
            .map(|l| l.split("//").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
        doc: doc_above(lines, t[first].line),
    })
}

/// The token that starts the body: the first `{` or `=` outside parentheses and brackets, or the `;` of a bodyless function.
fn body_start(t: &[Token], from: usize) -> Option<usize> {
    let mut nest = 0usize;
    for (j, tk) in t.iter().enumerate().skip(from) {
        match tk.tok {
            Tok::LParen | Tok::LBracket => nest += 1,
            Tok::RParen | Tok::RBracket => nest = nest.saturating_sub(1),
            Tok::LBrace | Tok::Eq | Tok::Semi if nest == 0 => return Some(j),
            _ => {}
        }
    }
    None
}

/// The contiguous `///` lines above the 1-based `line`, in source order. Attribute lines and plain `//` comment lines
/// (an `// allow:` directive) between the doc lines and the function are skipped.
fn doc_above(lines: &[&str], line: usize) -> Vec<String> {
    let mut doc = Vec::new();
    for l in lines[..line.saturating_sub(1).min(lines.len())]
        .iter()
        .rev()
    {
        let l = l.trim();
        if l.starts_with("///") {
            doc.push(l.to_string());
        } else if !(l.starts_with('@') || l.starts_with("//")) {
            break;
        }
    }
    doc.reverse();
    doc
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(src: &str) -> (Vec<FnItem>, Vec<ExItem>) {
        scan(src, &lexer::lex(src).unwrap())
    }

    #[test]
    fn signature_doc_and_examples_are_read_from_the_source() {
        let src = "/// First line.\n/// Second line.\npub fn area(w: Int,\n    h: Int): Int {\n    w * h\n}\n\nexamples area {\n    2, 3 => 6;\n    // note\n    0, 5 => 0;\n}\n";
        let (fns, exs) = items(src);
        assert_eq!(fns.len(), 1);
        assert_eq!(fns[0].sig, "pub fn area(w: Int, h: Int): Int");
        assert_eq!(fns[0].doc, ["/// First line.", "/// Second line."]);
        assert_eq!(fns[0].line, 3);
        assert_eq!(
            exs,
            [ExItem {
                name: "area".into(),
                line: 8,
                rows: vec!["2, 3 => 6;".into(), "0, 5 => 0;".into()]
            }]
        );
    }

    #[test]
    fn a_comment_inside_a_multi_line_signature_is_not_printed() {
        let (fns, _) = items("fn f(a: Int, // first\n    b: Int): Int = a + b;\n");
        assert_eq!(fns[0].sig, "fn f(a: Int, b: Int): Int");
    }

    #[test]
    fn expression_bodies_generics_and_methods() {
        let src = "fn id[T](x: T): T = x;\nimpl Show for P {\n    fn show(self): Str = \"p\";\n}\nfn g(x: Int): Int with IO {\n    x\n}\n";
        let (fns, _) = items(src);
        let sigs: Vec<&str> = fns.iter().map(|f| f.sig.as_str()).collect();
        assert_eq!(
            sigs,
            ["fn id[T](x: T): T", "fn g(x: Int): Int with IO"],
            "methods inside an impl are not top-level"
        );
    }

    #[test]
    fn doc_lines_stop_at_a_blank_line_and_skip_directives() {
        let lines: Vec<&str> =
            "/// not mine\n\n/// mine\n// allow: too_long reason=\"x\"\n@inline\nfn f() {}"
                .lines()
                .collect();
        assert_eq!(doc_above(&lines, 6), ["/// mine"]);
        assert!(doc_above(&lines, 1).is_empty());
    }

    #[test]
    fn b1633_entry_or_sibling_type_error_with_e1506_exits_nonzero_and_duplicates_are_deduped() {
        let base = std::env::temp_dir().join(format!("caiman_b1633_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        // 1. Entry with a type error + sibling defining exposed name must exit non-zero (never 0).
        let dir1 = base.join("entry_type_err");
        std::fs::create_dir_all(&dir1).unwrap();
        std::fs::write(dir1.join("caiman.toml"), "package = \"shape\"\nexposes = [\"area\", \"perimeter\"]\n").unwrap();
        std::fs::write(
            dir1.join("shape.cm"),
            "pub fn area(w: Int, h: Int): Int {\n    let bad: Int = true;\n    w * h\n}\n",
        )
        .unwrap();
        std::fs::write(dir1.join("edge.cm"), "pub fn perimeter(w: Int, h: Int): Int = 2 * (w + h);\n").unwrap();
        let code = main(&[dir1.join("shape.cm").to_string_lossy().into_owned()]);
        assert_ne!(code, ExitCode::SUCCESS, "entry type error + E1506 must not exit 0");

        // 2. Sibling with a type error + E1506 must also exit non-zero.
        let dir2 = base.join("sib_type_err");
        std::fs::create_dir_all(&dir2).unwrap();
        std::fs::write(dir2.join("caiman.toml"), "package = \"shape\"\nexposes = [\"area\", \"perimeter\"]\n").unwrap();
        std::fs::write(dir2.join("shape.cm"), "pub fn area(w: Int, h: Int): Int = w * h;\n").unwrap();
        std::fs::write(
            dir2.join("edge.cm"),
            "pub fn perimeter(w: Int, h: Int): Int {\n    let bad: Int = true;\n    2 * (w + h)\n}\n",
        )
        .unwrap();
        let code2 = main(&[dir2.join("shape.cm").to_string_lossy().into_owned()]);
        assert_ne!(code2, ExitCode::SUCCESS, "sibling type error + E1506 must not exit 0");

        // 3. Two siblings defining the same name + sibling redefining entry's exposed name are deduplicated.
        let dir3 = base.join("dedup");
        std::fs::create_dir_all(&dir3).unwrap();
        std::fs::write(dir3.join("caiman.toml"), "package = \"shape\"\nexposes = [\"area\", \"perimeter\"]\n").unwrap();
        std::fs::write(dir3.join("shape.cm"), "pub fn area(w: Int, h: Int): Int = w * h;\n").unwrap();
        std::fs::write(dir3.join("a_sib.cm"), "pub fn area(w: Int, h: Int): Int = 0;\npub fn perimeter(w: Int, h: Int): Int = 2 * (w + h);\n").unwrap();
        std::fs::write(dir3.join("b_sib.cm"), "pub fn perimeter(w: Int, h: Int): Int = 0;\n").unwrap();
        let (world, limits) = crate::loader::load_world(dir3.join("shape.cm").to_str().unwrap()).unwrap();
        let extra = vec![
            DocFile {
                shown: "a_sib.cm".into(),
                path: dir3.join("a_sib.cm").to_string_lossy().into_owned(),
                text: std::fs::read_to_string(dir3.join("a_sib.cm")).unwrap(),
            },
            DocFile {
                shown: "b_sib.cm".into(),
                path: dir3.join("b_sib.cm").to_string_lossy().into_owned(),
                text: std::fs::read_to_string(dir3.join("b_sib.cm")).unwrap(),
            },
        ];
        let rendered = render(&world, &|p| pkg::size_limits_of(&world, &limits, p), &extra).unwrap();
        assert_eq!(rendered.matches("fn area(").count(), 1, "duplicate area in:\n{rendered}");
        assert_eq!(rendered.matches("fn perimeter(").count(), 1, "duplicate perimeter in:\n{rendered}");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn b1634_unparsable_sibling_note_is_printed_before_e1506() {
        let base = std::env::temp_dir().join(format!("caiman_b1634_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        for (tag, bad_src) in [
            ("parse_err", "this is not valid caiman syntax"),
            ("lex_err", "pub fn perimeter(): Int = \"unterminated"),
        ] {
            let dir = base.join(tag);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("caiman.toml"), "package = \"shape\"\nexposes = [\"area\", \"perimeter\"]\n").unwrap();
            std::fs::write(dir.join("shape.cm"), "pub fn area(w: Int, h: Int): Int = w * h;\n").unwrap();
            std::fs::write(dir.join("edge.cm"), bad_src).unwrap();

            let mut buf = Vec::new();
            let code = run_with_err(&[dir.join("shape.cm").to_string_lossy().into_owned()], &mut buf);
            assert_eq!(code, ExitCode::from(1));
            let err_out = String::from_utf8_lossy(&buf);
            assert!(
                err_out.contains("note: ignored edge.cm: it does not parse"),
                "{tag}: missing ignored note in:\n{err_out}"
            );
        }

        let _ = std::fs::remove_dir_all(&base);
    }
}
