//! Readability and style lints (opt-in `--style` on `--lint-report`).
//!
//! Checks:
//! - `import_order`: contiguous `import` lines must be sorted lexicographically.
//! - `naming_convention`: `snake_case` for `fn` / `let`; `PascalCase` for `struct` / `enum` / `trait`.
//! - `pub_doc_missing`: `pub` declarations (`fn`/`struct`/`enum`/`trait`) missing a preceding `///` doc comment.
//!
//! Respects `// allow: <rule> reason="..."` directives on the line immediately above.

use std::fs;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyleViolation {
    pub rule: &'static str,
    pub path: String,
    pub line: usize,
    pub message: String,
}

fn is_snake_case(name: &str) -> bool {
    let trimmed = name.trim_start_matches('_');
    if trimmed.is_empty() {
        return true;
    }
    trimmed.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn is_pascal_case(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_uppercase() && chars.all(|c| c.is_ascii_alphanumeric())
}

fn allowed_by_prev(lines: &[&str], idx: usize, rule: &str) -> bool {
    if idx == 0 {
        return false;
    }
    let prev = lines[idx - 1].trim();
    if let Some(rest) = prev.strip_prefix("// allow:") {
        let rest = rest.trim();
        return rest.starts_with(rule) && rest.contains("reason=\"");
    }
    false
}

fn first_ident(s: &str) -> Option<&str> {
    let s = s.trim_start();
    let end = s.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(s.len());
    if end == 0 { None } else { Some(&s[..end]) }
}

/// Check style/readability rules on one source string.
pub fn check_source(path: &str, src: &str) -> Vec<StyleViolation> {
    let lines: Vec<&str> = src.lines().collect();
    let mut out = Vec::new();
    let mut prev_import: Option<(usize, &str)> = None;

    for (idx, raw) in lines.iter().enumerate() {
        let line_no = idx + 1;
        let t = raw.trim();

        // 1. Contiguous import sorting.
        if let Some(rest) = t.strip_prefix("import ") {
            let imp = rest.trim().trim_end_matches(';').trim();
            if let Some((_, prev)) = prev_import {
                if imp < prev && !allowed_by_prev(&lines, idx, "import_order") {
                    out.push(StyleViolation {
                        rule: "import_order",
                        path: path.to_string(),
                        line: line_no,
                        message: format!("import `{}` should come before `{}`", imp, prev),
                    });
                }
            }
            prev_import = Some((line_no, imp));
            continue;
        } else if !t.is_empty() && !t.starts_with("//") {
            prev_import = None;
        }

        // Skip comments and attributes.
        if t.starts_with("//") || t.starts_with('@') || t.is_empty() {
            continue;
        }

        // 2. Public doc comments.
        if let Some(after_pub) = t.strip_prefix("pub ") {
            let is_decl = after_pub.starts_with("fn ")
                || after_pub.starts_with("struct ")
                || after_pub.starts_with("enum ")
                || after_pub.starts_with("trait ");
            if is_decl && !allowed_by_prev(&lines, idx, "pub_doc_missing") {
                let has_doc = idx > 0 && {
                    let mut j = idx;
                    let mut found = false;
                    while j > 0 {
                        j -= 1;
                        let p = lines[j].trim();
                        if p.starts_with("///") {
                            found = true;
                            break;
                        }
                        if p.starts_with('@') || p.is_empty() {
                            if p.is_empty() {
                                break;
                            }
                            continue;
                        }
                        break;
                    }
                    found
                };
                if !has_doc {
                    out.push(StyleViolation {
                        rule: "pub_doc_missing",
                        path: path.to_string(),
                        line: line_no,
                        message: "public declaration is missing a `///` doc comment".to_string(),
                    });
                }
            }
        }

        // 3. Naming conventions.
        let body = t.strip_prefix("pub ").unwrap_or(t);
        if let Some(rest) = body.strip_prefix("fn ") {
            if let Some(name) = first_ident(rest) {
                if !is_snake_case(name) && !allowed_by_prev(&lines, idx, "naming_convention") {
                    out.push(StyleViolation {
                        rule: "naming_convention",
                        path: path.to_string(),
                        line: line_no,
                        message: format!("function `{}` should be snake_case", name),
                    });
                }
            }
        } else if let Some(rest) = body.strip_prefix("let ") {
            if let Some(name) = first_ident(rest) {
                let after = rest.trim_start()[name.len()..].trim_start();
                // Skip struct/enum pattern destructuring like `let Reply { ... } = r;` or `let Some(x) = v;`.
                let is_pattern = after.starts_with('{') || after.starts_with('(');
                if !is_pattern && name != "_" && !is_snake_case(name) && !allowed_by_prev(&lines, idx, "naming_convention") {
                    out.push(StyleViolation {
                        rule: "naming_convention",
                        path: path.to_string(),
                        line: line_no,
                        message: format!("binding `{}` should be snake_case", name),
                    });
                }
            }
        } else if let Some(rest) = body
            .strip_prefix("struct ")
            .or_else(|| body.strip_prefix("enum "))
            .or_else(|| body.strip_prefix("trait "))
        {
            if let Some(name) = first_ident(rest) {
                if !is_pascal_case(name) && !allowed_by_prev(&lines, idx, "naming_convention") {
                    out.push(StyleViolation {
                        rule: "naming_convention",
                        path: path.to_string(),
                        line: line_no,
                        message: format!("type `{}` should be PascalCase", name),
                    });
                }
            }
        }
    }
    out
}

pub fn check_file(path: &Path) -> Result<Vec<StyleViolation>, String> {
    let src = fs::read_to_string(path).map_err(|e| format!("cannot read {}: {}", path.display(), e))?;
    Ok(check_source(&path.display().to_string(), &src))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_unsorted_imports() {
        let src = "import std.text;\nimport std.acl;\n";
        let vs = check_source("t.cm", src);
        assert_eq!(vs.len(), 1);
        assert_eq!(vs[0].rule, "import_order");
        assert_eq!(vs[0].line, 2);
    }

    #[test]
    fn detects_naming_and_doc_violations() {
        let src = "pub fn BadName() {}\nstruct bad_struct {}\n";
        let vs = check_source("t.cm", src);
        let rules: Vec<&str> = vs.iter().map(|v| v.rule).collect();
        assert_eq!(rules, vec!["pub_doc_missing", "naming_convention", "naming_convention"]);
    }

    #[test]
    fn respects_allow_directive_and_doc_comments() {
        let src = "/// Good doc.\npub fn good_name() {}\n// allow: naming_convention reason=\"ffi\"\nfn ForeignName() {}\n";
        let vs = check_source("t.cm", src);
        assert!(vs.is_empty(), "unexpected violations: {:?}", vs);
    }

    #[test]
    fn accepts_sorted_imports_and_snake_let() {
        let src = "import std.acl;\nimport std.text;\nfn ok() {\n    let my_val = 1;\n    let _internal = 2;\n    let Reply { err, data } = r;\n    let Some(v) = opt;\n}\n";
        assert!(check_source("t.cm", src).is_empty());
    }
}
