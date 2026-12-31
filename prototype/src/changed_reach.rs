//! `caiman-proto test --changed`: reach through calls (lane 186, B-750). The matrix helper (`tools/matrix_gen.py
//! --changed-units`) selects the units whose direct callees hold a changed core piece; a unit that reaches the piece
//! through another function was missed. Here the runner maps the changed lines of each `.cm` file to the functions
//! that hold them and walks its own call graph of each program it loads: a unit is selected when a function it calls,
//! directly or through others, was changed. A file whose every changed line lies inside a function the graph knows is
//! then reached by its units, not as a whole; any other changed line keeps whole-file reach (DECISIONS 115.144 R1).
//! The graph over-approximates: a call is matched by name, a function used as a value counts as called, and a function
//! that runs without a call by its name (a trait method, an `on_unwind` handler, a convert, a registry entry) counts as
//! reached by every unit. A changed line maps to a function only when it lies strictly inside its body (not on the
//! header or the closing line), so an edit that also removed or added a neighbouring item keeps whole-file reach.

use crate::allocs::LineMap;
use crate::parser::{Block, Expr, ExprKind, Program};
use crate::testlower::{walk_block, walk_expr, Visit};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Changed line ranges of each changed `.cm` file, by canonical path: (first, last, deletion), 1-based and inclusive.
/// A pure deletion after line `c` is (c, c + 1, true): the lines that are now neighbours.
pub type Hunks = BTreeMap<PathBuf, Vec<(usize, usize, bool)>>;

/// The `.cm` hunks of `git diff -U0 base` in the checkout `top`, plus every untracked `.cm` file as one hunk.
pub fn changed_hunks(top: &Path, base: &str) -> Result<Hunks, String> {
    let git = |args: &[&str]| -> Result<String, String> {
        let out = Command::new("git").current_dir(top).args(args).output().map_err(|e| format!("git: {}", e))?;
        if !out.status.success() {
            return Err(format!("git {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()));
        }
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    };
    let mut hunks = BTreeMap::new();
    for (rel, hs) in parse_hunks(&git(&["diff", "-U0", "--no-color", "--no-ext-diff", base, "--"])?) {
        hunks.insert(canonical(&top.join(rel)), hs);
    }
    for rel in git(&["ls-files", "--others", "--exclude-standard"])?.lines().filter(|l| l.ends_with(".cm")) {
        let p = top.join(rel);
        let n = std::fs::read_to_string(&p).map(|t| t.lines().count()).unwrap_or(0);
        hunks.insert(canonical(&p), vec![(1, n.max(1), false)]);
    }
    Ok(hunks)
}

/// `git diff -U0` text to the changed new-file line ranges of each `.cm` file (repository-relative), as `Hunks` holds them.
pub fn parse_hunks(diff: &str) -> BTreeMap<String, Vec<(usize, usize, bool)>> {
    let mut out: BTreeMap<String, Vec<(usize, usize, bool)>> = BTreeMap::new();
    let mut cur: Option<String> = None;
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            cur = None;
        } else if let Some(p) = line.strip_prefix("+++ ") {
            cur = p.strip_prefix("b/").filter(|p| p.ends_with(".cm")).map(|p| p.to_string());
        } else if let (Some(f), Some(h)) = (&cur, line.strip_prefix("@@ -")) {
            let Some(new) = h.split(' ').nth(1).and_then(|s| s.strip_prefix('+')) else { continue };
            let (start, count) = match new.split_once(',') {
                Some((s, c)) => (s.parse::<usize>().unwrap_or(0), c.parse::<usize>().unwrap_or(1)),
                None => (new.parse::<usize>().unwrap_or(0), 1),
            };
            let range = if count == 0 { (start, start + 1, true) } else { (start.max(1), start + count - 1, false) };
            out.entry(f.clone()).or_default().push(range);
        }
    }
    out
}

fn canonical(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// What the changed lines reach in one program: the functions they change (`changed`), the files whose every changed line
/// lies in such a function (`mapped`: their units are selected by reach, not as whole files) and the call graph.
pub struct ProgReach {
    pub changed: BTreeSet<String>,
    pub mapped: BTreeSet<PathBuf>,
    calls: BTreeMap<String, BTreeSet<String>>,
    /// Functions that run without a call by their name: reached by every unit.
    implicit: BTreeSet<String>,
}

impl ProgReach {
    /// Whether a unit whose body names `roots` reaches a changed function, directly or through calls.
    pub fn hits(&self, roots: &BTreeSet<String>) -> bool {
        if self.changed.is_empty() {
            return false;
        }
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut todo: Vec<&str> = roots.iter().chain(self.implicit.iter()).map(|s| s.as_str()).collect();
        while let Some(n) = todo.pop() {
            if !seen.insert(n) {
                continue;
            }
            if self.changed.contains(n) {
                return true;
            }
            if let Some(next) = self.calls.get(n) {
                todo.extend(next.iter().map(|s| s.as_str()));
            }
        }
        false
    }
}

/// The names a body uses that may be functions: calls, spawns, method names and plain names (a function passed as a
/// value). `check#`, the test runner's check, is left out.
struct Names(BTreeSet<String>);
impl Visit for Names {
    fn expr(&mut self, e: &mut Expr) {
        match &e.kind {
            ExprKind::Call { name, .. } | ExprKind::Spawn { name, .. } if name != "check#" => {
                self.0.insert(name.clone());
            }
            ExprKind::Method { name, .. } | ExprKind::StaticCall { name, .. } | ExprKind::Var(name) => {
                self.0.insert(name.clone());
            }
            _ => {}
        }
    }
}

pub fn names_of_block(b: &Block) -> BTreeSet<String> {
    let mut v = Names(BTreeSet::new());
    walk_block(&mut b.clone(), &mut v);
    v.0
}

pub fn names_of_expr(e: &Expr) -> BTreeSet<String> {
    let mut v = Names(BTreeSet::new());
    walk_expr(&mut e.clone(), &mut v);
    v.0
}

/// The last line of the item that starts on line `start` (1-based) of `lines`: where its braces close, or the `;` of an
/// equation form written before any brace. Braces in `"..."` text and `//` comments do not count. None when the text
/// ends first.
fn item_end(lines: &[&str], start: usize) -> Option<usize> {
    let mut depth = 0i64;
    let mut opened = false;
    for (i, l) in lines.iter().enumerate().skip(start.checked_sub(1)?) {
        let mut chars = l.chars().peekable();
        let mut in_str = false;
        while let Some(c) = chars.next() {
            if in_str {
                match c {
                    '\\' => {
                        chars.next();
                    }
                    '"' => in_str = false,
                    _ => {}
                }
                continue;
            }
            match c {
                '"' => in_str = true,
                '/' if chars.peek() == Some(&'/') => break,
                '{' => {
                    depth += 1;
                    opened = true;
                }
                '}' => {
                    depth -= 1;
                    if opened && depth == 0 {
                        return Some(i + 1);
                    }
                }
                ';' if !opened && depth == 0 => return Some(i + 1),
                _ => {}
            }
        }
    }
    None
}

/// The reach of `hunks` in one loaded program (`map`: expanded line to (repository-relative file, line); `root`: the
/// repository the map is relative to). Only plain functions are mapped: a trait method, an `on_unwind` handler or a
/// registry entry runs without a call by its name, so a changed line inside one keeps its file's whole-file reach.
pub fn prog_reach(prog: &Program, map: &LineMap, root: &Path, hunks: &Hunks) -> ProgReach {
    let mut calls: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for f in &prog.fns {
        calls.entry(f.name.clone()).or_default().extend(names_of_block(&f.body));
    }
    let in_registry: BTreeSet<&str> = prog.registries.iter().flat_map(|r| r.entries.iter().map(|(_, f, _)| f.as_str())).collect();
    let is_plain = |n: &str| n.chars().all(|c| c.is_alphanumeric() || c == '_') && !in_registry.contains(n);
    let implicit: BTreeSet<String> = prog.fns.iter().map(|f| f.name.clone()).filter(|n| !is_plain(n)).collect();
    // spans of the plain functions, by file: (first line, last line, name)
    let mut spans: BTreeMap<PathBuf, Vec<(usize, usize, String)>> = BTreeMap::new();
    let mut texts: BTreeMap<PathBuf, String> = BTreeMap::new();
    for f in &prog.fns {
        let plain = is_plain(&f.name);
        let Some((file, line)) = map.get(f.line.saturating_sub(1)) else { continue };
        let path = canonical(&root.join(&**file));
        if !plain || !hunks.contains_key(&path) {
            continue;
        }
        let text = texts.entry(path.clone()).or_insert_with(|| std::fs::read_to_string(&path).unwrap_or_default());
        let lines: Vec<&str> = text.lines().collect();
        if let Some(end) = item_end(&lines, *line) {
            spans.entry(path).or_default().push((*line, end, f.name.clone()));
        }
    }
    let mut changed = BTreeSet::new();
    let mut mapped = BTreeSet::new();
    for (path, hs) in hunks {
        let Some(ss) = spans.get(path) else { continue };
        let mut all_in = true;
        for &(lo, hi, del) in hs {
            // the hunk must lie inside one function's body: a deletion between two of its lines, or changed lines
            // after its header line and before its closing line; the functions it touches are changed
            let inside = ss.iter().any(|(a, b, _)| if del { *a <= lo && hi <= *b } else { *a < lo && hi < *b });
            all_in &= inside;
            changed.extend(ss.iter().filter(|(a, b, _)| *a <= hi && lo <= *b).map(|(_, _, n)| n.clone()));
        }
        if all_in {
            mapped.insert(path.clone());
        }
    }
    ProgReach { changed, mapped, calls, implicit }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hunks_of_a_diff() {
        let d = "diff --git a/x.cm b/x.cm\n--- a/x.cm\n+++ b/x.cm\n@@ -3 +3 @@\n-a\n+b\n@@ -9,2 +9,0 @@\n-c\n-d\n@@ -20,0 +21,3 @@\n+e\ndiff --git a/y.rs b/y.rs\n+++ b/y.rs\n@@ -1 +1 @@\n";
        let h = parse_hunks(d);
        assert_eq!(h.get("x.cm"), Some(&vec![(3, 3, false), (9, 10, true), (21, 23, false)]));
        assert!(!h.contains_key("y.rs"), "only .cm files are mapped here");
    }

    #[test]
    fn item_end_counts_braces_outside_text_and_comments() {
        let lines = ["fn f(x: Int): Int {", "    let s = \"}\"; // }", "    x", "}", "fn g() = 1;"];
        assert_eq!(item_end(&lines, 1), Some(4));
        assert_eq!(item_end(&lines, 5), Some(5));
    }

    /// Lane 500 (DECISIONS 117.500, B-1688): the names of an index assignment's index and value are reached.
    #[test]
    fn walk_index_assign_names_used_only_in_the_value_and_the_index_are_reached() {
        let prog = crate::parser::parse("fn helper(n: Int): Int { n }\nfn slot(n: Int): Int { n }\npub fn main() {\n    var v = [0, 1];\n    v[0 + slot(1)] = helper(2) + 1;\n}\n").expect("parses");
        let main = prog.fns.iter().find(|f| f.name == "main").expect("main");
        let names = names_of_block(&main.body);
        assert!(names.contains("helper"), "the value is walked: {:?}", names);
        assert!(names.contains("slot"), "the index is walked: {:?}", names);
    }
}
