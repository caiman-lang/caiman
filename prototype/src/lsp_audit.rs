//! Human Auditor DX lenses for `caiman lsp` (`B-2540`, `P-LSP-2`).
//!
//! Projects compiler-verified facts directly from `audit.rs`, `allocs.rs`, `ide_complete.rs`,
//! and `types.rs` into LSP `inlayHint`, `semanticTokens`, and `codeLens` responses with
//! zero duplicated scanners and zero runtime overhead.

use crate::allocs::{self, Report, Site};
use crate::audit::{self, AuditRow};
use crate::ide_ast::{self, LineStarts};
use crate::ide_complete::{self, LocalTypeInfo};
use crate::loader::Loaded;
use crate::parser::{Block, Expr, ExprKind, Lit, Program, Stmt};
use std::collections::{BTreeMap, BTreeSet};

pub const SEMANTIC_TOKEN_TYPES: &[&str] = &[
    "variable",
    "parameter",
    "function",
    "type",
    "enumMember",
    "decorator",
    "property",
];

pub const SEMANTIC_TOKEN_MODIFIERS: &[&str] = &[
    "caiman.classifiedPii",
    "caiman.linearResource",
    "caiman.mutableVar",
    "caiman.trustBoundary",
];

pub const MOD_CLASSIFIED_PII: u32 = 1 << 0;
pub const MOD_LINEAR_RESOURCE: u32 = 1 << 1;
pub const MOD_MUTABLE_VAR: u32 = 1 << 2;
pub const MOD_TRUST_BOUNDARY: u32 = 1 << 3;

pub const CMD_SHOW_AUDIT_SUMMARY: &str = "caiman.showAuditSummary";
pub const CMD_RUN_TEST_SEEDED: &str = "caiman.runTestSeeded";
pub const CMD_RUN_BENCH: &str = "caiman.runBench";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlayHint {
    pub line0: u32,
    pub col0: u32,
    pub label: String,
    /// LSP InlayHintKind: 1 = Type, 2 = Parameter
    pub kind: u8,
    pub tooltip: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemanticToken {
    pub line0: u32,
    pub col0: u32,
    pub len: u32,
    pub token_type: u32,
    pub token_modifiers: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeLens {
    pub line0: u32,
    pub title: String,
    pub command: String,
    pub args_json: Vec<String>,
}

/// Runs the exact lowering pipeline expected by `allocs::analyze` on a cloned `Program`.
/// Always runs `crate::lower::lower_is(&mut prog_clone)` before `allocs::analyze` so
/// `ExprKind::Is` never triggers an unreachable panic in `allocs.rs`.
pub fn analyze_allocs(loaded: &Loaded) -> Report {
    let mut file_pkgs = std::collections::HashMap::new();
    for f in &loaded.world.files {
        file_pkgs.insert(f.shown.clone(), f.pkg.clone());
        file_pkgs.insert(f.path.clone(), f.pkg.clone());
    }
    allocs::set_file_packages(file_pkgs);

    if let Ok((lowered, _notes)) = front_end_lower_for_allocs(loaded.prog.clone(), &loaded.typed) {
        return allocs::analyze(&lowered, &loaded.map);
    }

    let mut prog_clone = loaded.prog.clone();
    if crate::patlower::run(&mut prog_clone).is_err() {
        return Report { sites: Vec::new(), functions: Vec::new() };
    }
    crate::lower::lower_is(&mut prog_clone);
    allocs::analyze(&prog_clone, &loaded.map)
}

fn front_end_lower_for_allocs(
    mut prog: Program,
    typed: &crate::pkg::TypedCtx,
) -> Result<(Program, Vec<String>), Vec<String>> {
    crate::patlower::run(&mut prog)?;
    crate::types::resolve_param_variants(&mut prog);
    crate::types::normalise_modes(&mut prog)?;
    let each_errs = crate::each::check(&prog);
    if !each_errs.is_empty() {
        return Err(each_errs);
    }
    crate::mono::lower_registries(&mut prog)?;
    crate::mono::insert_coercions(&mut prog);
    let report = crate::checker::check(&prog);
    if !report.errors.is_empty() {
        return Err(crate::patlower::explain(report.errors));
    }
    let (type_errs, _lint, rets, facts) = crate::types::check_infer_facts(&prog, &report.inferred);
    if typed.active() {
        let errs = crate::pkg::typed_checks(typed, &facts);
        if !type_errs.is_empty() {
            return Err(crate::patlower::explain(type_errs));
        }
        if !errs.is_empty() {
            return Err(errs);
        }
    } else if !type_errs.is_empty() {
        return Err(crate::patlower::explain(type_errs));
    }
    crate::templower::normal_form(&mut prog, &facts.temps, crate::templower::mode())?;
    crate::patlower::unmark(&mut prog);
    for (name, ty) in rets {
        if let Some(f) = prog.fns.iter_mut().find(|f| f.name == name) {
            f.ret = Some(ty);
        }
    }
    let stats = crate::mono::monomorphize(&mut prog);
    if stats.total > 0 {
        let inst = crate::checker::check(&prog);
        if !inst.errors.is_empty() {
            return Err(inst.errors);
        }
        let (inst_errs, _, _) = crate::types::check_infer(&prog, &inst.inferred);
        if !inst_errs.is_empty() {
            return Err(inst_errs);
        }
    }
    crate::lower::lower_is(&mut prog);
    Ok((prog, Vec::new()))
}

fn active_file_index(loaded: &Loaded, file_path: Option<&str>) -> usize {
    let Some(fp) = file_path else {
        return 0;
    };
    let norm = fp.replace('\\', "/");
    let canon = std::fs::canonicalize(fp)
        .ok()
        .map(|p| p.to_string_lossy().replace('\\', "/"));
    for (i, f) in loaded.world.files.iter().enumerate() {
        let fpath = f.path.replace('\\', "/");
        let fshown = f.shown.replace('\\', "/");
        if fpath == norm
            || fshown == norm
            || canon.as_deref() == Some(fpath.as_str())
            || norm.ends_with(&format!("/{}", fshown))
        {
            return i;
        }
    }
    0
}

fn is_active_line(loaded: &Loaded, idx: usize, vline: usize) -> Option<usize> {
    let f = loaded.world.files.get(idx)?;
    let line_count = f.text.lines().count() + 1;
    let start = f.base + 1;
    let end = f.base + line_count;
    if vline >= start && vline <= end {
        Some(vline - f.base)
    } else {
        None
    }
}

fn active_shown(loaded: &Loaded, idx: usize) -> &str {
    loaded
        .world
        .files
        .get(idx)
        .map_or("main.cm", |f| f.shown.as_str())
}

fn line_end_lsp(src: &str, ls: &LineStarts, line1: usize) -> (u32, u32) {
    let line_str = src.lines().nth(line1.saturating_sub(1)).unwrap_or("");
    let line0 = line1.saturating_sub(1) as u32;
    let col0 = line_str.encode_utf16().count() as u32;
    let _ = ls;
    (line0, col0)
}

fn personal_error_types(prog: &Program) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for imp in &prog.impls {
        let is_personal = imp
            .fields
            .iter()
            .any(|(k, v)| k == "personal" && matches!(v, Lit::Bool(true)));
        if is_personal {
            out.insert(imp.type_name.clone());
        }
    }
    out
}

fn classified_field_set(loaded: Option<&Loaded>) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let Some(l) = loaded {
        for m in &l.world.manifests {
            out.extend(m.classified_fields.iter().cloned());
        }
    }
    out
}

fn resource_type_set(prog: &Program) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for s in &prog.structs {
        if s.resource || s.unique {
            out.insert(s.name.clone());
        }
    }
    out
}

fn is_pii_type(ty: &str, personal_errs: &BTreeSet<String>) -> bool {
    if ty.contains("Classified[") || ty == "Classified" {
        return true;
    }
    for pe in personal_errs {
        if ty == pe || ty.contains(&format!("[{}]", pe)) || ty.contains(&format!("{},", pe)) {
            return true;
        }
    }
    false
}

fn is_resource_type(ty: &str, res_types: &BTreeSet<String>) -> bool {
    let stripped = ty
        .trim_start_matches("borrow ")
        .trim_start_matches("unique ")
        .trim_start_matches("var ")
        .split('<')
        .next()
        .unwrap_or(ty)
        .split('[')
        .next()
        .unwrap_or(ty)
        .trim();
    res_types.contains(stripped)
        || matches!(
            stripped,
            "File" | "TcpStream" | "TcpListener" | "DirLock" | "DeadlineScope" | "MutexGuard"
        )
}

fn collect_while_lines(b: &Block, out: &mut Vec<(usize, usize)>) {
    fn max_line_block(b: &Block, cur: usize) -> usize {
        let mut m = cur;
        for s in &b.stmts {
            m = m.max(max_line_stmt(s, cur));
        }
        if let Some(t) = &b.tail {
            m = m.max(max_line_expr(t, cur));
        }
        m
    }
    fn max_line_stmt(s: &Stmt, cur: usize) -> usize {
        match s {
            Stmt::While { line, body, .. } => max_line_block(body, cur.max(*line)),
            Stmt::Let { line, value, .. }
            | Stmt::Var { line, value, .. }
            | Stmt::SetVar { line, value, .. }
            | Stmt::Assign { line, value, .. }
            | Stmt::LetPair { line, value, .. }
            | Stmt::LetFields { line, value, .. }
            | Stmt::IndexAssign { line, value, .. } => max_line_expr(value, cur.max(*line)),
            Stmt::Return(e, line) => max_line_expr(e, cur.max(*line)),
            Stmt::Expr(e) | Stmt::Discard(e) => max_line_expr(e, cur),
            Stmt::Break(l) | Stmt::Continue(l) => cur.max(*l),
        }
    }
    fn max_line_expr(e: &Expr, cur: usize) -> usize {
        let mut m = cur.max(e.line);
        match &e.kind {
            ExprKind::If { then, els, .. } => {
                m = max_line_block(then, m);
                if let Some(eb) = els {
                    m = max_line_block(eb, m);
                }
            }
            ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => {
                m = max_line_block(b, m);
            }
            ExprKind::With { body, value, .. } => {
                m = max_line_expr(value, m);
                m = max_line_block(body, m);
            }
            ExprKind::Match { scrut, arms } => {
                m = max_line_expr(scrut, m);
                for a in arms {
                    m = max_line_expr(&a.body, m.max(a.line));
                }
            }
            _ => {}
        }
        m
    }
    for s in &b.stmts {
        match s {
            Stmt::While { line, body, .. } => {
                let end = max_line_block(body, *line);
                out.push((*line, end));
                collect_while_lines(body, out);
            }
            Stmt::Expr(e) => collect_while_expr(e, out),
            Stmt::Let { value, .. } | Stmt::Var { value, .. } => collect_while_expr(value, out),
            _ => {}
        }
    }
    if let Some(t) = &b.tail {
        collect_while_expr(t, out);
    }
}

fn collect_while_expr(e: &Expr, out: &mut Vec<(usize, usize)>) {
    match &e.kind {
        ExprKind::If { then, els, .. } => {
            collect_while_lines(then, out);
            if let Some(eb) = els {
                collect_while_lines(eb, out);
            }
        }
        ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => {
            collect_while_lines(b, out);
        }
        ExprKind::With { body, .. } => collect_while_lines(body, out),
        ExprKind::Match { arms, .. } => {
            for a in arms {
                collect_while_expr(&a.body, out);
            }
        }
        _ => {}
    }
}

fn collect_call_lines(b: &Block, out: &mut Vec<(usize, String)>) {
    fn visit_expr(e: &Expr, out: &mut Vec<(usize, String)>) {
        match &e.kind {
            ExprKind::Call { name, args, .. } => {
                out.push((e.line, name.clone()));
                for a in args {
                    visit_expr(a, out);
                }
            }
            ExprKind::Spawn { name, args } => {
                out.push((e.line, name.clone()));
                for a in args {
                    visit_expr(a, out);
                }
            }
            ExprKind::Method { recv, name, args, site } => {
                visit_expr(recv, out);
                let callee = site.borrow().clone().unwrap_or_else(|| name.clone());
                out.push((e.line, callee));
                for a in args {
                    visit_expr(a, out);
                }
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                visit_expr(lhs, out);
                visit_expr(rhs, out);
            }
            ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Try(x, _) | ExprKind::Field { base: x, .. } | ExprKind::Decode { arg: x, .. } => {
                visit_expr(x, out);
            }
            ExprKind::If { cond, then, els } => {
                visit_expr(cond, out);
                collect_call_lines(then, out);
                if let Some(eb) = els {
                    collect_call_lines(eb, out);
                }
            }
            ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => {
                collect_call_lines(b, out);
            }
            ExprKind::With { value, body, .. } => {
                visit_expr(value, out);
                collect_call_lines(body, out);
            }
            ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => {
                for (_, v) in fields {
                    visit_expr(v, out);
                }
            }
            ExprKind::Variant { args, .. } | ExprKind::StaticCall { args, .. } | ExprKind::VecLit(args) => {
                for a in args {
                    visit_expr(a, out);
                }
            }
            ExprKind::Match { scrut, arms } => {
                visit_expr(scrut, out);
                for a in arms {
                    visit_expr(&a.body, out);
                }
            }
            ExprKind::Index { base, index } => {
                visit_expr(base, out);
                visit_expr(index, out);
            }
            _ => {}
        }
    }
    for s in &b.stmts {
        match s {
            Stmt::Let { value, .. }
            | Stmt::Var { value, .. }
            | Stmt::SetVar { value, .. }
            | Stmt::Assign { value, .. }
            | Stmt::LetPair { value, .. }
            | Stmt::LetFields { value, .. } => visit_expr(value, out),
            Stmt::IndexAssign { index, value, .. } => {
                visit_expr(index, out);
                visit_expr(value, out);
            }
            Stmt::Expr(e) | Stmt::Return(e, _) | Stmt::Discard(e) => visit_expr(e, out),
            Stmt::While { cond, body, .. } => {
                visit_expr(cond, out);
                collect_call_lines(body, out);
            }
            Stmt::Break(_) | Stmt::Continue(_) => {}
        }
    }
    if let Some(t) = &b.tail {
        visit_expr(t, out);
    }
}

fn find_ident_col_on_line(line_str: &str, name: &str) -> Option<u32> {
    let bytes = line_str.as_bytes();
    let nb = name.as_bytes();
    if nb.is_empty() || bytes.len() < nb.len() {
        return None;
    }
    let is_id = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut i = 0;
    while let Some(pos) = line_str[i..].find(name) {
        let start = i + pos;
        let end = start + nb.len();
        let left_ok = start == 0 || !is_id(bytes[start - 1]);
        let right_ok = end == bytes.len() || !is_id(bytes[end]);
        if left_ok && right_ok {
            return Some(line_str[..end].encode_utf16().count() as u32);
        }
        i = start + 1;
    }
    None
}

fn find_all_ident_spans_on_line(line_str: &str, name: &str) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    let bytes = line_str.as_bytes();
    let nb = name.as_bytes();
    if nb.is_empty() || bytes.len() < nb.len() {
        return out;
    }
    let is_id = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut i = 0;
    let mut in_str = false;
    let mut esc = false;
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
            i += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            break;
        }
        if line_str[i..].starts_with(name) {
            let end = i + nb.len();
            let left_ok = i == 0 || !is_id(bytes[i - 1]);
            let right_ok = end == bytes.len() || !is_id(bytes[end]);
            if left_ok && right_ok {
                let col0 = line_str[..i].encode_utf16().count() as u32;
                let u16_len = name.encode_utf16().count() as u32;
                out.push((col0, u16_len));
                i = end;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Computes `textDocument/inlayHint` items for the active file.
///
/// Always-on (Author & Auditor):
/// - `Classified[T]` / `personal: true` / `classified_fields` PII badges and audited PII reveal badges
/// - `allocs.rs` heap-allocation site badges and `0-alloc loop` badges
///
/// Auditor mode (`auditor_mode = true`) additionally surfaces:
/// - Inferred `let` binding types (never echoing literal values of `Classified[T]`)
/// - Call-site and function `with <Effects>` / `@pure` badges
/// - `@foreign` / `ctx_detach` / `@wire` boundary hints
pub fn inlay_hints(
    src: &str,
    file_path: Option<&str>,
    loaded: Option<&Loaded>,
    auditor_mode: bool,
) -> Vec<InlayHint> {
    let ls = LineStarts::new(src);
    let lines: Vec<&str> = src.lines().collect();
    let mut hints = Vec::new();
    let mut seen: BTreeSet<(u32, u32, String)> = BTreeSet::new();
    let mut push_hint = |line1: usize, col0: u32, label: String, kind: u8, tooltip: String| {
        if line1 == 0 || line1 > lines.len() {
            return;
        }
        let line0 = (line1 - 1) as u32;
        if seen.insert((line0, col0, label.clone())) {
            hints.push(InlayHint { line0, col0, label, kind, tooltip });
        }
    };

    let parsed = ide_ast::parse_for_ide(src, src.len());
    let active_prog = parsed.prog.as_ref().or_else(|| loaded.map(|l| &l.prog));

    let (audit_rows, alloc_report, idx, personal_errs, cf_set) = if let Some(l) = loaded {
        let idx = active_file_index(l, file_path);
        let (rows, _, _) = audit::collect_program_audit(l, None, true);
        let report = analyze_allocs(l);
        let pe = personal_error_types(&l.prog);
        let cf = classified_field_set(Some(l));
        (Some(rows), Some(report), idx, pe, cf)
    } else {
        let pe = active_prog.map(personal_error_types).unwrap_or_default();
        (None, None, 0, pe, BTreeSet::new())
    };

    let active_pkg = loaded
        .and_then(|l| l.world.files.get(idx))
        .map_or("main", |f| f.pkg.as_str());
    let active_shown_path = loaded.map(|l| active_shown(l, idx));

    // 1. Always-on alloc hints from `allocs::analyze` (`Report::sites_for_fn`).
    if let (Some(l), Some(report)) = (loaded, alloc_report.as_ref()) {
        for f in &l.prog.fns {
            let Some(fn_line) = is_active_line(l, idx, f.line) else {
                continue;
            };
            let fn_sites: Vec<&Site> = report.sites_for_fn(&f.name);
            let mut active_site_lines = BTreeSet::new();
            for s in &fn_sites {
                if active_shown_path.is_some_and(|ap| s.file == ap || s.file == "?") && s.line > 0 && s.line <= lines.len() {
                    active_site_lines.insert(s.line);
                    let (_, col0) = line_end_lsp(src, &ls, s.line);
                    let hot_tag = if s.hot() { " [hot]" } else { "" };
                    let label = format!(" /* alloc: {}{} */", s.kind.name(), hot_tag);
                    push_hint(s.line, col0, label, 2, s.note.clone());
                }
            }
            let mut loops = Vec::new();
            collect_while_lines(&f.body, &mut loops);
            for (w_vline, w_end_vline) in loops {
                if let Some(w_line) = is_active_line(l, idx, w_vline) {
                    let end_line = is_active_line(l, idx, w_end_vline).unwrap_or(w_line);
                    let has_alloc = active_site_lines.range(w_line..=end_line).next().is_some();
                    if !has_alloc {
                        let (_, col0) = line_end_lsp(src, &ls, w_line);
                        push_hint(
                            w_line,
                            col0,
                            " /* 0-alloc loop */".to_string(),
                            2,
                            "Verified 0 steady-state allocation sites inside loop".to_string(),
                        );
                    }
                }
            }
            let _ = fn_line;
        }
    }

    // 2. Always-on PII (`Classified[T]` / `personal: true` / `classified_fields` / audited reveal)
    //    + Auditor-mode inferred `let` types and call-site effects.
    if let Some(prog) = active_prog {
        // Build function effect map for call-site badges (Auditor mode).
        let mut fn_effects: BTreeMap<String, Vec<String>> = BTreeMap::new();
        if let Some(rows) = &audit_rows {
            for r in rows.iter().filter(|r| r.kind == "fn") {
                if let Some((_, effs)) = r.fields.iter().find(|(k, _)| *k == "effects") {
                    if effs != "none" {
                        fn_effects.insert(
                            r.function.clone(),
                            effs.split(',').map(str::to_string).collect(),
                        );
                    }
                }
            }
        }
        for f in &prog.fns {
            if let Some(effs) = &f.effects {
                if !effs.is_empty() {
                    fn_effects.entry(f.name.clone()).or_insert_with(|| effs.clone());
                }
            }
        }

        for f in &prog.fns {
            let f_line_in_file = if let Some(l) = loaded {
                match is_active_line(l, idx, f.line) {
                    Some(in_l) => in_l,
                    None => continue,
                }
            } else {
                f.line
            };
            let locals: Vec<LocalTypeInfo> = ide_complete::infer_fn_locals(prog, &f.name);
            for loc in &locals {
                let in_line = if let Some(l) = loaded {
                    is_active_line(l, idx, loc.line).unwrap_or(loc.line)
                } else {
                    loc.line
                };
                if in_line == 0 || in_line > lines.len() {
                    continue;
                }
                let line_str = lines[in_line - 1];
                let is_pii = loc.is_classified
                    || is_pii_type(&loc.ty, &personal_errs)
                    || cf_set.contains(&loc.name);

                if is_pii {
                    let (_, col0) = line_end_lsp(src, &ls, in_line);
                    push_hint(
                        in_line,
                        col0,
                        format!(" /* PII: {} */", loc.ty),
                        2,
                        "Classified PII value; raw values are redacted from hints and logs".to_string(),
                    );
                } else if auditor_mode && loc.kind == "binding" && !loc.ty.is_empty() && loc.ty != "_" {
                    // Show `: Type` right after the binding name when no explicit `: Type` is written.
                    if let Some(col0) = find_ident_col_on_line(line_str, &loc.name) {
                        let rest = line_str.get(col0 as usize..).unwrap_or("");
                        if !rest.trim_start().starts_with(':') {
                            push_hint(
                                in_line,
                                col0,
                                format!(": {}", loc.ty),
                                1,
                                format!("Inferred type `{}`", loc.ty),
                            );
                        }
                    }
                }
            }

            if auditor_mode {
                // Function-level effect / pure badge.
                if f_line_in_file > 0 && f_line_in_file <= lines.len() {
                    let effs = fn_effects.get(&f.name).cloned().unwrap_or_default();
                    let (_, col0) = line_end_lsp(src, &ls, f_line_in_file);
                    if effs.is_empty() {
                        push_hint(
                            f_line_in_file,
                            col0,
                            " /* @pure */".to_string(),
                            2,
                            "No side effects".to_string(),
                        );
                    } else if f.effects.is_none() {
                        push_hint(
                            f_line_in_file,
                            col0,
                            format!(" /* inferred with {} */", effs.join(", ")),
                            2,
                            "Inferred private function effects".to_string(),
                        );
                    }
                }
                // Call-site effect rows.
                let mut calls = Vec::new();
                collect_call_lines(&f.body, &mut calls);
                for (c_vline, callee) in calls {
                    let c_line = if let Some(l) = loaded {
                        match is_active_line(l, idx, c_vline) {
                            Some(x) => x,
                            None => continue,
                        }
                    } else {
                        c_vline
                    };
                    let effs: Vec<String> = if let Some(e) = fn_effects.get(&callee) {
                        e.clone()
                    } else if let Some(be) = crate::checker::builtin_effects(&callee) {
                        be.iter().map(|s| s.to_string()).collect()
                    } else {
                        Vec::new()
                    };
                    if !effs.is_empty() {
                        let (_, col0) = line_end_lsp(src, &ls, c_line);
                        push_hint(
                            c_line,
                            col0,
                            format!(" /* with {} */", effs.join(", ")),
                            2,
                            format!("Call `{}` performs effects [{}]", callee, effs.join(", ")),
                        );
                    }
                }
            }
        }
    }

    // 3. Audit rows (always-on audited PII reveals; Auditor-mode ctx-detach & @foreign).
    if let Some(rows) = &audit_rows {
        for r in rows {
            if r.package != active_pkg {
                continue;
            }
            match r.kind {
                "reveal" if r.line > 0 && r.line <= lines.len() => {
                    let (_, col0) = line_end_lsp(src, &ls, r.line);
                    let via = r.fields.iter().find(|(k, _)| *k == "via").map_or("reveal", |(_, v)| v.as_str());
                    push_hint(
                        r.line,
                        col0,
                        format!(" /* AUDITED PII REVEAL ({}) */", via),
                        2,
                        "Audited Classified unwrap logged by compiler audit".to_string(),
                    );
                }
                "ctx-detach" if auditor_mode && r.line > 0 && r.line <= lines.len() => {
                    let (_, col0) = line_end_lsp(src, &ls, r.line);
                    push_hint(
                        r.line,
                        col0,
                        " /* TRUST BOUNDARY: ctx_detach */".to_string(),
                        2,
                        "Explicitly detaches context lineage".to_string(),
                    );
                }
                _ => {}
            }
        }
    }

    // 4. Direct source scan for `@wire` / `@foreign` / `personal: true` annotations (safe in single-file mode too).
    for (i, line) in lines.iter().enumerate() {
        let l1 = i + 1;
        let t = line.trim();
        if t.contains("personal: true") {
            let (_, col0) = line_end_lsp(src, &ls, l1);
            push_hint(
                l1,
                col0,
                " /* PII: personal error */".to_string(),
                2,
                "Error carries personal: true PII classification".to_string(),
            );
        }
        if auditor_mode && (t.starts_with("@foreign") || t.contains("@wire")) {
            let (_, col0) = line_end_lsp(src, &ls, l1);
            push_hint(
                l1,
                col0,
                " /* trust boundary */".to_string(),
                2,
                "FFI or wiring trust boundary".to_string(),
            );
        }
    }

    hints.sort_by_key(|h| (h.line0, h.col0));
    hints
}

/// Computes `textDocument/semanticTokens/full` entries with dedicated modifiers for
/// `Classified[T]` PII, linear resource handles, `var` bindings, and `@foreign`/`ctx_detach` boundaries.
pub fn semantic_tokens(
    src: &str,
    file_path: Option<&str>,
    loaded: Option<&Loaded>,
) -> Vec<SemanticToken> {
    let lines: Vec<&str> = src.lines().collect();
    let parsed = ide_ast::parse_for_ide(src, src.len());
    let active_prog = parsed.prog.as_ref().or_else(|| loaded.map(|l| &l.prog));
    let idx = loaded.map_or(0, |l| active_file_index(l, file_path));

    let personal_errs = active_prog.map(personal_error_types).unwrap_or_default();
    let res_types = active_prog.map(resource_type_set).unwrap_or_default();
    let cf_set = classified_field_set(loaded);

    let mut pii_names: BTreeSet<String> = cf_set.clone();
    let mut resource_names: BTreeSet<String> = BTreeSet::new();
    let mut var_names: BTreeSet<String> = BTreeSet::new();

    if let Some(prog) = active_prog {
        for s in &prog.structs {
            for (fname, fty) in &s.fields {
                let ty_str = format_ast_type(fty);
                if is_pii_type(&ty_str, &personal_errs) || cf_set.contains(fname) {
                    pii_names.insert(fname.clone());
                }
                if is_resource_type(&ty_str, &res_types) {
                    resource_names.insert(fname.clone());
                }
            }
        }
        for f in &prog.fns {
            if let Some(l) = loaded {
                if is_active_line(l, idx, f.line).is_none() {
                    continue;
                }
            }
            for loc in ide_complete::infer_fn_locals(prog, &f.name) {
                if loc.is_classified || is_pii_type(&loc.ty, &personal_errs) || cf_set.contains(&loc.name) {
                    pii_names.insert(loc.name.clone());
                }
                if loc.is_resource || is_resource_type(&loc.ty, &res_types) {
                    resource_names.insert(loc.name.clone());
                }
                if loc.is_mutable_var || loc.mode.as_deref() == Some("var") {
                    var_names.insert(loc.name.clone());
                }
            }
            collect_var_stmts(&f.body, &mut var_names);
        }
    }

    let mut tokens: Vec<SemanticToken> = Vec::new();
    let mut seen: BTreeSet<(u32, u32)> = BTreeSet::new();

    for (line_idx, line_str) in lines.iter().enumerate() {
        let line0 = line_idx as u32;
        let trimmed = line_str.trim();
        // Trust boundaries: @foreign, @export, ctx_detach, cls_reveal_*
        for kw in ["@foreign", "@export", "ctx_detach", "cls_reveal_str", "cls_reveal_int", "__cls_unwrap"] {
            if kw.starts_with('@') {
                if let Some(pos) = line_str.find(kw) {
                    if !trimmed.starts_with("//") {
                        let col0 = line_str[..pos].encode_utf16().count() as u32;
                        let len = kw.encode_utf16().count() as u32;
                        if seen.insert((line0, col0)) {
                            tokens.push(SemanticToken {
                                line0,
                                col0,
                                len,
                                token_type: 5, // decorator
                                token_modifiers: MOD_TRUST_BOUNDARY,
                            });
                        }
                    }
                }
            } else {
                for (col0, len) in find_all_ident_spans_on_line(line_str, kw) {
                    if seen.insert((line0, col0)) {
                        tokens.push(SemanticToken {
                            line0,
                            col0,
                            len,
                            token_type: 2, // function
                            token_modifiers: MOD_TRUST_BOUNDARY,
                        });
                    }
                }
            }
        }

        // `Classified` type tokens get PII modifier
        for (col0, len) in find_all_ident_spans_on_line(line_str, "Classified") {
            if seen.insert((line0, col0)) {
                tokens.push(SemanticToken {
                    line0,
                    col0,
                    len,
                    token_type: 3, // type
                    token_modifiers: MOD_CLASSIFIED_PII,
                });
            }
        }

        // Identifiers matching PII / resource / mutable var bindings
        let all_names: BTreeSet<&String> = pii_names
            .iter()
            .chain(resource_names.iter())
            .chain(var_names.iter())
            .collect();
        for name in all_names {
            let mut mods = 0u32;
            if pii_names.contains(name) {
                mods |= MOD_CLASSIFIED_PII;
            }
            if resource_names.contains(name) {
                mods |= MOD_LINEAR_RESOURCE;
            }
            if var_names.contains(name) {
                mods |= MOD_MUTABLE_VAR;
            }
            for (col0, len) in find_all_ident_spans_on_line(line_str, name) {
                if seen.insert((line0, col0)) {
                    tokens.push(SemanticToken {
                        line0,
                        col0,
                        len,
                        token_type: 0, // variable
                        token_modifiers: mods,
                    });
                }
            }
        }
    }

    tokens.sort_by_key(|t| (t.line0, t.col0));
    tokens
}

pub fn encode_semantic_tokens(tokens: &[SemanticToken]) -> Vec<u32> {
    let mut data = Vec::with_capacity(tokens.len() * 5);
    let mut prev_line = 0u32;
    let mut prev_col = 0u32;
    for tok in tokens {
        let delta_line = tok.line0 - prev_line;
        let delta_start = if delta_line == 0 {
            tok.col0 - prev_col
        } else {
            tok.col0
        };
        data.push(delta_line);
        data.push(delta_start);
        data.push(tok.len);
        data.push(tok.token_type);
        data.push(tok.token_modifiers);
        prev_line = tok.line0;
        prev_col = tok.col0;
    }
    data
}

fn collect_var_stmts(b: &Block, out: &mut BTreeSet<String>) {
    for s in &b.stmts {
        match s {
            Stmt::Var { name, value, .. } => {
                out.insert(name.clone());
                collect_var_expr(value, out);
            }
            Stmt::While { body, .. } => collect_var_stmts(body, out),
            Stmt::Expr(e) => collect_var_expr(e, out),
            Stmt::Let { value, .. } => collect_var_expr(value, out),
            _ => {}
        }
    }
    if let Some(t) = &b.tail {
        collect_var_expr(t, out);
    }
}

fn collect_var_expr(e: &Expr, out: &mut BTreeSet<String>) {
    match &e.kind {
        ExprKind::If { then, els, .. } => {
            collect_var_stmts(then, out);
            if let Some(eb) = els {
                collect_var_stmts(eb, out);
            }
        }
        ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => collect_var_stmts(b, out),
        ExprKind::With { body, .. } => collect_var_stmts(body, out),
        ExprKind::Match { arms, .. } => {
            for a in arms {
                collect_var_expr(&a.body, out);
            }
        }
        _ => {}
    }
}

fn format_ast_type(t: &crate::parser::Type) -> String {
    if t.args.is_empty() {
        t.name.clone()
    } else if matches!(t.name.as_str(), "borrow" | "unique" | "var") && t.args.len() == 1 {
        format!("{} {}", t.name, format_ast_type(&t.args[0]))
    } else {
        let args: Vec<String> = t.args.iter().map(format_ast_type).collect();
        format!("{}[{}]", t.name, args.join(", "))
    }
}

/// Formats the canonical 1-line `--audit` summary banner using `audit::collect_program_audit`,
/// `audit::summary_of`, and `allocs::analyze` (`P-LSP-2` single source of truth).
pub fn format_audit_banner(
    rows: &[AuditRow],
    unresolved: usize,
    alloc_report: &Report,
    scope_fn: Option<&str>,
) -> String {
    let sum = audit::summary_of(rows, unresolved);
    let count_of = |key: &str| sum.iter().find(|(k, _)| *k == key).map_or(0, |(_, v)| *v);

    let mut effs = BTreeSet::new();
    for r in rows.iter().filter(|r| r.kind == "fn") {
        if scope_fn.is_some_and(|fn_name| r.function != fn_name) {
            continue;
        }
        if let Some((_, e)) = r.fields.iter().find(|(k, _)| *k == "effects") {
            if e != "none" {
                for item in e.split(',').filter(|s| !s.is_empty()) {
                    effs.insert(item.to_string());
                }
            }
        }
    }
    if effs.is_empty() && scope_fn.is_some() {
        // Fallback to site effects when fn row had `none` or was folded.
        for r in rows.iter().filter(|r| r.kind == "site" && Some(r.function.as_str()) == scope_fn) {
            if let Some((_, e)) = r.fields.iter().find(|(k, _)| *k == "effect") {
                effs.insert(e.clone());
            }
        }
    }
    let eff_str = if effs.is_empty() {
        "none".to_string()
    } else {
        effs.into_iter().collect::<Vec<_>>().join(", ")
    };

    let mut peers = BTreeSet::new();
    for r in rows.iter().filter(|r| r.kind == "peer") {
        let host = r.fields.iter().find(|(k, _)| *k == "host").map_or("dynamic", |(_, v)| v.as_str());
        let port = r.fields.iter().find(|(k, _)| *k == "port").map_or("dynamic", |(_, v)| v.as_str());
        peers.insert(format!("{}:{}", host, port));
    }
    let peers_str = if peers.is_empty() {
        "none".to_string()
    } else {
        peers.into_iter().collect::<Vec<_>>().join(", ")
    };

    let foreign = count_of("foreign");
    let reveals = count_of("reveals");
    let ctx_detaches = rows.iter().filter(|r| r.kind == "ctx-detach").count();
    let alloc_count = match scope_fn {
        Some(fn_name) => alloc_report.sites_for_fn(fn_name).len(),
        None => alloc_report.sites.len(),
    };

    format!(
        "Audit: Effects=[{}] | Foreign={} | Peers=[{}] | PII Reveals={} | CtxDetach={} | Allocs={}",
        eff_str, foreign, peers_str, reveals, ctx_detaches, alloc_count
    )
}

/// Computes `textDocument/codeLens` items for the active file:
/// - Live `--audit` summary lenses above `main`, `@export`, `@foreign`, `ctx_detach`, and `@wire_root`
/// - Runnable `test` (`caiman.runTestSeeded`) and `bench` (`caiman.runBench`) lenses
pub fn code_lenses(
    src: &str,
    file_path: Option<&str>,
    uri: &str,
    loaded: Option<&Loaded>,
) -> Vec<CodeLens> {
    let mut lenses = Vec::new();
    let lines: Vec<&str> = src.lines().collect();
    let parsed = ide_ast::parse_for_ide(src, src.len());
    let active_prog = parsed.prog.as_ref().or_else(|| loaded.map(|l| &l.prog));

    let (rows, unresolved, alloc_report, idx) = if let Some(l) = loaded {
        let idx = active_file_index(l, file_path);
        let (rows, unresolved, _) = audit::collect_program_audit(l, None, true);
        let alloc_report = analyze_allocs(l);
        (rows, unresolved, alloc_report, idx)
    } else {
        (Vec::new(), 0, Report { sites: Vec::new(), functions: Vec::new() }, 0)
    };

    let mut audit_lines: BTreeSet<(usize, Option<String>)> = BTreeSet::new();

    if let Some(prog) = active_prog {
        for f in &prog.fns {
            let line1 = if let Some(l) = loaded {
                match is_active_line(l, idx, f.line) {
                    Some(x) => x,
                    None => continue,
                }
            } else {
                f.line
            };
            if f.name == "main" || f.foreign_attr().is_some() || f.export_attr().is_some() {
                audit_lines.insert((line1, Some(f.name.clone())));
            }
        }
        for t in &prog.tests {
            let line1 = if let Some(l) = loaded {
                match is_active_line(l, idx, t.line) {
                    Some(x) => x,
                    None => continue,
                }
            } else {
                t.line
            };
            if line1 > 0 {
                lenses.push(CodeLens {
                    line0: (line1 - 1) as u32,
                    title: format!("Run test \"{}\" (--seed 42)", t.name),
                    command: CMD_RUN_TEST_SEEDED.to_string(),
                    args_json: vec![uri.to_string(), t.name.clone(), "42".to_string()],
                });
            }
        }
        for b in &prog.benches {
            let line1 = if let Some(l) = loaded {
                match is_active_line(l, idx, b.line) {
                    Some(x) => x,
                    None => continue,
                }
            } else {
                b.line
            };
            if line1 > 0 {
                lenses.push(CodeLens {
                    line0: (line1 - 1) as u32,
                    title: format!("Run bench {}", b.func),
                    command: CMD_RUN_BENCH.to_string(),
                    args_json: vec![uri.to_string(), b.func.clone()],
                });
            }
        }
    }

    for (i, line) in lines.iter().enumerate() {
        let l1 = i + 1;
        let t = line.trim();
        if t.starts_with("@foreign") || t.starts_with("@export") || t.contains("@wire_root") || (!t.starts_with("//") && t.contains("ctx_detach(")) {
            audit_lines.insert((l1, None));
        }
    }

    for (l1, scope_fn) in audit_lines {
        if l1 == 0 || l1 > lines.len() {
            continue;
        }
        let title = if loaded.is_some() {
            format_audit_banner(&rows, unresolved, &alloc_report, scope_fn.as_deref())
        } else {
            "Audit: run check for full program summary".to_string()
        };
        lenses.push(CodeLens {
            line0: (l1 - 1) as u32,
            title,
            command: CMD_SHOW_AUDIT_SUMMARY.to_string(),
            args_json: vec![uri.to_string()],
        });
    }

    lenses.sort_by_key(|c| c.line0);
    lenses
}
