//! Column-accurate UTF-8/UTF-16 span mapping and error-recovering IDE AST builder.
//!
//! Converts `lexer::Token` char offsets into UTF-8 byte offsets and 1-based `(line, col)` /
//! 0-based LSP UTF-16 `(line, character)` coordinates without modifying `lexer.rs` or `parser.rs`.
//! Performs in-memory cursor-hole healing (`IdeHoleKind`) and item-level fallback recovery so
//! incomplete buffers remain analyzable with zero panics.

use crate::lexer::{lex, Tok, Token};
use crate::parser::{self, Program};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IdeSpan {
    pub start_byte: u32,
    pub end_byte: u32,
    pub line: u32,     // 1-based
    pub col: u16,      // 1-based UTF-8 char column
    pub end_line: u32, // 1-based
    pub end_col: u16,  // 1-based UTF-8 char column (exclusive end + 1)
}

#[derive(Clone, Debug)]
pub struct LineStarts {
    starts: Vec<u32>,
    len_bytes: u32,
    is_ascii: bool,
    char_checkpoints: Vec<(u32, u32)>, // (char_offset, byte_offset) every 64 chars when !is_ascii
}

impl LineStarts {
    pub fn new(src: &str) -> Self {
        let mut starts = vec![0u32];
        let bytes = src.as_bytes();
        for (i, &b) in bytes.iter().enumerate() {
            if b == b'\n' {
                starts.push((i + 1) as u32);
            }
        }
        let is_ascii = src.is_ascii();
        let mut char_checkpoints = Vec::new();
        if !is_ascii {
            for (char_idx, (byte_idx, _)) in src.char_indices().enumerate() {
                if char_idx % 64 == 0 {
                    char_checkpoints.push((char_idx as u32, byte_idx as u32));
                }
            }
        }
        Self {
            starts,
            len_bytes: src.len() as u32,
            is_ascii,
            char_checkpoints,
        }
    }

    fn snap_char_boundary(src: &str, byte_off: u32) -> usize {
        let mut b = (byte_off as usize).min(src.len());
        while b > 0 && !src.is_char_boundary(b) {
            b -= 1;
        }
        b
    }

    pub fn char_to_byte(&self, src: &str, char_off: usize) -> u32 {
        if self.is_ascii {
            return (char_off as u32).min(self.len_bytes);
        }
        let target = char_off as u32;
        let idx = self
            .char_checkpoints
            .partition_point(|&(c, _)| c <= target)
            .saturating_sub(1);
        let (base_c, base_b) = self.char_checkpoints.get(idx).copied().unwrap_or((0, 0));
        let rem = (target - base_c) as usize;
        let start = (base_b as usize).min(src.len());
        if let Some((rel_b, _)) = src[start..].char_indices().nth(rem) {
            (start + rel_b) as u32
        } else {
            self.len_bytes
        }
    }

    #[allow(dead_code)]
    pub fn byte_to_char(&self, src: &str, byte_off: u32) -> usize {
        let b = Self::snap_char_boundary(src, byte_off);
        if self.is_ascii {
            return b;
        }
        let target = b as u32;
        let idx = self
            .char_checkpoints
            .partition_point(|&(_, byte)| byte <= target)
            .saturating_sub(1);
        let (base_c, base_b) = self.char_checkpoints.get(idx).copied().unwrap_or((0, 0));
        let start = (base_b as usize).min(b);
        base_c as usize + src[start..b].chars().count()
    }

    #[allow(dead_code)]
    pub fn token_span(&self, src: &str, tok: &Token) -> IdeSpan {
        let sb = self.char_to_byte(src, tok.start);
        let eb = self.char_to_byte(src, tok.end).max(sb);
        self.span_of(src, sb, eb)
    }

    fn line_bounds(&self, src: &str, line_idx: usize) -> (usize, usize) {
        let start = self
            .starts
            .get(line_idx)
            .copied()
            .unwrap_or(self.len_bytes) as usize;
        let raw_end = self
            .starts
            .get(line_idx + 1)
            .copied()
            .unwrap_or(self.len_bytes) as usize;
        let end = if raw_end > start && src.as_bytes().get(raw_end - 1) == Some(&b'\n') {
            raw_end - 1
        } else {
            raw_end
        };
        (start.min(src.len()), end.min(src.len()))
    }

    pub fn byte_to_line_col(&self, src: &str, byte: u32) -> (u32, u16) {
        let b = Self::snap_char_boundary(src, byte);
        let line_idx = self
            .starts
            .partition_point(|&s| (s as usize) <= b)
            .saturating_sub(1);
        let line_start = self.starts.get(line_idx).copied().unwrap_or(0) as usize;
        let line_start = line_start.min(b);
        let col0 = if self.is_ascii {
            b - line_start
        } else {
            src[line_start..b].chars().count()
        };
        let line1 = (line_idx + 1) as u32;
        let col1 = (col0 + 1).min(u16::MAX as usize) as u16;
        (line1, col1)
    }

    pub fn line_col_to_byte(&self, src: &str, line: u32, col: u16) -> u32 {
        let line_idx = line.saturating_sub(1) as usize;
        if line_idx >= self.starts.len() {
            return self.len_bytes;
        }
        let (start, end) = self.line_bounds(src, line_idx);
        let target_col0 = col.saturating_sub(1) as usize;
        if self.is_ascii {
            return (start + target_col0).min(end) as u32;
        }
        if let Some((rel_b, _)) = src[start..end].char_indices().nth(target_col0) {
            (start + rel_b) as u32
        } else {
            end as u32
        }
    }

    #[allow(dead_code)]
    pub fn lsp_to_byte(&self, src: &str, line0: u32, utf16_col0: u32) -> u32 {
        let line_idx = line0 as usize;
        if line_idx >= self.starts.len() {
            return self.len_bytes;
        }
        let (start, end) = self.line_bounds(src, line_idx);
        if self.is_ascii {
            return (start + utf16_col0 as usize).min(end) as u32;
        }
        let mut units = 0u32;
        for (rel_b, ch) in src[start..end].char_indices() {
            if units >= utf16_col0 {
                return (start + rel_b) as u32;
            }
            units += ch.len_utf16() as u32;
        }
        end as u32
    }

    pub fn byte_to_lsp(&self, src: &str, byte: u32) -> (u32, u32) {
        let b = Self::snap_char_boundary(src, byte);
        let line_idx = self
            .starts
            .partition_point(|&s| (s as usize) <= b)
            .saturating_sub(1);
        let line_start = self
            .starts
            .get(line_idx)
            .copied()
            .unwrap_or(0) as usize;
        let line_start = line_start.min(b);
        let utf16_col0 = if self.is_ascii {
            (b - line_start) as u32
        } else {
            src[line_start..b].chars().map(|c| c.len_utf16() as u32).sum()
        };
        (line_idx as u32, utf16_col0)
    }

    pub fn span_of(&self, src: &str, start_byte: u32, end_byte: u32) -> IdeSpan {
        let sb = Self::snap_char_boundary(src, start_byte) as u32;
        let eb = (Self::snap_char_boundary(src, end_byte) as u32).max(sb);
        let (line, col) = self.byte_to_line_col(src, sb);
        let (end_line, end_col) = self.byte_to_line_col(src, eb);
        IdeSpan {
            start_byte: sb,
            end_byte: eb,
            line,
            col,
            end_line,
            end_col,
        }
    }

    pub fn line_span(&self, src: &str, line1: u32) -> IdeSpan {
        let line_idx = line1.saturating_sub(1) as usize;
        if line_idx >= self.starts.len() {
            return self.span_of(src, self.len_bytes, self.len_bytes);
        }
        let (start, end) = self.line_bounds(src, line_idx);
        self.span_of(src, start as u32, end as u32)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AstNodeSpan {
    pub kind: &'static str, // "fn" | "struct" | "enum" | "trait" | "impl" | "match" | "struct_lit" | "let" | "var" | "call" | "method"
    pub name: String,
    pub span: IdeSpan,
    pub body_close_byte: Option<u32>, // byte offset right before closing `}` for match/struct insertion
}

#[derive(Clone, Debug)]
struct RawTok {
    tok: Tok,
    start_byte: u32,
    end_byte: u32,
}

/// Tokenizes `src` via `lexer::lex` when valid, or falls back to a resilient scanner on
/// incomplete/malformed buffers so span indexing never fails or panics.
fn tokenize_with_bytes(src: &str, ls: &LineStarts) -> Vec<RawTok> {
    if let Ok(toks) = lex(src) {
        return toks
            .into_iter()
            .filter(|t| !matches!(t.tok, Tok::Eof))
            .map(|t| {
                let sb = ls.char_to_byte(src, t.start);
                let eb = ls.char_to_byte(src, t.end).max(sb);
                RawTok {
                    tok: t.tok,
                    start_byte: sb,
                    end_byte: eb,
                }
            })
            .collect();
    }
    resilient_scan(src)
}

fn resilient_scan(src: &str) -> Vec<RawTok> {
    let mut out = Vec::new();
    let bytes = src.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            out.push(RawTok {
                tok: Tok::Ident(src[start..i].to_string()),
                start_byte: start as u32,
                end_byte: i as u32,
            });
            continue;
        }
        if b.is_ascii_digit() {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let val = src[start..i].parse::<i64>().unwrap_or(0);
            out.push(RawTok {
                tok: Tok::Int(val),
                start_byte: start as u32,
                end_byte: i as u32,
            });
            continue;
        }
        if b == b'"' {
            let start = i;
            i += 1;
            let mut s = String::new();
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    let ch = src[i..].chars().next().unwrap_or('\0');
                    s.push(ch);
                    i += ch.len_utf8();
                }
            }
            out.push(RawTok {
                tok: Tok::Str(s),
                start_byte: start as u32,
                end_byte: i as u32,
            });
            continue;
        }
        if b >= 0x80 {
            let ch = src[i..].chars().next().unwrap_or('\0');
            i += ch.len_utf8().max(1);
            continue;
        }
        let two = bytes.get(i + 1).copied();
        let (tok, len) = match (b, two) {
            (b'=', Some(b'=')) => (Tok::EqEq, 2),
            (b'=', Some(b'>')) => (Tok::FatArrow, 2),
            (b'!', Some(b'=')) => (Tok::NotEq, 2),
            (b'=', _) => (Tok::Eq, 1),
            (b'!', _) => (Tok::Bang, 1),
            (b'<', Some(b'=')) => (Tok::Le, 2),
            (b'<', Some(b'<')) => (Tok::Shl, 2),
            (b'<', _) => (Tok::Lt, 1),
            (b'>', Some(b'=')) => (Tok::Ge, 2),
            (b'>', Some(b'>')) => (Tok::Shr, 2),
            (b'>', _) => (Tok::Gt, 1),
            (b'&', Some(b'&')) => (Tok::AndAnd, 2),
            (b'&', _) => (Tok::Amp, 1),
            (b'|', Some(b'|')) => (Tok::OrOr, 2),
            (b'|', _) => (Tok::Pipe, 1),
            (b'^', _) => (Tok::Caret, 1),
            (b'~', _) => (Tok::Tilde, 1),
            (b'%', _) => (Tok::Percent, 1),
            (b'.', Some(b'.')) => (Tok::DotDot, 2),
            (b'(', _) => (Tok::LParen, 1),
            (b')', _) => (Tok::RParen, 1),
            (b'{', _) => (Tok::LBrace, 1),
            (b'}', _) => (Tok::RBrace, 1),
            (b'[', _) => (Tok::LBracket, 1),
            (b']', _) => (Tok::RBracket, 1),
            (b',', _) => (Tok::Comma, 1),
            (b':', Some(b':')) => (Tok::ColonColon, 2),
            (b':', _) => (Tok::Colon, 1),
            (b'.', _) => (Tok::Dot, 1),
            (b';', _) => (Tok::Semi, 1),
            (b'+', _) => (Tok::Plus, 1),
            (b'-', _) => (Tok::Minus, 1),
            (b'*', _) => (Tok::Star, 1),
            (b'/', _) => (Tok::Slash, 1),
            (b'?', _) => (Tok::Question, 1),
            (b'@', _) => (Tok::At, 1),
            _ => {
                i += 1;
                continue;
            }
        };
        out.push(RawTok {
            tok,
            start_byte: i as u32,
            end_byte: (i + len) as u32,
        });
        i += len;
    }
    out
}

fn tok_ident(t: &RawTok) -> Option<&str> {
    match &t.tok {
        Tok::Ident(s) => Some(s.as_str()),
        _ => None,
    }
}

fn find_matching_brace(toks: &[RawTok], open_idx: usize) -> Option<usize> {
    if !matches!(toks.get(open_idx).map(|t| &t.tok), Some(Tok::LBrace)) {
        return None;
    }
    let mut depth = 0usize;
    for (idx, t) in toks.iter().enumerate().skip(open_idx) {
        match t.tok {
            Tok::LBrace => depth += 1,
            Tok::RBrace => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
    }
    None
}

fn find_next_brace_on_header(toks: &[RawTok], from: usize) -> Option<usize> {
    let mut paren = 0usize;
    let mut bracket = 0usize;
    for (idx, t) in toks.iter().enumerate().skip(from) {
        match t.tok {
            Tok::LParen => paren += 1,
            Tok::RParen => paren = paren.saturating_sub(1),
            Tok::LBracket => bracket += 1,
            Tok::RBracket => bracket = bracket.saturating_sub(1),
            Tok::LBrace if paren == 0 && bracket == 0 => return Some(idx),
            Tok::Semi if paren == 0 && bracket == 0 => return None,
            _ => {}
        }
    }
    None
}

fn is_control_or_decl_kw(w: &str) -> bool {
    matches!(
        w,
        "fn" | "pub"
            | "struct"
            | "enum"
            | "trait"
            | "sealed"
            | "impl"
            | "resource"
            | "unique"
            | "if"
            | "else"
            | "while"
            | "match"
            | "try"
            | "with"
            | "arena"
            | "select"
            | "for"
            | "test"
            | "examples"
            | "bench"
            | "registry"
            | "static"
            | "on_unwind"
    )
}

fn looks_like_struct_lit_body(toks: &[RawTok], lbrace_idx: usize) -> bool {
    let Some(next) = toks.get(lbrace_idx + 1) else {
        return false;
    };
    if matches!(next.tok, Tok::RBrace) {
        return true;
    }
    if tok_ident(next).is_some() && matches!(toks.get(lbrace_idx + 2).map(|t| &t.tok), Some(Tok::Colon)) {
        return true;
    }
    false
}

/// Tokenizes `src` via `lexer::lex` and converts `Token.start`/`end` char offsets to UTF-8 byte spans
/// via `LineStarts` to locate declarations, `match`/`struct_lit` closing braces, and identifier
/// occurrences safely on arbitrary UTF-8.
pub fn index_ast_spans(src: &str) -> Vec<AstNodeSpan> {
    let ls = LineStarts::new(src);
    let toks = tokenize_with_bytes(src, &ls);
    let mut nodes = Vec::new();
    let mut i = 0usize;
    while i < toks.len() {
        let Some(w) = tok_ident(&toks[i]) else {
            if matches!(toks[i].tok, Tok::Dot) {
                if let (Some(mname), Some(lp)) = (
                    toks.get(i + 1).and_then(tok_ident),
                    toks.get(i + 2).map(|t| &t.tok),
                ) {
                    if matches!(lp, Tok::LParen) {
                        nodes.push(AstNodeSpan {
                            kind: "method",
                            name: mname.to_string(),
                            span: ls.span_of(src, toks[i + 1].start_byte, toks[i + 1].end_byte),
                            body_close_byte: None,
                        });
                    }
                }
            }
            i += 1;
            continue;
        };

        match w {
            "fn" => {
                if let Some(name) = toks.get(i + 1).and_then(tok_ident) {
                    let close_idx = find_next_brace_on_header(&toks, i + 2)
                        .and_then(|lb| find_matching_brace(&toks, lb));
                    let end_byte = close_idx
                        .map(|ci| toks[ci].end_byte)
                        .unwrap_or(toks[i + 1].end_byte);
                    nodes.push(AstNodeSpan {
                        kind: "fn",
                        name: name.to_string(),
                        span: ls.span_of(src, toks[i].start_byte, end_byte),
                        body_close_byte: close_idx.map(|ci| toks[ci].start_byte),
                    });
                }
                i += 1;
            }
            "struct" => {
                if let Some(name) = toks.get(i + 1).and_then(tok_ident) {
                    let close_idx = find_next_brace_on_header(&toks, i + 2)
                        .and_then(|lb| find_matching_brace(&toks, lb));
                    let end_byte = close_idx
                        .map(|ci| toks[ci].end_byte)
                        .unwrap_or(toks[i + 1].end_byte);
                    nodes.push(AstNodeSpan {
                        kind: "struct",
                        name: name.to_string(),
                        span: ls.span_of(src, toks[i].start_byte, end_byte),
                        body_close_byte: close_idx.map(|ci| toks[ci].start_byte),
                    });
                }
                i += 1;
            }
            "unique" | "resource" if toks.get(i + 1).and_then(tok_ident) == Some("type") => {
                if let Some(name) = toks.get(i + 2).and_then(tok_ident) {
                    let close_idx = find_next_brace_on_header(&toks, i + 3)
                        .and_then(|lb| find_matching_brace(&toks, lb));
                    let end_byte = close_idx
                        .map(|ci| toks[ci].end_byte)
                        .unwrap_or(toks[i + 2].end_byte);
                    nodes.push(AstNodeSpan {
                        kind: "struct",
                        name: name.to_string(),
                        span: ls.span_of(src, toks[i].start_byte, end_byte),
                        body_close_byte: close_idx.map(|ci| toks[ci].start_byte),
                    });
                }
                i += 1;
            }
            "enum" => {
                if let Some(name) = toks.get(i + 1).and_then(tok_ident) {
                    let close_idx = find_next_brace_on_header(&toks, i + 2)
                        .and_then(|lb| find_matching_brace(&toks, lb));
                    let end_byte = close_idx
                        .map(|ci| toks[ci].end_byte)
                        .unwrap_or(toks[i + 1].end_byte);
                    nodes.push(AstNodeSpan {
                        kind: "enum",
                        name: name.to_string(),
                        span: ls.span_of(src, toks[i].start_byte, end_byte),
                        body_close_byte: close_idx.map(|ci| toks[ci].start_byte),
                    });
                }
                i += 1;
            }
            "trait" => {
                if let Some(name) = toks.get(i + 1).and_then(tok_ident) {
                    let close_idx = find_next_brace_on_header(&toks, i + 2)
                        .and_then(|lb| find_matching_brace(&toks, lb));
                    let end_byte = close_idx
                        .map(|ci| toks[ci].end_byte)
                        .unwrap_or(toks[i + 1].end_byte);
                    nodes.push(AstNodeSpan {
                        kind: "trait",
                        name: name.to_string(),
                        span: ls.span_of(src, toks[i].start_byte, end_byte),
                        body_close_byte: close_idx.map(|ci| toks[ci].start_byte),
                    });
                }
                i += 1;
            }
            "impl" => {
                if let Some(lb) = find_next_brace_on_header(&toks, i + 1) {
                    let close_idx = find_matching_brace(&toks, lb);
                    let end_byte = close_idx
                        .map(|ci| toks[ci].end_byte)
                        .unwrap_or(toks[lb].end_byte);
                    let name: String = toks[i + 1..lb]
                        .iter()
                        .filter_map(tok_ident)
                        .collect::<Vec<_>>()
                        .join(" ");
                    nodes.push(AstNodeSpan {
                        kind: "impl",
                        name,
                        span: ls.span_of(src, toks[i].start_byte, end_byte),
                        body_close_byte: close_idx.map(|ci| toks[ci].start_byte),
                    });
                }
                i += 1;
            }
            "match" => {
                if let Some(lb) = find_next_brace_on_header(&toks, i + 1) {
                    let close_idx = find_matching_brace(&toks, lb);
                    let end_byte = close_idx
                        .map(|ci| toks[ci].end_byte)
                        .unwrap_or(toks[lb].end_byte);
                    let scrut_start = toks.get(i + 1).map(|t| t.start_byte).unwrap_or(toks[i].end_byte);
                    let scrut_end = toks[lb].start_byte;
                    let scrut = src
                        .get(scrut_start as usize..scrut_end as usize)
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    nodes.push(AstNodeSpan {
                        kind: "match",
                        name: scrut,
                        span: ls.span_of(src, toks[i].start_byte, end_byte),
                        body_close_byte: close_idx.map(|ci| toks[ci].start_byte),
                    });
                }
                i += 1;
            }
            "let" => {
                if let Some(name) = toks.get(i + 1).and_then(tok_ident) {
                    nodes.push(AstNodeSpan {
                        kind: "let",
                        name: name.to_string(),
                        span: ls.span_of(src, toks[i + 1].start_byte, toks[i + 1].end_byte),
                        body_close_byte: None,
                    });
                }
                i += 1;
            }
            "var" => {
                // Distinguish `var x = ...` from `x: var T`
                let prev_is_colon_or_punct = i > 0
                    && matches!(
                        toks[i - 1].tok,
                        Tok::Colon | Tok::LParen | Tok::Comma | Tok::LBracket | Tok::Lt
                    );
                if !prev_is_colon_or_punct {
                    if let Some(name) = toks.get(i + 1).and_then(tok_ident) {
                        nodes.push(AstNodeSpan {
                            kind: "var",
                            name: name.to_string(),
                            span: ls.span_of(src, toks[i + 1].start_byte, toks[i + 1].end_byte),
                            body_close_byte: None,
                        });
                    }
                }
                i += 1;
            }
            _ => {
                let prev_is_dot = i > 0 && matches!(toks[i - 1].tok, Tok::Dot);
                let prev_is_fn = i > 0 && tok_ident(&toks[i - 1]) == Some("fn");
                let prev_is_decl = i > 0
                    && matches!(
                        tok_ident(&toks[i - 1]),
                        Some("struct" | "enum" | "trait" | "type" | "for" | "impl")
                    );
                if !prev_is_dot
                    && !prev_is_fn
                    && !is_control_or_decl_kw(w)
                    && matches!(toks.get(i + 1).map(|t| &t.tok), Some(Tok::LParen))
                {
                    nodes.push(AstNodeSpan {
                        kind: "call",
                        name: w.to_string(),
                        span: ls.span_of(src, toks[i].start_byte, toks[i].end_byte),
                        body_close_byte: None,
                    });
                } else if !prev_is_decl
                    && !is_control_or_decl_kw(w)
                    && w.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                    && matches!(toks.get(i + 1).map(|t| &t.tok), Some(Tok::LBrace))
                    && looks_like_struct_lit_body(&toks, i + 1)
                {
                    let close_idx = find_matching_brace(&toks, i + 1);
                    let end_byte = close_idx
                        .map(|ci| toks[ci].end_byte)
                        .unwrap_or(toks[i + 1].end_byte);
                    nodes.push(AstNodeSpan {
                        kind: "struct_lit",
                        name: w.to_string(),
                        span: ls.span_of(src, toks[i].start_byte, end_byte),
                        body_close_byte: close_idx.map(|ci| toks[ci].start_byte),
                    });
                }
                i += 1;
            }
        }
    }
    nodes
}

fn is_ascii_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

pub fn ident_at_byte(src: &str, byte_off: usize) -> Option<(String, IdeSpan)> {
    let ls = LineStarts::new(src);
    let mut b = LineStarts::snap_char_boundary(src, byte_off.min(src.len()) as u32);
    let bytes = src.as_bytes();
    if b == bytes.len() || !is_ascii_ident_byte(bytes[b]) {
        if b > 0 && is_ascii_ident_byte(bytes[b - 1]) {
            b -= 1;
        } else {
            return None;
        }
    }
    let mut start = b;
    while start > 0 && is_ascii_ident_byte(bytes[start - 1]) {
        start -= 1;
    }
    let mut end = b + 1;
    while end < bytes.len() && is_ascii_ident_byte(bytes[end]) {
        end += 1;
    }
    let word = src.get(start..end)?;
    let first = word.as_bytes().first().copied()?;
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return None;
    }
    Some((word.to_string(), ls.span_of(src, start as u32, end as u32)))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IdeHoleKind {
    Dot { base_expr: String },
    Path { prefix: String },
    Variant { scrutinee_expr: String, covered_variants: Vec<String> },
    Field { type_name: String, filled_fields: Vec<String> },
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct IdeHole {
    pub kind: IdeHoleKind,
    pub span: IdeSpan,
    pub enclosing_fn: Option<String>,
    pub expected_type: Option<String>,
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct IdeParseResult {
    pub healed_src: String,
    pub prog: Option<Program>,
    pub hole: Option<IdeHole>,
    pub line_starts: LineStarts,
    pub parse_errors: Vec<(IdeSpan, String)>,
}

/// Replaces `import ...;` lines with equal-length spaces so byte offsets remain aligned and
/// `parser::parse_at` can parse multi-file `.cm` buffers directly.
pub(crate) fn blank_import_directives(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut item_seen = false;
    for chunk in src.split_inclusive('\n') {
        let (line, nl) = if let Some(s) = chunk.strip_suffix('\n') {
            (s, "\n")
        } else {
            (chunk, "")
        };
        let t = line.trim();
        let is_import = !item_seen && t.starts_with("import") && t.get(6..7).is_some_and(|c| c.starts_with(char::is_whitespace));
        if is_import {
            for _ in 0..line.len() {
                out.push(' ');
            }
            out.push_str(nl);
        } else {
            if !t.is_empty() && !t.starts_with("//") {
                item_seen = true;
            }
            out.push_str(chunk);
        }
    }
    out
}

fn find_enclosing_fn(src: &str, cursor_byte: usize) -> Option<String> {
    let nodes = index_ast_spans(src);
    let mut best: Option<&AstNodeSpan> = None;
    for n in &nodes {
        if n.kind == "fn" {
            let sb = n.span.start_byte as usize;
            let eb = n.span.end_byte as usize;
            if sb <= cursor_byte && (cursor_byte <= eb || n.body_close_byte.is_none()) {
                best = Some(n);
            }
        }
    }
    best.map(|b| b.name.clone())
}

fn extract_base_expr_before_dot(prefix: &str) -> String {
    let bytes = prefix.as_bytes();
    let mut end = bytes.len();
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    let mut i = end;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    while i > 0 {
        let b = bytes[i - 1];
        match b {
            b')' => paren += 1,
            b'(' => {
                if paren == 0 {
                    break;
                }
                paren -= 1;
            }
            b']' => bracket += 1,
            b'[' => {
                if bracket == 0 {
                    break;
                }
                bracket -= 1;
            }
            _ if paren > 0 || bracket > 0 => {}
            b'.' | b':' => {
                // Allow chained `a.b` or `E::V`
            }
            _ if is_ascii_ident_byte(b) => {}
            _ => break,
        }
        i -= 1;
    }
    prefix[i..end].trim().to_string()
}

fn extract_covered_variants(arm_src: &str) -> Vec<String> {
    let mut covered = Vec::new();
    // Only consider completed/headed arms (segments containing `=>` at depth 0)
    let ls = LineStarts::new(arm_src);
    let toks = tokenize_with_bytes(arm_src, &ls);
    let mut depth = 0usize;
    let mut arm_start_idx = 0usize;
    let mut arm_has_arrow = false;
    let mut segments: Vec<&[RawTok]> = Vec::new();
    for (idx, t) in toks.iter().enumerate() {
        match t.tok {
            Tok::LBrace | Tok::LParen | Tok::LBracket => depth += 1,
            Tok::RBrace | Tok::RParen | Tok::RBracket => depth = depth.saturating_sub(1),
            Tok::FatArrow if depth == 0 => {
                arm_has_arrow = true;
            }
            Tok::Comma if depth == 0 => {
                if arm_has_arrow {
                    segments.push(&toks[arm_start_idx..idx]);
                }
                arm_start_idx = idx + 1;
                arm_has_arrow = false;
            }
            _ => {}
        }
    }
    if arm_has_arrow && arm_start_idx < toks.len() {
        segments.push(&toks[arm_start_idx..]);
    }

    for seg in segments {
        let mut s_depth = 0usize;
        let mut i = 0usize;
        while i < seg.len() {
            match seg[i].tok {
                Tok::FatArrow if s_depth == 0 => break,
                Tok::LBrace | Tok::LParen | Tok::LBracket => {
                    s_depth += 1;
                    i += 1;
                }
                Tok::RBrace | Tok::RParen | Tok::RBracket => {
                    s_depth = s_depth.saturating_sub(1);
                    i += 1;
                }
                Tok::Ident(ref name) if s_depth == 0 => {
                    if matches!(seg.get(i + 1).map(|t| &t.tok), Some(Tok::ColonColon)) {
                        if let Some(vname) = seg.get(i + 2).and_then(tok_ident) {
                            if !covered.iter().any(|c| c == vname) {
                                covered.push(vname.to_string());
                            }
                            i += 3;
                            continue;
                        }
                    } else if name != "_" {
                        let is_variant_like = name.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                            || matches!(seg.get(i + 1).map(|t| &t.tok), Some(Tok::LParen));
                        if is_variant_like && !covered.iter().any(|c| c == name) {
                            covered.push(name.clone());
                        }
                    }
                    i += 1;
                }
                _ => i += 1,
            }
        }
    }
    covered
}

fn extract_filled_fields(body_src: &str) -> Vec<String> {
    let mut filled = Vec::new();
    let ls = LineStarts::new(body_src);
    let toks = tokenize_with_bytes(body_src, &ls);
    let mut depth = 0usize;
    let mut i = 0usize;
    while i < toks.len() {
        match toks[i].tok {
            Tok::LBrace | Tok::LParen | Tok::LBracket => depth += 1,
            Tok::RBrace | Tok::RParen | Tok::RBracket => depth = depth.saturating_sub(1),
            Tok::Ident(ref name) if depth == 0 => {
                if matches!(toks.get(i + 1).map(|t| &t.tok), Some(Tok::Colon)) {
                    if !filled.iter().any(|f| f == name) {
                        filled.push(name.clone());
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    filled
}

fn cursor_in_comment_or_str(src: &str, cursor_byte: usize) -> bool {
    let prefix = &src[..cursor_byte.min(src.len())];
    let last_line = prefix.rsplit('\n').next().unwrap_or(prefix);
    let mut in_str = false;
    let mut escaped = false;
    let bytes = last_line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if in_str {
            if escaped {
                escaped = false;
            } else if bytes[i] == b'\\' {
                escaped = true;
            } else if bytes[i] == b'"' {
                in_str = false;
            }
        } else if bytes[i] == b'"' {
            in_str = true;
        } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            return true;
        }
        i += 1;
    }
    in_str
}

/// Detects the innermost IDE hole at `cursor_byte`, returning `(hole, replace_start, replace_end, replacement)`
/// for in-memory healing.
fn detect_hole(src: &str, cursor_byte: usize, ls: &LineStarts) -> Option<(IdeHole, usize, usize, String)> {
    let c = LineStarts::snap_char_boundary(src, cursor_byte as u32);
    let prefix = &src[..c];
    let enclosing_fn = find_enclosing_fn(src, c);
    let in_comment = cursor_in_comment_or_str(src, c);

    // Strip any trailing partial identifier at cursor when checking for `.` / `::`
    let mut ident_start = c;
    while ident_start > 0 && is_ascii_ident_byte(prefix.as_bytes()[ident_start - 1]) {
        ident_start -= 1;
    }
    let before_ident = &prefix[..ident_start];
    let trimmed_before = before_ident.trim_end_matches(|ch: char| ch == ' ' || ch == '\t');

    if !in_comment {
        // 1. Path hole: `Enum::` or `Enum::part`
        if let Some(before_cc) = trimmed_before.strip_suffix("::") {
            let mut p_start = before_cc.len();
            while p_start > 0 && is_ascii_ident_byte(before_cc.as_bytes()[p_start - 1]) {
                p_start -= 1;
            }
            let p_name = before_cc[p_start..].trim().to_string();
            if !p_name.is_empty() {
                let hole = IdeHole {
                    kind: IdeHoleKind::Path { prefix: p_name },
                    span: ls.span_of(src, p_start as u32, c as u32),
                    enclosing_fn,
                    expected_type: None,
                };
                // Check if inside a match arm (`match x { Enum::`)
                if let Some((scrut, covered, _)) = find_enclosing_match(src, c) {
                    let vhole = IdeHole {
                        kind: IdeHoleKind::Variant {
                            scrutinee_expr: scrut,
                            covered_variants: covered,
                        },
                        span: ls.span_of(src, ident_start as u32, c as u32),
                        enclosing_fn: hole.enclosing_fn,
                        expected_type: None,
                    };
                    return Some((vhole, p_start, c, "_ => 0".to_string()));
                }
                return Some((hole, before_cc.len(), c, String::new()));
            }
        }

        // 2. Dot hole: `base.` or `base.part` (not `..` and not decimal `3.`)
        if let Some(before_dot) = trimmed_before.strip_suffix('.') {
            if !before_dot.ends_with('.') {
                let dot_byte = trimmed_before.len() - 1;
                let base_expr = extract_base_expr_before_dot(before_dot);
                let is_numeric_float = !base_expr.is_empty()
                    && base_expr.chars().all(|ch| ch.is_ascii_digit())
                    && before_ident == trimmed_before;
                if !base_expr.is_empty() && !is_numeric_float {
                    let hole = IdeHole {
                        kind: IdeHoleKind::Dot { base_expr },
                        span: ls.span_of(src, dot_byte as u32, c as u32),
                        enclosing_fn,
                        expected_type: None,
                    };
                    return Some((hole, dot_byte, c, String::new()));
                }
            }
        }

        // 3. `x is <CURSOR>` or `x is not <CURSOR>`
        if let Some(scrut) = detect_is_hole(trimmed_before) {
            let hole = IdeHole {
                kind: IdeHoleKind::Variant {
                    scrutinee_expr: scrut,
                    covered_variants: Vec::new(),
                },
                span: ls.span_of(src, ident_start as u32, c as u32),
                enclosing_fn,
                expected_type: None,
            };
            return Some((hole, c, c, "true".to_string()));
        }
    }

    // 4. Inside `match <scrut> { ... <CURSOR> ... }`
    if let Some((scrut, covered, match_body_start)) = find_enclosing_match(src, c) {
        let hole = IdeHole {
            kind: IdeHoleKind::Variant {
                scrutinee_expr: scrut,
                covered_variants: covered,
            },
            span: ls.span_of(src, ident_start as u32, c as u32),
            enclosing_fn,
            expected_type: None,
        };
        let tail_start = src[match_body_start..c]
            .rfind(|ch| ch == ',' || ch == '{')
            .map(|rel| match_body_start + rel + 1)
            .unwrap_or(match_body_start);
        return Some((hole, tail_start, c, String::new()));
    }

    // 5. Inside `Type { f1: v1, <CURSOR> }` or `Type.new_in(a, f1: v1, <CURSOR>)`
    if let Some((type_name, filled, body_start)) = find_enclosing_struct_lit(src, c) {
        let hole = IdeHole {
            kind: IdeHoleKind::Field {
                type_name,
                filled_fields: filled,
            },
            span: ls.span_of(src, ident_start as u32, c as u32),
            enclosing_fn,
            expected_type: None,
        };
        let tail_start = src[body_start..c]
            .rfind(|ch| ch == ',' || ch == '{')
            .map(|rel| body_start + rel + 1)
            .unwrap_or(body_start);
        return Some((hole, tail_start, c, String::new()));
    }

    None
}

fn detect_is_hole(trimmed_before: &str) -> Option<String> {
    let before = if let Some(b) = trimmed_before.strip_suffix("not") {
        if b.chars().last().is_some_and(|ch| ch.is_whitespace()) {
            b.trim_end()
        } else {
            return None;
        }
    } else {
        trimmed_before
    };
    let before_is = before.strip_suffix("is")?;
    if !before_is.chars().last().is_some_and(|ch| ch.is_whitespace()) {
        return None;
    }
    let scrut = extract_base_expr_before_dot(before_is);
    if scrut.is_empty() {
        None
    } else {
        Some(scrut)
    }
}

fn find_enclosing_match(src: &str, cursor_byte: usize) -> Option<(String, Vec<String>, usize)> {
    let prefix = &src[..cursor_byte.min(src.len())];
    let ls = LineStarts::new(prefix);
    let toks = tokenize_with_bytes(prefix, &ls);
    let mut brace_stack: Vec<usize> = Vec::new();
    for (idx, t) in toks.iter().enumerate() {
        match t.tok {
            Tok::LBrace => brace_stack.push(idx),
            Tok::RBrace => {
                brace_stack.pop();
            }
            _ => {}
        }
    }
    for &lb_idx in brace_stack.iter().rev() {
        // Walk backwards from `{` to see if `match` precedes it at the same paren depth
        let mut paren = 0usize;
        let mut k = lb_idx;
        while k > 0 {
            k -= 1;
            match toks[k].tok {
                Tok::RParen => paren += 1,
                Tok::LParen => {
                    if paren == 0 {
                        break;
                    }
                    paren -= 1;
                }
                Tok::RBrace | Tok::Semi if paren == 0 => break,
                Tok::Ident(ref w) if paren == 0 && w == "match" => {
                    let scrut_start = toks.get(k + 1).map(|t| t.start_byte as usize).unwrap_or(0);
                    let scrut_end = toks[lb_idx].start_byte as usize;
                    let scrut = prefix.get(scrut_start..scrut_end).unwrap_or("").trim().to_string();
                    let body_start = toks[lb_idx].end_byte as usize;
                    let arm_src = prefix.get(body_start..).unwrap_or("");
                    // Ensure cursor is not inside an arm's body `{ ... }`? No, brace_stack's innermost
                    // enclosing brace IS the match brace!
                    let covered = extract_covered_variants(arm_src);
                    return Some((scrut, covered, body_start));
                }
                _ => {}
            }
        }
    }
    None
}

fn find_enclosing_struct_lit(src: &str, cursor_byte: usize) -> Option<(String, Vec<String>, usize)> {
    let prefix = &src[..cursor_byte.min(src.len())];
    let ls = LineStarts::new(prefix);
    let toks = tokenize_with_bytes(prefix, &ls);
    let mut brace_stack: Vec<usize> = Vec::new();
    for (idx, t) in toks.iter().enumerate() {
        match t.tok {
            Tok::LBrace => brace_stack.push(idx),
            Tok::RBrace => {
                brace_stack.pop();
            }
            _ => {}
        }
    }
    let &lb_idx = brace_stack.last()?;
    if lb_idx == 0 {
        return None;
    }
    let type_name = tok_ident(&toks[lb_idx - 1])?;
    if !type_name.chars().next().is_some_and(|c| c.is_ascii_uppercase())
        || is_control_or_decl_kw(type_name)
    {
        return None;
    }
    let prev_is_decl = lb_idx >= 2
        && matches!(
            tok_ident(&toks[lb_idx - 2]),
            Some("struct" | "enum" | "trait" | "type" | "for" | "impl")
        );
    if prev_is_decl {
        return None;
    }
    // Reject function bodies (`fn foo(): Type { ... }` or `fn foo() with Eff { ... }`):
    // walk back at brace depth 0 to check if `fn` or `)`/`:` precedes this header `{`.
    let mut k = lb_idx;
    let mut p_depth = 0usize;
    let mut b_depth = 0usize;
    while k > 0 {
        k -= 1;
        match &toks[k].tok {
            Tok::RParen => p_depth += 1,
            Tok::LParen => p_depth = p_depth.saturating_sub(1),
            Tok::RBracket => b_depth += 1,
            Tok::LBracket => b_depth = b_depth.saturating_sub(1),
            Tok::LBrace | Tok::RBrace | Tok::Semi | Tok::Eq | Tok::FatArrow
                if p_depth == 0 && b_depth == 0 =>
            {
                break;
            }
            Tok::Ident(w) if p_depth == 0 && b_depth == 0 && w == "fn" => {
                return None;
            }
            _ => {}
        }
    }
    let body_start = toks[lb_idx].end_byte as usize;
    let body_src = prefix.get(body_start..).unwrap_or("");
    let filled = extract_filled_fields(body_src);
    Some((type_name.to_string(), filled, body_start))
}

fn close_unclosed_delimiters(s: &str) -> String {
    let mut out = s.to_string();
    let mut in_str = false;
    let mut escaped = false;
    let mut stack: Vec<char> = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'(' => stack.push(')'),
            b'[' => stack.push(']'),
            b'{' => stack.push('}'),
            b')' | b']' | b'}' => {
                let want = b as char;
                if let Some(pos) = stack.iter().rposition(|&c| c == want) {
                    stack.truncate(pos);
                }
            }
            _ => {}
        }
        i += 1;
    }
    if in_str {
        if escaped {
            out.push('\\');
        }
        out.push('"');
    }
    for &c in stack.iter().rev() {
        out.push(c);
    }
    out
}

fn parse_error_span(msg: &str, ls: &LineStarts, src: &str) -> IdeSpan {
    if let Some(p) = msg.find("at line ") {
        let digits: String = msg[p + 8..].chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(line1) = digits.parse::<u32>() {
            return ls.line_span(src, line1);
        }
    }
    ls.span_of(src, 0, 0)
}

fn heal_around_cursor(base: &str, hole: Option<&(IdeHole, usize, usize, String)>) -> String {
    let Some((h, rep_start, rep_end, rep_text)) = hole else {
        return base.to_string();
    };
    let mut s = base.to_string();
    let rs = (*rep_start).min(s.len());
    let re = (*rep_end).min(s.len()).max(rs);
    s.replace_range(rs..re, rep_text);
    if matches!(h.kind, IdeHoleKind::Dot { .. }) {
        // If deleting `.partial` leaves `base_expr` followed by a new statement without `;`,
        // insert `;` when the next non-whitespace token begins a new statement.
        let rest = s[rs..].trim_start();
        let next_is_stmt_start = ["let ", "var ", "return ", "while ", "for ", "if ", "match ", "arena ", "with "]
            .iter()
            .any(|kw| rest.starts_with(kw));
        if next_is_stmt_start {
            s.insert(rs, ';');
        }
    }
    s
}

/// Splits source text into top-level item chunks so intact sibling declarations can be parsed
/// independently when one item is malformed or truncated.
fn split_top_level_items(src: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut cur = String::new();
    let mut brace_depth = 0usize;
    let mut paren_depth = 0usize;
    for chunk in src.split_inclusive('\n') {
        let t = chunk.trim_start();
        let starts_item = brace_depth == 0
            && paren_depth == 0
            && [
                "fn ",
                "pub fn ",
                "idempotent fn ",
                "nocancel fn ",
                "struct ",
                "unique type ",
                "resource type ",
                "enum ",
                "trait ",
                "sealed trait ",
                "impl ",
                "static ",
                "registry ",
                "test ",
                "examples ",
                "bench ",
                "@",
            ]
            .iter()
            .any(|p| t.starts_with(p));
        if starts_item && !cur.trim().is_empty() && !cur.trim_end().ends_with(')') && !cur.trim_start().starts_with('@') {
            items.push(std::mem::take(&mut cur));
        }
        cur.push_str(chunk);
        let mut in_str = false;
        let mut esc = false;
        let bytes = chunk.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            if in_str {
                if esc {
                    esc = false;
                } else if b == b'\\' {
                    esc = true;
                } else if b == b'"' {
                    in_str = false;
                }
            } else if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
                break;
            } else {
                match b {
                    b'"' => in_str = true,
                    b'{' => brace_depth += 1,
                    b'}' => brace_depth = brace_depth.saturating_sub(1),
                    b'(' => paren_depth += 1,
                    b')' => paren_depth = paren_depth.saturating_sub(1),
                    _ => {}
                }
            }
            i += 1;
        }
    }
    if !cur.trim().is_empty() {
        items.push(cur);
    }
    items
}

fn empty_program() -> Program {
    Program {
        fns: Vec::new(),
        impls: Vec::new(),
        converts: Vec::new(),
        traits: Vec::new(),
        trait_impls: Vec::new(),
        structs: Vec::new(),
        enums: Vec::new(),
        statics: Vec::new(),
        tests: Vec::new(),
        examples: Vec::new(),
        benches: Vec::new(),
        registries: Vec::new(),
        imported_from: 0,
    }
}

fn merge_program(dst: &mut Program, src: Program) {
    dst.fns.extend(src.fns);
    dst.impls.extend(src.impls);
    dst.converts.extend(src.converts);
    dst.traits.extend(src.traits);
    dst.trait_impls.extend(src.trait_impls);
    dst.structs.extend(src.structs);
    dst.enums.extend(src.enums);
    dst.statics.extend(src.statics);
    dst.tests.extend(src.tests);
    dst.examples.extend(src.examples);
    dst.benches.extend(src.benches);
    dst.registries.extend(src.registries);
}

/// Recovers a partial function prefix (keeping statements before the broken/incomplete tail).
fn recover_partial_fn_item(item_src: &str, start_line: usize) -> Option<Program> {
    let lines: Vec<&str> = item_src.lines().collect();
    if lines.is_empty() {
        return None;
    }
    for keep in (1..=lines.len()).rev() {
        let candidate = close_unclosed_delimiters(&lines[..keep].join("\n"));
        if let Ok(prog) = parser::parse_at(&candidate, start_line) {
            return Some(prog);
        }
    }
    None
}

/// Pure read-only AST recovery around `cursor_byte`. Never panics on truncated/malformed input.
/// Preserves sibling declarations and earlier statements by healing incomplete hole regions in
/// memory before calling `parser::parse_at`.
pub fn parse_for_ide(src: &str, cursor_byte: usize) -> IdeParseResult {
    let ls = LineStarts::new(src);
    let c = LineStarts::snap_char_boundary(src, cursor_byte.min(src.len()) as u32);
    let blanked = blank_import_directives(src);
    let detected = detect_hole(&blanked, c, &ls);
    let healed_raw = heal_around_cursor(&blanked, detected.as_ref());
    let hole = detected.map(|(h, _, _, _)| h);

    // Attempt 1: direct parse of healed buffer (plus closed delimiters if truncated)
    let mut parse_errors = Vec::new();
    match parser::parse_at(&healed_raw, 1) {
        Ok(prog) => {
            return IdeParseResult {
                healed_src: healed_raw,
                prog: Some(prog),
                hole,
                line_starts: ls,
                parse_errors,
            };
        }
        Err(err) => {
            parse_errors.push((parse_error_span(&err, &ls, src), err));
        }
    }

    let closed = close_unclosed_delimiters(&healed_raw);
    if closed != healed_raw {
        if let Ok(prog) = parser::parse_at(&closed, 1) {
            return IdeParseResult {
                healed_src: closed,
                prog: Some(prog),
                hole,
                line_starts: ls,
                parse_errors,
            };
        }
    }

    // Attempt 2: item-by-item recovery preserving all intact sibling items and earlier statements
    let items = split_top_level_items(&healed_raw);
    let mut combined = empty_program();
    let mut any_recovered = false;
    let mut line_cursor = 1usize;
    for item in &items {
        let item_lines = item.lines().count().max(1);
        if let Ok(p) = parser::parse_at(item, line_cursor) {
            merge_program(&mut combined, p);
            any_recovered = true;
        } else {
            let item_closed = close_unclosed_delimiters(item);
            if let Ok(p) = parser::parse_at(&item_closed, line_cursor) {
                merge_program(&mut combined, p);
                any_recovered = true;
            } else if let Some(p) = recover_partial_fn_item(item, line_cursor) {
                merge_program(&mut combined, p);
                any_recovered = true;
            }
        }
        line_cursor += item_lines;
    }

    IdeParseResult {
        healed_src: closed,
        prog: if any_recovered { Some(combined) } else { None },
        hole,
        line_starts: ls,
        parse_errors,
    }
}

/// Resolve a 1-based `(line, col)` query to byte offset + `IdeSpan`.
#[allow(dead_code)]
pub fn resolve_line_col_span(src: &str, line1: u32, col1: u16) -> (usize, IdeSpan) {
    let ls = LineStarts::new(src);
    let byte = ls.line_col_to_byte(src, line1, col1);
    let span = if let Some((_, sp)) = ident_at_byte(src, byte as usize) {
        sp
    } else {
        ls.span_of(src, byte, byte)
    };
    (byte as usize, span)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_multibyte_and_utf16_span_roundtrip() {
        // Line 1: `let a = "café";` (é is 2 UTF-8 bytes, 1 UTF-16 unit)
        // Line 2: `let b = "🚀π";` (🚀 is 4 UTF-8 bytes, 2 UTF-16 units; π is 2 UTF-8 bytes, 1 UTF-16 unit)
        let src = "let a = \"café\";\nlet b = \"🚀π\";\nlet c = foo;";
        let ls = LineStarts::new(src);
        assert!(!ls.is_ascii);

        let toks = lex(src).unwrap();
        let foo_tok = toks.iter().find(|t| t.tok == Tok::Ident("foo".into())).unwrap();
        let sp = ls.token_span(src, foo_tok);
        assert_eq!(sp.line, 3);
        assert_eq!(sp.col, 9);
        assert_eq!(&src[sp.start_byte as usize..sp.end_byte as usize], "foo");

        // Verify roundtrip byte <-> char and line/col <-> byte on line 2 after 🚀π
        let b_pi = src.find('π').unwrap() as u32;
        let (l1, c1) = ls.byte_to_line_col(src, b_pi);
        assert_eq!((l1, c1), (2, 11)); // `let b = "` (9) + 🚀 (10) -> π is col 11
        assert_eq!(ls.line_col_to_byte(src, l1, c1), b_pi);

        let (lsp_l, lsp_c) = ls.byte_to_lsp(src, b_pi);
        assert_eq!((lsp_l, lsp_c), (1, 11)); // 0-based line 1, UTF-16 col: 9 + 2 (surrogate pair) = 11
        assert_eq!(ls.lsp_to_byte(src, lsp_l, lsp_c), b_pi);

        let ch_pi = ls.byte_to_char(src, b_pi);
        assert_eq!(ls.char_to_byte(src, ch_pi), b_pi);
    }

    #[test]
    fn recovers_all_four_hole_kinds_preserving_siblings() {
        let dot_src = "fn helper(): Int = 1;\nfn main() {\n    let x = 1;\n    x.\n}\nfn after(): Int = 2;\n";
        let cursor = dot_src.find("x.").unwrap() + 2;
        let res = parse_for_ide(dot_src, cursor);
        assert!(matches!(res.hole.as_ref().map(|h| &h.kind), Some(IdeHoleKind::Dot { base_expr }) if base_expr == "x"));
        let prog = res.prog.expect("prog recovered");
        assert!(prog.fns.iter().any(|f| f.name == "helper"));
        assert!(prog.fns.iter().any(|f| f.name == "after"));

        let path_src = "enum S { A, B }\nfn main() {\n    let x = S::\n}\n";
        let cursor = path_src.find("S::").unwrap() + 3;
        let res = parse_for_ide(path_src, cursor);
        assert!(matches!(res.hole.as_ref().map(|h| &h.kind), Some(IdeHoleKind::Path { prefix }) if prefix == "S"));

        let match_src = "enum S { A, B, C }\nfn f(s: S): Int {\n    match s {\n        S::A => 1,\n        \n    }\n}\n";
        let cursor = match_src.find("S::A => 1,\n        ").unwrap() + "S::A => 1,\n        ".len();
        let res = parse_for_ide(match_src, cursor);
        match res.hole.as_ref().map(|h| &h.kind) {
            Some(IdeHoleKind::Variant { scrutinee_expr, covered_variants }) => {
                assert_eq!(scrutinee_expr, "s");
                assert_eq!(covered_variants, &vec!["A".to_string()]);
            }
            other => panic!("unexpected hole: {other:?}"),
        }

        let field_src = "struct P { x: Int, y: Int }\nfn main() {\n    let p = P { x: 1, };\n}\n";
        let cursor = field_src.find("x: 1, ").unwrap() + "x: 1, ".len();
        let res = parse_for_ide(field_src, cursor);
        match res.hole.as_ref().map(|h| &h.kind) {
            Some(IdeHoleKind::Field { type_name, filled_fields }) => {
                assert_eq!(type_name, "P");
                assert_eq!(filled_fields, &vec!["x".to_string()]);
            }
            other => panic!("unexpected hole: {other:?}"),
        }
    }

    #[test]
    fn five_thousand_single_token_truncations_zero_panics() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut files = Vec::new();
        for dir in ["std", "examples"] {
            let p = root.join(dir);
            collect_cm(&p, &mut files);
        }
        files.sort();
        let mut mutations = Vec::new();
        for f in &files {
            if let Ok(src) = std::fs::read_to_string(f) {
                let ls = LineStarts::new(&src);
                if let Ok(toks) = lex(&src) {
                    for t in toks {
                        let eb = ls.char_to_byte(&src, t.end) as usize;
                        if eb > 0 && eb <= src.len() {
                            mutations.push(src[..eb].to_string());
                        }
                    }
                }
            }
            if mutations.len() >= 5000 {
                break;
            }
        }
        assert!(mutations.len() >= 5000, "got {} mutations", mutations.len());
        for m in mutations.into_iter().take(5000) {
            let ls = LineStarts::new(&m);
            let _ = ls.byte_to_line_col(&m, m.len() as u32);
            let _ = ls.byte_to_lsp(&m, m.len() as u32);
            let _ = index_ast_spans(&m);
            let _ = ident_at_byte(&m, m.len());
            let _ = parse_for_ide(&m, m.len());
        }
    }

    fn collect_cm(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut entries: Vec<_> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
        entries.sort();
        for p in entries {
            if p.is_dir() {
                collect_cm(&p, out);
            } else if p.extension().and_then(|s| s.to_str()) == Some("cm") {
                out.push(p);
            }
        }
    }
}
