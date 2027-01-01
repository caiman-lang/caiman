//! Line- and trivia-preserving Caiman source formatter (`B-2531`; `docs/design/FRONT_END_DESIGN.md` section 3).
//!
//! Never inserts or deletes line breaks: line `L` of the input remains line `L` of the output,
//! every `//` / `//!` / `// allow:` / `// core:` comment and `import ...;` directive is preserved
//! verbatim, indentation uses canonical 4-space steps per open bracket depth, intra-line token
//! spacing is normalized safely, and a mandatory post-format lexer guard verifies 100% identical
//! `(Tok, line)` token streams before returning.

use crate::lexer::{self, Tok};
use crate::loader::{self, Directive};
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Debug, Clone, PartialEq, Eq)]
enum LTok<'a> {
    Ident(&'a str),
    Num(&'a str),
    Str(&'a str),
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Semi,
    ColonColon,
    Colon,
    DotDotEq,
    DotDot,
    Dot,
    FatArrow,
    ThinArrow,
    EqEq,
    NotEq,
    Le,
    Ge,
    Shl,
    Shr,
    Eq,
    AndAnd,
    OrOr,
    Lt,
    Gt,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Amp,
    Pipe,
    Caret,
    Bang,
    Tilde,
    Question,
    At,
}

impl<'a> LTok<'a> {
    fn as_str(&self) -> &'a str {
        match self {
            LTok::Ident(s) | LTok::Num(s) | LTok::Str(s) => s,
            LTok::LParen => "(",
            LTok::RParen => ")",
            LTok::LBrace => "{",
            LTok::RBrace => "}",
            LTok::LBracket => "[",
            LTok::RBracket => "]",
            LTok::Comma => ",",
            LTok::Semi => ";",
            LTok::ColonColon => "::",
            LTok::Colon => ":",
            LTok::DotDotEq => "..=",
            LTok::DotDot => "..",
            LTok::Dot => ".",
            LTok::FatArrow => "=>",
            LTok::ThinArrow => "->",
            LTok::EqEq => "==",
            LTok::NotEq => "!=",
            LTok::Le => "<=",
            LTok::Ge => ">=",
            LTok::Shl => "<<",
            LTok::Shr => ">>",
            LTok::Eq => "=",
            LTok::AndAnd => "&&",
            LTok::OrOr => "||",
            LTok::Lt => "<",
            LTok::Gt => ">",
            LTok::Plus => "+",
            LTok::Minus => "-",
            LTok::Star => "*",
            LTok::Slash => "/",
            LTok::Percent => "%",
            LTok::Amp => "&",
            LTok::Pipe => "|",
            LTok::Caret => "^",
            LTok::Bang => "!",
            LTok::Tilde => "~",
            LTok::Question => "?",
            LTok::At => "@",
        }
    }

    fn is_closer(&self) -> bool {
        matches!(self, LTok::RBrace | LTok::RParen | LTok::RBracket)
    }

    fn is_opener(&self) -> bool {
        matches!(self, LTok::LBrace | LTok::LParen | LTok::LBracket)
    }
}

/// Keywords after which `(`, `[`, or `-` starts an expression rather than a function call, indexing, or binary subtraction.
fn is_space_before_delim_kw(w: &str) -> bool {
    matches!(
        w,
        "let"
            | "var"
            | "if"
            | "else"
            | "while"
            | "for"
            | "in"
            | "match"
            | "return"
            | "check"
            | "discard"
            | "is"
            | "not"
            | "where"
            | "with"
            | "arena"
            | "budget"
            | "pub"
            | "fn"
            | "struct"
            | "enum"
            | "trait"
            | "sealed"
            | "impl"
            | "type"
            | "unique"
            | "own"
            | "borrow"
            | "dyn"
            | "spawn"
            | "test"
            | "examples"
            | "bench"
            | "static"
            | "registry"
            | "idempotent"
            | "par"
            | "select"
    )
}

/// Whether `tok` can end a value expression (so a following `-` is binary subtraction rather than unary negation).
fn can_end_value_expr(tok: &LTok<'_>) -> bool {
    match tok {
        LTok::Num(_) | LTok::Str(_) | LTok::RParen | LTok::RBracket | LTok::RBrace | LTok::Question => true,
        LTok::Ident(w) => !is_space_before_delim_kw(w),
        _ => false,
    }
}

fn is_binary_or_assign_op(tok: &LTok<'_>, is_unary_minus: bool) -> bool {
    if is_unary_minus {
        return false;
    }
    matches!(
        tok,
        LTok::Plus
            | LTok::Minus
            | LTok::Star
            | LTok::Slash
            | LTok::Percent
            | LTok::EqEq
            | LTok::NotEq
            | LTok::Lt
            | LTok::Le
            | LTok::Gt
            | LTok::Ge
            | LTok::Shl
            | LTok::Shr
            | LTok::AndAnd
            | LTok::OrOr
            | LTok::Amp
            | LTok::Pipe
            | LTok::Caret
            | LTok::Eq
            | LTok::FatArrow
            | LTok::ThinArrow
    )
}

/// Hard lexical maximal-munch guard: returns `true` whenever omitting whitespace between `left` and `right`
/// could cause `crate::lexer::lex` to fuse or alter token boundaries.
fn must_separate_lexically(left: &LTok<'_>, right: &LTok<'_>, after_right: Option<&LTok<'_>>) -> bool {
    let ls = left.as_str();
    let rs = right.as_str();
    let Some(lc) = ls.chars().last() else { return false };
    let Some(rc) = rs.chars().next() else { return false };
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    if is_word(lc) && is_word(rc) {
        return true;
    }
    // `1` + `.` + `2` would fuse into Float `1.2` if both spaces disappeared.
    if matches!(left, LTok::Num(n) if !n.contains('.'))
        && matches!(right, LTok::Dot)
        && matches!(after_right, Some(LTok::Num(m)) if m.as_bytes().first().is_some_and(u8::is_ascii_digit))
    {
        return true;
    }
    matches!(
        (lc, rc),
        ('=', '=' | '>')
            | ('!', '=')
            | ('<', '=' | '<')
            | ('>', '=' | '>')
            | ('&', '&')
            | ('|', '|')
            | ('.', '.')
            | (':', ':')
            | ('/', '/')
    )
}

fn needs_space_between(
    prev: &LTok<'_>,
    prev_unary_minus: bool,
    curr: &LTok<'_>,
    curr_unary_minus: bool,
    next: Option<&LTok<'_>>,
) -> bool {
    if must_separate_lexically(prev, curr, next) {
        return true;
    }
    // Empty delimiters: `()`, `[]`, `{}`
    if matches!(
        (prev, curr),
        (LTok::LParen, LTok::RParen) | (LTok::LBracket, LTok::RBracket) | (LTok::LBrace, LTok::RBrace)
    ) {
        return false;
    }
    // Inside `(...)` and `[...]`: no space after `(` / `[` or before `)` / `]`
    if matches!(prev, LTok::LParen | LTok::LBracket) || matches!(curr, LTok::RParen | LTok::RBracket) {
        return false;
    }
    // Inside non-empty `{ ... }`: space after `{` and before `}`
    if matches!(prev, LTok::LBrace) || matches!(curr, LTok::RBrace) {
        return true;
    }
    // Never space before `,`, `;`, `:`, `::`, `.`, `..`, `..=`, `?`
    if matches!(
        curr,
        LTok::Comma
            | LTok::Semi
            | LTok::Colon
            | LTok::ColonColon
            | LTok::Dot
            | LTok::DotDot
            | LTok::DotDotEq
            | LTok::Question
    ) {
        return false;
    }
    // Never space after `::`, `.`, `..`, `..=`
    if matches!(prev, LTok::ColonColon | LTok::Dot | LTok::DotDot | LTok::DotDotEq) {
        return false;
    }
    // Never space after prefix `!`, `~`, or unary `-` (unless followed by another `-` / `!`? `- -1` needs separation!)
    if matches!(prev, LTok::Bang | LTok::Tilde) {
        return false;
    }
    if prev_unary_minus {
        return matches!(curr, LTok::Minus);
    }
    // `@` attribute (`@foreign`) and region (`Rec@a`, `Cell[Leaf]@`)
    if matches!(prev, LTok::At) {
        return false;
    }
    if matches!(curr, LTok::At) {
        return !matches!(prev, LTok::Ident(_) | LTok::RBracket | LTok::RParen);
    }
    // Space after `,`, `;`, `:`
    if matches!(prev, LTok::Comma | LTok::Semi | LTok::Colon) {
        return true;
    }
    // Space before `{`
    if matches!(curr, LTok::LBrace) {
        return true;
    }
    // Binary and assignment/arrow operators: space on both sides
    if is_binary_or_assign_op(prev, prev_unary_minus) || is_binary_or_assign_op(curr, curr_unary_minus) {
        return true;
    }
    // Before `(`: space after keywords (`if (x)`, `let (a, b)`), no space for calls (`foo(x)`, `f()(x)`)
    if matches!(curr, LTok::LParen) {
        return match prev {
            LTok::Ident(w) => is_space_before_delim_kw(w),
            LTok::RParen | LTok::RBracket | LTok::Question => false,
            _ => true,
        };
    }
    // Before `[`: space after keywords (`return [1]`), no space for generics/indexing (`Vec[Int]`, `v[i]`)
    if matches!(curr, LTok::LBracket) {
        return match prev {
            LTok::Ident(w) => is_space_before_delim_kw(w),
            LTok::RParen | LTok::RBracket | LTok::Question => false,
            _ => true,
        };
    }
    // Unary `-`, `!`, `~`: space before unless handled above (`(`, `[`, `..`, `!`, `~`, `@`)
    if curr_unary_minus || matches!(curr, LTok::Bang | LTok::Tilde) {
        return true;
    }
    // After `}`, `)`, `]`, `?` before an identifier/literal/keyword (`} else`, `(a) is`)
    if matches!(prev, LTok::RBrace | LTok::RParen | LTok::RBracket | LTok::Question) {
        return true;
    }
    true
}

struct ScannedSegment<'a> {
    toks: Vec<LTok<'a>>,
    trailing_comment: Option<&'a str>,
    unclosed_str: Option<&'a str>,
}

/// Scans a single-line code segment (starting outside a string literal) into layout tokens,
/// an optional trailing `//...` comment, and an optional unclosed multi-line `"..."` string start.
fn scan_code_segment<'a>(seg: &'a str) -> ScannedSegment<'a> {
    let bytes = seg.as_bytes();
    let n = bytes.len();
    let mut toks = Vec::new();
    let mut trailing_comment = None;
    let mut unclosed_str = None;
    let mut i = 0usize;

    while i < n {
        let b = bytes[i];
        if b == b' ' || b == b'\t' || b == b'\r' {
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            trailing_comment = Some(&seg[i..]);
            break;
        }
        if b == b'"' {
            let start = i;
            i += 1;
            let mut closed = false;
            while i < n {
                if bytes[i] == b'\\' {
                    // Advance past `\` and the escaped UTF-8 char
                    i += 1;
                    if i < n {
                        let ch_len = seg[i..].chars().next().map_or(1, char::len_utf8);
                        i += ch_len;
                    }
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    closed = true;
                    break;
                }
                let ch_len = seg[i..].chars().next().map_or(1, char::len_utf8);
                i += ch_len;
            }
            if closed {
                toks.push(LTok::Str(&seg[start..i]));
            } else {
                unclosed_str = Some(&seg[start..]);
                break;
            }
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            toks.push(LTok::Ident(&seg[start..i]));
            continue;
        }
        if b.is_ascii_digit() {
            let start = i;
            if b == b'0' && matches!(bytes.get(i + 1), Some(b'x' | b'X')) {
                i += 2;
                while i < n && (bytes[i].is_ascii_hexdigit() || bytes[i] == b'_') {
                    i += 1;
                }
                toks.push(LTok::Num(&seg[start..i]));
                continue;
            }
            while i < n && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if bytes.get(i) == Some(&b'.') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
                i += 1;
                while i < n && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            if matches!(bytes.get(i), Some(b'e' | b'E')) {
                let mut k = i + 1;
                if matches!(bytes.get(k), Some(b'+' | b'-')) {
                    k += 1;
                }
                if bytes.get(k).is_some_and(u8::is_ascii_digit) {
                    while k < n && bytes[k].is_ascii_digit() {
                        k += 1;
                    }
                    i = k;
                }
            }
            toks.push(LTok::Num(&seg[start..i]));
            continue;
        }
        let b1 = bytes.get(i + 1).copied();
        let b2 = bytes.get(i + 2).copied();
        let (tok, len) = match (b, b1, b2) {
            (b'.', Some(b'.'), Some(b'=')) => (LTok::DotDotEq, 3),
            (b'.', Some(b'.'), _) => (LTok::DotDot, 2),
            (b'.', _, _) => (LTok::Dot, 1),
            (b'=', Some(b'='), _) => (LTok::EqEq, 2),
            (b'=', Some(b'>'), _) => (LTok::FatArrow, 2),
            (b'=', _, _) => (LTok::Eq, 1),
            (b'!', Some(b'='), _) => (LTok::NotEq, 2),
            (b'!', _, _) => (LTok::Bang, 1),
            (b'<', Some(b'='), _) => (LTok::Le, 2),
            (b'<', Some(b'<'), _) => (LTok::Shl, 2),
            (b'<', _, _) => (LTok::Lt, 1),
            (b'>', Some(b'='), _) => (LTok::Ge, 2),
            (b'>', Some(b'>'), _) => (LTok::Shr, 2),
            (b'>', _, _) => (LTok::Gt, 1),
            (b'-', Some(b'>'), _) => (LTok::ThinArrow, 2),
            (b'-', _, _) => (LTok::Minus, 1),
            (b'&', Some(b'&'), _) => (LTok::AndAnd, 2),
            (b'&', _, _) => (LTok::Amp, 1),
            (b'|', Some(b'|'), _) => (LTok::OrOr, 2),
            (b'|', _, _) => (LTok::Pipe, 1),
            (b':', Some(b':'), _) => (LTok::ColonColon, 2),
            (b':', _, _) => (LTok::Colon, 1),
            (b'(', _, _) => (LTok::LParen, 1),
            (b')', _, _) => (LTok::RParen, 1),
            (b'{', _, _) => (LTok::LBrace, 1),
            (b'}', _, _) => (LTok::RBrace, 1),
            (b'[', _, _) => (LTok::LBracket, 1),
            (b']', _, _) => (LTok::RBracket, 1),
            (b',', _, _) => (LTok::Comma, 1),
            (b';', _, _) => (LTok::Semi, 1),
            (b'+', _, _) => (LTok::Plus, 1),
            (b'*', _, _) => (LTok::Star, 1),
            (b'/', _, _) => (LTok::Slash, 1),
            (b'%', _, _) => (LTok::Percent, 1),
            (b'^', _, _) => (LTok::Caret, 1),
            (b'~', _, _) => (LTok::Tilde, 1),
            (b'?', _, _) => (LTok::Question, 1),
            (b'@', _, _) => (LTok::At, 1),
            _ => {
                let ch_len = seg[i..].chars().next().map_or(1, char::len_utf8);
                (LTok::Ident(&seg[i..i + ch_len]), ch_len)
            }
        };
        toks.push(tok);
        i += len;
    }

    ScannedSegment { toks, trailing_comment, unclosed_str }
}

/// Renders a slice of `LTok` with canonical intra-line spacing into `out`.
/// `after_value` indicates whether the token immediately preceding `toks[0]` on this line was a value-ending token
/// (for instance, the closing quote of a multi-line string literal).
fn render_tokens(out: &mut String, toks: &[LTok<'_>], mut prev_ended_value: bool) {
    let mut unary_flags = Vec::with_capacity(toks.len());
    for (idx, tok) in toks.iter().enumerate() {
        let is_unary = if matches!(tok, LTok::Minus) {
            if idx == 0 {
                !prev_ended_value
            } else {
                !can_end_value_expr(&toks[idx - 1])
            }
        } else {
            false
        };
        unary_flags.push(is_unary);
        prev_ended_value = can_end_value_expr(tok);
    }

    for (idx, tok) in toks.iter().enumerate() {
        if idx > 0 {
            let need_sp = needs_space_between(
                &toks[idx - 1],
                unary_flags[idx - 1],
                tok,
                unary_flags[idx],
                toks.get(idx + 1),
            );
            if need_sp {
                out.push(' ');
            }
        }
        out.push_str(tok.as_str());
    }
}

fn update_depth(depth: &mut usize, toks: &[LTok<'_>]) {
    for tok in toks {
        if tok.is_opener() {
            *depth += 1;
        } else if tok.is_closer() {
            *depth = depth.saturating_sub(1);
        }
    }
}

/// Replaces valid `import a.b;` directive lines with blank lines (matching `loader.rs`) and returns
/// `(directive_blanked_text, Vec<(line_number, Directive)>)`.
fn blank_import_directives(text: &str) -> (String, Vec<(usize, Directive)>) {
    let mut body = String::with_capacity(text.len() + 1);
    let mut directives = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx + 1;
        match loader::directive(line) {
            Ok(Some(d)) => {
                directives.push((line_no, d));
                body.push('\n');
            }
            _ => {
                body.push_str(line);
                body.push('\n');
            }
        }
    }
    (body, directives)
}

fn non_eof_pairs(text: &str) -> Result<Vec<(Tok, usize)>, String> {
    let toks = lexer::lex(text)?;
    Ok(toks.into_iter().filter(|t| t.tok != Tok::Eof).map(|t| (t.tok, t.line)).collect())
}

/// Formats Caiman source code while preserving 100% of line numbers, comments (`//`, `//!`, `// allow:`, `// core:`),
/// `import ...;` directives, and `(Tok, line)` lexer token streams.
pub fn format_source_line_preserving(src: &str) -> Result<String, String> {
    let normalized: Cow<'_, str> = if src.contains("\r\n") {
        Cow::Owned(src.replace("\r\n", "\n"))
    } else {
        Cow::Borrowed(src)
    };

    // 1. Pre-format lex check (on both directive-blanked and full normalized source).
    let (blanked_in, directives_in) = blank_import_directives(&normalized);
    let blanked_toks_in = non_eof_pairs(&blanked_in)?;
    let raw_toks_in = non_eof_pairs(&normalized)?;

    if normalized.is_empty() {
        return Ok(String::new());
    }

    // 2. Line-by-line trivia-preserving layout formatting.
    let mut out = String::with_capacity(normalized.len() + 16);
    let mut depth: usize = 0;
    let mut in_string = false;

    for raw_line in normalized.lines() {
        if in_string {
            // Find whether the multi-line string literal closes on this line.
            let bytes = raw_line.as_bytes();
            let mut i = 0usize;
            let mut closed_at = None;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 1;
                    if i < bytes.len() {
                        let ch_len = raw_line[i..].chars().next().map_or(1, char::len_utf8);
                        i += ch_len;
                    }
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    closed_at = Some(i);
                    break;
                }
                let ch_len = raw_line[i..].chars().next().map_or(1, char::len_utf8);
                i += ch_len;
            }
            match closed_at {
                None => {
                    // Entire line is inside a multi-line string: preserve every byte verbatim.
                    out.push_str(raw_line);
                    out.push('\n');
                    continue;
                }
                Some(end_idx) => {
                    in_string = false;
                    out.push_str(&raw_line[..end_idx]);
                    let rest_raw = &raw_line[end_idx..];
                    let rest_trimmed = rest_raw.trim_end_matches(|c| c == ' ' || c == '\t');
                    if !rest_trimmed.is_empty() {
                        let probe = scan_code_segment(rest_raw);
                        let seg = if probe.unclosed_str.is_some() {
                            probe
                        } else {
                            scan_code_segment(rest_trimmed)
                        };
                        if let Some(first) = seg.toks.first() {
                            let first_unary = false; // string literal ended a value expr
                            if needs_space_between(
                                &LTok::Str("\"\""),
                                false,
                                first,
                                first_unary,
                                seg.toks.get(1),
                            ) {
                                out.push(' ');
                            }
                        }
                        render_tokens(&mut out, &seg.toks, true);
                        update_depth(&mut depth, &seg.toks);
                        if let Some(unclosed) = seg.unclosed_str {
                            if let Some(last) = seg.toks.last() {
                                if needs_space_between(last, false, &LTok::Str("\"\""), false, None) {
                                    out.push(' ');
                                }
                            } else {
                                out.push(' ');
                            }
                            out.push_str(unclosed);
                            in_string = true;
                        } else if let Some(comment) = seg.trailing_comment {
                            out.push(' ');
                            out.push_str(comment);
                        }
                    }
                    out.push('\n');
                    continue;
                }
            }
        }

        let trimmed = raw_line.trim_matches(|c| c == ' ' || c == '\t');
        if trimmed.is_empty() {
            out.push('\n');
            continue;
        }
        if trimmed.starts_with("//") {
            for _ in 0..(depth * 4) {
                out.push(' ');
            }
            out.push_str(trimmed);
            out.push('\n');
            continue;
        }
        if matches!(loader::directive(trimmed), Ok(Some(_))) {
            for _ in 0..(depth * 4) {
                out.push(' ');
            }
            out.push_str(trimmed);
            out.push('\n');
            continue;
        }

        // Note: if `raw_line` opens an unclosed multi-line string literal at the end, preserve any
        // trailing horizontal whitespace inside that string literal!
        let left_trimmed = raw_line.trim_start_matches(|c| c == ' ' || c == '\t');
        let probe = scan_code_segment(left_trimmed);
        let seg = if probe.unclosed_str.is_some() {
            probe
        } else {
            scan_code_segment(trimmed)
        };

        let leading_closers = seg.toks.iter().take_while(|t| t.is_closer()).count();
        let line_depth = depth.saturating_sub(leading_closers);
        for _ in 0..(line_depth * 4) {
            out.push(' ');
        }

        render_tokens(&mut out, &seg.toks, false);
        update_depth(&mut depth, &seg.toks);

        if let Some(unclosed) = seg.unclosed_str {
            if let Some(last) = seg.toks.last() {
                let last_unary = matches!(last, LTok::Minus) && {
                    let k = seg.toks.len();
                    k == 1 || !can_end_value_expr(&seg.toks[k - 2])
                };
                if needs_space_between(last, last_unary, &LTok::Str("\"\""), false, None) {
                    out.push(' ');
                }
            }
            out.push_str(unclosed);
            in_string = true;
        } else if let Some(comment) = seg.trailing_comment {
            if !seg.toks.is_empty() {
                out.push(' ');
            }
            out.push_str(comment);
        }

        out.push('\n');
    }

    // 3. Mandatory post-format token-stream & line-count guard.
    if normalized.lines().count() != out.lines().count() {
        return Err("internal formatter error: line count changed during formatting".to_string());
    }
    let (blanked_out, directives_out) = blank_import_directives(&out);
    if directives_in != directives_out {
        return Err("internal formatter error: import directives changed during formatting".to_string());
    }
    let blanked_toks_out = non_eof_pairs(&blanked_out)
        .map_err(|e| format!("internal formatter error: formatted output failed lexing: {}", e))?;
    if blanked_toks_in != blanked_toks_out {
        return Err("internal formatter error: token stream drifted during formatting".to_string());
    }
    let raw_toks_out = non_eof_pairs(&out)
        .map_err(|e| format!("internal formatter error: formatted output failed raw lexing: {}", e))?;
    if raw_toks_in != raw_toks_out {
        return Err("internal formatter error: raw token stream drifted during formatting".to_string());
    }

    Ok(out)
}

/// Alias for `format_source_line_preserving` used by IDE/LSP formatting handlers.
pub fn format_source(src: &str) -> Result<String, String> {
    format_source_line_preserving(src)
}

const SKIP_DIRS: &[&str] = &[".git", "target", "scratch", ".caiman-cache"];
const FMT_USAGE: &str = "usage: caiman fmt [--check] [<paths...>]";

fn collect_cm_files(root: &Path, is_top: bool, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let md = if is_top {
        std::fs::metadata(root).map_err(|e| format!("cannot read {}: {}", root.display(), e))?
    } else {
        let smd = std::fs::symlink_metadata(root)
            .map_err(|e| format!("cannot read {}: {}", root.display(), e))?;
        if smd.file_type().is_symlink() {
            return Ok(());
        }
        smd
    };

    if md.is_file() {
        if is_top || root.extension().and_then(|e| e.to_str()) == Some("cm") {
            out.push(root.to_path_buf());
        }
        return Ok(());
    }
    if md.is_dir() {
        if !is_top {
            if let Some(name) = root.file_name().and_then(|n| n.to_str()) {
                if SKIP_DIRS.contains(&name) {
                    return Ok(());
                }
            }
        }
        let rd = std::fs::read_dir(root)
            .map_err(|e| format!("cannot read directory {}: {}", root.display(), e))?;
        let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
        entries.sort();
        for entry in entries {
            collect_cm_files(&entry, false, out)?;
        }
    }
    Ok(())
}

/// CLI entrypoint for `caiman fmt [--check] [<paths...>]`.
pub fn fmt_cli(args: &[String]) -> ExitCode {
    let mut check_only = false;
    let mut paths: Vec<PathBuf> = Vec::new();
    for a in args {
        match a.as_str() {
            "--check" => check_only = true,
            "-h" | "--help" => {
                println!("{}", FMT_USAGE);
                return ExitCode::SUCCESS;
            }
            s if s.starts_with('-') => {
                eprintln!("error: unknown `fmt` option `{}`\n{}", s, FMT_USAGE);
                return ExitCode::from(2);
            }
            _ => paths.push(PathBuf::from(a)),
        }
    }
    if paths.is_empty() {
        paths.push(PathBuf::from("."));
    }

    let mut files = Vec::new();
    for p in &paths {
        if let Err(msg) = collect_cm_files(p, true, &mut files) {
            eprintln!("error: {}", msg);
            return ExitCode::from(2);
        }
    }

    let mut unformatted = false;
    let mut had_error = false;
    for file in files {
        let raw = match std::fs::read_to_string(&file) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("error: cannot read {}: {}", file.display(), e);
                return ExitCode::from(2);
            }
        };
        let formatted = match format_source_line_preserving(&raw) {
            Ok(f) => f,
            Err(msg) => {
                eprintln!("{}: {}", file.display(), loader::fatal_line(&msg));
                had_error = true;
                continue;
            }
        };
        if raw != formatted {
            if check_only {
                eprintln!("{}", file.display());
                unformatted = true;
            } else if let Err(e) = std::fs::write(&file, formatted) {
                eprintln!("error: cannot write {}: {}", file.display(), e);
                return ExitCode::from(2);
            }
        }
    }

    if had_error || unformatted {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_lines_comments_directives_and_idempotence() {
        let src = "  import std.data;  \n//! doc { }\n// allow: x reason=\"y\"\n// core: id=a.b cost=O1 alloc=no syscalls=0 hot=none tune=none\npub fn f(a:Int,b:Int):Int{\nlet s = \"// { } \\\" [ ]\";  // tail\nif a<=b && b>=0 {\nreturn -1;\n}\na - b\n}\n";
        let f1 = format_source_line_preserving(src).expect("format");
        let f2 = format_source_line_preserving(&f1).expect("idempotent");
        assert_eq!(f1, f2);
        assert_eq!(src.lines().count(), f1.lines().count());
        assert!(f1.contains("    let s = \"// { } \\\" [ ]\"; // tail\n"));
        assert!(f1.contains("        return -1;\n"));
        assert!(f1.contains("    a - b\n"));
    }

    #[test]
    fn rejects_lex_errors_cleanly() {
        assert!(format_source_line_preserving("pub fn main() { let s = \"unterminated; }").is_err());
        assert!(format_source_line_preserving("pub fn main() { let s = \"\\q\"; }").is_err());
    }
}
