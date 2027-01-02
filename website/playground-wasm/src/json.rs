//! A minimal JSON reader and writer (no dependency, no `serde`): enough for the playground request and response.
//!
//! The reader is strict: anything that is not valid JSON is an error, and a request that is not an object is an error
//! too, so a malformed frame answers `bad_request` instead of reaching the compiler. The writer escapes what JSON
//! requires (`"`, `\`, control characters) and leaves every other character as UTF-8.

/// The deepest a frame may nest: a hostile frame (`{"a":{"a":{...}}}` 50,000 deep) would otherwise exhaust the stack
/// of the parser, and of the drop of the value it builds. The limit is checked while parsing, so the value never
/// gets deeper than this and nothing that walks or drops it recurses deeply.
pub const MAX_DEPTH: usize = 64;

/// A JSON value.
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    /// A number kept as written; an integer request field reads it with [`Json::as_i64`].
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    /// Members in written order; a duplicate key keeps the last one.
    Obj(Vec<(String, Json)>),
}

impl Json {
    /// The member `key` of an object.
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(members) => members.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// The value as an integer, when it is a number with no fractional part that fits `i64`.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Json::Num(n) if n.is_finite() && n.fract() == 0.0 && *n >= -(2f64.powi(53)) && *n <= 2f64.powi(53) => Some(*n as i64),
            _ => None,
        }
    }

    /// The value as a string.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    /// The value as an array.
    pub fn as_arr(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(items) => Some(items),
            _ => None,
        }
    }

    /// Whether the value is `null`.
    pub fn is_null(&self) -> bool {
        matches!(self, Json::Null)
    }
}

/// Parses a whole JSON document. Trailing content after the value is an error.
pub fn parse(text: &str) -> Result<Json, String> {
    let bytes: Vec<char> = text.chars().collect();
    let mut p = Parser { src: &bytes, pos: 0, depth: 0 };
    p.ws();
    let value = p.value()?;
    p.ws();
    if p.pos != p.src.len() {
        return Err(format!("trailing content at offset {}", p.pos));
    }
    Ok(value)
}

struct Parser<'a> {
    src: &'a [char],
    pos: usize,
    depth: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<char> {
        self.src.get(self.pos).copied()
    }

    fn ws(&mut self) {
        while matches!(self.peek(), Some(' ') | Some('\t') | Some('\n') | Some('\r')) {
            self.pos += 1;
        }
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn value(&mut self) -> Result<Json, String> {
        match self.peek() {
            None => Err("unexpected end of input".to_string()),
            Some('{') => self.object(),
            Some('[') => self.array(),
            Some('"') => self.string().map(Json::Str),
            Some('t') => self.word("true", Json::Bool(true)),
            Some('f') => self.word("false", Json::Bool(false)),
            Some('n') => self.word("null", Json::Null),
            Some(c) if c == '-' || c.is_ascii_digit() => self.number(),
            Some(c) => Err(format!("unexpected character `{}` at offset {}", c, self.pos)),
        }
    }

    fn word(&mut self, w: &str, v: Json) -> Result<Json, String> {
        for c in w.chars() {
            if !self.eat(c) {
                return Err(format!("bad literal at offset {}", self.pos));
            }
        }
        Ok(v)
    }

    /// Enters a container: the nesting limit is checked here, so a frame deeper than [`MAX_DEPTH`] is an error and
    /// the parser never recurses further.
    fn enter(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(format!("the frame nests deeper than {} levels", MAX_DEPTH));
        }
        Ok(())
    }

    fn object(&mut self) -> Result<Json, String> {
        self.enter()?;
        self.pos += 1;
        let mut members = Vec::new();
        self.ws();
        if self.eat('}') {
            self.depth -= 1;
            return Ok(Json::Obj(members));
        }
        loop {
            self.ws();
            let key = self.string()?;
            self.ws();
            if !self.eat(':') {
                return Err(format!("expected `:` at offset {}", self.pos));
            }
            self.ws();
            let value = self.value()?;
            members.push((key, value));
            self.ws();
            if self.eat(',') {
                continue;
            }
            if self.eat('}') {
                self.depth -= 1;
                return Ok(Json::Obj(members));
            }
            return Err(format!("expected `,` or `}}` at offset {}", self.pos));
        }
    }

    fn array(&mut self) -> Result<Json, String> {
        self.enter()?;
        self.pos += 1;
        let mut items = Vec::new();
        self.ws();
        if self.eat(']') {
            self.depth -= 1;
            return Ok(Json::Arr(items));
        }
        loop {
            self.ws();
            items.push(self.value()?);
            self.ws();
            if self.eat(',') {
                continue;
            }
            if self.eat(']') {
                self.depth -= 1;
                return Ok(Json::Arr(items));
            }
            return Err(format!("expected `,` or `]` at offset {}", self.pos));
        }
    }

    fn string(&mut self) -> Result<String, String> {
        if !self.eat('"') {
            return Err(format!("expected a string at offset {}", self.pos));
        }
        let mut out = String::new();
        loop {
            let Some(c) = self.peek() else {
                return Err("unterminated string".to_string());
            };
            self.pos += 1;
            match c {
                '"' => return Ok(out),
                '\\' => {
                    let Some(e) = self.peek() else {
                        return Err("unterminated escape".to_string());
                    };
                    self.pos += 1;
                    match e {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'b' => out.push('\u{8}'),
                        'f' => out.push('\u{c}'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'u' => {
                            let hi = self.hex4()?;
                            let c = if (0xD800..0xDC00).contains(&hi) {
                                if !self.eat('\\') || !self.eat('u') {
                                    return Err("a lone surrogate is not a character".to_string());
                                }
                                let lo = self.hex4()?;
                                if !(0xDC00..0xE000).contains(&lo) {
                                    return Err("a lone surrogate is not a character".to_string());
                                }
                                let cp = 0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00);
                                char::from_u32(cp).ok_or_else(|| "bad code point".to_string())?
                            } else {
                                char::from_u32(hi).ok_or_else(|| "bad code point".to_string())?
                            };
                            out.push(c);
                        }
                        other => return Err(format!("bad escape `\\{}`", other)),
                    }
                }
                c if (c as u32) < 0x20 => return Err("a control character is not allowed in a string".to_string()),
                c => out.push(c),
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, String> {
        let mut v = 0u32;
        for _ in 0..4 {
            let Some(c) = self.peek() else {
                return Err("truncated \\u escape".to_string());
            };
            let d = c.to_digit(16).ok_or_else(|| format!("bad hex digit `{}`", c))?;
            self.pos += 1;
            v = v * 16 + d;
        }
        Ok(v)
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.pos;
        self.eat('-');
        while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.eat('.') {
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some('e') | Some('E')) {
            self.pos += 1;
            if matches!(self.peek(), Some('+') | Some('-')) {
                self.pos += 1;
            }
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        let text: String = self.src[start..self.pos].iter().collect();
        text.parse::<f64>().map(Json::Num).map_err(|_| format!("bad number `{}`", text))
    }
}

/// Appends `s` as a JSON string (with the quotes).
pub fn write_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Appends `s` as a JSON string, or `null` when it is absent.
pub fn write_opt_str(out: &mut String, s: Option<&str>) {
    match s {
        Some(s) => write_str(out, s),
        None => out.push_str("null"),
    }
}
