//! Lexer for the prototype subset of the illustrative Caiman syntax.

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Ident(String),
    Int(i64),
    /// A decimal literal with a fraction, `3.14` (optionally `2.5e-3`).
    Float(f64),
    Str(String),
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Colon,
    ColonColon,
    Dot,
    Semi,
    Eq,
    /// `=>` in a match arm (R-MAT-1).
    FatArrow,
    /// `..` in `for i in a..b` (half-open range).
    DotDot,
    EqEq,
    NotEq,
    Lt,
    /// `<=` (R-OPS-1).
    Le,
    /// `<<` (R-OPS-3).
    Shl,
    Gt,
    /// `>=` (R-OPS-1).
    Ge,
    /// `>>` (R-OPS-3).
    Shr,
    Plus,
    Minus,
    Star,
    Slash,
    /// `%` (R-OPS-1).
    Percent,
    /// `!` on a Bool (R-OPS-2); `!=` is `NotEq`.
    Bang,
    /// `&&` and `||` (R-OPS-2, short-circuit).
    AndAnd,
    OrOr,
    /// `&`, `|`, `^` and `~` on integers (R-OPS-3).
    Amp,
    Pipe,
    Caret,
    Tilde,
    Question,
    At,
    Eof,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub tok: Tok,
    pub line: usize,
    /// Char offsets of the token text (lane 119, `fix --modes`): `start` to `end`, exclusive.
    pub start: usize,
    pub end: usize,
}

/// One string escape. `rest` starts at the backslash. Returns the character and how many source characters the
/// escape took. `\n \t \r \0 \' \" \\`, `\xHH` (00 to 7F, so a `Str` stays UTF-8) and `\u{H..}` (1 to 6 hex digits, a
/// Unicode scalar value). An unknown escape letter keeps its old text; a known escape in a bad form says why.
fn read_escape(rest: &[char], line: usize) -> Result<(char, usize), String> {
    let bad = |why: &str| format!("error: bad escape at line {}: {}", line, why);
    match rest.get(1).copied() {
        Some('n') => Ok(('\n', 2)),
        Some('t') => Ok(('\t', 2)),
        Some('r') => Ok(('\r', 2)),
        Some('0') => Ok(('\0', 2)),
        Some('\'') => Ok(('\'', 2)),
        Some('"') => Ok(('"', 2)),
        Some('\\') => Ok(('\\', 2)),
        Some('x') => {
            let hex = |k: usize| rest.get(k).and_then(|c| c.to_digit(16));
            match (hex(2), hex(3)) {
                (Some(h), Some(l)) => {
                    let v = h * 16 + l;
                    if v > 0x7F {
                        Err(bad("\\x above 0x7F in a string"))
                    } else {
                        Ok((char::from(v as u8), 4))
                    }
                }
                _ => Err(bad("\\x needs two hex digits")),
            }
        }
        Some('u') => {
            let shape = "\\u needs 1 to 6 hex digits in braces";
            if rest.get(2) != Some(&'{') {
                return Err(bad(shape));
            }
            let mut v: u32 = 0;
            let mut n = 0;
            loop {
                match rest.get(3 + n) {
                    Some('}') if n > 0 => break,
                    Some(c) if n < 6 && c.is_ascii_hexdigit() => {
                        v = v * 16 + c.to_digit(16).unwrap_or(0);
                        n += 1;
                    }
                    _ => return Err(bad(shape)),
                }
            }
            match char::from_u32(v) {
                Some(ch) => Ok((ch, 4 + n)),
                None => Err(bad("\\u is not a Unicode scalar value")),
            }
        }
        _ => Err(format!("error: unknown escape at line {}", line)),
    }
}

/// Lexes `src` from line 1.
pub fn lex(src: &str) -> Result<Vec<Token>, String> {
    lex_at(src, 1)
}

/// The scanner of `lex`, `lex_at` and `lex_spans` (lane 158, piece E): each token with its span `start..end` in chars.
fn scan(src: &str, first_line: usize) -> Result<Vec<(Token, usize, usize)>, String> {
    let chars: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut line = first_line;

    while i < chars.len() {
        let c = chars[i];
        if c == '\n' {
            line += 1;
            i += 1;
            continue;
        }
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '/' && chars.get(i + 1) == Some(&'/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == 'b' && chars.get(i + 1) == Some(&'\'') {
            let bad = || format!("error: expected one ASCII character in byte literal at line {}", line);
            let start = i;
            i += 2;
            let (value, len) = match chars.get(i) {
                Some('\\') if chars.get(i + 1) != Some(&'u') => read_escape(&chars[i..], line).map_err(|_| bad())?,
                Some('\\') => return Err(bad()),
                Some('\'' | '\r' | '\n') | None => return Err(bad()),
                Some(ch) => (*ch, 1),
            };
            i += len;
            if !value.is_ascii() || chars.get(i) != Some(&'\'') {
                return Err(bad());
            }
            i += 1;
            out.push((Token { tok: Tok::Int(value as i64), line, start, end: i }, start, i));
            continue;
        }
        if c.is_ascii_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            out.push((Token { tok: Tok::Ident(word), line, start, end: i }, start, i));
            continue;
        }
        if c.is_ascii_digit() {
            let start = i;
            if c == '0' && matches!(chars.get(i + 1), Some('x') | Some('X')) {
                let mut j = i + 2;
                let mut digits = String::new();
                let mut prev_underscore = false;
                if !chars.get(j).is_some_and(|ch| ch.is_ascii_hexdigit()) {
                    return Err(format!("error: bad hex integer literal at line {}", line));
                }
                while j < chars.len() {
                    let ch = chars[j];
                    if ch.is_ascii_hexdigit() {
                        digits.push(ch);
                        prev_underscore = false;
                        j += 1;
                    } else if ch == '_' {
                        if prev_underscore {
                            return Err(format!("error: bad hex integer literal at line {}", line));
                        }
                        prev_underscore = true;
                        j += 1;
                    } else if ch.is_ascii_alphanumeric() {
                        return Err(format!("error: bad hex integer literal at line {}", line));
                    } else {
                        break;
                    }
                }
                if prev_underscore {
                    return Err(format!("error: bad hex integer literal at line {}", line));
                }
                i = j;
                let value = i64::from_str_radix(&digits, 16)
                    .map_err(|_| format!("error: integer literal out of range at line {}", line))?;
                out.push((Token { tok: Tok::Int(value), line, start, end: i }, start, i));
                continue;
            }
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            // `3.14`, `2.5e-3`, `1e21`: a fraction needs a digit after the dot, so `1..5` and `x.0` keep their meaning;
            // an exponent needs a digit after the `e` (and an optional sign), so `1else` is not a number.
            let mut j = i;
            let mut is_float = false;
            if chars.get(j) == Some(&'.') && chars.get(j + 1).is_some_and(|c| c.is_ascii_digit()) {
                j += 1;
                while j < chars.len() && chars[j].is_ascii_digit() {
                    j += 1;
                }
                is_float = true;
            }
            if matches!(chars.get(j), Some('e') | Some('E')) {
                let mut k = j + 1;
                if matches!(chars.get(k), Some('+') | Some('-')) {
                    k += 1;
                }
                if chars.get(k).is_some_and(|c| c.is_ascii_digit()) {
                    while k < chars.len() && chars[k].is_ascii_digit() {
                        k += 1;
                    }
                    j = k;
                    is_float = true;
                }
            }
            if is_float {
                i = j;
                let text: String = chars[start..i].iter().collect();
                let value: f64 = text.parse().map_err(|_| format!("error: bad number at line {}", line))?;
                if !value.is_finite() {
                    return Err(format!("error: number out of range at line {}", line));
                }
                out.push((Token { tok: Tok::Float(value), line, start, end: i }, start, i));
                continue;
            }
            let text: String = chars[start..i].iter().collect();
            let value: i64 = text
                .parse()
                .map_err(|_| format!("error: integer literal out of range at line {}", line))?;
            out.push((Token { tok: Tok::Int(value), line, start, end: i }, start, i));
            continue;
        }
        if c == '"' {
            let (start_line, tstart) = (line, i);
            i += 1;
            let mut s = String::new();
            loop {
                match chars.get(i) {
                    None => {
                        return Err(format!(
                            "error: unterminated string starting at line {}",
                            start_line
                        ))
                    }
                    Some('"') => {
                        i += 1;
                        break;
                    }
                    Some('\\') => {
                        // The cursor moves by the length of the escape it read; `line` is not touched.
                        let (ch, used) = read_escape(&chars[i..], line)?;
                        s.push(ch);
                        i += used;
                    }
                    Some('\n') => {
                        line += 1;
                        s.push('\n');
                        i += 1;
                    }
                    Some(&ch) => {
                        s.push(ch);
                        i += 1;
                    }
                }
            }
            out.push((Token { tok: Tok::Str(s), line: start_line, start: tstart, end: i }, tstart, i));
            continue;
        }
        let two = chars.get(i + 1).copied();
        let (tok, len) = match (c, two) {
            ('=', Some('=')) => (Tok::EqEq, 2),
            ('=', Some('>')) => (Tok::FatArrow, 2),
            ('!', Some('=')) => (Tok::NotEq, 2),
            ('=', _) => (Tok::Eq, 1),
            ('!', _) => (Tok::Bang, 1),
            ('<', Some('=')) => (Tok::Le, 2),
            ('<', Some('<')) => (Tok::Shl, 2),
            ('<', _) => (Tok::Lt, 1),
            ('>', Some('=')) => (Tok::Ge, 2),
            ('>', Some('>')) => (Tok::Shr, 2),
            ('>', _) => (Tok::Gt, 1),
            ('&', Some('&')) => (Tok::AndAnd, 2),
            ('&', _) => (Tok::Amp, 1),
            ('|', Some('|')) => (Tok::OrOr, 2),
            ('|', _) => (Tok::Pipe, 1),
            ('^', _) => (Tok::Caret, 1),
            ('~', _) => (Tok::Tilde, 1),
            ('%', _) => (Tok::Percent, 1),
            ('.', Some('.')) => (Tok::DotDot, 2),
            ('(', _) => (Tok::LParen, 1),
            (')', _) => (Tok::RParen, 1),
            ('{', _) => (Tok::LBrace, 1),
            ('}', _) => (Tok::RBrace, 1),
            ('[', _) => (Tok::LBracket, 1),
            (']', _) => (Tok::RBracket, 1),
            (',', _) => (Tok::Comma, 1),
            (':', Some(':')) => (Tok::ColonColon, 2),
            (':', _) => (Tok::Colon, 1),
            ('.', _) => (Tok::Dot, 1),
            (';', _) => (Tok::Semi, 1),
            ('+', _) => (Tok::Plus, 1),
            ('-', _) => (Tok::Minus, 1),
            ('*', _) => (Tok::Star, 1),
            ('/', _) => (Tok::Slash, 1),
            ('?', _) => (Tok::Question, 1),
            ('@', _) => (Tok::At, 1),
            _ => {
                return Err(format!("error: unexpected character {:?} at line {}", c, line))
            }
        };
        out.push((Token { tok, line, start: i, end: i + len }, i, i + len));
        i += len;
    }
    out.push((Token { tok: Tok::Eof, line, start: chars.len(), end: chars.len() }, chars.len(), chars.len()));
    Ok(out)
}

/// Lexes `src`, numbering its first line `first_line` (lane 158: the loader gives each file a range of lines).
pub fn lex_at(src: &str, first_line: usize) -> Result<Vec<Token>, String> {
    Ok(scan(src, first_line)?.into_iter().map(|(t, _, _)| t).collect())
}

/// Lexes `src` (lane 158, piece E): each token with its byte span `start..end` in `src`, from the scanner of `lex`.
pub fn lex_spans(src: &str) -> Result<Vec<(Token, usize, usize)>, String> {
    let at: Vec<usize> = src.char_indices().map(|(b, _)| b).chain(std::iter::once(src.len())).collect();
    Ok(scan(src, 1)?.into_iter().map(|(t, s, e)| (t, at[s], at[e])).collect())
}

/// A layout item emitted by `lex_layout` for layout-aware tooling (`scip.rs`, style analyzers).
#[derive(Debug, Clone, PartialEq)]
pub enum LayoutItem {
    /// A token with its exact raw source slice (strings, numbers, identifiers, punctuation).
    Tok { tok: Tok, raw: String, line: usize, col: usize },
    /// A `// ...` comment (kept byte-for-byte, excluding the trailing newline).
    Comment { text: String, line: usize, col: usize, inline: bool },
    /// A line break (`\n`).
    Newline { line: usize },
}

/// Trivia-keeping scan of `src` (DECISIONS 116.173 / docs/design/FRONT_END_DESIGN.md).
/// Preserves every comment, raw token slice, and line break verbatim; never alters `lex()`.
pub fn lex_layout(src: &str) -> Result<Vec<LayoutItem>, String> {
    let toks = lex(src)?;
    let chars: Vec<char> = src.chars().collect();
    let mut items = Vec::new();
    let mut i = 0usize;
    let mut ti = 0usize;
    let mut line = 1usize;
    let mut col = 1usize;
    let mut line_has_code = false;

    while i < chars.len() {
        let c = chars[i];
        if c == '\r' {
            i += 1;
            continue;
        }
        if c == '\n' {
            items.push(LayoutItem::Newline { line });
            line += 1;
            col = 1;
            line_has_code = false;
            i += 1;
            continue;
        }
        if c == ' ' || c == '\t' || c.is_whitespace() {
            col += 1;
            i += 1;
            continue;
        }
        if c == '/' && chars.get(i + 1) == Some(&'/') {
            let start = i;
            let start_col = col;
            while i < chars.len() && chars[i] != '\n' && chars[i] != '\r' {
                i += 1;
                col += 1;
            }
            let text: String = chars[start..i].iter().collect();
            items.push(LayoutItem::Comment { text, line, col: start_col, inline: line_has_code });
            continue;
        }
        if let Some(t) = toks.get(ti) {
            if t.tok != Tok::Eof && t.start == i {
                let raw: String = chars[t.start..t.end].iter().collect();
                let start_col = col;
                for ch in raw.chars() {
                    if ch == '\n' {
                        line += 1;
                        col = 1;
                    } else if ch != '\r' {
                        col += 1;
                    }
                }
                items.push(LayoutItem::Tok { tok: t.tok.clone(), raw, line: t.line, col: start_col });
                line_has_code = true;
                i = t.end;
                ti += 1;
                continue;
            }
        }
        col += 1;
        i += 1;
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lex_token_spans_are_char_offsets() {
        // `"é"` is three chars (one of them not ASCII); the spans count chars, end exclusive, Eof at the end.
        let toks = lex("ab \"é\" <= 12").unwrap();
        let spans: Vec<(usize, usize)> = toks.iter().map(|t| (t.start, t.end)).collect();
        assert_eq!(spans, vec![(0, 2), (3, 6), (7, 9), (10, 12), (12, 12)]);
    }

    #[test]
    fn lexes_effects_strings_and_lines() {
        let src = "pub fn f(x: Int): Int with Net, Clock {\n  net_call(\"a\\n\") == 1 // comment\n}";
        let toks = lex(src).unwrap();
        let kinds: Vec<Tok> = toks.iter().map(|t| t.tok.clone()).collect();
        assert_eq!(kinds[0], Tok::Ident("pub".into()));
        assert_eq!(kinds[1], Tok::Ident("fn".into()));
        assert!(kinds.contains(&Tok::Str("a\n".into())));
        assert!(kinds.contains(&Tok::EqEq));
        // `net_call` is on line 2, the closing brace on line 3.
        let net = toks.iter().find(|t| t.tok == Tok::Ident("net_call".into())).unwrap();
        assert_eq!(net.line, 2);
        let rbrace = toks.iter().find(|t| t.tok == Tok::RBrace).unwrap();
        assert_eq!(rbrace.line, 3);
        assert_eq!(kinds.last(), Some(&Tok::Eof));
    }

    #[test]
    fn carriage_return_escape_is_byte_13_and_other_unknown_escapes_stay_errors() {
        let toks = lex("\"a\\rb\"").unwrap();
        assert_eq!(toks[0].tok, Tok::Str("a\rb".into()));
        assert_eq!(lex("\"a\\rb\"").map(|t| match &t[0].tok { Tok::Str(s) => s.as_bytes()[1], _ => 0 }), Ok(13));
        let err = lex("\"\\q\"").unwrap_err();
        assert!(err.contains("unknown escape"), "{}", err);
    }

    // ----- Lane 425 (B-196): the string escapes GRAMMAR.ebnf and SYNTAX.md S15 promise -----

    /// The text of the one `Str` token that `src` (a whole program text) lexes to.
    fn escape_str(src: &str) -> String {
        match lex(src).unwrap_or_else(|e| panic!("{src:?} did not lex: {e}")).remove(0).tok {
            Tok::Str(s) => s,
            other => panic!("{src:?} lexed to {other:?}"),
        }
    }

    /// Accepted escapes: the literal source text (between the quotes) and the exact bytes it stands for.
    macro_rules! escape_ok {
        ($($name:ident: $src:expr => $bytes:expr;)*) => {
            $(#[test]
            fn $name() {
                let src = format!("\"{}\"", $src);
                assert_eq!(escape_str(&src).as_bytes(), $bytes, "{src}");
            })*
        };
    }

    escape_ok! {
        lexer_escape_nul: r"a\0b" => b"a\x00b";
        lexer_escape_nul_then_digits_is_not_octal: r"\012" => b"\x0012";
        lexer_escape_apostrophe: r"a\'b" => b"a'b";
        lexer_escape_hex_00: r"\x00" => b"\x00";
        lexer_escape_hex_41: r"a\x41b" => b"aAb";
        lexer_escape_hex_7f_lower: r"\x7f" => b"\x7f";
        lexer_escape_hex_7f_upper: r"\x7F" => b"\x7f";
        lexer_escape_hex_mixed_case_digits: r"\x4a\x4A" => b"JJ";
        lexer_escape_unicode_41: r"\u{41}" => b"A";
        lexer_escape_unicode_e9_is_two_bytes: r"\u{e9}" => &[0xC3, 0xA9];
        lexer_escape_unicode_20ac_is_three_bytes: r"\u{20AC}" => &[0xE2, 0x82, 0xAC];
        lexer_escape_unicode_1f600_is_four_bytes: r"\u{1F600}" => &[0xF0, 0x9F, 0x98, 0x80];
        lexer_escape_unicode_max_scalar: r"\u{10FFFF}" => &[0xF4, 0x8F, 0xBF, 0xBF];
        lexer_escape_unicode_leading_zeros: r"\u{000041}" => b"A";
        lexer_escape_unicode_just_below_surrogates: r"\u{D7FF}" => &[0xED, 0x9F, 0xBF];
        lexer_escape_unicode_just_above_surrogates: r"\u{E000}" => &[0xEE, 0x80, 0x80];
        lexer_escape_unicode_zero: r"\u{0}" => b"\x00";
        lexer_escape_backslash_and_quote_still_work: r#"\\ \" \n \t \r"# => b"\\ \" \n \t \r";
        lexer_escape_mixed_literal: r"\0\'\x41\u{e9}\n\r\x7F\u{1F600}" => &[0x00, b'\'', b'A', 0xC3, 0xA9, b'\n', b'\r', 0x7F, 0xF0, 0x9F, 0x98, 0x80];
    }

    /// A rejected escape: the whole error text, byte for byte.
    macro_rules! escape_err {
        ($($name:ident: $src:expr => $err:expr;)*) => {
            $(#[test]
            fn $name() {
                let src = format!("\"{}\"", $src);
                assert_eq!(lex(&src).unwrap_err(), $err, "{src}");
            })*
        };
    }

    escape_err! {
        lexer_escape_err_hex_none: r"\x" => "error: bad escape at line 1: \\x needs two hex digits";
        lexer_escape_err_hex_one_digit: r"\x4" => "error: bad escape at line 1: \\x needs two hex digits";
        lexer_escape_err_hex_not_hex: r"\x4g" => "error: bad escape at line 1: \\x needs two hex digits";
        lexer_escape_err_hex_80: r"\x80" => "error: bad escape at line 1: \\x above 0x7F in a string";
        lexer_escape_err_hex_ff: r"\xff" => "error: bad escape at line 1: \\x above 0x7F in a string";
        lexer_escape_err_unicode_no_brace: r"\u41" => "error: bad escape at line 1: \\u needs 1 to 6 hex digits in braces";
        lexer_escape_err_unicode_open_only: r"\u{" => "error: bad escape at line 1: \\u needs 1 to 6 hex digits in braces";
        lexer_escape_err_unicode_empty: r"\u{}" => "error: bad escape at line 1: \\u needs 1 to 6 hex digits in braces";
        lexer_escape_err_unicode_unclosed: r"\u{41" => "error: bad escape at line 1: \\u needs 1 to 6 hex digits in braces";
        lexer_escape_err_unicode_seven_digits: r"\u{1234567}" => "error: bad escape at line 1: \\u needs 1 to 6 hex digits in braces";
        lexer_escape_err_unicode_not_hex: r"\u{4g}" => "error: bad escape at line 1: \\u needs 1 to 6 hex digits in braces";
        lexer_escape_err_unicode_above_max: r"\u{110000}" => "error: bad escape at line 1: \\u is not a Unicode scalar value";
        lexer_escape_err_unicode_surrogate_low: r"\u{D800}" => "error: bad escape at line 1: \\u is not a Unicode scalar value";
        lexer_escape_err_unicode_surrogate_high: r"\u{DFFF}" => "error: bad escape at line 1: \\u is not a Unicode scalar value";
        lexer_escape_err_unknown_letter_keeps_its_text: r"\q" => "error: unknown escape at line 1";
        lexer_escape_err_backslash_before_newline_is_unknown: "\\\n" => "error: unknown escape at line 1";
    }

    #[test]
    fn lexer_escape_err_line_is_the_line_of_the_escape() {
        // A newline inside the literal moves the line the error names, for both error texts.
        assert_eq!(lex("\"a\nb\\x8f\"").unwrap_err(), "error: bad escape at line 2: \\x above 0x7F in a string");
        assert_eq!(lex("x\n\"\n\\q\"").unwrap_err(), "error: unknown escape at line 3");
    }

    #[test]
    fn lexer_escape_does_not_touch_lines_or_following_tokens() {
        // An escape is no newline, and the token after the string keeps its line and the right start.
        let toks = lex("\"\\u{1F600}\\0\" 7").unwrap();
        assert_eq!(toks[0].line, 1);
        assert_eq!((toks[0].start, toks[0].end), (0, 13));
        assert_eq!(toks[1].tok, Tok::Int(7));
        assert_eq!((toks[1].line, toks[1].start), (1, 14));
    }

    #[test]
    fn rejects_unterminated_string() {
        let err = lex("let s = \"abc").unwrap_err();
        assert!(err.contains("unterminated string"), "{}", err);
    }

    // ----- Hole closers (TRACE_MATRIX.md, H8): one lexer test per token kind that no lexer or parser test names -----

    /// The token kinds of `src`, without the final end-of-input token.
    fn kinds(src: &str) -> Vec<Tok> {
        lex(src).unwrap().into_iter().map(|t| t.tok).filter(|t| *t != Tok::Eof).collect()
    }

    #[test]
    fn token_amp_is_lexed() {
        assert!(kinds("a & b").contains(&Tok::Amp), "{:?}", kinds("a & b"));
    }

    #[test]
    fn token_and_and_is_lexed() {
        assert!(kinds("a && b").contains(&Tok::AndAnd), "{:?}", kinds("a && b"));
    }

    #[test]
    fn token_at_is_lexed() {
        assert!(kinds("@a").contains(&Tok::At), "{:?}", kinds("@a"));
    }

    #[test]
    fn token_bang_is_lexed() {
        assert!(kinds("!a").contains(&Tok::Bang), "{:?}", kinds("!a"));
    }

    #[test]
    fn token_caret_is_lexed() {
        assert!(kinds("a ^ b").contains(&Tok::Caret), "{:?}", kinds("a ^ b"));
    }

    #[test]
    fn token_colon_is_lexed() {
        assert!(kinds("a: b").contains(&Tok::Colon), "{:?}", kinds("a: b"));
    }

    #[test]
    fn token_colon_colon_is_lexed() {
        assert!(kinds("a::b").contains(&Tok::ColonColon), "{:?}", kinds("a::b"));
    }

    #[test]
    fn token_comma_is_lexed() {
        assert!(kinds("a, b").contains(&Tok::Comma), "{:?}", kinds("a, b"));
    }

    #[test]
    fn token_dot_is_lexed() {
        assert!(kinds("a.b").contains(&Tok::Dot), "{:?}", kinds("a.b"));
    }

    #[test]
    fn token_dot_dot_is_lexed() {
        assert!(kinds("0..3").contains(&Tok::DotDot), "{:?}", kinds("0..3"));
    }

    #[test]
    fn token_eq_is_lexed() {
        assert!(kinds("a = b").contains(&Tok::Eq), "{:?}", kinds("a = b"));
    }

    #[test]
    fn token_fat_arrow_is_lexed() {
        assert!(kinds("a => b").contains(&Tok::FatArrow), "{:?}", kinds("a => b"));
    }

    #[test]
    fn token_ge_is_lexed() {
        assert!(kinds("a >= b").contains(&Tok::Ge), "{:?}", kinds("a >= b"));
    }

    #[test]
    fn token_gt_is_lexed() {
        assert!(kinds("a > b").contains(&Tok::Gt), "{:?}", kinds("a > b"));
    }

    #[test]
    fn token_lbrace_is_lexed() {
        assert!(kinds("{ a }").contains(&Tok::LBrace), "{:?}", kinds("{ a }"));
    }

    #[test]
    fn token_lbracket_is_lexed() {
        assert!(kinds("[a]").contains(&Tok::LBracket), "{:?}", kinds("[a]"));
    }

    #[test]
    fn token_lparen_is_lexed() {
        assert!(kinds("(a)").contains(&Tok::LParen), "{:?}", kinds("(a)"));
    }

    #[test]
    fn token_le_is_lexed() {
        assert!(kinds("a <= b").contains(&Tok::Le), "{:?}", kinds("a <= b"));
    }

    #[test]
    fn token_lt_is_lexed() {
        assert!(kinds("a < b").contains(&Tok::Lt), "{:?}", kinds("a < b"));
    }

    #[test]
    fn token_minus_is_lexed() {
        assert!(kinds("a - b").contains(&Tok::Minus), "{:?}", kinds("a - b"));
    }

    #[test]
    fn token_not_eq_is_lexed() {
        assert!(kinds("a != b").contains(&Tok::NotEq), "{:?}", kinds("a != b"));
    }

    #[test]
    fn token_or_or_is_lexed() {
        assert!(kinds("a || b").contains(&Tok::OrOr), "{:?}", kinds("a || b"));
    }

    #[test]
    fn token_percent_is_lexed() {
        assert!(kinds("a % b").contains(&Tok::Percent), "{:?}", kinds("a % b"));
    }

    #[test]
    fn token_pipe_is_lexed() {
        assert!(kinds("a | b").contains(&Tok::Pipe), "{:?}", kinds("a | b"));
    }

    #[test]
    fn token_plus_is_lexed() {
        assert!(kinds("a + b").contains(&Tok::Plus), "{:?}", kinds("a + b"));
    }

    #[test]
    fn token_question_is_lexed() {
        assert!(kinds("a?").contains(&Tok::Question), "{:?}", kinds("a?"));
    }

    #[test]
    fn token_rbracket_is_lexed() {
        assert!(kinds("[a]").contains(&Tok::RBracket), "{:?}", kinds("[a]"));
    }

    #[test]
    fn token_rparen_is_lexed() {
        assert!(kinds("(a)").contains(&Tok::RParen), "{:?}", kinds("(a)"));
    }

    #[test]
    fn token_semi_is_lexed() {
        assert!(kinds("a;").contains(&Tok::Semi), "{:?}", kinds("a;"));
    }

    #[test]
    fn token_shl_is_lexed() {
        assert!(kinds("a << 1").contains(&Tok::Shl), "{:?}", kinds("a << 1"));
    }

    #[test]
    fn token_shr_is_lexed() {
        assert!(kinds("a >> 1").contains(&Tok::Shr), "{:?}", kinds("a >> 1"));
    }

    #[test]
    fn token_slash_is_lexed() {
        assert!(kinds("a / b").contains(&Tok::Slash), "{:?}", kinds("a / b"));
    }

    #[test]
    fn token_star_is_lexed() {
        assert!(kinds("a * b").contains(&Tok::Star), "{:?}", kinds("a * b"));
    }

    #[test]
    fn token_tilde_is_lexed() {
        assert!(kinds("~a").contains(&Tok::Tilde), "{:?}", kinds("~a"));
    }

    #[test]
    fn token_int_literal_is_lexed_with_its_value() {
        assert_eq!(kinds("42"), vec![Tok::Int(42)]);
    }

    #[test]
    fn token_hex_literals_and_errors() {
        assert_eq!(kinds("0xFF"), vec![Tok::Int(255)]);
        assert_eq!(kinds("0x0"), vec![Tok::Int(0)]);
        assert_eq!(kinds("0x0a_bc"), vec![Tok::Int(0xabc)]);
        assert_eq!(kinds("0x7fffffffffffffff"), vec![Tok::Int(i64::MAX)]);
        let overflow = lex("0x8000000000000000").unwrap_err();
        assert!(overflow.contains("out of range"), "{overflow}");
        for bad in ["0x", "0x_1", "0x1_", "0x1__2", "0x1g"] {
            let err = lex(bad).unwrap_err();
            assert!(err.contains("bad hex integer literal"), "{bad}: {err}");
        }
    }
}
