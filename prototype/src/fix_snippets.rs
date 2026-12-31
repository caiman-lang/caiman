//! `caiman-proto fix --modes` on Rust files (lane 119, task D). The Caiman programs of a `.rs` file are its string
//! literals that contain `fn ` once the placeholders of a `format!` template are filled in from the file's own `const`
//! items. Each one is planned in memory by `fix_modes::plan_text`; its edits are mapped back to the `.rs` file through
//! the char offset of every char of the literal. An edit that falls in text a placeholder copied from a const is left to
//! that const's own literal. Nothing is written unless `--write-to DIR` is given.

use crate::fix_modes::{apply, marker_offset, plan_text, with_marker, Flags, Out, Tally};
use crate::parser;
use std::collections::{BTreeMap, BTreeSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Component, Path, PathBuf};

/// The marker line as a snippet's text carries it (lane 119); the `.rs` file writes it as an escape or a newline.
const SNIPPET_MARKER: &str = "// modes: new\n";
/// The review kinds, in the order of `Tally::reviews` (lane 119).
const REVIEW_KINDS: [&str; 6] = ["counted-borrow", "type-change", "kept", "kept-file", "unresolved", "marker-sensitive"];

/// Where a char of a literal's text is in the `.rs` file: its char span there, or `None` when a `format!` placeholder
/// copied it in from a const (lane 119).
type Span = Option<(usize, usize)>;

/// A string literal of the `.rs` file (lane 119, task D).
struct Lit {
    /// The char index of its first char: the opening quote, or the `r` of a raw string.
    start: usize,
    /// The char index of its first content char.
    content: usize,
    /// The char index after its last char.
    end: usize,
    raw: bool,
    /// Its unescaped text, one entry per char.
    text: Vec<(char, Span)>,
    /// For the template of a `format!(`: the arguments after it, as written and trimmed.
    args: Option<Vec<String>>,
}

/// The literals of a `.rs` file in order, and its `const NAME: &str = "...";` items by name (lane 119).
struct Scan {
    lits: Vec<Lit>,
    consts: BTreeMap<String, usize>,
}

/// The char index of the first non-whitespace char at or after `k` (lane 119).
fn skip_ws(chars: &[char], mut k: usize) -> usize {
    while k < chars.len() && chars[k].is_whitespace() {
        k += 1;
    }
    k
}

/// The char index after the identifier chars that run from `k` (lane 119).
fn word_end(chars: &[char], mut k: usize) -> usize {
    while k < chars.len() && (chars[k] == '_' || chars[k].is_alphanumeric()) {
        k += 1;
    }
    k
}

/// The identifier that starts at `k`, and the char index after it (lane 119).
fn ident_at(chars: &[char], k: usize) -> Option<(String, usize)> {
    let c = *chars.get(k)?;
    if c != '_' && !c.is_alphabetic() {
        return None;
    }
    let end = word_end(chars, k);
    Some((chars[k..end].iter().collect(), end))
}

/// Reads the normal string whose opening quote is at `q`: its unescaped text and the char index after its closing quote
/// (lane 119). The escapes are Rust's; a backslash before a newline skips the newline and the whitespace after it.
fn read_normal(chars: &[char], q: usize) -> Option<(Vec<(char, Span)>, usize)> {
    let mut out = Vec::new();
    let mut j = q + 1;
    while j < chars.len() {
        let c = chars[j];
        if c == '"' {
            return Some((out, j + 1));
        }
        if c != '\\' {
            out.push((c, Some((j, j + 1))));
            j += 1;
            continue;
        }
        let next = *chars.get(j + 1)?;
        match next {
            '\n' | '\r' => {
                j = skip_ws(chars, j + 1);
            }
            'x' => {
                let hex: String = chars.get(j + 2..j + 4)?.iter().collect();
                out.push((char::from(u8::from_str_radix(&hex, 16).ok()?), Some((j, j + 4))));
                j += 4;
            }
            'u' => {
                if chars.get(j + 2) != Some(&'{') {
                    return None;
                }
                let close = (j + 3..chars.len()).find(|&k| chars[k] == '}')?;
                let hex: String = chars[j + 3..close].iter().filter(|c| **c != '_').collect();
                out.push((char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?, Some((j, close + 1))));
                j = close + 1;
            }
            _ => {
                let ch = match next {
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    '0' => '\0',
                    other => other,
                };
                out.push((ch, Some((j, j + 2))));
                j += 2;
            }
        }
    }
    None
}

/// Reads the raw string whose hashes (or opening quote) start at `p`, just after its `r` (lane 119): the char index of its
/// content, its text as it is, and the char index after its closing quote and hashes.
fn read_raw(chars: &[char], p: usize) -> Option<(usize, Vec<(char, Span)>, usize)> {
    let hashes = chars[p.min(chars.len())..].iter().take_while(|&&c| c == '#').count();
    let q = p + hashes;
    if chars.get(q) != Some(&'"') {
        return None;
    }
    let content = q + 1;
    let closes = |j: usize| chars.get(j) == Some(&'"') && (j + 1..j + 1 + hashes).all(|k| chars.get(k) == Some(&'#'));
    let end = (content..chars.len()).find(|&j| closes(j))?;
    let text = (content..end).map(|k| (chars[k], Some((k, k + 1)))).collect();
    Some((content, text, end + 1 + hashes))
}

/// The string literal that starts at `k` (a `"`, or an `r` before its hashes and quote), or `None` (lane 119).
fn read_literal_at(chars: &[char], k: usize) -> Option<Lit> {
    match *chars.get(k)? {
        '"' => {
            let (text, end) = read_normal(chars, k)?;
            Some(Lit { start: k, content: k + 1, end, raw: false, text, args: None })
        }
        'r' => {
            let (content, text, end) = read_raw(chars, k + 1)?;
            Some(Lit { start: k, content, end, raw: true, text, args: None })
        }
        _ => None,
    }
}

/// Skips what starts with the quote at `i` (lane 119): a char literal (`'x'`, `'\''`, `'\u{..}'`), or else a lifetime or a
/// label, of which only the quote is skipped. Returns the char index after what was skipped.
fn skip_quote(chars: &[char], i: usize) -> usize {
    if chars.get(i + 1) == Some(&'\\') {
        return (i + 3..chars.len()).find(|&k| chars[k] == '\'').map_or(i + 1, |k| k + 1);
    }
    if chars.get(i + 2) == Some(&'\'') && chars.get(i + 1) != Some(&'\'') {
        return i + 3;
    }
    i + 1
}

/// The char index after the block comment that starts at `i`; block comments nest (lane 119).
fn skip_block_comment(chars: &[char], mut i: usize) -> usize {
    let mut depth = 0usize;
    while i < chars.len() {
        if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
            depth += 1;
            i += 2;
        } else if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
            depth = depth.saturating_sub(1);
            i += 2;
            if depth == 0 {
                return i;
            }
        } else {
            i += 1;
        }
    }
    i
}

/// `const NAME: &str = "...";` from the char index after `const` (lane 119): the name, the literal and the char index
/// after the `;`. `None` for any other item.
fn read_const(chars: &[char], at: usize) -> Option<(String, Lit, usize)> {
    let k = skip_ws(chars, at);
    let (name, k) = ident_at(chars, k)?;
    let k = skip_ws(chars, k);
    if chars.get(k) != Some(&':') {
        return None;
    }
    let k = skip_ws(chars, k + 1);
    if chars.get(k) != Some(&'&') {
        return None;
    }
    let k = skip_ws(chars, k + 1);
    let (ty, k) = ident_at(chars, k)?;
    if ty != "str" {
        return None;
    }
    let k = skip_ws(chars, k);
    if chars.get(k) != Some(&'=') {
        return None;
    }
    let k = skip_ws(chars, k + 1);
    let lit = read_literal_at(chars, k)?;
    let k = skip_ws(chars, lit.end);
    if chars.get(k) != Some(&';') {
        return None;
    }
    Some((name, lit, k + 1))
}

/// The char index of the first char of the template of a `format!(` whose name ends before `at` (lane 119), or `None`.
fn format_template_at(chars: &[char], at: usize) -> Option<usize> {
    if chars.get(at) != Some(&'!') {
        return None;
    }
    let k = skip_ws(chars, at + 1);
    if chars.get(k) != Some(&'(') {
        return None;
    }
    Some(skip_ws(chars, k + 1))
}

/// The arguments of a `format!(` call, from the char index after its template (lane 119): each one as written, trimmed.
fn read_args(chars: &[char], from: usize) -> Vec<String> {
    let mut args = Vec::new();
    let mut k = from;
    loop {
        k = skip_ws(chars, k);
        if chars.get(k) != Some(&',') {
            break;
        }
        k = skip_ws(chars, k + 1);
        if k >= chars.len() || chars[k] == ')' {
            break;
        }
        let start = k;
        let mut depth = 0usize;
        while k < chars.len() {
            match chars[k] {
                '"' => {
                    k = read_normal(chars, k).map_or(k + 1, |(_, end)| end);
                    continue;
                }
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' if depth == 0 => break,
                ')' | ']' | '}' => depth -= 1,
                ',' if depth == 0 => break,
                _ => {}
            }
            k += 1;
        }
        args.push(chars[start..k].iter().collect::<String>().trim().to_string());
    }
    args
}

/// The text an argument of a `format!` stands for (lane 119): the unescaped text of a const of the file when the argument
/// is a bare identifier naming one, else nothing. Its chars have no place in the `.rs` file.
fn value_of(arg: &str, scan: &Scan) -> Vec<(char, Span)> {
    match scan.consts.get(arg) {
        Some(&k) => scan.lits[k].text.iter().map(|p| (p.0, None)).collect(),
        None => Vec::new(),
    }
}

/// The text of a `format!` template with its placeholders filled (lane 119, task D): `{{` and `}}` are one brace; a
/// placeholder takes the text of its argument (`{}` the next one, `{N}` argument N, `{name}` the const of that name), and
/// nothing when that is not a const of the file.
fn fill_template(text: &[(char, Span)], args: &[String], scan: &Scan) -> Vec<(char, Span)> {
    let mut out = Vec::new();
    let mut k = 0;
    let mut positional = 0;
    while k < text.len() {
        let c = text[k].0;
        let doubled = text.get(k + 1).map(|p| p.0) == Some(c);
        if (c == '{' || c == '}') && doubled {
            out.push(text[k]);
            k += 2;
        } else if c == '{' {
            match (k + 1..text.len()).find(|&m| text[m].0 == '}') {
                Some(close) => {
                    let body: String = text[k + 1..close].iter().map(|p| p.0).collect();
                    let name = body.split(':').next().unwrap_or("").trim();
                    let value = if name.is_empty() {
                        positional += 1;
                        args.get(positional - 1).map_or_else(Vec::new, |a| value_of(a, scan))
                    } else if name.chars().all(|ch| ch.is_ascii_digit()) {
                        name.parse::<usize>().ok().and_then(|n| args.get(n)).map_or_else(Vec::new, |a| value_of(a, scan))
                    } else {
                        value_of(name, scan)
                    };
                    out.extend(value);
                    k = close + 1;
                }
                None => {
                    out.push(text[k]);
                    k += 1;
                }
            }
        } else {
            out.push(text[k]);
            k += 1;
        }
    }
    out
}

/// The literals and the consts of a `.rs` file (lane 119, task D). Comments, char literals, lifetimes and byte strings
/// are skipped; normal and raw strings are read, and so are the templates of `format!(` and the `const` items.
fn scan(chars: &[char]) -> Scan {
    let mut lits: Vec<Lit> = Vec::new();
    let mut consts: BTreeMap<String, usize> = BTreeMap::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '/' && chars.get(i + 1) == Some(&'/') {
            i = (i..chars.len()).find(|&k| chars[k] == '\n').unwrap_or(chars.len());
        } else if c == '/' && chars.get(i + 1) == Some(&'*') {
            i = skip_block_comment(chars, i);
        } else if c == '"' {
            match read_literal_at(chars, i) {
                Some(lit) => {
                    i = lit.end;
                    lits.push(lit);
                }
                None => i += 1,
            }
        } else if c == '\'' {
            i = skip_quote(chars, i);
        } else if c == '_' || c.is_alphabetic() {
            let start = i;
            let end = word_end(chars, i);
            let word: String = chars[start..end].iter().collect();
            i = end;
            match word.as_str() {
                "r" if matches!(chars.get(end), Some('#') | Some('"')) => {
                    if let Some(lit) = read_literal_at(chars, start) {
                        i = lit.end;
                        lits.push(lit);
                    }
                }
                "br" if matches!(chars.get(end), Some('#') | Some('"')) => {
                    // A raw byte string: read past it and keep nothing.
                    if let Some((_, _, after)) = read_raw(chars, end) {
                        i = after;
                    }
                }
                "b" if chars.get(end) == Some(&'"') => {
                    // A byte string: read past it and keep nothing.
                    if let Some((_, after)) = read_normal(chars, end) {
                        i = after;
                    }
                }
                "const" => {
                    if let Some((name, lit, after)) = read_const(chars, end) {
                        consts.insert(name, lits.len());
                        lits.push(lit);
                        i = after;
                    }
                }
                "format" => {
                    if let Some(k) = format_template_at(chars, end) {
                        if let Some(mut lit) = read_literal_at(chars, k) {
                            lit.args = Some(read_args(chars, lit.end));
                            i = lit.end;
                            lits.push(lit);
                        }
                    }
                }
                _ => {}
            }
        } else {
            i += 1;
        }
    }
    Scan { lits, consts }
}

/// The text of a literal as the planner reads it (lane 119): a template with its placeholders filled, else its text.
fn snippet_of(lit: &Lit, scan: &Scan) -> Vec<(char, Span)> {
    match &lit.args {
        Some(args) => fill_template(&lit.text, args, scan),
        None => lit.text.clone(),
    }
}

/// The char indices where the lines of a `.rs` file start, to map a char index to its line (lane 119).
struct LineIndex(Vec<usize>);

impl LineIndex {
    fn new(chars: &[char]) -> LineIndex {
        let mut starts = vec![0];
        starts.extend(chars.iter().enumerate().filter(|(_, c)| **c == '\n').map(|(i, _)| i + 1));
        LineIndex(starts)
    }

    /// The 1-based line of the char at `at`.
    fn line_of(&self, at: usize) -> usize {
        self.0.partition_point(|&s| s <= at)
    }
}

/// One parameter or return of a snippet (lane 119, task D), as the planner names it: its line, its char span in the
/// snippet, its text, and its span in the `.rs` file (`None` when it is copied from a const).
struct Item {
    line: usize,
    span: (usize, usize),
    ret: bool,
    name: String,
    fn_name: String,
    text: String,
    rs: Option<(usize, usize)>,
}

/// The parameters and returns of a snippet in the order the planner decides them (lane 119, task D).
fn items_of(text: &str, snip: &[(char, Span)]) -> Option<Vec<Item>> {
    let (_, sites) = parser::parse_sites(text).ok()?;
    let chars: Vec<char> = text.chars().collect();
    let rs_of = |s: usize, e: usize| -> Option<(usize, usize)> {
        let spans = snip.get(s..e)?.iter().map(|p| p.1).collect::<Option<Vec<(usize, usize)>>>()?;
        Some((spans.first()?.0, spans.last()?.1))
    };
    let mut items = Vec::new();
    for sig in &sites {
        for p in &sig.params {
            items.push(Item {
                line: p.line,
                span: (p.start, p.end),
                ret: false,
                name: p.name.clone(),
                fn_name: sig.name.clone(),
                text: chars[p.start..p.end].iter().collect(),
                rs: rs_of(p.start, p.end),
            });
        }
        if let Some(r) = &sig.ret {
            items.push(Item {
                line: r.line,
                span: (r.start, r.end),
                ret: true,
                name: String::new(),
                fn_name: sig.name.clone(),
                text: chars[r.start..r.end].iter().collect(),
                rs: rs_of(r.start, r.end),
            });
        }
    }
    Some(items)
}

/// The before and after texts of an `edit` line (lane 119): ``label `before` -> `after` ``. A return's `: ` is dropped.
fn edit_parts(text: &str) -> Option<(String, String)> {
    let (label, rest) = text.split_once(" `")?;
    let inner = rest.strip_suffix('`')?;
    let (before, after) = inner.split_once("` -> `")?;
    let (before, after) = if label == "pass2 ret" {
        (before.strip_prefix(": ")?, after.strip_prefix(": ")?)
    } else {
        (before, after)
    };
    Some((before.to_string(), after.to_string()))
}

/// The parameter and its function, from the body of a review line: ``name` of `fn` `` (lane 119).
fn who_of(body: &str) -> Option<(String, String)> {
    let rest = body.strip_prefix('`')?;
    let (name, rest) = rest.split_once('`')?;
    let (fn_name, _) = rest.strip_prefix(" of `")?.split_once('`')?;
    Some((name.to_string(), fn_name.to_string()))
}

/// The function of a review line about a return: ``unique return of `T` of `fn` kept`` (lane 119).
fn ret_of(body: &str) -> Option<String> {
    let rest = body.strip_prefix("unique return of `")?;
    let (_, rest) = rest.split_once("` of `")?;
    let (fn_name, _) = rest.split_once('`')?;
    Some(fn_name.to_string())
}

/// The parameter and its function, from a drop-candidate line (lane 119, pass 4).
fn pass4_of(text: &str) -> Option<(String, String)> {
    let rest = text.strip_prefix("own ")?;
    let (name, rest) = rest.split_once(" of ")?;
    let (fn_name, _) = rest.split_once(" is never ")?;
    Some((name.to_string(), fn_name.to_string()))
}

/// The item each out of a plan is about (lane 119, task D): an `edit` by its before text and its line; a review or a
/// drop-candidate line by its parameter or return, its function and its line. Each kind is matched in order, so the
/// same text twice on one line still finds its own item. `None` for the lines that name no item.
fn locate(outs: &[Out], items: &[Item]) -> Vec<Option<usize>> {
    let mut loc = vec![None; outs.len()];
    let (mut from_edit, mut from_review, mut from_pass4) = (0usize, 0usize, 0usize);
    for (k, o) in outs.iter().enumerate() {
        match o.prefix {
            "edit" => {
                let Some((before, _)) = edit_parts(&o.text) else {
                    continue;
                };
                let hit = (from_edit..items.len()).find(|&j| items[j].line == o.line && items[j].text == before);
                if let Some(j) = hit {
                    loc[k] = Some(j);
                    from_edit = j + 1;
                }
            }
            "review" => {
                let body = o.text.split_once(' ').map_or("", |(_, b)| b);
                if let Some((name, fn_name)) = who_of(body) {
                    let hit = (from_review..items.len()).find(|&j| {
                        !items[j].ret && items[j].line == o.line && items[j].name == name && items[j].fn_name == fn_name
                    });
                    if let Some(j) = hit {
                        loc[k] = Some(j);
                        from_review = j;
                    }
                } else if let Some(fn_name) = ret_of(body) {
                    let hit = (from_review..items.len())
                        .find(|&j| items[j].ret && items[j].line == o.line && items[j].fn_name == fn_name);
                    if let Some(j) = hit {
                        loc[k] = Some(j);
                        from_review = j;
                    }
                }
            }
            "pass4" => {
                let Some((name, fn_name)) = pass4_of(&o.text) else {
                    continue;
                };
                let hit = (from_pass4..items.len()).find(|&j| {
                    !items[j].ret && items[j].line == o.line && items[j].name == name && items[j].fn_name == fn_name
                });
                if let Some(j) = hit {
                    loc[k] = Some(j);
                    from_pass4 = j + 1;
                }
            }
            _ => {}
        }
    }
    loc
}

/// The old spellings of a snippet, counted in its text (lane 119): `(borrow, var, unique)`, where `borrow` counts
/// `: borrow ` and `borrow self`, and `unique` counts `: unique ` and `unique self`.
fn old_spellings(text: &str) -> (usize, usize, usize) {
    let borrow = text.matches(": borrow ").count() + text.matches("borrow self").count();
    let var = text.matches(": var ").count();
    let unique = text.matches(": unique ").count() + text.matches("unique self").count();
    (borrow, var, unique)
}

/// The `borrow`, `unique` and `var` words of a snippet's text that are in no parameter and no return (lane 119): the
/// words in comments and string literals are not counted.
fn other_position(text: &str) -> usize {
    let chars: Vec<char> = text.chars().collect();
    let spans: Vec<(usize, usize)> = match parser::parse_sites(text) {
        Ok((_, sites)) => sites
            .iter()
            .flat_map(|s| s.params.iter().map(|p| (p.start, p.end)).chain(s.ret.as_ref().map(|r| (r.start, r.end))))
            .collect(),
        Err(_) => Vec::new(),
    };
    let mut count = 0;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '/' && chars.get(i + 1) == Some(&'/') {
            i = (i..chars.len()).find(|&k| chars[k] == '\n').unwrap_or(chars.len());
        } else if c == '/' && chars.get(i + 1) == Some(&'*') {
            i = skip_block_comment(&chars, i);
        } else if c == '"' {
            i = read_normal(&chars, i).map_or(i + 1, |(_, end)| end);
        } else if c == '_' || c.is_alphabetic() {
            let end = word_end(&chars, i);
            let word: String = chars[i..end].iter().collect();
            if matches!(word.as_str(), "borrow" | "unique" | "var") && !spans.iter().any(|&(s, e)| s <= i && i < e) {
                // An old spelling is a type's mode word: after `:`, `(`, `,`, `[` or `<`. A `var x = ..` binding is not one.
                let before = chars[..i].iter().rev().find(|c| !c.is_whitespace()).copied();
                if matches!(before, Some(':' | '(' | ',' | '[' | '<')) {
                    count += 1;
                }
            }
            i = end;
        } else {
            i += 1;
        }
    }
    count
}

/// The line in the `.rs` file of a snippet line that names no item (lane 119): the line of the first char of that snippet
/// line that a file char stands for, or the literal's own line `at` when none does.
fn approx_line(snip: &[(char, Span)], line: usize, at: usize, lines: &LineIndex) -> usize {
    let mut k = 0;
    let mut cur = 1;
    while cur < line && k < snip.len() {
        if snip[k].0 == '\n' {
            cur += 1;
        }
        k += 1;
    }
    (k..snip.len()).find_map(|m| snip[m].1.map(|(s, _)| lines.line_of(s))).unwrap_or(at)
}

/// The marker as the `.rs` file writes it (lane 119): `\n` inside a normal literal, a real newline inside a raw one.
fn marker_text(raw: bool) -> &'static str {
    if raw {
        SNIPPET_MARKER
    } else {
        "// modes: new\\n"
    }
}

/// Reads the rewritten file back and checks it (lane 119, task D): the same number of literals, and each checked snippet
/// reads back as the text the planner gave it. Returns the rewritten text.
fn verify_rewrite(src: &str, edits: &[(usize, usize, String)], checks: &[(usize, String)], before: &Scan) -> Result<String, String> {
    let text = apply(src, edits);
    let after = scan(&text.chars().collect::<Vec<char>>());
    if after.lits.len() != before.lits.len() {
        return Err(format!("the rewrite changes the number of literals ({} to {})", before.lits.len(), after.lits.len()));
    }
    for (li, planned) in checks {
        let got: String = snippet_of(&after.lits[*li], &after).iter().map(|p| p.0).collect();
        if got != *planned {
            return Err(format!("the rewrite does not read back as planned at literal {}", li));
        }
    }
    Ok(text)
}

/// The plan of one `.rs` file (lane 119, task D): its output lines (the `snippets` line last), its counts, and the
/// rewritten text when a snippet is rewritten and every check passes.
#[derive(Default)]
struct RsPlan {
    lines: Vec<String>,
    literals: usize,
    kept: usize,
    parsed: usize,
    unparsed: usize,
    unparsed_spellings: usize,
    spell_borrow: usize,
    spell_var: usize,
    spell_unique: usize,
    other: usize,
    tally: Tally,
    failed: bool,
    rewritten: Option<String>,
}

/// Plans the snippets of one `.rs` file (lane 119, task D). Every literal that contains `fn ` once its placeholders are
/// filled is planned by `plan_text`; its edits that fall in its own text are reported, and the file is rewritten when
/// every check passes. `path` is only printed.
fn plan_rs(path: &str, src: &str, flags: Flags) -> RsPlan {
    let chars: Vec<char> = src.chars().collect();
    let sc = scan(&chars);
    let lines = LineIndex::new(&chars);
    let mut rp = RsPlan { literals: sc.lits.len(), ..RsPlan::default() };
    // The edits of the rewritten file, in the chars of `src`, and the snippets that must read back as planned.
    let mut file_edits: Vec<(usize, usize, String)> = Vec::new();
    let mut checks: Vec<(usize, String)> = Vec::new();
    for (li, lit) in sc.lits.iter().enumerate() {
        let snip = snippet_of(lit, &sc);
        let text: String = snip.iter().map(|p| p.0).collect();
        if !text.contains("fn ") {
            continue;
        }
        rp.kept += 1;
        let at = lines.line_of(lit.start);
        let plan = match catch_unwind(AssertUnwindSafe(|| plan_text(&text, flags))) {
            Ok(plan) => plan,
            Err(_) => {
                rp.failed = true;
                rp.lines.push(format!("error {}:{}: the planner failed", path, at));
                continue;
            }
        };
        if let Some(e) = &plan.error {
            rp.unparsed += 1;
            let (b, v, u) = old_spellings(&text);
            if b + v + u > 0 {
                rp.unparsed_spellings += 1;
                rp.spell_borrow += b;
                rp.spell_var += v;
                rp.spell_unique += u;
                rp.lines.push(format!("skip {}:{}: {}", path, at, e.lines().next().unwrap_or("")));
            }
            continue;
        }
        if let Some(msg) = &plan.failure {
            rp.failed = true;
            rp.lines.push(format!("error {}:{}: {}", path, at, msg));
            continue;
        }
        let Some(items) = items_of(&text, &snip) else {
            rp.failed = true;
            rp.lines.push(format!("error {}:{}: the snippet does not parse on its second read", path, at));
            continue;
        };
        rp.parsed += 1;
        let loc = locate(&plan.outs, &items);
        // An out is kept unless it is about an item copied from a const (its edit is that const's own).
        let keep: Vec<bool> = loc.iter().map(|l| l.map_or(true, |j| items[j].rs.is_some())).collect();
        // The kept edits, in the snippet's chars (for the check and the other-position count) and in the file's.
        let mut reps: Vec<(usize, usize, String)> = Vec::new();
        let mut pending: Vec<(usize, usize, String)> = Vec::new();
        for (k, o) in plan.outs.iter().enumerate() {
            if !keep[k] || o.prefix != "edit" || o.text.starts_with("marker") {
                continue;
            }
            let (Some(j), Some((_, after))) = (loc[k], edit_parts(&o.text)) else {
                rp.failed = true;
                rp.lines.push(format!("error {}:{}: an edit is not located in its snippet", path, at));
                continue;
            };
            let Some(rs) = items[j].rs else {
                continue;
            };
            reps.push((items[j].span.0, items[j].span.1, after.clone()));
            pending.push((rs.0, rs.1, after));
        }
        // The planned text is the snippet with its kept edits, and the marker on top when the planner put one there.
        let added = plan.tally.markers > 0;
        if lit.args.is_none() && !reps.is_empty() {
            let mut expect = apply(&text, &reps);
            if added {
                expect = with_marker(&expect);
            }
            if expect != plan.text {
                rp.failed = true;
                rp.lines.push(format!("error {}:{}: internal: the kept edits do not give the planned text", path, at));
                continue;
            }
            checks.push((li, plan.text.clone()));
        }
        let wrote_marker = added && !reps.is_empty();
        if wrote_marker {
            // The marker goes where the planner put it (lane 300, A5): at the start of the snippet, or of line 2 under a `//` header.
            let off = marker_offset(&text);
            let Some(place) = (if off == 0 { Some(lit.content) } else { snip.get(off).and_then(|p| p.1).map(|sp| sp.0) }) else {
                rp.failed = true;
                rp.lines.push(format!("error {}:{}: internal: the marker has no place in the file", path, at));
                continue;
            };
            file_edits.push((place, place, marker_text(lit.raw).to_string()));
            rp.tally.markers += 1;
        }
        file_edits.extend(pending);
        // The items with a counted borrow: their edit is a copy (lane 119, the counted-borrow review).
        let counted: BTreeSet<usize> = (0..plan.outs.len())
            .filter(|&k| keep[k] && plan.outs[k].prefix == "review" && plan.outs[k].text.starts_with("counted-borrow"))
            .filter_map(|k| loc[k])
            .collect();
        let out_line = |k: usize| match loc[k] {
            Some(j) => items[j].rs.map_or(at, |rs| lines.line_of(rs.0)),
            None => approx_line(&snip, plan.outs[k].line, at, &lines),
        };
        for (k, o) in plan.outs.iter().enumerate() {
            if !keep[k] || o.prefix != "edit" || o.text.starts_with("marker") {
                continue;
            }
            let label = o.text.split(" `").next().unwrap_or("");
            match label {
                "pass1 borrow" if loc[k].is_some_and(|j| counted.contains(&j)) => rp.tally.borrow_counted += 1,
                "pass1 borrow" => rp.tally.borrow_unique += 1,
                "pass1 var" => rp.tally.var += 1,
                "pass1 unique" => rp.tally.unique += 1,
                "pass2 own" => rp.tally.own += 1,
                "pass2 ret" => rp.tally.ret += 1,
                _ => {}
            }
            rp.lines.push(format!("edit {}:{}: {}", path, out_line(k), o.text));
        }
        if wrote_marker {
            rp.lines.push(format!("edit {}:{}: marker", path, at));
        }
        for (k, o) in plan.outs.iter().enumerate() {
            if !keep[k] || o.prefix == "edit" {
                continue;
            }
            match o.prefix {
                "broken" => rp.tally.broken += 1,
                "pass4" => rp.tally.pass4 += 1,
                "review" => {
                    let kind = o.text.split(' ').next().unwrap_or("");
                    if let Some(i) = REVIEW_KINDS.iter().position(|r| *r == kind) {
                        rp.tally.reviews[i] += 1;
                    }
                }
                _ => {}
            }
            rp.lines.push(format!("{} {}:{}: {}", o.prefix, path, out_line(k), o.text));
        }
        rp.other += other_position(&apply(&text, &reps));
    }
    if !file_edits.is_empty() && !rp.failed && rp.tally.broken == 0 {
        match verify_rewrite(src, &file_edits, &checks, &sc) {
            Ok(text) => rp.rewritten = Some(text),
            Err(msg) => {
                rp.failed = true;
                rp.lines.push(format!("error {}: {}", path, msg));
            }
        }
    }
    rp.lines.push(snippets_line(path, &rp));
    rp
}

/// The `snippets` line of a file (lane 119, task D): its literals and snippets, the unparsed snippets with old spellings,
/// the old words left outside parameters, and the edits, reviews and checks of the parsed snippets.
fn snippets_line(path: &str, rp: &RsPlan) -> String {
    let t = &rp.tally;
    let borrow = t.borrow_unique + t.borrow_counted;
    let edits = borrow + t.var + t.unique + t.own + t.ret + t.markers;
    format!(
        "snippets {}: literals {}, kept {}, parsed {}, unparsed {} (with old spellings {}: borrow {}, var {}, unique {}), other-position {}, edits {} (pass1 borrow {} [unique-kind {}, counted {}], var {}, unique {}; pass2 own {}, ret {}; markers {}), review {}, broken {}, pass4 {}",
        path,
        rp.literals,
        rp.kept,
        rp.parsed,
        rp.unparsed,
        rp.unparsed_spellings,
        rp.spell_borrow,
        rp.spell_var,
        rp.spell_unique,
        rp.other,
        edits,
        borrow,
        t.borrow_unique,
        t.borrow_counted,
        t.var,
        t.unique,
        t.own,
        t.ret,
        t.markers,
        t.reviews.iter().sum::<usize>(),
        t.broken,
        t.pass4
    )
}

/// What `run` reports to the summary of `fix --modes` (lane 119, task D).
#[derive(Default)]
pub(crate) struct FileResult {
    pub(crate) parsed: bool,
    pub(crate) changed: bool,
    pub(crate) failed: bool,
    pub(crate) tally: Tally,
}

/// Writes a rewritten `.rs` file under `dir`, at its path as given without the root and any `.` or `..` part (lane 119).
fn write_file(dir: &Path, path: &str, text: &str) -> Result<(), String> {
    let rel: PathBuf = Path::new(path)
        .components()
        .filter_map(|c| if let Component::Normal(n) = c { Some(n) } else { None })
        .collect();
    let target = dir.join(rel);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("cannot create {}: {}", parent.display(), e))?;
    }
    std::fs::write(&target, text).map_err(|e| format!("cannot write {}: {}", target.display(), e))
}

/// Plans one `.rs` file and prints its lines; writes the rewrite under `write_to` when there is one (lane 119, task D).
pub(crate) fn run(path: &str, flags: Flags, write_to: Option<&Path>) -> FileResult {
    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            println!("skip {}: cannot read: {}", path, e);
            return FileResult { failed: true, ..FileResult::default() };
        }
    };
    let rp = plan_rs(path, &src, flags);
    for line in &rp.lines {
        println!("{}", line);
    }
    let mut failed = rp.failed;
    if let (Some(dir), Some(text)) = (write_to, &rp.rewritten) {
        if let Err(e) = write_file(dir, path, text) {
            println!("error {}: {}", path, e);
            failed = true;
        }
    }
    FileResult { parsed: rp.parsed > 0, changed: rp.rewritten.is_some(), failed, tally: rp.tally }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The scanned file: its chars and its literals and consts.
    fn scanned(src: &str) -> (Vec<char>, Scan) {
        let chars: Vec<char> = src.chars().collect();
        let sc = scan(&chars);
        (chars, sc)
    }

    /// The unescaped text of a literal.
    fn text_of(lit: &Lit) -> String {
        lit.text.iter().map(|p| p.0).collect()
    }

    #[test]
    fn escapes_and_their_offsets() {
        let src = r#"let s = "a\tb\x41\u{42}\"c";"#;
        let (chars, sc) = scanned(src);
        assert_eq!(sc.lits.len(), 1);
        let got: Vec<(char, String)> = sc.lits[0]
            .text
            .iter()
            .map(|&(c, sp)| (c, sp.map_or(String::from("<none>"), |(s, e)| chars[s..e].iter().collect())))
            .collect();
        let want: Vec<(char, &str)> =
            vec![('a', "a"), ('\t', "\\t"), ('b', "b"), ('A', "\\x41"), ('B', "\\u{42}"), ('"', "\\\""), ('c', "c")];
        let got: Vec<(char, &str)> = got.iter().map(|(c, s)| (*c, s.as_str())).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn a_line_continuation_skips_the_newline_and_the_indent() {
        let src = "let s = \"fn f(a: Int,\\\n    b: Int) {}\";\n";
        let (chars, sc) = scanned(src);
        assert_eq!(text_of(&sc.lits[0]), "fn f(a: Int,b: Int) {}");
        let b = sc.lits[0].text[12].1.unwrap();
        assert_eq!(chars[b.0], 'b');
        assert_eq!(LineIndex::new(&chars).line_of(b.0), 2);
    }

    #[test]
    fn raw_strings_of_any_hash_count_are_read_as_they_are() {
        let src = "let a = r\"fn f() {}\";\nlet b = r#\"fn g() { \"q\" }\"#;\n";
        let (chars, sc) = scanned(src);
        let texts: Vec<String> = sc.lits.iter().map(text_of).collect();
        assert_eq!(texts, vec!["fn f() {}".to_string(), "fn g() { \"q\" }".to_string()]);
        assert!(sc.lits.iter().all(|l| l.raw));
        let q = sc.lits[1].text[9].1.unwrap();
        assert_eq!(sc.lits[1].text[9].0, '"');
        assert_eq!(chars[q.0..q.1].iter().collect::<String>(), "\"");
    }

    #[test]
    fn a_format_template_fills_its_placeholders_from_the_consts() {
        let src = "const TREE: &str = \"struct T { x: Int }\\n\";\nlet s = format!(\"{}fn f(b: borrow Bytes) {{ }}\\n{}\", TREE, \"x\");\n";
        let (_, sc) = scanned(src);
        let tpl = sc.lits.iter().position(|l| l.args.is_some()).unwrap();
        assert_eq!(sc.lits[tpl].args.clone().unwrap(), vec!["TREE".to_string(), "\"x\"".to_string()]);
        let snip = snippet_of(&sc.lits[tpl], &sc);
        let text: String = snip.iter().map(|p| p.0).collect();
        assert_eq!(text, "struct T { x: Int }\nfn f(b: borrow Bytes) { }\n");
        assert!(snip[0].1.is_none(), "a char copied from a const has no place in the literal");
        // The first brace is the const's own (`struct T { x: Int }`); the doubled one after `fn f` is the template's.
        let at = text.find("fn f").unwrap();
        let brace = at + snip[at..].iter().position(|p| p.0 == '{').unwrap();
        assert!(snip[brace].1.is_some(), "a doubled brace is the literal's own");
    }

    #[test]
    fn comments_and_char_literals_are_not_read_as_strings() {
        let src = "// \"fn no()\"\n/* \"fn nope\" /* \"x\" */ \"fn nope2\" */\nfn c() { let a = '\"'; let b = '\\''; let d = '\\\\'; let e: &'static str = \"fn yes()\"; }\n";
        let (_, sc) = scanned(src);
        let texts: Vec<String> = sc.lits.iter().map(text_of).collect();
        assert_eq!(texts, vec!["fn yes()".to_string()]);
    }

    #[test]
    fn byte_strings_are_skipped() {
        let src = "let a = b\"fn x()\"; let b = br\"fn y()\"; let c = b'\"';\n";
        let (_, sc) = scanned(src);
        assert!(sc.lits.is_empty());
    }

    #[test]
    fn an_edit_is_reported_on_the_rs_line_of_its_parameter() {
        let src = [
            "fn helper() {}",
            "const PROG: &str = \"struct Link {\\",
            "    fd: Int\\",
            "}\\",
            "fn fd_of(c: borrow Link): Int {\\",
            "    c.fd\\",
            "}\\",
            "pub fn main() {\\",
            "    print(fd_of(Link { fd: 4 }));\\",
            "}\\",
            "\";",
            "",
        ]
        .join("\n");
        let rp = plan_rs("x.rs", &src, Flags::default());
        assert!(
            rp.lines.contains(&"edit x.rs:5: pass1 borrow `c: borrow Link` -> `c: Link`".to_string()),
            "{:?}",
            rp.lines
        );
    }

    #[test]
    fn the_rewritten_rs_file_has_the_marker_as_an_escape_and_the_edit() {
        let src = r#"const PROG: &str = "struct Link {\n    fd: Int\n}\nfn fd_of(c: borrow Link): Int {\n    c.fd\n}\npub fn main() {\n    let l = Link { fd: 4 };\n    print(fd_of(l));\n}\n";
"#;
        let rp = plan_rs("x.rs", src, Flags::default());
        let want = src.replace("PROG: &str = \"", "PROG: &str = \"// modes: new\\n").replace("c: borrow Link", "c: Link");
        assert_eq!(rp.rewritten.as_deref(), Some(want.as_str()), "{:?}", rp.lines);
    }

    #[test]
    fn the_marker_of_a_snippet_with_a_comment_header_goes_below_the_header() {
        // Lane 300, A5: line 1 of the snippet is a `//` comment, so the marker is the escape after it, as the planner puts it.
        let src = r#"const PROG: &str = "// expect: 4\nstruct Link {\n    fd: Int\n}\nfn fd_of(c: borrow Link): Int {\n    c.fd\n}\npub fn main() {\n    let l = Link { fd: 4 };\n    print(fd_of(l));\n}\n";
"#;
        let rp = plan_rs("x.rs", src, Flags::default());
        let want = src.replace("// expect: 4\\n", "// expect: 4\\n// modes: new\\n").replace("c: borrow Link", "c: Link");
        assert_eq!(rp.rewritten.as_deref(), Some(want.as_str()), "{:?}", rp.lines);
    }

    #[test]
    fn an_edit_in_text_a_placeholder_copied_from_a_const_is_left_to_the_const() {
        let src = "const FN_: &str = \"struct Link {\\n    fd: Int\\n}\\nfn fd_of(c: borrow Link): Int {\\n    c.fd\\n}\\npub fn main() {}\\n\";\nfn t() {\n    let s = format!(\"{}\", FN_);\n}\n";
        let rp = plan_rs("x.rs", src, Flags::default());
        let edits: Vec<&String> = rp.lines.iter().filter(|l| l.starts_with("edit ")).collect();
        assert_eq!(edits.len(), 2, "{:?}", rp.lines);
        assert!(edits[0].starts_with("edit x.rs:1: pass1 borrow `c: borrow Link`"), "{:?}", rp.lines);
        assert_eq!(rp.tally.borrow_counted, 1);
    }

    #[test]
    fn an_unparsed_snippet_is_counted_with_its_old_spellings() {
        let src = "const BAD: &str = \"fn bad(b: borrow Bytes {\\n\";\n";
        let rp = plan_rs("x.rs", src, Flags::default());
        assert_eq!(rp.unparsed, 1);
        assert!(
            rp.lines.last().unwrap().contains("unparsed 1 (with old spellings 1: borrow 1, var 0, unique 0)"),
            "{:?}",
            rp.lines
        );
    }

    #[test]
    fn other_position_counts_the_old_words_outside_parameters_and_returns() {
        let parsed = "fn f(b: unique Bytes): Int {\n    // unique var\n    let s = \"borrow\";\n    1\n}\n";
        assert!(parser::parse_sites(parsed).is_ok());
        assert_eq!(other_position(parsed), 0);
        // A `var` binding is a keyword, not an old spelling; a mode word after `:` in a body is one.
        let binding = "fn f(b: Int): Int {\n    var x = 1;\n    x\n}\n";
        assert!(parser::parse_sites(binding).is_ok());
        assert_eq!(other_position(binding), 0);
        assert_eq!(other_position("let q: unique P = b;"), 1);
    }

    #[test]
    fn fill_match_and_fill_struct_synthesize_missing_items() {
        let src = "enum Color { Red, Green, Blue }\nfn pick(c: Color): Int {\n    match c {\n        Color::Red => 1,\n    }\n}\n";
        let patches = plan_fill_match(src, Some(3)).unwrap();
        assert_eq!(patches.len(), 1);
        let out = apply_patches(src, &patches);
        assert!(out.contains("Color::Green => exit(1),"), "{out}");
        assert!(out.contains("Color::Blue => exit(1),"), "{out}");

        let s_src = "struct Item { id: Int, name: Str, ok: Bool }\nfn mk(): Item {\n    Item { id: 7 }\n}\n";
        let s_patches = plan_fill_struct(s_src, Some(3)).unwrap();
        assert_eq!(s_patches.len(), 1);
        let s_out = apply_patches(s_src, &s_patches);
        assert!(s_out.contains("name: \"\""), "{s_out}");
        assert!(s_out.contains("ok: false"), "{s_out}");
    }
}

// ---------- Type-directed `--fill-match` and `--fill-struct` synthesis ----------

fn extract_arm_patterns_in_body(body_src: &str) -> (Vec<String>, bool) {
    let mut covered = Vec::new();
    let mut has_wild = false;
    let Ok(toks) = crate::lexer::lex(body_src) else {
        return (covered, has_wild);
    };
    let mut depth = 0usize;
    let mut at_arm_start = true;
    let mut i = 0usize;
    while i < toks.len() {
        match toks[i].tok {
            crate::lexer::Tok::LBrace
            | crate::lexer::Tok::LParen
            | crate::lexer::Tok::LBracket => {
                depth += 1;
                i += 1;
            }
            crate::lexer::Tok::RBrace
            | crate::lexer::Tok::RParen
            | crate::lexer::Tok::RBracket => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            crate::lexer::Tok::FatArrow if depth == 0 => {
                at_arm_start = false;
                i += 1;
            }
            crate::lexer::Tok::Comma if depth == 0 => {
                at_arm_start = true;
                i += 1;
            }
            crate::lexer::Tok::Ident(ref name) if depth == 0 && at_arm_start => {
                if name == "_" {
                    has_wild = true;
                } else if matches!(
                    toks.get(i + 1).map(|t| &t.tok),
                    Some(crate::lexer::Tok::ColonColon)
                ) {
                    if let Some(crate::lexer::Tok::Ident(vname)) = toks.get(i + 2).map(|t| &t.tok) {
                        covered.push(vname.clone());
                        i += 3;
                        continue;
                    }
                } else if name.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                    covered.push(name.clone());
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    (covered, has_wild)
}

fn extract_filled_fields_in_body(body_src: &str) -> Vec<String> {
    let mut filled = Vec::new();
    let Ok(toks) = crate::lexer::lex(body_src) else {
        return filled;
    };
    let mut depth = 0usize;
    let mut i = 0usize;
    while i < toks.len() {
        match toks[i].tok {
            crate::lexer::Tok::LBrace
            | crate::lexer::Tok::LParen
            | crate::lexer::Tok::LBracket => depth += 1,
            crate::lexer::Tok::RBrace
            | crate::lexer::Tok::RParen
            | crate::lexer::Tok::RBracket => depth = depth.saturating_sub(1),
            crate::lexer::Tok::Ident(ref name) if depth == 0 => {
                if matches!(toks.get(i + 1).map(|t| &t.tok), Some(crate::lexer::Tok::Colon)) {
                    filled.push(name.clone());
                }
            }
            _ => {}
        }
        i += 1;
    }
    filled
}

fn indent_of_line_at(src: &str, byte_off: usize) -> String {
    let prefix = &src[..byte_off.min(src.len())];
    let line = prefix.rsplit('\n').next().unwrap_or("");
    line.chars().take_while(|c| *c == ' ' || *c == '\t').collect()
}

fn strip_ty_name(ty: &str) -> String {
    let mut s = ty.trim();
    for kw in ["borrow ", "var ", "unique ", "own "] {
        if let Some(rest) = s.strip_prefix(kw) {
            s = rest.trim_start();
        }
    }
    s.split('@')
        .next()
        .unwrap_or(s)
        .split('[')
        .next()
        .unwrap_or(s)
        .trim()
        .to_string()
}

pub fn plan_fill_match(
    src: &str,
    target_line: Option<usize>,
) -> Result<Vec<crate::ide_complete::TextEditPatch>, String> {
    let nodes = crate::ide_ast::index_ast_spans(src);
    let parsed = crate::ide_ast::parse_for_ide(src, 0);
    let prog = parsed
        .prog
        .ok_or_else(|| "cannot parse program for --fill-match".to_string())?;
    let mut patches = Vec::new();
    for node in nodes.iter().filter(|n| n.kind == "match") {
        if let Some(tl) = target_line {
            if tl < node.span.line as usize || tl > node.span.end_line as usize {
                continue;
            }
        }
        let Some(close_byte) = node.body_close_byte else {
            continue;
        };
        let node_slice = src
            .get(node.span.start_byte as usize..close_byte as usize)
            .ok_or_else(|| "invalid match byte span".to_string())?;
        let Some(brace_rel) = node_slice.find('{') else {
            continue;
        };
        let body_start = node.span.start_byte as usize + brace_rel + 1;
        let body_src = &src[body_start..close_byte as usize];
        let (covered, has_wild) = extract_arm_patterns_in_body(body_src);
        if has_wild {
            continue;
        }
        let type_res =
            crate::ide_complete::infer_type_at(src, None, node.span.line, Some(node.span.col));
        let scrut = node.name.trim();
        let scrut_ty = type_res
            .items
            .iter()
            .rfind(|l| l.name == scrut)
            .map(|l| strip_ty_name(&l.ty))
            .or_else(|| {
                // Direct variant prefix in existing arms, e.g. `Color::Red` -> `Color`
                body_src.split("::").next().and_then(|head| {
                    let w: String = head
                        .chars()
                        .rev()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .collect::<String>()
                        .chars()
                        .rev()
                        .collect();
                    if w.is_empty() { None } else { Some(w) }
                })
            })
            .unwrap_or_default();
        if scrut_ty.is_empty() {
            continue;
        }
        let base_indent = indent_of_line_at(src, node.span.start_byte as usize);
        let arm_indent = format!("{}    ", base_indent);
        let Some(arms_text) = crate::ide_complete::synthesize_missing_match_arms(
            &prog,
            &scrut_ty,
            &covered,
            &arm_indent,
        ) else {
            continue;
        };
        let before_close = &src[body_start..close_byte as usize];
        let trimmed = before_close.trim_end();
        let edit_start = body_start + trimmed.len();
        let comma_prefix = if trimmed.is_empty() || trimmed.ends_with(',') {
            ""
        } else {
            ","
        };
        let new_text = format!("{}\n{}\n{}", comma_prefix, arms_text, base_indent);
        patches.push(crate::ide_complete::TextEditPatch {
            start_byte: edit_start,
            end_byte: close_byte as usize,
            new_text,
        });
    }
    Ok(patches)
}

pub fn plan_fill_struct(
    src: &str,
    target_line: Option<usize>,
) -> Result<Vec<crate::ide_complete::TextEditPatch>, String> {
    let nodes = crate::ide_ast::index_ast_spans(src);
    let parsed = crate::ide_ast::parse_for_ide(src, 0);
    let prog = parsed
        .prog
        .ok_or_else(|| "cannot parse program for --fill-struct".to_string())?;
    let mut patches = Vec::new();
    for node in nodes.iter().filter(|n| n.kind == "struct_lit") {
        if let Some(tl) = target_line {
            if tl < node.span.line as usize || tl > node.span.end_line as usize {
                continue;
            }
        }
        let Some(close_byte) = node.body_close_byte else {
            continue;
        };
        let node_slice = src
            .get(node.span.start_byte as usize..close_byte as usize)
            .ok_or_else(|| "invalid struct_lit byte span".to_string())?;
        let Some(brace_rel) = node_slice.find('{') else {
            continue;
        };
        let body_start = node.span.start_byte as usize + brace_rel + 1;
        let body_src = &src[body_start..close_byte as usize];
        let filled = extract_filled_fields_in_body(body_src);
        let Some(fields_text) =
            crate::ide_complete::synthesize_missing_struct_fields(&prog, &node.name, &filled)
        else {
            continue;
        };
        let trimmed = body_src.trim_end();
        let edit_start = body_start + trimmed.len();
        let new_text = if trimmed.is_empty() {
            format!(" {} ", fields_text)
        } else if trimmed.ends_with(',') {
            format!(" {} ", fields_text)
        } else {
            format!(", {} ", fields_text)
        };
        patches.push(crate::ide_complete::TextEditPatch {
            start_byte: edit_start,
            end_byte: close_byte as usize,
            new_text,
        });
    }
    Ok(patches)
}

pub fn apply_patches(src: &str, patches: &[crate::ide_complete::TextEditPatch]) -> String {
    let mut sorted = patches.to_vec();
    sorted.sort_by(|a, b| {
        b.start_byte
            .cmp(&a.start_byte)
            .then_with(|| b.end_byte.cmp(&a.end_byte))
    });
    let mut out = src.to_string();
    for p in sorted {
        let s = p.start_byte.min(out.len());
        let e = p.end_byte.min(out.len()).max(s);
        out.replace_range(s..e, &p.new_text);
    }
    out
}

fn split_path_and_line(arg: &str) -> (String, Option<usize>) {
    if let Some((path, line_s)) = arg.rsplit_once(':') {
        if let Ok(line) = line_s.parse::<usize>() {
            return (path.to_string(), Some(line));
        }
    }
    (arg.to_string(), None)
}

/// Supports:
///   caiman-proto fix --fill-match <file.cm>[:line] [--write] [--json]
///   caiman-proto fix --fill-struct <file.cm>[:line] [--write] [--json]
pub fn fill_cli(args: &[String]) -> std::process::ExitCode {
    let mut fill_match = false;
    let mut fill_struct = false;
    let mut write = false;
    let mut json = false;
    let mut line_opt: Option<usize> = None;
    let mut file: Option<String> = None;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--fill-match" => fill_match = true,
            "--fill-struct" => fill_struct = true,
            "--write" => write = true,
            "--json" => json = true,
            "--line" => {
                i += 1;
                line_opt = args.get(i).and_then(|s| s.parse().ok());
            }
            other if !other.starts_with('-') => {
                let (p, l) = split_path_and_line(other);
                file = Some(p);
                if l.is_some() {
                    line_opt = l;
                }
            }
            _ => {}
        }
        i += 1;
    }

    let Some(path) = file else {
        eprintln!("usage: caiman-proto fix --fill-match|--fill-struct <file.cm>[:line] [--write] [--json]");
        return std::process::ExitCode::from(2);
    };
    let src = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: cannot read {}: {}", path, e);
            return std::process::ExitCode::from(2);
        }
    };
    let patches_res = if fill_match {
        plan_fill_match(&src, line_opt)
    } else if fill_struct {
        plan_fill_struct(&src, line_opt)
    } else {
        eprintln!("error: specify --fill-match or --fill-struct");
        return std::process::ExitCode::from(2);
    };
    let patches = match patches_res {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {}", e);
            return std::process::ExitCode::from(1);
        }
    };
    let updated = apply_patches(&src, &patches);
    if write && !patches.is_empty() {
        if let Err(e) = std::fs::write(&path, &updated) {
            eprintln!("error: cannot write {}: {}", path, e);
            return std::process::ExitCode::from(2);
        }
    }
    if json {
        let pj: Vec<String> = patches
            .iter()
            .map(|p| {
                format!(
                    "{{\"start_byte\": {}, \"end_byte\": {}, \"new_text\": {}}}",
                    p.start_byte,
                    p.end_byte,
                    crate::ide_complete::jstr(&p.new_text)
                )
            })
            .collect();
        println!(
            "{{\"file\": {}, \"patches\": [{}], \"updated\": {}}}",
            crate::ide_complete::jstr(&path),
            pj.join(", "),
            crate::ide_complete::jstr(&updated)
        );
    } else {
        print!("{}", updated);
    }
    std::process::ExitCode::SUCCESS
}
