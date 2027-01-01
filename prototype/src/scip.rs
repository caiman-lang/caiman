//! Zero-dependency SCIP-compatible JSON indexer & AST summary emitter for Caiman.
//!
//! Subcommands:
//! - `caiman-proto scip [--out index.scip.json] <file-or-dir>...`
//!   Emits a SCIP-compatible JSON index with `metadata`, `documents`, `occurrences` (exact 0-indexed
//!   `[line, start_col, line, end_col]` ranges from `lexer::lex_layout`), and `symbols` (with `///` doc comments).
//! - `caiman-proto --emit-ast <file.cm>`
//!   Emits a JSON summary of the parsed AST (`fns`, `structs`, `enums`, `traits`, `statics`, `registries`, `tests`).

use crate::lexer::{self, LayoutItem, Tok};
use crate::parser;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Debug, Clone)]
struct SymbolDecl {
    symbol: String,
    kind: &'static str, // "fn" | "struct" | "enum" | "trait" | "static" | "registry"
    name: String,
    line0: usize,
    col0: usize,
    end_col0: usize,
    docs: Vec<String>,
}

#[derive(Debug, Clone)]
struct Occurrence {
    line0: usize,
    col0: usize,
    end_col0: usize,
    symbol: String,
    symbol_roles: u32, // SCIP bit 0 = Definition (1), 0 = ReadAccess/Reference
}

#[derive(Debug, Clone)]
struct DocIndex {
    relative_path: String,
    decls: Vec<SymbolDecl>,
    occurrences: Vec<Occurrence>,
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn scip_symbol_for(rel_path: &str, kind: &str, name: &str) -> String {
    let suffix = match kind {
        "fn" => format!("{}().", name),
        "struct" | "enum" | "trait" => format!("{}#", name),
        _ => format!("{}.", name),
    };
    format!("caiman . `{}`/`{}`", rel_path, suffix)
}

fn collect_cm_files(path: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    if path.is_file() {
        if path.extension().and_then(|e| e.to_str()) == Some("cm") {
            out.push(path.to_path_buf());
        }
        return Ok(());
    }
    if path.is_dir() {
        let mut entries: Vec<_> = fs::read_dir(path)
            .map_err(|e| format!("cannot read {}: {}", path.display(), e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("cannot read {}: {}", path.display(), e))?;
        entries.sort_by_key(|e| e.path());
        for entry in entries {
            let p = entry.path();
            if p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with('.')) {
                continue;
            }
            collect_cm_files(&p, out)?;
        }
        return Ok(());
    }
    Err(format!("path not found: {}", path.display()))
}

fn docs_above(lines: &[&str], line1: usize) -> Vec<String> {
    let mut docs = Vec::new();
    let mut idx = line1.saturating_sub(1);
    while idx > 0 {
        idx -= 1;
        let t = lines[idx].trim();
        if let Some(d) = t.strip_prefix("///") {
            docs.push(d.trim().to_string());
        } else {
            break;
        }
    }
    docs.reverse();
    docs
}

fn extract_decls(rel_path: &str, src: &str) -> Result<Vec<SymbolDecl>, String> {
    let items = lexer::lex_layout(src)?;
    let lines: Vec<&str> = src.lines().collect();
    let toks: Vec<(Tok, String, usize, usize)> = items
        .into_iter()
        .filter_map(|it| match it {
            LayoutItem::Tok { tok, raw, line, col } => Some((tok, raw, line, col)),
            _ => None,
        })
        .collect();

    let mut decls = Vec::new();
    let mut depth: usize = 0;
    let mut i = 0usize;
    while i < toks.len() {
        let (tok, raw, line, col) = &toks[i];
        match tok {
            Tok::LBrace => depth += 1,
            Tok::RBrace => depth = depth.saturating_sub(1),
            Tok::Ident(_) if depth == 0 => {
                let kind = match raw.as_str() {
                    "fn" => Some("fn"),
                    "struct" => Some("struct"),
                    "enum" => Some("enum"),
                    "trait" => Some("trait"),
                    "static" => Some("static"),
                    "registry" => Some("registry"),
                    _ => None,
                };
                if let Some(k) = kind {
                    if let Some((Tok::Ident(name), _, nline, ncol)) = toks.get(i + 1) {
                        let line0 = nline.saturating_sub(1);
                        let col0 = ncol.saturating_sub(1);
                        let end_col0 = col0 + name.chars().count();
                        decls.push(SymbolDecl {
                            symbol: scip_symbol_for(rel_path, k, name),
                            kind: k,
                            name: name.clone(),
                            line0,
                            col0,
                            end_col0,
                            docs: docs_above(&lines, *line),
                        });
                        i += 1;
                    }
                }
            }
            _ => {}
        }
        let _ = col;
        i += 1;
    }
    Ok(decls)
}

fn build_index(inputs: &[(String, String)]) -> Result<Vec<DocIndex>, String> {
    let mut all_decls: Vec<(String, Vec<SymbolDecl>)> = Vec::new();
    let mut global_symbols: HashMap<String, String> = HashMap::new();

    for (rel, src) in inputs {
        let decls = extract_decls(rel, src)?;
        for d in &decls {
            global_symbols.entry(d.name.clone()).or_insert_with(|| d.symbol.clone());
        }
        all_decls.push((rel.clone(), decls));
    }

    let mut docs = Vec::with_capacity(inputs.len());
    for ((rel, src), (_, decls)) in inputs.iter().zip(all_decls.into_iter()) {
        let mut local_symbols: HashMap<String, String> = global_symbols.clone();
        for d in &decls {
            local_symbols.insert(d.name.clone(), d.symbol.clone());
        }

        let mut def_positions: HashMap<(usize, usize), &str> = HashMap::new();
        let mut occs = Vec::new();
        for d in &decls {
            def_positions.insert((d.line0, d.col0), d.symbol.as_str());
            occs.push(Occurrence {
                line0: d.line0,
                col0: d.col0,
                end_col0: d.end_col0,
                symbol: d.symbol.clone(),
                symbol_roles: 1, // Definition
            });
        }

        let items = lexer::lex_layout(src)?;
        for it in items {
            if let LayoutItem::Tok { tok: Tok::Ident(name), line, col, .. } = it {
                let line0 = line.saturating_sub(1);
                let col0 = col.saturating_sub(1);
                if def_positions.contains_key(&(line0, col0)) {
                    continue;
                }
                if let Some(sym) = local_symbols.get(&name) {
                    occs.push(Occurrence {
                        line0,
                        col0,
                        end_col0: col0 + name.chars().count(),
                        symbol: sym.clone(),
                        symbol_roles: 0, // Reference
                    });
                }
            }
        }
        occs.sort_by_key(|o| (o.line0, o.col0));
        docs.push(DocIndex { relative_path: rel.clone(), decls, occurrences: occs });
    }
    Ok(docs)
}

/// Render a SCIP-compatible JSON document from indexed files.
pub fn render_scip_json(inputs: &[(String, String)]) -> Result<String, String> {
    let docs = build_index(inputs)?;
    let mut doc_json = Vec::with_capacity(docs.len());
    for d in &docs {
        let occ_json: Vec<String> = d
            .occurrences
            .iter()
            .map(|o| {
                format!(
                    "{{\"range\":[{},{},{},{}],\"symbol\":\"{}\",\"symbol_roles\":{}}}",
                    o.line0,
                    o.col0,
                    o.line0,
                    o.end_col0,
                    json_escape(&o.symbol),
                    o.symbol_roles
                )
            })
            .collect();
        let sym_json: Vec<String> = d
            .decls
            .iter()
            .map(|s| {
                let docs_arr: Vec<String> = s.docs.iter().map(|l| format!("\"{}\"", json_escape(l))).collect();
                format!(
                    "{{\"symbol\":\"{}\",\"kind\":\"{}\",\"documentation\":[{}]}}",
                    json_escape(&s.symbol),
                    s.kind,
                    docs_arr.join(",")
                )
            })
            .collect();
        doc_json.push(format!(
            "{{\"language\":\"caiman\",\"relative_path\":\"{}\",\"occurrences\":[{}],\"symbols\":[{}]}}",
            json_escape(&d.relative_path),
            occ_json.join(","),
            sym_json.join(",")
        ));
    }
    Ok(format!(
        "{{\"metadata\":{{\"version\":0,\"tool_info\":{{\"name\":\"caiman\",\"version\":\"0.1.0\"}},\"project_root\":\".\"}},\"documents\":[{}]}}",
        doc_json.join(",")
    ))
}

/// Render a JSON summary of the parsed AST of one Caiman file (`--emit-ast`).
pub fn render_ast_json(src: &str) -> Result<String, String> {
    let prog = parser::parse(src)?;
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    counts.insert("fns", prog.fns.len());
    counts.insert("structs", prog.structs.len());
    counts.insert("enums", prog.enums.len());
    counts.insert("traits", prog.traits.len());
    counts.insert("trait_impls", prog.trait_impls.len());
    counts.insert("statics", prog.statics.len());
    counts.insert("registries", prog.registries.len());
    counts.insert("tests", prog.tests.len());
    counts.insert("examples", prog.examples.len());
    counts.insert("benches", prog.benches.len());

    let fns: Vec<String> = prog
        .fns
        .iter()
        .map(|f| format!("{{\"name\":\"{}\"}}", json_escape(&f.name)))
        .collect();
    let structs: Vec<String> = prog
        .structs
        .iter()
        .map(|s| format!("{{\"name\":\"{}\",\"unique\":{},\"resource\":{}}}", json_escape(&s.name), s.unique, s.resource))
        .collect();
    let enums: Vec<String> = prog
        .enums
        .iter()
        .map(|e| format!("{{\"name\":\"{}\",\"line\":{},\"variants\":{}}}", json_escape(&e.name), e.line, e.variants.len()))
        .collect();
    let traits: Vec<String> = prog
        .traits
        .iter()
        .map(|t| format!("{{\"name\":\"{}\",\"line\":{},\"methods\":{}}}", json_escape(&t.name), t.line, t.methods.len()))
        .collect();
    let statics: Vec<String> = prog
        .statics
        .iter()
        .map(|s| format!("{{\"name\":\"{}\"}}", json_escape(&s.name)))
        .collect();
    let registries: Vec<String> = prog
        .registries
        .iter()
        .map(|r| format!("{{\"name\":\"{}\"}}", json_escape(&r.name)))
        .collect();

    Ok(format!(
        "{{\"counts\":{{{}}},\"fns\":[{}],\"structs\":[{}],\"enums\":[{}],\"traits\":[{}],\"statics\":[{}],\"registries\":[{}]}}",
        counts.iter().map(|(k, v)| format!("\"{}\":{}", k, v)).collect::<Vec<_>>().join(","),
        fns.join(","),
        structs.join(","),
        enums.join(","),
        traits.join(","),
        statics.join(","),
        registries.join(",")
    ))
}

/// CLI entry point for `caiman-proto scip [--out FILE] <file-or-dir>...`.
pub fn scip_cli(args: &[String]) -> ExitCode {
    let mut out_path: Option<String> = None;
    let mut raw_paths: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--out" {
            if let Some(p) = args.get(i + 1) {
                out_path = Some(p.clone());
                i += 2;
                continue;
            } else {
                eprintln!("error: --out requires a path");
                return ExitCode::from(2);
            }
        }
        raw_paths.push(args[i].clone());
        i += 1;
    }
    if raw_paths.is_empty() {
        eprintln!("usage: caiman scip [--out index.scip.json] <file-or-dir>...");
        return ExitCode::from(2);
    }

    let mut files = Vec::new();
    for p in &raw_paths {
        if let Err(e) = collect_cm_files(Path::new(p), &mut files) {
            eprintln!("error: {}", e);
            return ExitCode::from(2);
        }
    }
    let mut inputs = Vec::with_capacity(files.len());
    for f in files {
        match fs::read_to_string(&f) {
            Ok(src) => inputs.push((f.display().to_string(), src)),
            Err(e) => {
                eprintln!("error: cannot read {}: {}", f.display(), e);
                return ExitCode::from(2);
            }
        }
    }
    let json = match render_scip_json(&inputs) {
        Ok(j) => j,
        Err(e) => {
            eprintln!("error: {}", e);
            return ExitCode::from(1);
        }
    };
    if let Some(p) = out_path {
        if let Err(e) = fs::write(&p, format!("{}\n", json)) {
            eprintln!("error: cannot write {}: {}", p, e);
            return ExitCode::from(2);
        }
    } else {
        println!("{}", json);
    }
    ExitCode::SUCCESS
}

/// CLI entry point for `caiman-proto --emit-ast <file.cm>`.
pub fn emit_ast_cli(args: &[String]) -> ExitCode {
    let Some(path) = args.first() else {
        eprintln!("usage: caiman --emit-ast <file.cm>");
        return ExitCode::from(2);
    };
    let src = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: cannot read {}: {}", path, e);
            return ExitCode::from(2);
        }
    };
    match render_ast_json(&src) {
        Ok(json) => {
            println!("{}", json);
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error: {}", e);
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scip_indexes_definitions_references_and_docs() {
        let a = "/// Adds numbers.\nfn add(x: Int, y: Int): Int {\n    return x + y;\n}\n".to_string();
        let b = "fn main() {\n    let z = add(1, 2);\n}\n".to_string();
        let json = render_scip_json(&[("a.cm".into(), a), ("b.cm".into(), b)]).unwrap();
        assert!(json.contains("\"language\":\"caiman\""));
        assert!(json.contains("\"documentation\":[\"Adds numbers.\"]"));
        assert!(json.contains("\"symbol_roles\":1")); // definition
        assert!(json.contains("\"symbol_roles\":0")); // reference in b.cm
        assert!(json.contains("caiman . `a.cm`/`add().`"));
    }

    #[test]
    fn emit_ast_json_reports_top_level_items() {
        let src = "struct Point { x: Int, y: Int }\nenum Color { Red, Blue }\nfn origin(): Point { return Point { x: 0, y: 0 }; }\n";
        let json = render_ast_json(src).unwrap();
        assert!(json.contains("\"fns\":1"));
        assert!(json.contains("\"structs\":1"));
        assert!(json.contains("\"enums\":1"));
        assert!(json.contains("\"name\":\"origin\""));
        assert!(json.contains("\"name\":\"Point\""));
    }
}
