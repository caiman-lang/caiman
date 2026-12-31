//! Size and complexity guards (lane 047, DECISIONS 103.35 and 103.42; counting rules in docs/spec/SIZE_LINTS.md).
//!
//! Compiler configuration, checked in the package pass (pkg.rs): per function the code lines, the deepest nesting,
//! the parameter count and the cognitive complexity; per file the code lines. Every limit has a level (allow, warn,
//! deny); `deny` is a hard compile error. Only packages with a manifest are checked, so the default package `main`
//! (and with it layers 0 to 3) never sees these messages.
//!
//! Counting works on tokens, so comments, blank lines and doc comments are never counted. `examples` and `test`
//! blocks are skipped for every cap; an `examples` block has its own soft limit that only hints.
//! The exception form is the comment directive `// allow: <rule> reason="..."` (the `// core:` precedent): the
//! reason is mandatory, a directive without one is the error E1606.

use crate::lexer::{self, Tok, Token};
use std::collections::BTreeMap;
use std::cell::Cell;

// Thread-local: the compiler checks packages on the main thread, and tests run in parallel threads.
thread_local! {
    static FORCE_DENY: Cell<bool> = const { Cell::new(false) };
}

/// Release and CI builds force every size and complexity limit to `deny` (`--lint-deny` or CAIMAN_LINT=deny).
pub fn set_force_deny(on: bool) {
    FORCE_DENY.with(|c| c.set(on));
}

pub fn force_deny() -> bool {
    FORCE_DENY.with(Cell::get) || std::env::var("CAIMAN_LINT").is_ok_and(|v| v == "deny")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Allow,
    Warn,
    Deny,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rule {
    TooLong,
    TooDeep,
    TooManyParams,
    TooComplex,
    FileTooLong,
    TestFileTooLong,
    ExamplesLong,
}

pub const RULES: [Rule; 7] =
    [Rule::TooLong, Rule::TooDeep, Rule::TooManyParams, Rule::TooComplex, Rule::FileTooLong, Rule::TestFileTooLong, Rule::ExamplesLong];

impl Rule {
    /// The name used in `// allow: <rule>` and in the baseline.
    pub fn name(self) -> &'static str {
        match self {
            Rule::TooLong => "too_long",
            Rule::TooDeep => "too_deep",
            Rule::TooManyParams => "too_many_params",
            Rule::TooComplex => "too_complex",
            Rule::FileTooLong => "file_too_long",
            Rule::TestFileTooLong => "test_file_too_long",
            Rule::ExamplesLong => "examples_long",
        }
    }
    /// The configuration key of the limit (`<key>_level` is its level).
    pub fn key(self) -> &'static str {
        match self {
            Rule::TooLong => "max_fn_lines",
            Rule::TooDeep => "max_nesting",
            Rule::TooManyParams => "max_params",
            Rule::TooComplex => "max_cognitive",
            Rule::FileTooLong => "max_file_lines",
            Rule::TestFileTooLong => "max_test_file_lines",
            Rule::ExamplesLong => "max_examples_lines",
        }
    }
    pub fn code(self) -> &'static str {
        match self {
            Rule::TooLong => "1601",
            Rule::TooDeep => "1602",
            Rule::TooManyParams => "1603",
            Rule::TooComplex => "1604",
            Rule::FileTooLong | Rule::TestFileTooLong => "1605",
            Rule::ExamplesLong => "1607",
        }
    }
    fn idx(self) -> usize {
        RULES.iter().position(|r| *r == self).unwrap()
    }
    fn from_name(n: &str) -> Option<Rule> {
        RULES.iter().copied().find(|r| r.name() == n)
    }
    fn is_file_rule(self) -> bool {
        matches!(self, Rule::FileTooLong | Rule::TestFileTooLong)
    }
    fn hint(self) -> &'static str {
        match self {
            Rule::TooLong => "split it into smaller functions, one per step",
            Rule::TooDeep => "move the inner part into its own function, or return early",
            Rule::TooManyParams => "group related parameters into one struct",
            Rule::TooComplex => "split the branches into functions with a clear name, or simplify the conditions",
            Rule::FileTooLong | Rule::TestFileTooLong => "split the file by topic into two files",
            Rule::ExamplesLong => "move the long block to `<name>_test.cm` in the same package",
        }
    }
    fn what(self) -> &'static str {
        match self {
            Rule::TooLong => "lines of code",
            Rule::TooDeep => "levels of nesting",
            Rule::TooManyParams => "parameters",
            Rule::TooComplex => "cognitive complexity",
            Rule::FileTooLong | Rule::TestFileTooLong => "lines of code",
            Rule::ExamplesLong => "lines of examples",
        }
    }
}

/// Limits and levels of the size and complexity guards. Defaults come from the calibration in docs/measurements/SIZE_CALIBRATION.md.
#[derive(Debug, Clone, PartialEq)]
pub struct SizeLimits {
    pub limit: [usize; 7],
    pub level: [Level; 7],
}

impl Default for SizeLimits {
    fn default() -> SizeLimits {
        // Order of RULES. The examples rule is a hint and never leaves Warn. Cognitive complexity is off by default
        // (DECISIONS 103.74 item 3, lane 175): `strict`, `level` or `max_cognitive_level` turn it on.
        let mut level = [Level::Warn; 7];
        level[Rule::TooComplex.idx()] = Level::Allow;
        SizeLimits { limit: [60, 4, 6, 15, 500, 1000, 20], level }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Val {
    Int(i64),
    Str(String),
    Bool(bool),
}

impl SizeLimits {
    /// Applies one configuration key: `max_*` (a limit), `max_*_level`, `level` (all limits) or `strict`.
    /// Ok(false) means the key is not a size key.
    pub fn apply(&mut self, key: &str, val: &Val) -> Result<bool, String> {
        fn level_of(v: &Val, key: &str) -> Result<Level, String> {
            match v {
                Val::Str(s) if s == "allow" => Ok(Level::Allow),
                Val::Str(s) if s == "warn" => Ok(Level::Warn),
                Val::Str(s) if s == "deny" => Ok(Level::Deny),
                _ => Err(format!("`{}` must be \"allow\", \"warn\" or \"deny\"", key)),
            }
        }
        if key == "strict" {
            match val {
                Val::Bool(true) => {
                    for r in RULES {
                        if r != Rule::ExamplesLong {
                            self.level[r.idx()] = Level::Deny;
                        }
                    }
                }
                Val::Bool(false) => {}
                _ => return Err("`strict` must be true or false".to_string()),
            }
            return Ok(true);
        }
        if key == "level" {
            let l = level_of(val, key)?;
            for r in RULES {
                self.level[r.idx()] = l;
            }
            return Ok(true);
        }
        for r in RULES {
            if key == r.key() {
                match val {
                    Val::Int(n) if *n >= 0 => self.limit[r.idx()] = *n as usize,
                    _ => return Err(format!("`{}` needs a non-negative integer", key)),
                }
                return Ok(true);
            }
            if key.strip_suffix("_level") == Some(r.key()) {
                self.level[r.idx()] = level_of(val, key)?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The same limits with the cognitive rule measured even where it is off (`--lint-report` is the calibration tool).
    pub fn for_report(mut self) -> SizeLimits {
        let i = Rule::TooComplex.idx();
        if self.level[i] == Level::Allow {
            self.level[i] = Level::Warn;
        }
        self
    }

    /// The level that applies now: release and CI builds force deny (the examples hint stays a hint).
    fn effective(&self, r: Rule) -> Level {
        let l = self.level[r.idx()];
        if r == Rule::ExamplesLong {
            return l.min(Level::Warn);
        }
        if force_deny() && l != Level::Allow {
            Level::Deny
        } else {
            l
        }
    }
}

// ---------- metrics ----------

#[derive(Debug, Clone, Default)]
pub struct FnMetrics {
    pub name: String,
    pub line: usize,
    pub lines: usize,
    pub nesting: usize,
    pub params: usize,
    pub cognitive: usize,
    /// Rules allowed by a directive on this function.
    pub allowed: Vec<Rule>,
}

#[derive(Debug, Clone, Default)]
pub struct Directive {
    pub line: usize,
    pub rule: String,
    pub reason: String,
    /// The item the directive attaches to (function or examples block name), "" for a file rule.
    pub target: String,
}

#[derive(Debug, Clone, Default)]
pub struct FileMetrics {
    pub path: String,
    pub pkg: String,
    pub is_test: bool,
    /// Code lines of the file, without `examples` and `test` blocks; 0 for a generated file.
    pub lines: usize,
    pub generated: bool,
    pub fns: Vec<FnMetrics>,
    /// (name, line, code lines) of each `examples` block.
    pub examples: Vec<(String, usize, usize)>,
    pub directives: Vec<Directive>,
    /// Malformed directives (line, message): always errors.
    pub bad_directives: Vec<(usize, String)>,
    /// Directives that attach to nothing (line).
    pub orphan_directives: Vec<usize>,
}

fn code_lines(t: &[Token], from: usize, to: usize) -> usize {
    let mut n = 0;
    let mut last = 0;
    for tk in &t[from..=to.min(t.len().saturating_sub(1))] {
        if tk.line != last && tk.tok != Tok::Eof {
            n += 1;
            last = tk.line;
        }
    }
    n
}

fn is_kw(t: &Token, k: &str) -> bool {
    matches!(&t.tok, Tok::Ident(n) if n == k)
}

/// Index of the token that closes the brace opened at `open`.
fn close_brace(t: &[Token], open: usize) -> usize {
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

/// The generated marker: `@generated` in the first three lines (such a file is not counted).
fn is_generated(text: &str) -> bool {
    text.lines().take(3).any(|l| l.trim_start().starts_with("//") && l.contains("@generated"))
}

/// Pure `//` comment lines outside string literals: `(1-based line, text starting at "//")`.
fn comment_lines(text: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut it = text.char_indices().peekable();
    let mut line = 1usize;
    let mut in_str = false;
    let mut only_ws = true;
    while let Some((idx, ch)) = it.next() {
        if in_str {
            if ch == '\\' {
                if let Some((_, esc)) = it.next() {
                    if esc == '\n' {
                        line += 1;
                    }
                }
            } else if ch == '"' {
                in_str = false;
            } else if ch == '\n' {
                line += 1;
            }
            continue;
        }
        if ch == '"' {
            in_str = true;
            only_ws = false;
        } else if ch == '/' && it.peek().is_some_and(|&(_, next)| next == '/') {
            it.next();
            let mut end = text.len();
            while let Some(&(j, c)) = it.peek() {
                if c == '\n' {
                    end = j;
                    break;
                }
                it.next();
            }
            if only_ws {
                out.push((line, text[idx..end].trim_end_matches('\r')));
            }
        } else if ch == '\n' {
            line += 1;
            only_ws = true;
        } else if !ch.is_whitespace() {
            only_ws = false;
        }
    }
    out
}

fn parse_directives(text: &str, m: &mut FileMetrics) {
    for (line, comment) in comment_lines(text) {
        let rest = if let Some(rest) = comment.strip_prefix("// allow:") {
            rest
        } else {
            if !comment.starts_with("///") {
                let body = comment.strip_prefix("//").unwrap_or("").trim_start();
                let is_allow_typo = body.starts_with("allow:")
                    || body.strip_prefix("allow").is_some_and(|r| r.starts_with(char::is_whitespace) && r.trim_start().starts_with(':'));
                if is_allow_typo {
                    m.bad_directives.push((
                        line,
                        "malformed `// allow:` directive: write `// allow: <rule> reason=\"why\"` (one space after `//`, none before `:`)".to_string(),
                    ));
                }
            }
            continue;
        };
        let rest = rest.trim();
        let (rule, tail) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        if Rule::from_name(rule).is_none() {
            m.bad_directives.push((line, format!("unknown rule `{}` in `// allow:`", rule)));
            continue;
        }
        let reason = tail.trim().strip_prefix("reason=\"").and_then(|r| r.strip_suffix('"')).unwrap_or("");
        if reason.trim().is_empty() {
            m.bad_directives.push((line, format!("`// allow: {}` needs a reason: write `// allow: {} reason=\"why\"`", rule, rule)));
            continue;
        }
        m.directives.push(Directive { line, rule: rule.to_string(), reason: reason.to_string(), target: String::new() });
    }
}

/// Measures one file. A file that does not lex yields no metrics (the normal front end reports it).
pub fn measure(path: &str, pkg: &str, text: &str) -> Option<FileMetrics> {
    let t = lexer::lex(text).ok()?;
    let mut m = FileMetrics {
        path: path.to_string(),
        pkg: pkg.to_string(),
        is_test: path.ends_with("_test.cm"),
        generated: is_generated(text),
        ..Default::default()
    };
    parse_directives(text, &mut m);
    let lines: Vec<&str> = text.lines().collect();
    let mut skipped_lines = 0usize;
    let mut depth = 0usize; // brace depth outside functions
    let mut i = 0;
    while i + 1 < t.len() {
        match &t[i].tok {
            Tok::LBrace => depth += 1,
            Tok::RBrace => depth = depth.saturating_sub(1),
            _ => {}
        }
        let top = depth == 0;
        if top && (is_kw(&t[i], "examples") || is_kw(&t[i], "test")) {
            let named = matches!(t[i + 1].tok, Tok::Ident(_) | Tok::Str(_));
            if named && t.get(i + 2).is_some_and(|x| x.tok == Tok::LBrace) {
                let end = close_brace(&t, i + 2);
                let n = code_lines(&t, i, end);
                skipped_lines += n;
                if is_kw(&t[i], "examples") {
                    let name = match &t[i + 1].tok {
                        Tok::Ident(s) | Tok::Str(s) => s.clone(),
                        _ => String::new(),
                    };
                    m.examples.push((name, t[i].line, n));
                }
                i = end + 1;
                depth = 0;
                continue;
            }
        }
        if is_kw(&t[i], "fn") {
            if let Tok::Ident(name) = &t[i + 1].tok {
                if let Some((f, end)) = measure_fn(&t, i, name) {
                    m.fns.push(f);
                    // a function nested in a top-level item keeps `depth`; its tokens are consumed here
                    i = end + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    let total = code_lines(&t, 0, t.len() - 1);
    m.lines = if m.generated { 0 } else { total.saturating_sub(skipped_lines) };
    attach_directives(&mut m, &t, &lines);
    Some(m)
}

/// Directives for function rules and `examples_long` attach to the next item when only comment lines lie between;
/// file rules apply to the whole file wherever they stand.
fn attach_directives(m: &mut FileMetrics, t: &[Token], lines: &[&str]) {
    let mut starts: Vec<(usize, String, bool)> = Vec::new(); // line of the item's first token, name, is_fn
    for (i, tk) in t.iter().enumerate() {
        if is_kw(tk, "fn") && matches!(t.get(i + 1).map(|x| &x.tok), Some(Tok::Ident(_))) {
            let Some(Tok::Ident(n)) = t.get(i + 1).map(|x| &x.tok) else { continue };
            let line = if i > 0 && is_kw(&t[i - 1], "pub") { t[i - 1].line } else { tk.line };
            starts.push((line, n.clone(), true));
        }
    }
    for (name, line, _) in &m.examples {
        starts.push((*line, name.clone(), false));
    }
    let mut ds = std::mem::take(&mut m.directives);
    for d in &mut ds {
        let rule = Rule::from_name(&d.rule).unwrap();
        if rule.is_file_rule() {
            continue;
        }
        let mut l = d.line; // 1-based line of the directive; `lines[l]` is the next line
        while l < lines.len() && lines[l].trim_start().starts_with("//") {
            l += 1;
        }
        let want_fn = rule != Rule::ExamplesLong;
        match starts.iter().find(|(sl, _, is_fn)| *sl == l + 1 && *is_fn == want_fn) {
            Some((_, name, _)) => d.target = name.clone(),
            None => m.orphan_directives.push(d.line),
        }
    }
    for d in &ds {
        if let Some(f) = m.fns.iter_mut().find(|f| !d.target.is_empty() && f.name == d.target && d.rule != "examples_long") {
            if let Some(r) = Rule::from_name(&d.rule) {
                f.allowed.push(r);
            }
        }
    }
    m.directives = ds;
}

/// Metrics of the function whose `fn` token is at `i`; returns the index of its last token.
fn measure_fn(t: &[Token], i: usize, name: &str) -> Option<(FnMetrics, usize)> {
    let mut j = i + 2;
    while j < t.len() && t[j].tok != Tok::LParen {
        if matches!(t[j].tok, Tok::LBrace | Tok::Semi) {
            return None;
        }
        j += 1;
    }
    if j >= t.len() {
        return None;
    }
    // parameters: commas at paren depth 1 and bracket depth 0
    let (mut pd, mut bd, mut params, mut any) = (0i32, 0i32, 0usize, false);
    let mut k = j;
    while k < t.len() {
        match t[k].tok {
            Tok::LParen => pd += 1,
            Tok::RParen => {
                pd -= 1;
                if pd == 0 {
                    break;
                }
            }
            Tok::LBracket => bd += 1,
            Tok::RBracket => bd -= 1,
            Tok::Comma if pd == 1 && bd == 0 => params += 1,
            _ if pd == 1 => any = true,
            _ => {}
        }
        k += 1;
    }
    if any {
        params += 1;
        if t.get(k.wrapping_sub(1)).is_some_and(|x| x.tok == Tok::Comma) {
            params -= 1; // trailing comma
        }
    }
    // body: the first `{`, or an `= expr;` body, or no body (`;`)
    let mut b = k + 1;
    let mut bracket = 0i32;
    while b < t.len() {
        match t[b].tok {
            Tok::LBracket => bracket += 1,
            Tok::RBracket => bracket -= 1,
            Tok::LBrace | Tok::Semi | Tok::Eq if bracket == 0 => break,
            _ => {}
        }
        b += 1;
    }
    if b >= t.len() || t[b].tok == Tok::Semi {
        return None;
    }
    let end = if t[b].tok == Tok::LBrace {
        close_brace(t, b)
    } else {
        let (mut d, mut e) = (0i32, b);
        for (x, tk) in t.iter().enumerate().skip(b) {
            match tk.tok {
                Tok::LParen | Tok::LBrace | Tok::LBracket => d += 1,
                Tok::RParen | Tok::RBrace | Tok::RBracket => d -= 1,
                Tok::Semi if d == 0 => {
                    e = x;
                    break;
                }
                _ => {}
            }
            e = x;
        }
        e
    };
    let start = if i > 0 && is_kw(&t[i - 1], "pub") { i - 1 } else { i };
    let (nesting, cognitive) = nesting_and_cognitive(t, b, end, name);
    let f = FnMetrics { name: name.to_string(), line: t[start].line, lines: code_lines(t, start, end), nesting, params, cognitive, allowed: Vec::new() };
    Some((f, end))
}

/// Deepest nesting and cognitive complexity of the body tokens `from..=to` (rules in docs/spec/SIZE_LINTS.md).
fn nesting_and_cognitive(t: &[Token], from: usize, to: usize, fname: &str) -> (usize, usize) {
    let mut stack: Vec<bool> = Vec::new(); // true = the block of a nesting construct
    let mut nest = 0usize;
    let (mut max_nest, mut cog) = (0usize, 0usize);
    let mut pending: Option<i32> = None; // paren depth at which the next `{` opens a construct block
    let mut pd = 0i32;
    let mut last_op: Option<Tok> = None;
    let mut recursive = false;
    for j in from..=to {
        match &t[j].tok {
            Tok::LParen | Tok::LBracket => pd += 1,
            Tok::RParen | Tok::RBracket => pd -= 1,
            Tok::LBrace => {
                let construct = pending == Some(pd);
                if construct {
                    pending = None;
                    nest += 1;
                    max_nest = max_nest.max(nest);
                }
                stack.push(construct);
                last_op = None;
            }
            Tok::RBrace => {
                if stack.pop() == Some(true) {
                    nest -= 1;
                }
                last_op = None;
            }
            Tok::Semi => last_op = None,
            Tok::AndAnd | Tok::OrOr => {
                if last_op.as_ref() != Some(&t[j].tok) {
                    cog += 1;
                    last_op = Some(t[j].tok.clone());
                }
            }
            Tok::Ident(k) => match k.as_str() {
                "if" => {
                    pending = Some(pd);
                    if j == 0 || !is_kw(&t[j - 1], "else") {
                        cog += 1 + nest;
                    }
                }
                "else" => {
                    pending = Some(pd);
                    cog += 1;
                }
                "match" | "while" | "for" => {
                    pending = Some(pd);
                    cog += 1 + nest;
                }
                n if n == fname && !recursive => {
                    let called = t.get(j + 1).is_some_and(|x| x.tok == Tok::LParen);
                    let after_dot = j > 0 && (t[j - 1].tok == Tok::Dot || is_kw(&t[j - 1], "fn"));
                    if called && !after_dot {
                        recursive = true;
                        cog += 1;
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    (max_nest, cog)
}

// ---------- baseline (ratchet) ----------

/// Committed violations that are tolerated: key `rule:path:item` -> the value when recorded. Paths are relative to
/// the baseline file's directory. It can only shrink.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Baseline {
    pub dir: String,
    pub entries: BTreeMap<String, usize>,
}

pub const BASELINE_FILE: &str = "caiman-lint-baseline.toml";

impl Baseline {
    pub fn parse(dir: &str, text: &str) -> Result<Baseline, String> {
        let mut b = Baseline { dir: dir.to_string(), entries: BTreeMap::new() };
        for (n, raw) in text.lines().enumerate() {
            let line = raw.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let (k, v) = line.rsplit_once('=').ok_or_else(|| format!("baseline line {}: expected `\"key\" = number`", n + 1))?;
            let k = k.trim().trim_matches('"').to_string();
            let v = v.trim().parse::<usize>().map_err(|_| format!("baseline line {}: bad number", n + 1))?;
            b.entries.insert(k, v);
        }
        Ok(b)
    }

    pub fn render(&self) -> String {
        let mut s = String::from(
            "# Size and complexity baseline (lane 047, docs/spec/SIZE_LINTS.md). Violations that already existed; only NEW ones fail.\n\
             # It can only shrink: `caiman-proto --lint-baseline update <file.cm>` removes fixed entries and refuses growth.\n",
        );
        for (k, v) in &self.entries {
            s.push_str(&format!("\"{}\" = {}\n", k, v));
        }
        s
    }

    fn rel(&self, path: &str) -> String {
        path.strip_prefix(&format!("{}/", self.dir.trim_end_matches('/'))).unwrap_or(path).to_string()
    }
}

// ---------- evaluation ----------

#[derive(Debug, Clone)]
pub struct Violation {
    pub rule: Rule,
    pub pkg: String,
    pub path: String,
    pub item: String,
    pub line: usize,
    pub value: usize,
    pub limit: usize,
    pub level: Level,
    pub reason: Option<String>,
    pub baselined: bool,
}

impl Violation {
    pub fn key(&self, b: &Baseline) -> String {
        format!("{}:{}:{}", self.rule.name(), b.rel(&self.path), self.item)
    }
    pub fn message(&self) -> String {
        let (kind, sev) = match (self.rule, self.level) {
            (Rule::ExamplesLong, _) => ("hint", "H"),
            (_, Level::Deny) => ("error", "E"),
            _ => ("warning", "W"),
        };
        let what = if self.rule.is_file_rule() {
            format!("{} `{}`", if self.rule == Rule::TestFileTooLong { "test file" } else { "file" }, self.path)
        } else if self.rule == Rule::ExamplesLong {
            format!("the examples block `{}`", self.item)
        } else {
            format!("function `{}` in package `{}`", self.item, self.pkg)
        };
        format!(
            "{}[{}{}]: {} has {} {} (limit {}); {} (or write `// allow: {} reason=\"...\"`) at line {} of {}",
            kind, sev, self.rule.code(), what, self.value, self.rule.what(), self.limit, self.rule.hint(), self.rule.name(), self.line, self.path
        )
    }
}

/// Every violation of the given files under the given limits (level Allow rules are skipped). `limits_of` gives
/// the limits of a package.
pub fn violations(files: &[FileMetrics], limits_of: &dyn Fn(&str) -> SizeLimits) -> Vec<Violation> {
    let mut out = Vec::new();
    for f in files {
        let lim = limits_of(&f.pkg);
        let mut push = |rule: Rule, item: &str, line: usize, value: usize, reason: Option<String>| {
            let level = lim.effective(rule);
            if level == Level::Allow || value <= lim.limit[rule.idx()] {
                return;
            }
            out.push(Violation {
                rule,
                pkg: f.pkg.clone(),
                path: f.path.clone(),
                item: item.to_string(),
                line,
                value,
                limit: lim.limit[rule.idx()],
                level,
                reason,
                baselined: false,
            });
        };
        let reason_of = |rule: Rule, target: &str| {
            f.directives.iter().find(|d| d.rule == rule.name() && (rule.is_file_rule() || d.target == target)).map(|d| d.reason.clone())
        };
        for func in &f.fns {
            for (rule, v) in [
                (Rule::TooLong, func.lines),
                (Rule::TooDeep, func.nesting),
                (Rule::TooManyParams, func.params),
                (Rule::TooComplex, func.cognitive),
            ] {
                push(rule, &func.name, func.line, v, reason_of(rule, &func.name).filter(|_| func.allowed.contains(&rule)));
            }
        }
        let frule = if f.is_test { Rule::TestFileTooLong } else { Rule::FileTooLong };
        push(frule, "*", 1, f.lines, reason_of(frule, ""));
        for (name, line, n) in &f.examples {
            push(Rule::ExamplesLong, name, *line, *n, reason_of(Rule::ExamplesLong, name));
        }
    }
    out
}

fn directive_error(path: &str, line: usize, msg: &str) -> String {
    format!("error[E1606]: {} at line {} of {}", msg, line, path)
}

/// The `error[E1606]` lines of the malformed `// allow:` directives of files given as (path, text), and nothing else: the
/// default package, whose limits are off, is checked for these only (lane 359, B-726).
pub fn directive_errors<'a>(files: impl Iterator<Item = (&'a str, &'a str)>) -> Vec<String> {
    let mut errors = Vec::new();
    for (path, text) in files {
        let mut m = FileMetrics::default();
        parse_directives(text, &mut m);
        errors.extend(m.bad_directives.iter().map(|(line, msg)| directive_error(path, *line, msg)));
    }
    errors
}

/// Lane 433 (B-940, DECISIONS 117.433 D4; B-1632): whether the rule of baseline entry `key` is off (level Allow) for
/// the package that owns the file in the key. The file is found among the measured `files` by its path relative to the
/// baseline's directory; an entry whose file is no longer measured (deleted) is stale (`false`), so it is reported as
/// `W1608` and dropped by `update`.
pub fn entry_rule_off(b: &Baseline, key: &str, files: &[FileMetrics], limits_of: &dyn Fn(&str) -> SizeLimits) -> bool {
    let Some((rule, rest)) = key.split_once(':') else { return false };
    let Some(rule) = Rule::from_name(rule) else { return false };
    let path = rest.rsplit_once(':').map_or(rest, |(p, _)| p);
    let Some(f) = files.iter().find(|f| b.rel(&f.path) == path) else {
        return false;
    };
    limits_of(&f.pkg).level[rule.idx()] == Level::Allow
}

/// Warnings and errors from the violations: allowed ones and baselined ones are silent. Also the directive errors
/// and the baseline entries that can shrink (an entry of a rule that is off is not one of them).
pub fn diagnostics(
    files: &[FileMetrics],
    vs: &mut [Violation],
    baseline: Option<&Baseline>,
    limits_of: &dyn Fn(&str) -> SizeLimits,
) -> (Vec<String>, Vec<String>) {
    let (mut warnings, mut errors) = (Vec::new(), Vec::new());
    for f in files {
        for (line, msg) in &f.bad_directives {
            errors.push(directive_error(&f.path, *line, msg));
        }
        for line in &f.orphan_directives {
            warnings.push(format!("warning[W1609]: the `// allow:` at line {} of {} is not directly above a function, so it allows nothing", line, f.path));
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    for v in vs.iter_mut() {
        if v.reason.is_some() {
            continue;
        }
        if let Some(b) = baseline {
            let k = v.key(b);
            seen.insert(k.clone());
            if b.entries.get(&k).is_some_and(|old| v.value <= *old) {
                v.baselined = true;
                continue;
            }
        }
        if v.level == Level::Deny {
            errors.push(v.message());
        } else {
            warnings.push(v.message());
        }
    }
    if let Some(b) = baseline {
        for (k, old) in &b.entries {
            if entry_rule_off(b, k, files, limits_of) {
                continue;
            }
            let now = vs.iter().find(|v| v.reason.is_none() && v.key(b) == *k).map(|v| v.value);
            match now {
                None => warnings.push(format!("warning[W1608]: baseline entry `{}` is fixed; run `caiman-proto --lint-baseline update` to shrink the baseline", k)),
                Some(n) if n < *old => warnings.push(format!("warning[W1608]: baseline entry `{}` improved from {} to {}; run `caiman-proto --lint-baseline update`", k, old, n)),
                _ => {}
            }
        }
    }
    (warnings, errors)
}

/// The shrunken baseline for `update`: refuses (Err) when a violation is new or larger than recorded. An entry for which
/// `rule_off` is true (see `entry_rule_off`) has no violation by design and stays as it was.
pub fn shrink_baseline(old: &Baseline, vs: &[Violation], rule_off: &dyn Fn(&str) -> bool) -> Result<Baseline, Vec<String>> {
    let mut next = Baseline { dir: old.dir.clone(), entries: BTreeMap::new() };
    let mut grown = Vec::new();
    for v in vs.iter().filter(|v| v.reason.is_none() && v.rule != Rule::ExamplesLong) {
        let k = v.key(old);
        match old.entries.get(&k) {
            Some(o) if v.value <= *o => {
                next.entries.insert(k, v.value);
            }
            Some(o) => grown.push(format!("{} grew from {} to {}", k, o, v.value)),
            None => grown.push(format!("{} is new ({})", k, v.value)),
        }
    }
    for (k, o) in old.entries.iter().filter(|(k, _)| rule_off(k)) {
        next.entries.entry(k.clone()).or_insert(*o);
    }
    if grown.is_empty() {
        Ok(next)
    } else {
        Err(grown)
    }
}

pub fn initial_baseline(dir: &str, vs: &[Violation]) -> Baseline {
    let mut b = Baseline { dir: dir.to_string(), entries: BTreeMap::new() };
    for v in vs.iter().filter(|v| v.reason.is_none() && v.rule != Rule::ExamplesLong) {
        b.entries.insert(v.key(&b.clone()), v.value);
    }
    b
}

// ---------- report ----------

fn percentile(sorted: &[usize], p: usize) -> usize {
    if sorted.is_empty() {
        return 0;
    }
    sorted[((sorted.len() - 1) * p).div_ceil(100)]
}

/// Distribution of the five metrics over the given files (calibration, docs/measurements/SIZE_CALIBRATION.md).
pub fn distribution(files: &[FileMetrics]) -> String {
    let mut cols: [(&str, Vec<usize>); 4] =
        [("fn lines", vec![]), ("nesting", vec![]), ("params", vec![]), ("cognitive", vec![])];
    let mut file_lines: Vec<usize> = Vec::new();
    let mut test_lines: Vec<usize> = Vec::new();
    let mut ex_lines: Vec<usize> = Vec::new();
    for f in files {
        for func in &f.fns {
            cols[0].1.push(func.lines);
            cols[1].1.push(func.nesting);
            cols[2].1.push(func.params);
            cols[3].1.push(func.cognitive);
        }
        if f.is_test { test_lines.push(f.lines) } else { file_lines.push(f.lines) }
        ex_lines.extend(f.examples.iter().map(|e| e.2));
    }
    let d = SizeLimits::default();
    let pass = files
        .iter()
        .flat_map(|f| &f.fns)
        .filter(|f| f.lines <= d.limit[0] && f.nesting <= d.limit[1] && f.params <= d.limit[2] && f.cognitive <= d.limit[3])
        .count();
    cols.iter_mut().for_each(|c| c.1.sort_unstable());
    file_lines.sort_unstable();
    test_lines.sort_unstable();
    ex_lines.sort_unstable();
    let mut s = format!("{:<12} {:>6} {:>5} {:>5} {:>5} {:>5} {:>5} {:>5}\n", "metric", "n", "p50", "p75", "p90", "p95", "p99", "max");
    let mut row = |name: &str, v: &[usize]| {
        s.push_str(&format!(
            "{:<12} {:>6} {:>5} {:>5} {:>5} {:>5} {:>5} {:>5}\n",
            name, v.len(), percentile(v, 50), percentile(v, 75), percentile(v, 90), percentile(v, 95), percentile(v, 99), v.last().copied().unwrap_or(0)
        ));
    };
    for (n, v) in &cols {
        row(n, v);
    }
    row("file lines", &file_lines);
    row("test file", &test_lines);
    row("examples", &ex_lines);
    let n = cols[0].1.len();
    s.push_str(&format!("functions passing all four function limits at the defaults: {} of {} ({:.1}%)\n", pass, n, 100.0 * pass as f64 / n.max(1) as f64));
    s
}

/// Text report: per package the counts per rule and the top offenders, then the exceptions and the baselined count.
pub fn report(files: &[FileMetrics], vs: &[Violation], baseline: Option<&Baseline>) -> String {
    let mut s = String::new();
    let mut pkgs: Vec<&str> = files.iter().map(|f| f.pkg.as_str()).collect();
    pkgs.sort_unstable();
    pkgs.dedup();
    for p in pkgs {
        let fs: Vec<&FileMetrics> = files.iter().filter(|f| f.pkg == p).collect();
        let nfn: usize = fs.iter().map(|f| f.fns.len()).sum();
        s.push_str(&format!("package {}: {} files, {} functions\n", p, fs.len(), nfn));
        let mine: Vec<&Violation> = vs.iter().filter(|v| v.pkg == p && v.reason.is_none()).collect();
        for r in RULES {
            let n = mine.iter().filter(|v| v.rule == r).count();
            s.push_str(&format!("  {:<20} {} over the limit\n", r.name(), n));
        }
        let mut top: Vec<&&Violation> = mine.iter().collect();
        top.sort_by(|a, b| (b.value * a.limit.max(1)).cmp(&(a.value * b.limit.max(1))).then(a.item.cmp(&b.item)));
        for v in top.iter().take(5) {
            s.push_str(&format!("  top: {} {}={} (limit {}) {}:{}\n", v.rule.name(), v.item, v.value, v.limit, v.path, v.line));
        }
        let ex: Vec<&Violation> = vs.iter().filter(|v| v.pkg == p && v.reason.is_some()).collect();
        for v in ex {
            s.push_str(&format!("  allowed: {} {} ({}) reason: {}\n", v.rule.name(), v.item, v.path, v.reason.as_deref().unwrap_or("")));
        }
    }
    let base = vs.iter().filter(|v| v.baselined).count();
    if baseline.is_some() {
        s.push_str(&format!("baselined violations: {}\n", base));
    }
    // A malformed `// allow:` is an error in every package, so the report names it (lane 359, B-726).
    for f in files {
        for (line, msg) in &f.bad_directives {
            s.push_str(&directive_error(&f.path, *line, msg));
            s.push('\n');
        }
    }
    s
}

#[cfg(test)]
mod directive_error_tests {
    use super::*;

    /// Lane 359 (B-726): `directive_errors` reports the malformed directives of a file and nothing else, with the same
    /// text as `diagnostics`.
    #[test]
    fn directive_errors_report_only_the_malformed_directives() {
        let body = "fn f() {\n    let x = 1;\n}\n";
        let text = format!("// allow: too_long\n{}// allow: too_long reason=\"ok\"\n{}// allow: nope reason=\"x\"\n", body, body);
        let errs = directive_errors([("a.cm", text.as_str()), ("b.cm", "fn h() {}\n")].into_iter());
        assert_eq!(errs.len(), 2, "{:?}", errs);
        assert!(errs[0].starts_with("error[E1606]: `// allow: too_long` needs a reason") && errs[0].ends_with("at line 1 of a.cm"), "{:?}", errs);
        assert!(errs[1].contains("unknown rule `nope`") && errs[1].contains("of a.cm"), "{:?}", errs);
        let m = measure("a.cm", "p", &text).unwrap();
        let (_, d) = diagnostics(&[m], &mut [], None, &|_| SizeLimits::default());
        assert_eq!(d, errs);
    }
}
