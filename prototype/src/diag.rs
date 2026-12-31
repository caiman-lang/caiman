//! Diagnostics for people and for tools (lane 045, DECISIONS 103.37 and 103.61).
//!
//! The checkers produce one string per problem: `error[E1401]: text (R-TYP-1) at line 3`, optionally followed by a
//! line `help: fix`. This module splits that string into fields once, at the edge. The human text keeps the code
//! (a name to look up) but never the internal rule id; `--diagnostics=json` carries code, span, rule, reason and fix
//! in a stable schema (docs/spec/DIAGNOSTICS_JSON.md, schema 1).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

static JSON: AtomicBool = AtomicBool::new(false);
/// Warnings of the front end that `--diagnostics=json` holds until `flush_warnings` prints them (B-541).
static PENDING: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// `--diagnostics=json`: print the diagnostics as one JSON document on stderr instead of text.
pub fn set_json(on: bool) {
    JSON.store(on, Ordering::Relaxed);
}

/// Whether `--diagnostics=json` is on.
pub fn json_on() -> bool {
    JSON.load(Ordering::Relaxed)
}

pub struct Diag {
    /// `error`, or `warning` when the message starts with `warning[`.
    pub severity: &'static str,
    pub code: Option<String>,
    pub line: Option<usize>,
    /// The file of a line outside the entry file, when the message names it (` at line L of F`, lane 158).
    pub file: Option<String>,
    pub rule: Option<String>,
    pub reason: String,
    /// The reason as written for people, with its `at line N` where the checker put it.
    text: String,
    /// The fix was derived by this module (a parse error's expected token), not written by the checker: JSON only.
    derived: bool,
    pub fix: Option<String>,
    /// `compile` for the checker and parser, `run` for a stop while the program runs.
    pub phase: &'static str,
}

/// Cut `(R-XXX-N)` (or `(R-A-1, R-B-2)`) out of `s`; returns the rest and the rule text.
fn take_rule(s: &str) -> (String, Option<String>) {
    let b = s.as_bytes();
    let mut i = 0;
    while let Some(off) = s[i..].find("(R-") {
        let start = i + off;
        if let Some(close) = s[start..].find(')') {
            let inner = &s[start + 1..start + close];
            let ok = inner.split(',').all(|p| {
                let p = p.trim();
                let parts: Vec<&str> = p.split('-').collect();
                parts.len() == 3 && parts[0] == "R" && !parts[1].is_empty() && parts[1].chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) && !parts[2].is_empty() && parts[2].chars().all(|c| c.is_ascii_digit())
            });
            if ok {
                let mut head = s[..start].to_string();
                // Drop the space before the bracket; when the bracket ends the text keep the rest as it is.
                if head.ends_with(' ') {
                    head.pop();
                }
                let tail = &s[start + close + 1..];
                let _ = b;
                return (format!("{}{}", head, tail), Some(inner.to_string()));
            }
        }
        i = start + 3;
    }
    (s.to_string(), None)
}

pub fn parse(raw: &str, phase: &'static str) -> Diag {
    let (first, help) = match raw.split_once("\nhelp: ") {
        Some((a, h)) => (a, Some(h.trim().to_string())),
        None => (raw, None),
    };
    let severity = if first.starts_with("warning") { "warning" } else { "error" };
    let mut rest = first.trim_start_matches(severity).to_string();
    let mut code = None;
    if let Some(r) = rest.strip_prefix('[') {
        if let Some((c, after)) = r.split_once(']') {
            code = Some(c.to_string());
            rest = after.to_string();
        }
    }
    let rest = rest.strip_prefix(':').unwrap_or(&rest).trim().to_string();
    let (rest, rule) = take_rule(&rest);
    // The span: the first ` at line N` of the text, and the file after it when the line is in another file
    // (` at line L of F`, lane 158). The path runs to the end of the line or to a `: `.
    let mut line = None;
    let mut file = None;
    let mut reason = rest.clone();
    if let Some(p) = rest.find(" at line ") {
        let digits: String = rest[p + 9..].chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(n) = digits.parse::<usize>() {
            line = Some(n);
            let mut end = p + 9 + digits.len();
            if let Some(path) = rest[end..].strip_prefix(" of ") {
                let path = path.lines().next().unwrap_or("");
                let cut = path.find(": ").unwrap_or(path.len());
                file = Some(path[..cut].trim().to_string());
                end += 4 + cut;
            }
            reason = format!("{}{}", &rest[..p], &rest[end..]);
        }
    }
    // A parse error that says what it expected carries that as its fix: write it.
    let derived = help.is_none();
    let help = help.or_else(|| {
        let i = rest.find("expected ")? + 9;
        let what = rest[i..].split(", found").next()?.trim();
        if what.is_empty() || !rest.contains("parse error") {
            return None;
        }
        Some(format!("write {} here", what))
    });
    Diag { severity, code, line, file, rule, reason: reason.trim().to_string(), text: rest, derived, fix: help, phase }
}

impl Diag {
    /// The text a person reads: `error[E1401]: reason at line 3` and the `help:` line, with no rule id.
    pub fn human(&self) -> String {
        let mut s = String::from(self.severity);
        if let Some(c) = &self.code {
            s.push_str(&format!("[{}]", c));
        }
        s.push_str(": ");
        s.push_str(&self.text);
        if let Some(f) = self.fix.as_ref().filter(|_| !self.derived) {
            s.push_str(&format!("\nhelp: {}", f));
        }
        s
    }

    fn json(&self, file: &str) -> String {
        let file = self.file.as_deref().unwrap_or(file);
        let q =|o: &Option<String>| o.as_ref().map_or("null".to_string(), |v| jstr(v));
        let line = self.line.map_or("null".to_string(), |l| l.to_string());
        format!(
            "{{\"code\": {}, \"severity\": \"{}\", \"phase\": \"{}\", \"span\": {{\"file\": {}, \"line\": {}, \"end_line\": {}}}, \"rule\": {}, \"reason\": {}, \"fix\": {}}}",
            q(&self.code),
            self.severity,
            self.phase,
            jstr(file),
            line,
            line,
            q(&self.rule),
            jstr(&self.reason),
            q(&self.fix)
        )
    }
}

fn jstr(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// The JSON document for these raw diagnostics, all of one phase: `{"schema": 1, "diagnostics": [...]}`.
pub fn to_json(raw: &[String], file: &str, phase: &'static str) -> String {
    let items: Vec<(&str, &'static str)> = raw.iter().map(|r| (r.as_str(), phase)).collect();
    to_json_phased(&items, file)
}

/// The same document for (raw diagnostic, phase) pairs: each diagnostic keeps its own phase (B-1075).
fn to_json_phased(items: &[(&str, &'static str)], file: &str) -> String {
    let items: Vec<String> = items
        .iter()
        .flat_map(|&(r, phase)| split_multi(&crate::loader::show_lines(r)).into_iter().map(move |d| parse(&d, phase).json(file)))
        .collect();
    format!("{{\"schema\": 1, \"diagnostics\": [{}]}}", items.join(", "))
}

/// The document of an emit: the held warnings keep phase `compile` whatever the phase of the call, the new items take it.
fn document(held: Vec<String>, raw: &[String], file: &str, phase: &'static str) -> String {
    let items: Vec<(&str, &'static str)> = held.iter().map(|r| (r.as_str(), "compile")).chain(raw.iter().map(|r| (r.as_str(), phase))).collect();
    to_json_phased(&items, file)
}

/// A raw string may hold several diagnostics joined by newlines (the package gate joins with `\n`): a line that starts
/// with `error` or `warning` begins a new one, any other line (`help:`) belongs to the previous.
fn split_multi(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for l in raw.lines() {
        if l.starts_with("error") || l.starts_with("warning") || out.is_empty() {
            out.push(l.to_string());
        } else if let Some(last) = out.last_mut() {
            last.push('\n');
            last.push_str(l);
        }
    }
    out
}

/// Print compile-time diagnostics to stderr in the chosen format. `file` names the source in the JSON span.
pub fn emit(raw: &[String], file: &str) {
    emit_phase(raw, file, "compile");
}

/// Hold front-end warnings (W1610, W1611) until the front end has passed, then `flush_warnings` prints them as their own
/// JSON document (B-541). Text mode prints them at once.
pub fn defer_warnings(ws: &[String]) {
    if !ws.is_empty() {
        PENDING.lock().unwrap_or_else(|e| e.into_inner()).extend(ws.iter().cloned());
    }
}

fn take_pending() -> Vec<String> {
    std::mem::take(&mut *PENDING.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Print the held warnings as their own document; nothing when there are none. Every mode that runs or emits calls it
/// right after the front end passes, so the warnings are out before the program starts (B-1077). A run that stops
/// afterwards prints that error in a second document through `emit_phase`.
pub fn flush_warnings(file: &str) {
    let ws = take_pending();
    if !ws.is_empty() {
        eprintln!("{}", to_json(&ws, file, "compile"));
    }
}

/// A `Fatal` load error (an unreadable file, E1606, E1502, B-1070): the text line of `loader::fatal_line` as before, or
/// with `--diagnostics=json` one document of phase `compile`. A message with ` at line N of F` names that file in the span,
/// any other the file given on the command line.
pub fn emit_fatal(msg: &str, file: &str) {
    if JSON.load(Ordering::Relaxed) {
        eprintln!("{}", document(take_pending(), &[msg.to_string()], file, "compile"));
    } else {
        eprintln!("{}", human_lines(&crate::loader::fatal_line(msg)));
    }
}

pub fn emit_phase(raw: &[String], file: &str, phase: &'static str) {
    if JSON.load(Ordering::Relaxed) {
        eprintln!("{}", document(take_pending(), raw, file, phase));
    } else {
        for r in raw {
            for d in split_multi(&crate::loader::show_lines(r)) {
                eprintln!("{}", parse(&d, phase).human());
            }
        }
    }
}

/// Format raw diagnostic text the way the plain run prints it (B-1824): expand joined-program lines and drop `(R-...)`
/// rule tags from diagnostic lines while leaving plain fatal messages untouched.
pub fn human_lines(raw: &str) -> String {
    let shown = crate::loader::show_lines(raw);
    if shown.is_empty() {
        return shown;
    }
    split_multi(&shown)
        .into_iter()
        .map(|d| {
            let trimmed = d.trim_start();
            if trimmed.starts_with("error[") || trimmed.starts_with("warning[") || trimmed.starts_with("error:") || trimmed.starts_with("warning:") {
                parse(trimmed, "compile").human()
            } else {
                d
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rule_id_leaves_the_human_text_and_stays_in_the_field() {
        let d = parse("error[E1401]: type mismatch: expected Int, found Bool (R-TYP-1) at line 2", "compile");
        assert_eq!(d.code.as_deref(), Some("E1401"));
        assert_eq!(d.rule.as_deref(), Some("R-TYP-1"));
        assert_eq!(d.line, Some(2));
        assert_eq!(d.human(), "error[E1401]: type mismatch: expected Int, found Bool at line 2");
    }

    #[test]
    fn help_line_is_the_fix() {
        let d = parse("error[E0107]: dropped (R-OWN-7) at line 4\nhelp: call `close()`", "compile");
        assert_eq!(d.fix.as_deref(), Some("call `close()`"));
        assert_eq!(d.human(), "error[E0107]: dropped at line 4\nhelp: call `close()`");
    }

    #[test]
    fn parse_error_has_no_code_and_keeps_its_line() {
        let d = parse("error: parse error at line 3: expected `;`, found `}`", "compile");
        assert_eq!(d.code, None);
        assert_eq!(d.line, Some(3));
        assert_eq!(d.rule, None);
    }

    #[test]
    fn a_line_of_another_file_keeps_its_file() {
        let d = parse("error: parse error at line 3 of lib/h.cm: expected `;`, found `}`", "compile");
        assert_eq!(d.line, Some(3));
        assert_eq!(d.file.as_deref(), Some("lib/h.cm"));
        assert_eq!(d.reason, "parse error: expected `;`, found `}`");
        assert_eq!(d.human(), "error: parse error at line 3 of lib/h.cm: expected `;`, found `}`");
    }

    #[test]
    fn a_warning_is_severity_warning_with_its_line() {
        let d = parse("warning[W1610]: `f` calls itself as its last step at line 3", "compile");
        assert_eq!(d.severity, "warning");
        assert_eq!(d.code.as_deref(), Some("W1610"));
        assert_eq!(d.line, Some(3));
        assert_eq!(d.human(), "warning[W1610]: `f` calls itself as its last step at line 3");
        let j = to_json(&["warning[W1611]: a at line 2".to_string(), "error[E1401]: b at line 4".to_string()], "x.cm", "compile");
        assert!(j.contains("\"severity\": \"warning\"") && j.contains("\"severity\": \"error\""), "{}", j);
    }

    #[test]
    fn json_escapes_and_has_every_field() {
        let j = to_json(&["error[E1401]: a \"b\" (R-TYP-1) at line 2\nhelp: fix it".to_string()], "x.cm", "compile");
        for k in ["\"code\": \"E1401\"", "\"rule\": \"R-TYP-1\"", "\"line\": 2", "\"fix\": \"fix it\"", "a \\\"b\\\"", "\"schema\": 1"] {
            assert!(j.contains(k), "{} in {}", k, j);
        }
    }

    #[test]
    fn a_held_warning_keeps_phase_compile_next_to_a_run_time_stop() {
        let held = vec!["warning[W1610]: `f` calls itself as its last step at line 3".to_string()];
        let j = document(held, &["error: integer overflow at line 9".to_string()], "x.cm", "run");
        let phases: Vec<&str> = j.match_indices("\"phase\": \"").map(|(i, m)| j[i + m.len()..].split('"').next().unwrap()).collect();
        assert_eq!(phases, ["compile", "run"], "{}", j);
        assert!(j.find("\"severity\": \"warning\"").unwrap() < j.find("\"severity\": \"error\"").unwrap(), "{}", j);
    }

    #[test]
    fn human_lines_drops_rule_tags_and_keeps_plain_messages() {
        let raw = "error[E1407]: non-exhaustive `match` (R-TRT-10) at line 3 of app/main.cm\nhelp: end with `_`";
        assert_eq!(human_lines(raw), "error[E1407]: non-exhaustive `match` at line 3 of app/main.cm\nhelp: end with `_`");
        assert_eq!(human_lines("cannot open foo.cm: no such file"), "cannot open foo.cm: no such file");
    }
}
