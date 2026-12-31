//! Type-directed completion, local type inference, and diagnostic fix-it engine.
//!
//! Consumes `ide_ast`, `parser::Program`, `checker`, and `loader`/`pkg` manifests to deliver:
//! - Sequential next-missing `enum` variant ranking in `match`/`is` with payload binder snippets
//! - Expected-type `Enum::Variant` completions in call, `let`, `return`, and binary contexts
//! - Mode/effect-aware dot completion (`x.`) with Tier 1 linear resource closers, `E0706` opaque
//!   boundary enforcement, `let -> var` / `with <Effects>` auto-adaptation, and UFCS rewrite
//! - Struct literal unfilled-field completion and deterministic arm/field synthesis

use crate::checker;
use crate::ide_ast::{
    self, ident_at_byte, index_ast_spans, parse_for_ide, IdeHoleKind, IdeSpan, LineStarts,
};
use crate::loader;
use crate::parser::{
    self, BinOp, Block, EnumDef, Expr, ExprKind, FnDef, Pat, Program, SelectArmKind, Stmt,
    StructDef, TraitDef, Type,
};
use crate::pkg::{self, Manifest};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum CompleteKind {
    LinearAction, // Tier 1: `.commit()`, `.rollback()`, `.close()` on unclosed linear resource
    Variant,      // Enum variant (next-missing arm #1 or expected-type variant)
    Field,        // Visible struct field or unfilled struct literal field
    Method,       // Inherent/trait/collection method (mode/effect aware)
    UfcsFunction, // Imported package free function compatible with `typeof(x)`
    BatchAction,  // e.g. `[Fill all N remaining Enum arms]`
    Symbol,       // Local/fn/type/enum in scope
}

impl CompleteKind {
    pub fn as_str(self) -> &'static str {
        match self {
            CompleteKind::LinearAction => "LinearAction",
            CompleteKind::Variant => "Variant",
            CompleteKind::Field => "Field",
            CompleteKind::Method => "Method",
            CompleteKind::UfcsFunction => "UfcsFunction",
            CompleteKind::BatchAction => "BatchAction",
            CompleteKind::Symbol => "Symbol",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextEditPatch {
    pub start_byte: usize,
    pub end_byte: usize,
    pub new_text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompleteItem {
    pub label: String,
    pub kind: CompleteKind,
    pub detail: String,
    pub doc: Option<String>,
    pub insert_text: String,
    pub is_snippet: bool,
    pub sort_priority: u32,
    pub replace_span: Option<(usize, usize)>,
    pub additional_edits: Vec<TextEditPatch>,
    pub badges: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct CompleteResult {
    pub items: Vec<CompleteItem>,
    pub context_summary: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalTypeInfo {
    pub name: String,
    pub kind: &'static str, // "param" | "binding" | "expr" | "call" | "fn"
    pub ty: String,
    pub mode: Option<String>,   // "borrow" | "var" | "own" | "unique"
    pub region: Option<String>, // e.g. "@a" if arena-bound
    pub effects: Vec<String>,
    pub is_classified: bool,
    pub is_resource: bool,
    pub is_mutable_var: bool,
    pub line: usize,
    pub start_byte: Option<u32>,
    pub end_byte: Option<u32>,
}

#[derive(Clone, Debug, Default)]
#[allow(dead_code)]
pub struct TypeAtResult {
    pub found: bool,
    pub fn_name: Option<String>,
    pub declared_effects: Vec<String>,
    pub inferred_effects: Vec<String>,
    pub items: Vec<LocalTypeInfo>,
    pub target_expr_type: Option<String>,
    pub target_mode: Option<String>,
}

#[derive(Clone, Debug)]
struct ImportedModule {
    qual: String,
    pkg_name: String,
    manifest: Option<Manifest>,
    prog: Program,
    docs: HashMap<String, String>,
}

#[derive(Clone, Debug)]
struct WorldView {
    current_pkg: String,
    current_prog: Program,
    current_docs: HashMap<String, String>,
    imports: Vec<ImportedModule>,
    opaque_owners: HashMap<String, String>, // type_name -> owning pkg_name
    classified_fields: HashSet<String>,
    inferred_effects: BTreeMap<String, Vec<String>>,
}

impl WorldView {
    fn is_opaque_to_current(&self, type_name: &str) -> Option<&str> {
        let plain = strip_type_wrappers(type_name);
        if let Some(owner) = self.opaque_owners.get(plain) {
            if owner != &self.current_pkg {
                return Some(owner.as_str());
            }
        }
        if self.current_pkg != "syncx" && is_syncx_builtin_type(plain) {
            return Some("syncx");
        }
        None
    }

    fn find_enum(&self, name: &str) -> Option<&EnumDef> {
        let plain = strip_type_wrappers(name);
        self.current_prog
            .enums
            .iter()
            .find(|e| e.name == plain)
            .or_else(|| {
                self.imports
                    .iter()
                    .find_map(|m| m.prog.enums.iter().find(|e| e.name == plain))
            })
    }

    fn find_struct(&self, name: &str) -> Option<(&StructDef, &str)> {
        let plain = strip_type_wrappers(name);
        if let Some(s) = self.current_prog.structs.iter().find(|s| s.name == plain) {
            return Some((s, self.current_pkg.as_str()));
        }
        for m in &self.imports {
            if let Some(s) = m.prog.structs.iter().find(|s| s.name == plain) {
                return Some((s, m.pkg_name.as_str()));
            }
        }
        None
    }

    fn find_trait(&self, name: &str) -> Option<&TraitDef> {
        let plain = strip_type_wrappers(name);
        self.current_prog
            .traits
            .iter()
            .find(|t| t.name == plain)
            .or_else(|| {
                self.imports
                    .iter()
                    .find_map(|m| m.prog.traits.iter().find(|t| t.name == plain))
            })
    }

    fn all_fns(&self) -> Vec<(&FnDef, &str, Option<&str>, Option<&str>)> {
        let mut out = Vec::new();
        for f in &self.current_prog.fns {
            out.push((
                f,
                self.current_pkg.as_str(),
                None,
                self.current_docs.get(&f.name).map(String::as_str),
            ));
        }
        for m in &self.imports {
            let exposed = m.manifest.as_ref().map(|mf| &mf.exposes);
            for f in &m.prog.fns {
                if is_plain_fn_name(&f.name) && is_exposed_item(exposed, &f.name) {
                    out.push((
                        f,
                        m.pkg_name.as_str(),
                        Some(m.qual.as_str()),
                        m.docs.get(&f.name).map(String::as_str),
                    ));
                }
            }
        }
        out
    }

    fn all_structs(&self) -> Vec<(&StructDef, &str, Option<&str>)> {
        let mut out = Vec::new();
        for s in &self.current_prog.structs {
            out.push((s, self.current_pkg.as_str(), None));
        }
        for m in &self.imports {
            let exposed = m.manifest.as_ref().map(|mf| &mf.exposes);
            for s in &m.prog.structs {
                if is_exposed_item(exposed, &s.name) {
                    out.push((s, m.pkg_name.as_str(), Some(m.qual.as_str())));
                }
            }
        }
        out
    }

    fn all_enums(&self) -> Vec<(&EnumDef, &str, Option<&str>)> {
        let mut out = Vec::new();
        for e in &self.current_prog.enums {
            out.push((e, self.current_pkg.as_str(), None));
        }
        for m in &self.imports {
            let exposed = m.manifest.as_ref().map(|mf| &mf.exposes);
            for e in &m.prog.enums {
                if is_exposed_item(exposed, &e.name) {
                    out.push((e, m.pkg_name.as_str(), Some(m.qual.as_str())));
                }
            }
        }
        out
    }

    fn find_fn(&self, name: &str) -> Option<&FnDef> {
        let plain = name.split('.').next_back().unwrap_or(name);
        self.current_prog
            .fns
            .iter()
            .find(|f| f.name == plain || f.name == name)
            .or_else(|| {
                self.imports
                    .iter()
                    .find_map(|m| m.prog.fns.iter().find(|f| f.name == plain || f.name == name))
            })
    }

    fn is_error_enum(&self, enum_name: &str) -> bool {
        let plain = strip_type_wrappers(enum_name);
        if self
            .current_prog
            .impls
            .iter()
            .any(|i| i.type_name == plain)
        {
            return true;
        }
        self.imports
            .iter()
            .any(|m| m.prog.impls.iter().any(|i| i.type_name == plain))
    }

    fn enum_owner_pkg(&self, enum_name: &str) -> Option<&str> {
        let plain = strip_type_wrappers(enum_name);
        if self.current_prog.enums.iter().any(|e| e.name == plain) {
            return Some(self.current_pkg.as_str());
        }
        for m in &self.imports {
            if m.prog.enums.iter().any(|e| e.name == plain) {
                return Some(m.pkg_name.as_str());
            }
        }
        None
    }
}

fn is_plain_fn_name(name: &str) -> bool {
    !name.contains("::") && !name.contains('[') && !name.contains('$') && !name.contains('#')
}

fn is_exposed_item(exposes: Option<&Vec<String>>, name: &str) -> bool {
    let Some(ex) = exposes else {
        return true;
    };
    if ex.is_empty() || ex.iter().any(|x| x == "*") {
        return true;
    }
    ex.iter().any(|x| x == name)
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

fn collect_item_docs(src: &str) -> HashMap<String, String> {
    let mut docs = HashMap::new();
    let mut pending: Vec<String> = Vec::new();
    for line in src.lines() {
        let t = line.trim();
        if let Some(d) = t.strip_prefix("///") {
            pending.push(d.trim().to_string());
        } else if let Some(d) = t.strip_prefix("// core:") {
            pending.push(format!("core: {}", d.trim()));
        } else if let Some(d) = t.strip_prefix("//") {
            pending.push(d.trim().to_string());
        } else if t.is_empty() {
            pending.clear();
        } else {
            if !pending.is_empty() {
                if let Some(name) = extract_decl_name(t) {
                    docs.insert(name, pending.join("\n"));
                }
                pending.clear();
            }
        }
    }
    docs
}

fn extract_decl_name(line: &str) -> Option<String> {
    let mut s = line;
    for kw in ["pub ", "idempotent ", "nocancel ", "sealed "] {
        if let Some(r) = s.strip_prefix(kw) {
            s = r.trim_start();
        }
    }
    let rest = s
        .strip_prefix("fn ")
        .or_else(|| s.strip_prefix("struct "))
        .or_else(|| s.strip_prefix("enum "))
        .or_else(|| s.strip_prefix("trait "))
        .or_else(|| s.strip_prefix("unique type "))
        .or_else(|| s.strip_prefix("resource type "))?;
    let name: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if name.is_empty() {
        None
    } else {
        Some(name)
    }
}

fn find_manifest_near(path: &Path) -> Option<(PathBuf, Manifest)> {
    let mut dir = if path.is_dir() {
        Some(path)
    } else {
        path.parent()
    };
    while let Some(d) = dir {
        let cand = d.join("caiman.toml");
        if cand.is_file() {
            if let Ok(txt) = std::fs::read_to_string(&cand) {
                if let Ok(m) = pkg::parse_manifest(&txt) {
                    return Some((d.to_path_buf(), m));
                }
            }
        }
        dir = d.parent();
    }
    None
}

fn parse_import_directives(src: &str) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    for line in src.lines() {
        if let Ok(Some(loader::Directive::Import(segs))) = loader::directive(line) {
            out.push(segs);
        }
    }
    out
}

fn resolve_import_path(from_file: Option<&Path>, segs: &[String]) -> Option<PathBuf> {
    if segs.is_empty() {
        return None;
    }
    if segs[0] == "std" {
        let root = loader::std_root()?;
        if segs.len() < 2 {
            return None;
        }
        let cand = root.join(format!("{}.cm", segs[1..].join("/")));
        return cand.is_file().then_some(cand);
    }
    let from = from_file?;
    let rel = format!("{}.cm", segs.join("/"));
    let mut dir = from.parent();
    while let Some(d) = dir {
        let cand = d.join(&rel);
        if cand.is_file() {
            return Some(cand);
        }
        dir = d.parent();
    }
    None
}

thread_local! {
    static IMPORT_CACHE: std::cell::RefCell<HashMap<PathBuf, ImportedModule>> =
        std::cell::RefCell::new(HashMap::new());
}

fn load_world_view(src: &str, file_path: Option<&str>, current_prog: Program) -> WorldView {
    let from_path = file_path.map(Path::new);
    let current_manifest_info = from_path.and_then(find_manifest_near);
    let current_pkg = current_manifest_info
        .as_ref()
        .map(|(_, m)| m.name.clone())
        .unwrap_or_else(|| pkg::DEFAULT_PKG.to_string());
    let current_manifest = current_manifest_info.map(|(_, m)| m);

    let mut opaque_owners = HashMap::new();
    let mut classified_fields = HashSet::new();
    if let Some(ref mf) = current_manifest {
        for o in &mf.opaque {
            opaque_owners.insert(o.clone(), current_pkg.clone());
        }
        for a in &mf.aggregates {
            opaque_owners.insert(a.clone(), current_pkg.clone());
        }
        for cf in &mf.classified_fields {
            classified_fields.insert(cf.clone());
        }
    }

    let mut imports = Vec::new();
    let mut seen_files: HashSet<PathBuf> = HashSet::new();
    let import_directives = parse_import_directives(src);
    for segs in import_directives {
        let Some(target) = resolve_import_path(from_path, &segs) else {
            continue;
        };
        let canon = std::fs::canonicalize(&target).unwrap_or_else(|_| target.clone());
        if !seen_files.insert(canon.clone()) {
            continue;
        }
        let cached = IMPORT_CACHE.with(|c| c.borrow().get(&canon).cloned());
        let mut mod_entry = if let Some(m) = cached {
            m
        } else {
            let Ok(text) = std::fs::read_to_string(&canon) else {
                continue;
            };
            let prog = parse_for_ide(&text, 0).prog.unwrap_or_else(empty_program);
            let docs = collect_item_docs(&text);
            let mf_info = find_manifest_near(&canon);
            let pkg_name = mf_info
                .as_ref()
                .map(|(_, m)| m.name.clone())
                .unwrap_or_else(|| pkg::DEFAULT_PKG.to_string());
            let manifest = mf_info.map(|(_, m)| m);
            let qual = segs.last().cloned().unwrap_or_default();
            let entry = ImportedModule {
                qual,
                pkg_name,
                manifest,
                prog,
                docs,
            };
            IMPORT_CACHE.with(|c| {
                c.borrow_mut().insert(canon.clone(), entry.clone());
            });
            entry
        };
        mod_entry.qual = segs.last().cloned().unwrap_or(mod_entry.qual);
        if let Some(ref mf) = mod_entry.manifest {
            for o in &mf.opaque {
                opaque_owners.insert(o.clone(), mod_entry.pkg_name.clone());
            }
            for a in &mf.aggregates {
                opaque_owners.insert(a.clone(), mod_entry.pkg_name.clone());
            }
            for cf in &mf.classified_fields {
                classified_fields.insert(cf.clone());
            }
        }
        imports.push(mod_entry);
    }

    // Best-effort inferred effects from `checker::check`
    let mut combined = current_prog.clone();
    for m in &imports {
        combined.fns.extend(m.prog.fns.clone());
        combined.traits.extend(m.prog.traits.clone());
        combined.trait_impls.extend(m.prog.trait_impls.clone());
        combined.structs.extend(m.prog.structs.clone());
        combined.enums.extend(m.prog.enums.clone());
    }
    let inferred_effects = checker::check(&combined).inferred;

    WorldView {
        current_pkg,
        current_prog,
        current_docs: collect_item_docs(src),
        imports,
        opaque_owners,
        classified_fields,
        inferred_effects,
    }
}

pub fn format_type(ty: &Type) -> String {
    let base = if ty.args.is_empty() {
        ty.name.clone()
    } else if matches!(ty.name.as_str(), "borrow" | "var" | "unique") && ty.args.len() == 1 {
        let src_part = ty
            .source
            .as_ref()
            .map(|s| format!("[{}]", s))
            .unwrap_or_default();
        return format!("{}{} {}", ty.name, src_part, format_type(&ty.args[0]));
    } else if ty.name == "dyn" && ty.args.len() == 1 {
        format!("dyn {}", format_type(&ty.args[0]))
    } else {
        let args: Vec<String> = ty.args.iter().map(format_type).collect();
        format!("{}[{}]", ty.name, args.join(", "))
    };
    if let Some(ref reg) = ty.region {
        format!("{}@{}", base, reg)
    } else {
        base
    }
}

fn split_mode_and_inner(ty_str: &str) -> (Option<String>, String) {
    let t = ty_str.trim();
    for kw in ["borrow", "var", "unique"] {
        if let Some(rest) = t.strip_prefix(kw) {
            if rest.starts_with(' ') {
                return (Some(kw.to_string()), rest.trim_start().to_string());
            }
            if let Some(after_src) = rest.strip_prefix('[') {
                if let Some((_, inner)) = after_src.split_once(']') {
                    return (Some(kw.to_string()), inner.trim_start().to_string());
                }
            }
        }
    }
    (None, t.to_string())
}

fn strip_type_wrappers(ty_str: &str) -> &str {
    let mut s = ty_str.trim();
    loop {
        let mut changed = false;
        for kw in ["borrow ", "var ", "unique ", "own "] {
            if let Some(rest) = s.strip_prefix(kw) {
                s = rest.trim_start();
                changed = true;
                break;
            }
        }
        if !changed && s.starts_with("borrow[") {
            if let Some((_, rest)) = s.split_once(']') {
                s = rest.trim_start();
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    if let Some((head, _)) = s.split_once('@') {
        s = head.trim();
    }
    if let Some((head, _)) = s.split_once('[') {
        s = head.trim();
    }
    s
}

fn split_region(ty_str: &str) -> Option<String> {
    let t = ty_str.trim();
    if let Some((_, reg)) = t.rsplit_once('@') {
        if !reg.is_empty() && reg.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Some(format!("@{}", reg));
        }
    }
    None
}

fn is_classified_type(ty_str: &str) -> bool {
    ty_str.contains("Classified[") || ty_str.trim() == "Classified"
}

fn is_syncx_builtin_type(name: &str) -> bool {
    matches!(
        name,
        "Mutex"
            | "Watch"
            | "WatchTx"
            | "WatchRx"
            | "WatchPair"
            | "RwSnapshot"
            | "OnceCell"
            | "BroadcastTx"
            | "Pool"
            | "ErrGroup"
            | "Singleflight"
            | "OneshotPair"
            | "BroadcastRx"
            | "BroadcastPair"
            | "MutexGuard"
            | "OnceTicket"
            | "PoolInitTicket"
            | "Lease"
            | "EgWorker"
            | "OneshotTx"
            | "OneshotRx"
            | "SfLeader"
            | "OnceAcquire"
            | "PoolAcquire"
            | "SfOutcome"
    )
}

fn is_resource_type_in(world: &WorldView, ty_str: &str) -> bool {
    let plain = strip_type_wrappers(ty_str);
    if matches!(
        plain,
        "File"
            | "Conn"
            | "Listener"
            | "MutexGuard"
            | "OnceTicket"
            | "PoolInitTicket"
            | "Lease"
            | "EgWorker"
            | "OneshotTx"
            | "OneshotRx"
            | "SfLeader"
    ) {
        return true;
    }
    world
        .find_struct(plain)
        .is_some_and(|(s, _)| s.resource)
}

fn extract_generic_args(ty_str: &str) -> Vec<String> {
    let (_, inner) = split_mode_and_inner(ty_str);
    let inner = inner.split('@').next().unwrap_or(&inner).trim();
    let Some(start) = inner.find('[') else {
        return Vec::new();
    };
    let Some(end) = inner.rfind(']') else {
        return Vec::new();
    };
    if end <= start {
        return Vec::new();
    }
    let body = &inner[start + 1..end];
    let mut args = Vec::new();
    let mut depth = 0usize;
    let mut last = 0usize;
    for (idx, ch) in body.char_indices() {
        match ch {
            '[' => depth += 1,
            ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                args.push(body[last..idx].trim().to_string());
                last = idx + 1;
            }
            _ => {}
        }
    }
    let tail = body[last..].trim();
    if !tail.is_empty() {
        args.push(tail.to_string());
    }
    args
}

fn is_unique_kind_type(world: &WorldView, ty_str: &str) -> bool {
    let plain = strip_type_wrappers(ty_str);
    if matches!(
        plain,
        "Bytes" | "Vec" | "Slice" | "Receiver" | "File" | "Conn" | "Listener" | "Handle"
    ) {
        return true;
    }
    if world
        .find_struct(plain)
        .is_some_and(|(s, _)| s.unique || s.resource)
    {
        return true;
    }
    if world.find_enum(plain).is_some_and(|e| e.unique) {
        return true;
    }
    false
}

fn param_mode_and_ty(p: &parser::Param, world: &WorldView) -> (String, String) {
    let full = format_type(&p.ty);
    let (explicit_mode, inner) = split_mode_and_inner(&full);
    let mode = match explicit_mode {
        Some(m) => m,
        None if p.read => "borrow".to_string(),
        None if is_unique_kind_type(world, &inner) => "own".to_string(),
        None => "own".to_string(),
    };
    (mode, full)
}

fn builtin_ret_type(name: &str, arg_tys: &[String]) -> Option<String> {
    let a0 = arg_tys.first().map(String::as_str).unwrap_or("_");
    let ret = match name {
        "classify" => format!("Classified[{}]", a0),
        "bytes_new" | "bytes_with_cap" | "bytes_from_str" | "bytes_new_in" | "slice" => {
            "Bytes".to_string()
        }
        "str_from_bytes" | "parse_int" | "parse_float" => "Result[ConvertError, Str]".to_string(),
        "int_str" | "path_from_bytes" => "Str".to_string(),
        "len" | "bytes_len" | "bytes_cap" | "bytes_get" | "bytes_get_i8" | "bytes_get_i16"
        | "bytes_get_i32" | "bytes_get_i64" | "bytes_get_u16" | "bytes_get_u32"
        | "bytes_get_u64" | "bytes_get_be" | "widen" | "vec_len" | "to_int" | "bytes_hash64"
        | "str_hash64" | "crc32c" | "crc32c_update" | "now" | "wall_clock_ms"
        | "monotonic_ms" | "file_size" | "tcp_peer_ip4" | "tcp_listener_port" => "Int".to_string(),
        "float" | "floor" | "ceil" | "round" | "sqrt" | "abs" | "float_from_bits" => {
            "Float".to_string()
        }
        "bytes_eq" | "bytes_eq_str" | "vec_push" | "vec_swap" => "Bool".to_string(),
        "vec_new" => "Vec[_]".to_string(),
        "vec_fill" => format!("Vec[{}]", arg_tys.get(1).map(String::as_str).unwrap_or("_")),
        "vec_pop" => {
            let elem = extract_generic_args(a0)
                .into_iter()
                .next()
                .unwrap_or_else(|| "_".to_string());
            format!("Option[{}]", elem)
        }
        "channel" => "Channel[_]".to_string(),
        "send" => "Result[ChanError, Unit]".to_string(),
        "recv" => {
            let elem = extract_generic_args(a0)
                .into_iter()
                .next()
                .unwrap_or_else(|| "_".to_string());
            format!("Result[ChanError, {}]", elem)
        }
        "try_recv" => {
            let elem = extract_generic_args(a0)
                .into_iter()
                .next()
                .unwrap_or_else(|| "_".to_string());
            format!("Option[{}]", elem)
        }
        "file_open" | "file_open_read" | "file_create" | "file_open_append" => {
            "Result[IoError, File]".to_string()
        }
        "tcp_listen" | "tcp_listen_at" => "Result[IoError, Listener]".to_string(),
        "tcp_accept" | "tcp_connect" | "tcp_connect_to" => "Result[IoError, Conn]".to_string(),
        "tcp_read" | "file_read_at" | "stdin_read" => "Result[IoError, Int]".to_string(),
        "tcp_write" | "file_append" | "file_sync" => "Result[IoError, Unit]".to_string(),
        "Ok" => format!("Result[_, {}]", a0),
        "Err" => format!("Result[{}, _]", a0),
        "Some" => format!("Option[{}]", a0),
        "None" => "Option[_]".to_string(),
        "own" => a0.to_string(),
        "raw_input" => "Raw[Bytes]".to_string(),
        "arg" | "raw_line" => "Str".to_string(),
        "exit" => "Never".to_string(),
        _ => return None,
    };
    Some(ret)
}

fn infer_expr_type(
    expr: &Expr,
    env: &HashMap<String, LocalTypeInfo>,
    world: &WorldView,
) -> Option<String> {
    match &expr.kind {
        ExprKind::Int(..) => Some("Int".to_string()),
        ExprKind::Float(_) => Some("Float".to_string()),
        ExprKind::Str(_) => Some("Str".to_string()),
        ExprKind::Bool(_) => Some("Bool".to_string()),
        ExprKind::Var(n) => env.get(n).map(|l| l.ty.clone()),
        ExprKind::Binary { op, .. } => match op {
            BinOp::Eq | BinOp::NotEq | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
            | BinOp::And | BinOp::Or => Some("Bool".to_string()),
            _ => infer_expr_type_bin(expr, env, world),
        },
        ExprKind::Not(_) | ExprKind::Is { .. } => Some("Bool".to_string()),
        ExprKind::Neg(inner, _) | ExprKind::BitNot(inner, _) => infer_expr_type(inner, env, world),
        ExprKind::StructLit { name, .. } => Some(name.clone()),
        ExprKind::NewIn { ty, region, .. } => Some(format!("{}@{}", ty, region)),
        ExprKind::Variant { ty, name, args } => {
            if !ty.is_empty() {
                Some(ty.clone())
            } else if name == "Some" {
                let a = args
                    .first()
                    .and_then(|e| infer_expr_type(e, env, world))
                    .unwrap_or_else(|| "_".to_string());
                Some(format!("Option[{}]", a))
            } else if name == "None" {
                Some("Option[_]".to_string())
            } else if name == "Ok" {
                let a = args
                    .first()
                    .and_then(|e| infer_expr_type(e, env, world))
                    .unwrap_or_else(|| "_".to_string());
                Some(format!("Result[_, {}]", a))
            } else if name == "Err" {
                let a = args
                    .first()
                    .and_then(|e| infer_expr_type(e, env, world))
                    .unwrap_or_else(|| "_".to_string());
                Some(format!("Result[{}, _]", a))
            } else {
                None
            }
        }
        ExprKind::Decode { target, .. } => Some(format!("Result[DecodeError, {}]", format_type(target))),
        ExprKind::Try(inner, _) => {
            let t = infer_expr_type(inner, env, world)?;
            let plain = strip_type_wrappers(&t);
            if plain == "Result" {
                extract_generic_args(&t).into_iter().nth(1)
            } else if plain == "Option" {
                extract_generic_args(&t).into_iter().next()
            } else {
                Some(t)
            }
        }
        ExprKind::Call { name, args, .. } => {
            let arg_tys: Vec<String> = args
                .iter()
                .map(|a| infer_expr_type(a, env, world).unwrap_or_else(|| "_".to_string()))
                .collect();
            if let Some(f) = world.find_fn(name) {
                return f.ret.as_ref().map(format_type).or_else(|| Some("Unit".to_string()));
            }
            if let Some(r) = builtin_ret_type(name, &arg_tys) {
                return Some(r);
            }
            // Fallback for constructors / variant calls like Some(x)
            if name == "dyn" && args.len() == 1 {
                return infer_expr_type(&args[0], env, world);
            }
            None
        }
        ExprKind::Spawn { name, .. } => {
            let ret = world
                .find_fn(name)
                .and_then(|f| f.ret.as_ref())
                .map(format_type)
                .unwrap_or_else(|| "Unit".to_string());
            Some(format!("Handle[{}]", ret))
        }
        ExprKind::Field { base, name } => {
            let bty = infer_expr_type(base, env, world)?;
            let (sdef, _) = world.find_struct(&bty)?;
            let (_, fty) = sdef.fields.iter().find(|(fn_, _)| fn_ == name)?;
            Some(format_type(fty))
        }
        ExprKind::Method { recv, name, .. } => {
            let rty = infer_expr_type(recv, env, world)?;
            let plain = strip_type_wrappers(&rty);
            if name == "close" {
                if let Some((s, _)) = world.find_struct(plain) {
                    let closes = s.closes.as_deref().unwrap_or("IoError");
                    return Some(format!("Result[{}, Unit]", closes));
                }
                return Some("Result[IoError, Unit]".to_string());
            }
            if name == "clone" {
                return Some(rty);
            }
            if name == "join" && plain == "Handle" {
                return extract_generic_args(&rty).into_iter().next();
            }
            if name == "get" && plain == "Cell" {
                return extract_generic_args(&rty).into_iter().next();
            }
            // Trait impl method lookup
            for ti in world
                .current_prog
                .trait_impls
                .iter()
                .chain(world.imports.iter().flat_map(|m| m.prog.trait_impls.iter()))
            {
                if ti.type_name == plain {
                    let full = format!("{}::{}[{}]", ti.trait_name, name, plain);
                    if let Some(f) = world.find_fn(&full) {
                        return f.ret.as_ref().map(format_type);
                    }
                }
            }
            if let Some((_, tr_name)) = rty.split_once("dyn ") {
                if let Some(tr) = world.find_trait(tr_name.trim()) {
                    if let Some(m) = tr.methods.iter().find(|m| m.name == *name) {
                        return m.ret.as_ref().map(format_type);
                    }
                }
            }
            None
        }
        ExprKind::VecLit(elems) => {
            let elem = elems
                .first()
                .and_then(|e| infer_expr_type(e, env, world))
                .unwrap_or_else(|| "_".to_string());
            Some(format!("Vec[{}]", elem))
        }
        ExprKind::Index { base, .. } => {
            let bty = infer_expr_type(base, env, world)?;
            extract_generic_args(&bty).into_iter().next()
        }
        ExprKind::If { then, els, .. } => then
            .tail
            .as_deref()
            .and_then(|t| infer_expr_type(t, env, world))
            .or_else(|| {
                els.as_ref()
                    .and_then(|b| b.tail.as_deref())
                    .and_then(|t| infer_expr_type(t, env, world))
            }),
        ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => {
            b.tail.as_deref().and_then(|t| infer_expr_type(t, env, world))
        }
        ExprKind::With { body, .. } => {
            body.tail.as_deref().and_then(|t| infer_expr_type(t, env, world))
        }
        ExprKind::Match { arms, .. } => arms
            .first()
            .and_then(|a| infer_expr_type(&a.body, env, world)),
        ExprKind::Select { arms, .. } => arms
            .first()
            .and_then(|a| infer_expr_type(&a.body, env, world)),
        ExprKind::StaticCall { ty, name, .. } => {
            for tr in world
                .current_prog
                .traits
                .iter()
                .chain(world.imports.iter().flat_map(|m| m.prog.traits.iter()))
            {
                if let Some(m) = tr.methods.iter().find(|m| m.name == *name) {
                    return m.ret.as_ref().map(format_type);
                }
            }
            let _ = ty;
            None
        }
    }
}

fn infer_expr_type_bin(
    expr: &Expr,
    env: &HashMap<String, LocalTypeInfo>,
    world: &WorldView,
) -> Option<String> {
    let ExprKind::Binary { lhs, rhs, .. } = &expr.kind else {
        return None;
    };
    infer_expr_type(lhs, env, world).or_else(|| infer_expr_type(rhs, env, world))
}

fn expr_effects(expr: &Expr, world: &WorldView) -> Vec<String> {
    let mut set = BTreeSet::new();
    collect_expr_effects(expr, world, &mut set);
    set.into_iter().collect()
}

fn collect_expr_effects(expr: &Expr, world: &WorldView, out: &mut BTreeSet<String>) {
    match &expr.kind {
        ExprKind::Call { name, args, .. } => {
            if let Some(fx) = checker::builtin_effects(name) {
                for e in fx {
                    out.insert((*e).to_string());
                }
            } else if let Some(f) = world.find_fn(name) {
                if let Some(fx) = &f.effects {
                    out.extend(fx.iter().cloned());
                } else if let Some(fx) = world.inferred_effects.get(&f.name) {
                    out.extend(fx.iter().cloned());
                }
            }
            for a in args {
                collect_expr_effects(a, world, out);
            }
        }
        ExprKind::Spawn { args, .. } => {
            out.insert("Spawn".to_string());
            for a in args {
                collect_expr_effects(a, world, out);
            }
        }
        ExprKind::Method { recv, name, args, .. } => {
            if name == "join" {
                out.insert("Suspend".to_string());
            }
            collect_expr_effects(recv, world, out);
            for a in args {
                collect_expr_effects(a, world, out);
            }
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            collect_expr_effects(lhs, world, out);
            collect_expr_effects(rhs, world, out);
        }
        ExprKind::Neg(x, _) | ExprKind::BitNot(x, _) | ExprKind::Not(x) | ExprKind::Try(x, _) => {
            collect_expr_effects(x, world, out);
        }
        ExprKind::If { cond, then, els } => {
            collect_expr_effects(cond, world, out);
            collect_block_effects(then, world, out);
            if let Some(b) = els {
                collect_block_effects(b, world, out);
            }
        }
        ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => {
            collect_block_effects(b, world, out);
        }
        ExprKind::With { value, body, .. } => {
            collect_expr_effects(value, world, out);
            collect_block_effects(body, world, out);
        }
        ExprKind::Match { scrut, arms } => {
            collect_expr_effects(scrut, world, out);
            for a in arms {
                collect_expr_effects(&a.body, world, out);
            }
        }
        ExprKind::Select { arms, .. } => {
            out.insert("Suspend".to_string());
            for a in arms {
                collect_expr_effects(&a.body, world, out);
            }
        }
        _ => {}
    }
}

fn collect_block_effects(b: &Block, world: &WorldView, out: &mut BTreeSet<String>) {
    for s in &b.stmts {
        match s {
            Stmt::Let { value, .. }
            | Stmt::Var { value, .. }
            | Stmt::LetFields { value, .. }
            | Stmt::LetPair { value, .. }
            | Stmt::Assign { value, .. }
            | Stmt::SetVar { value, .. }
            | Stmt::Return(value, _) => collect_expr_effects(value, world, out),
            Stmt::IndexAssign { index, value, .. } => {
                collect_expr_effects(index, world, out);
                collect_expr_effects(value, world, out);
            }
            Stmt::Expr(e) | Stmt::Discard(e) => collect_expr_effects(e, world, out),
            Stmt::While { cond, body, .. } => {
                collect_expr_effects(cond, world, out);
                collect_block_effects(body, world, out);
            }
            Stmt::Break(_) | Stmt::Continue(_) => {}
        }
    }
    if let Some(t) = &b.tail {
        collect_expr_effects(t, world, out);
    }
}

fn bind_pattern_locals(
    pat: &Pat,
    scrut_ty: &str,
    line: usize,
    world: &WorldView,
    env: &mut HashMap<String, LocalTypeInfo>,
    out: &mut Vec<LocalTypeInfo>,
) {
    match pat {
        Pat::Wild | Pat::Lit(..) => {}
        Pat::Bind(name) => {
            if name != "_" {
                let info = LocalTypeInfo {
                    name: name.clone(),
                    kind: "binding",
                    ty: scrut_ty.to_string(),
                    mode: split_mode_and_inner(scrut_ty).0,
                    region: split_region(scrut_ty),
                    effects: Vec::new(),
                    is_classified: is_classified_type(scrut_ty),
                    is_resource: is_resource_type_in(world, scrut_ty),
                    is_mutable_var: false,
                    line,
                    start_byte: None,
                    end_byte: None,
                };
                env.insert(name.clone(), info.clone());
                out.push(info);
            }
        }
        Pat::Variant { ty, name, binds } => {
            let plain_scrut = strip_type_wrappers(scrut_ty);
            let enum_name = if ty.is_empty() { plain_scrut } else { ty.as_str() };
            let payloads = variant_payload_types(world, enum_name, name, scrut_ty);
            for (idx, b) in binds.iter().enumerate() {
                if b == "_" {
                    continue;
                }
                let pty = payloads.get(idx).cloned().unwrap_or_else(|| "_".to_string());
                let info = LocalTypeInfo {
                    name: b.clone(),
                    kind: "binding",
                    ty: pty.clone(),
                    mode: split_mode_and_inner(&pty).0,
                    region: split_region(&pty),
                    effects: Vec::new(),
                    is_classified: is_classified_type(&pty),
                    is_resource: is_resource_type_in(world, &pty),
                    is_mutable_var: false,
                    line,
                    start_byte: None,
                    end_byte: None,
                };
                env.insert(b.clone(), info.clone());
                out.push(info);
            }
        }
        Pat::Or(alts) => {
            if let Some(first) = alts.first() {
                bind_pattern_locals(first, scrut_ty, line, world, env, out);
            }
        }
        Pat::Nest { ty, name, subs } => {
            let plain_scrut = strip_type_wrappers(scrut_ty);
            let enum_name = if ty.is_empty() { plain_scrut } else { ty.as_str() };
            let payloads = variant_payload_types(world, enum_name, name, scrut_ty);
            for (idx, sub) in subs.iter().enumerate() {
                let pty = payloads.get(idx).cloned().unwrap_or_else(|| "_".to_string());
                bind_pattern_locals(sub, &pty, line, world, env, out);
            }
        }
    }
}

fn variant_payload_types(
    world: &WorldView,
    enum_name: &str,
    var_name: &str,
    scrut_ty: &str,
) -> Vec<String> {
    let plain = strip_type_wrappers(enum_name);
    if plain == "Option" || var_name == "Some" || var_name == "None" {
        if var_name == "Some" {
            let elem = extract_generic_args(scrut_ty)
                .into_iter()
                .next()
                .unwrap_or_else(|| "_".to_string());
            return vec![elem];
        }
        return Vec::new();
    }
    if plain == "Result" || var_name == "Ok" || var_name == "Err" {
        let args = extract_generic_args(scrut_ty);
        if var_name == "Ok" {
            return vec![args.get(1).cloned().unwrap_or_else(|| "_".to_string())];
        }
        if var_name == "Err" {
            return vec![args.first().cloned().unwrap_or_else(|| "_".to_string())];
        }
    }
    if let Some(edef) = world.find_enum(plain) {
        if let Some((_, pts)) = edef.variants.iter().find(|(v, _)| v == var_name) {
            return pts.iter().map(format_type).collect();
        }
    }
    Vec::new()
}

fn walk_block_locals(
    block: &Block,
    world: &WorldView,
    env: &mut HashMap<String, LocalTypeInfo>,
    out: &mut Vec<LocalTypeInfo>,
    max_line: Option<usize>,
) {
    for stmt in &block.stmts {
        let sline = stmt_line(stmt);
        if let Some(ml) = max_line {
            if sline > ml && ml > 0 {
                continue;
            }
        }
        match stmt {
            Stmt::Let { name, ty, value, line } => {
                walk_expr_locals(value, world, env, out, max_line);
                let inferred = ty
                    .as_ref()
                    .map(format_type)
                    .or_else(|| infer_expr_type(value, env, world))
                    .unwrap_or_else(|| "_".to_string());
                let (mode, _) = split_mode_and_inner(&inferred);
                let fx = expr_effects(value, world);
                let mut is_cls = is_classified_type(&inferred);
                if let ExprKind::Field { name: fname, .. } = &value.kind {
                    if world.classified_fields.contains(fname) {
                        is_cls = true;
                    }
                }
                let info = LocalTypeInfo {
                    name: name.clone(),
                    kind: "binding",
                    ty: inferred.clone(),
                    mode: mode.or_else(|| Some("own".to_string())),
                    region: split_region(&inferred),
                    effects: fx,
                    is_classified: is_cls,
                    is_resource: is_resource_type_in(world, &inferred),
                    is_mutable_var: false,
                    line: *line,
                    start_byte: None,
                    end_byte: None,
                };
                env.insert(name.clone(), info.clone());
                out.push(info);
            }
            Stmt::Var { name, ty, value, line } => {
                walk_expr_locals(value, world, env, out, max_line);
                let inferred = ty
                    .as_ref()
                    .map(format_type)
                    .or_else(|| infer_expr_type(value, env, world))
                    .unwrap_or_else(|| "_".to_string());
                let fx = expr_effects(value, world);
                let info = LocalTypeInfo {
                    name: name.clone(),
                    kind: "binding",
                    ty: inferred.clone(),
                    mode: Some("var".to_string()),
                    region: split_region(&inferred),
                    effects: fx,
                    is_classified: is_classified_type(&inferred),
                    is_resource: is_resource_type_in(world, &inferred),
                    is_mutable_var: true,
                    line: *line,
                    start_byte: None,
                    end_byte: None,
                };
                env.insert(name.clone(), info.clone());
                out.push(info);
            }
            Stmt::LetPair { tx, rx, value, line } => {
                walk_expr_locals(value, world, env, out, max_line);
                let vty = infer_expr_type(value, env, world).unwrap_or_else(|| "Channel[_]".to_string());
                let elem = extract_generic_args(&vty)
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| "_".to_string());
                for (bname, bty, is_res) in [
                    (tx, format!("Sender[{}]", elem), false),
                    (rx, format!("Receiver[{}]", elem), false),
                ] {
                    if bname != "_" {
                        let info = LocalTypeInfo {
                            name: bname.clone(),
                            kind: "binding",
                            ty: bty.clone(),
                            mode: Some("own".to_string()),
                            region: None,
                            effects: Vec::new(),
                            is_classified: is_classified_type(&bty),
                            is_resource: is_res,
                            is_mutable_var: false,
                            line: *line,
                            start_byte: None,
                            end_byte: None,
                        };
                        env.insert(bname.clone(), info.clone());
                        out.push(info);
                    }
                }
            }
            Stmt::LetFields { ty, fields, value, line, .. } => {
                walk_expr_locals(value, world, env, out, max_line);
                for f in fields {
                    let fty = world
                        .find_struct(ty)
                        .and_then(|(s, _)| s.fields.iter().find(|(fn_, _)| fn_ == f))
                        .map(|(_, t)| format_type(t))
                        .unwrap_or_else(|| "_".to_string());
                    let info = LocalTypeInfo {
                        name: f.clone(),
                        kind: "binding",
                        ty: fty.clone(),
                        mode: split_mode_and_inner(&fty).0.or_else(|| Some("own".to_string())),
                        region: split_region(&fty),
                        effects: Vec::new(),
                        is_classified: is_classified_type(&fty),
                        is_resource: is_resource_type_in(world, &fty),
                        is_mutable_var: false,
                        line: *line,
                        start_byte: None,
                        end_byte: None,
                    };
                    env.insert(f.clone(), info.clone());
                    out.push(info);
                }
            }
            Stmt::Expr(e) | Stmt::Discard(e) | Stmt::Return(e, _) => {
                walk_expr_locals(e, world, env, out, max_line);
                if let Stmt::Expr(Expr { kind: ExprKind::If { cond, els: None, .. }, .. }) = stmt {
                    if let ExprKind::Is { scrut, pat, negated: true } = &cond.kind {
                        let st = infer_expr_type(scrut, env, world).unwrap_or_else(|| "_".to_string());
                        bind_pattern_locals(pat, &st, stmt_line(stmt), world, env, out);
                    }
                }
            }
            Stmt::Assign { value, .. } | Stmt::SetVar { value, .. } => {
                walk_expr_locals(value, world, env, out, max_line);
            }
            Stmt::IndexAssign { index, value, .. } => {
                walk_expr_locals(index, world, env, out, max_line);
                walk_expr_locals(value, world, env, out, max_line);
            }
            Stmt::While { cond, body, .. } => {
                walk_expr_locals(cond, world, env, out, max_line);
                let mut inner = env.clone();
                walk_block_locals(body, world, &mut inner, out, max_line);
            }
            Stmt::Break(_) | Stmt::Continue(_) => {}
        }
    }
    if let Some(tail) = &block.tail {
        if max_line.is_none_or(|ml| tail.line <= ml || ml == 0) {
            walk_expr_locals(tail, world, env, out, max_line);
        }
    }
}

fn walk_expr_locals(
    expr: &Expr,
    world: &WorldView,
    env: &mut HashMap<String, LocalTypeInfo>,
    out: &mut Vec<LocalTypeInfo>,
    max_line: Option<usize>,
) {
    match &expr.kind {
        ExprKind::With { name, value, body, .. } => {
            walk_expr_locals(value, world, env, out, max_line);
            let ty = infer_expr_type(value, env, world).unwrap_or_else(|| "_".to_string());
            let mut inner = env.clone();
            let info = LocalTypeInfo {
                name: name.clone(),
                kind: "binding",
                ty: ty.clone(),
                mode: Some("own".to_string()),
                region: split_region(&ty),
                effects: expr_effects(value, world),
                is_classified: is_classified_type(&ty),
                is_resource: is_resource_type_in(world, &ty),
                is_mutable_var: false,
                line: expr.line,
                start_byte: None,
                end_byte: None,
            };
            inner.insert(name.clone(), info.clone());
            out.push(info);
            walk_block_locals(body, world, &mut inner, out, max_line);
        }
        ExprKind::Arena { name, budget, block } => {
            if let Some(b) = budget {
                walk_expr_locals(b, world, env, out, max_line);
            }
            let mut inner = env.clone();
            let info = LocalTypeInfo {
                name: name.clone(),
                kind: "binding",
                ty: "arena".to_string(),
                mode: None,
                region: Some(format!("@{}", name)),
                effects: Vec::new(),
                is_classified: false,
                is_resource: false,
                is_mutable_var: false,
                line: expr.line,
                start_byte: None,
                end_byte: None,
            };
            inner.insert(name.clone(), info.clone());
            out.push(info);
            walk_block_locals(block, world, &mut inner, out, max_line);
        }
        ExprKind::Block(b) | ExprKind::TryBlock(b) => {
            let mut inner = env.clone();
            walk_block_locals(b, world, &mut inner, out, max_line);
        }
        ExprKind::If { cond, then, els } => {
            walk_expr_locals(cond, world, env, out, max_line);
            let mut then_env = env.clone();
            if let ExprKind::Is { scrut, pat, negated: false } = &cond.kind {
                let st = infer_expr_type(scrut, env, world).unwrap_or_else(|| "_".to_string());
                bind_pattern_locals(pat, &st, expr.line, world, &mut then_env, out);
            }
            walk_block_locals(then, world, &mut then_env, out, max_line);
            if let Some(eb) = els {
                let mut els_env = env.clone();
                if let ExprKind::Is { scrut, pat, negated: true } = &cond.kind {
                    let st = infer_expr_type(scrut, env, world).unwrap_or_else(|| "_".to_string());
                    bind_pattern_locals(pat, &st, expr.line, world, &mut els_env, out);
                }
                walk_block_locals(eb, world, &mut els_env, out, max_line);
            }
        }
        ExprKind::Match { scrut, arms } => {
            walk_expr_locals(scrut, world, env, out, max_line);
            let st = infer_expr_type(scrut, env, world).unwrap_or_else(|| "_".to_string());
            for a in arms {
                let mut arm_env = env.clone();
                bind_pattern_locals(&a.pat, &st, a.line, world, &mut arm_env, out);
                walk_expr_locals(&a.body, world, &mut arm_env, out, max_line);
            }
        }
        ExprKind::Select { arms, .. } => {
            for a in arms {
                let mut arm_env = env.clone();
                if let SelectArmKind::Recv { bind, chan } = &a.kind {
                    if bind != "_" {
                        let cty = infer_expr_type(chan, env, world).unwrap_or_default();
                        let elem = extract_generic_args(&cty)
                            .into_iter()
                            .next()
                            .unwrap_or_else(|| "_".to_string());
                        let info = LocalTypeInfo {
                            name: bind.clone(),
                            kind: "binding",
                            ty: elem.clone(),
                            mode: Some("own".to_string()),
                            region: None,
                            effects: Vec::new(),
                            is_classified: is_classified_type(&elem),
                            is_resource: is_resource_type_in(world, &elem),
                            is_mutable_var: false,
                            line: a.line,
                            start_byte: None,
                            end_byte: None,
                        };
                        arm_env.insert(bind.clone(), info.clone());
                        out.push(info);
                    }
                }
                walk_expr_locals(&a.body, world, &mut arm_env, out, max_line);
            }
        }
        ExprKind::Call { name, args, .. } => {
            for a in args {
                walk_expr_locals(a, world, env, out, max_line);
            }
            let fx = expr_effects(expr, world);
            let ty = infer_expr_type(expr, env, world).unwrap_or_else(|| "_".to_string());
            out.push(LocalTypeInfo {
                name: name.clone(),
                kind: "call",
                ty: ty.clone(),
                mode: None,
                region: split_region(&ty),
                effects: fx,
                is_classified: is_classified_type(&ty),
                is_resource: is_resource_type_in(world, &ty),
                is_mutable_var: false,
                line: expr.line,
                start_byte: None,
                end_byte: None,
            });
        }
        _ => {}
    }
}

fn stmt_line(s: &Stmt) -> usize {
    match s {
        Stmt::Let { line, .. }
        | Stmt::Var { line, .. }
        | Stmt::LetPair { line, .. }
        | Stmt::LetFields { line, .. }
        | Stmt::Assign { line, .. }
        | Stmt::IndexAssign { line, .. }
        | Stmt::SetVar { line, .. }
        | Stmt::While { line, .. }
        | Stmt::Break(line)
        | Stmt::Continue(line)
        | Stmt::Return(_, line) => *line,
        Stmt::Expr(e) | Stmt::Discard(e) => e.line,
    }
}

fn collect_fn_locals_in(f: &FnDef, world: &WorldView, max_line: Option<usize>) -> Vec<LocalTypeInfo> {
    let mut env = HashMap::new();
    let mut out = Vec::new();
    for p in &f.params {
        let (mode, full) = param_mode_and_ty(p, world);
        let info = LocalTypeInfo {
            name: p.name.clone(),
            kind: "param",
            ty: full.clone(),
            mode: Some(mode),
            region: split_region(&full),
            effects: Vec::new(),
            is_classified: is_classified_type(&full),
            is_resource: is_resource_type_in(world, &full),
            is_mutable_var: false,
            line: f.line,
            start_byte: None,
            end_byte: None,
        };
        env.insert(p.name.clone(), info.clone());
        out.push(info);
    }
    walk_block_locals(&f.body, world, &mut env, &mut out, max_line);
    out
}

#[allow(dead_code)]
pub fn infer_fn_locals(prog: &Program, fn_name: &str) -> Vec<LocalTypeInfo> {
    let world = WorldView {
        current_pkg: pkg::DEFAULT_PKG.to_string(),
        current_prog: prog.clone(),
        current_docs: HashMap::new(),
        imports: Vec::new(),
        opaque_owners: HashMap::new(),
        classified_fields: HashSet::new(),
        inferred_effects: checker::check(prog).inferred,
    };
    let Some(f) = prog.fns.iter().find(|f| f.name == fn_name) else {
        return Vec::new();
    };
    collect_fn_locals_in(f, &world, None)
}

pub fn infer_type_at(
    src: &str,
    file_path: Option<&str>,
    line1: u32,
    col1: Option<u16>,
) -> TypeAtResult {
    let ls = LineStarts::new(src);
    let byte = match col1 {
        Some(c) => ls.line_col_to_byte(src, line1, c) as usize,
        None => ls.line_col_to_byte(src, line1, 1) as usize,
    };
    let parsed = parse_for_ide(src, byte);
    let prog = parsed.prog.unwrap_or_else(empty_program);
    let world = load_world_view(src, file_path, prog);
    let span_nodes = index_ast_spans(src);

    let enclosing_fn_name = parsed
        .hole
        .as_ref()
        .and_then(|h| h.enclosing_fn.clone())
        .or_else(|| {
            span_nodes
                .iter()
                .filter(|n| n.kind == "fn" && n.span.line <= line1 && line1 <= n.span.end_line)
                .map(|n| n.name.clone())
                .next_back()
        });

    let Some(fn_name) = enclosing_fn_name else {
        // Check top-level struct/enum symbol at cursor
        if let Some((ident, sp)) = ident_at_byte(src, byte) {
            if let Some((s, _)) = world.find_struct(&ident) {
                return TypeAtResult {
                    found: true,
                    fn_name: None,
                    declared_effects: Vec::new(),
                    inferred_effects: Vec::new(),
                    items: vec![LocalTypeInfo {
                        name: s.name.clone(),
                        kind: "fn",
                        ty: if s.resource {
                            format!("resource type {}", s.name)
                        } else if s.unique {
                            format!("unique type {}", s.name)
                        } else {
                            format!("struct {}", s.name)
                        },
                        mode: None,
                        region: None,
                        effects: Vec::new(),
                        is_classified: false,
                        is_resource: s.resource,
                        is_mutable_var: false,
                        line: s.line,
                        start_byte: Some(sp.start_byte),
                        end_byte: Some(sp.end_byte),
                    }],
                    target_expr_type: Some(s.name.clone()),
                    target_mode: None,
                };
            }
            if let Some(f) = world.find_fn(&ident) {
                let sig = format_fn_signature(f);
                return TypeAtResult {
                    found: true,
                    fn_name: Some(f.name.clone()),
                    declared_effects: f.effects.clone().unwrap_or_default(),
                    inferred_effects: world
                        .inferred_effects
                        .get(&f.name)
                        .cloned()
                        .unwrap_or_default(),
                    items: vec![LocalTypeInfo {
                        name: f.name.clone(),
                        kind: "fn",
                        ty: sig.clone(),
                        mode: None,
                        region: None,
                        effects: f.effects.clone().unwrap_or_default(),
                        is_classified: is_classified_type(&sig),
                        is_resource: false,
                        is_mutable_var: false,
                        line: f.line,
                        start_byte: Some(sp.start_byte),
                        end_byte: Some(sp.end_byte),
                    }],
                    target_expr_type: Some(sig),
                    target_mode: None,
                };
            }
        }
        return TypeAtResult::default();
    };

    let Some(fdef) = world.current_prog.fns.iter().find(|f| f.name == fn_name) else {
        return TypeAtResult::default();
    };
    let mut locals = collect_fn_locals_in(fdef, &world, None);
    for item in &mut locals {
        if let Some(node) = span_nodes
            .iter()
            .find(|n| n.name == item.name && n.span.line as usize == item.line)
        {
            item.start_byte = Some(node.span.start_byte);
            item.end_byte = Some(node.span.end_byte);
        }
    }

    let declared_effects = fdef.effects.clone().unwrap_or_default();
    let inferred_effects = world
        .inferred_effects
        .get(&fdef.name)
        .cloned()
        .unwrap_or_else(|| {
            let mut set = BTreeSet::new();
            collect_block_effects(&fdef.body, &world, &mut set);
            set.into_iter().collect()
        });

    let mut target_expr_type = None;
    let mut target_mode = None;
    if let Some((ident, _)) = ident_at_byte(src, byte) {
        if let Some(hit) = locals
            .iter()
            .rfind(|l| l.name == ident && l.line <= line1 as usize)
        {
            target_expr_type = Some(hit.ty.clone());
            target_mode = hit.mode.clone();
        } else if let Some(callee) = world.find_fn(&ident) {
            target_expr_type = Some(format_fn_signature(callee));
        } else if let Some(s) = world.find_struct(&ident).map(|(s, _)| s) {
            target_expr_type = Some(s.name.clone());
        } else if let Some(e) = world.find_enum(&ident) {
            target_expr_type = Some(e.name.clone());
        }
    }

    let line_items: Vec<LocalTypeInfo> = locals
        .iter()
        .filter(|l| l.line == line1 as usize || l.kind == "param")
        .cloned()
        .collect();
    let items = if line_items.is_empty() {
        locals
    } else {
        line_items
    };

    TypeAtResult {
        found: true,
        fn_name: Some(fn_name),
        declared_effects,
        inferred_effects,
        items,
        target_expr_type,
        target_mode,
    }
}

fn format_fn_signature(f: &FnDef) -> String {
    let params: Vec<String> = f
        .params
        .iter()
        .map(|p| {
            if p.name == "self" {
                let ts = format_type(&p.ty);
                if ts.starts_with("borrow") || ts.starts_with("var") || ts.starts_with("unique") {
                    format!("{} self", ts.split_whitespace().next().unwrap_or("borrow"))
                } else {
                    "self".to_string()
                }
            } else {
                format!("{}: {}", p.name, format_type(&p.ty))
            }
        })
        .collect();
    let ret = f
        .ret
        .as_ref()
        .map(|r| format!(": {}", format_type(r)))
        .unwrap_or_default();
    let eff = f
        .effects
        .as_ref()
        .filter(|e| !e.is_empty())
        .map(|e| format!(" with {}", e.join(", ")))
        .unwrap_or_default();
    format!("fn {}({}){}{}", f.name, params.join(", "), ret, eff)
}

fn snake_case_binder(ty: &Type, idx: usize, used: &mut HashSet<String>) -> String {
    let raw = strip_type_wrappers(&format_type(ty)).to_string();
    let base = match raw.as_str() {
        "Int" | "Int8" | "Int16" | "Int32" | "Int64" | "UInt8" | "UInt16" | "UInt32"
        | "UInt64" => "n".to_string(),
        "Float" => "x".to_string(),
        "Bool" => "flag".to_string(),
        "Str" | "String" => "s".to_string(),
        "Bytes" => "buf".to_string(),
        "Context" => "ctx".to_string(),
        _ => {
            let mut out = String::new();
            for (i, ch) in raw.chars().enumerate() {
                if ch.is_ascii_uppercase() {
                    if i > 0 && !out.ends_with('_') {
                        out.push('_');
                    }
                    out.push(ch.to_ascii_lowercase());
                } else if ch.is_ascii_alphanumeric() || ch == '_' {
                    out.push(ch);
                }
            }
            if out.is_empty() {
                format!("v{}", idx + 1)
            } else {
                out
            }
        }
    };
    if used.insert(base.clone()) {
        return base;
    }
    let mut k = 2usize;
    loop {
        let cand = format!("{}_{}", base, k);
        if used.insert(cand.clone()) {
            return cand;
        }
        k += 1;
    }
}

fn variant_arm_snippet(
    enum_prefix: Option<&str>,
    vname: &str,
    payloads: &[Type],
    is_match: bool,
) -> String {
    let head = match enum_prefix {
        Some(p) => format!("{}::{}", p, vname),
        None => vname.to_string(),
    };
    let pat = if payloads.is_empty() {
        head
    } else {
        let mut used = HashSet::new();
        let binders: Vec<String> = payloads
            .iter()
            .enumerate()
            .map(|(i, t)| snake_case_binder(t, i, &mut used))
            .collect();
        format!("{}({})", head, binders.join(", "))
    };
    if is_match {
        format!("{} => $0,", pat)
    } else {
        pat
    }
}

fn resolve_expr_str_type(
    expr_src: &str,
    locals: &[LocalTypeInfo],
    world: &WorldView,
) -> Option<String> {
    let trimmed = expr_src.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(prog) = parser::parse_at(&format!("fn __probe__() {{ {}; }}", trimmed), 1) {
        if let Some(f) = prog.fns.first() {
            if let Some(Stmt::Expr(e)) = f.body.stmts.first() {
                let mut env = HashMap::new();
                for l in locals {
                    env.insert(l.name.clone(), l.clone());
                }
                if let Some(ty) = infer_expr_type(e, &env, world) {
                    return Some(ty);
                }
            }
        }
    }
    // Fallback simple var / field lookup
    if let Some(l) = locals.iter().rfind(|l| l.name == trimmed) {
        return Some(l.ty.clone());
    }
    None
}

fn resource_closed_before_line(f: &FnDef, var_name: &str, line1: usize) -> bool {
    fn block_closes(b: &Block, var_name: &str, line1: usize) -> bool {
        for s in &b.stmts {
            if stmt_line(s) >= line1 {
                break;
            }
            match s {
                Stmt::Expr(e) | Stmt::Discard(e) => {
                    if expr_closes(e, var_name) {
                        return true;
                    }
                }
                Stmt::Let { value, .. } | Stmt::Var { value, .. } => {
                    if expr_closes(value, var_name) {
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }
    fn expr_closes(e: &Expr, var_name: &str) -> bool {
        match &e.kind {
            ExprKind::Method { recv, name, .. } if matches!(name.as_str(), "close" | "commit" | "rollback") => {
                matches!(&recv.kind, ExprKind::Var(n) if n == var_name)
            }
            ExprKind::Try(inner, _) => expr_closes(inner, var_name),
            _ => false,
        }
    }
    block_closes(&f.body, var_name, line1)
}

fn parse_partial_prefix(src: &str, cursor_byte: usize) -> (String, usize) {
    let c = cursor_byte.min(src.len());
    let bytes = src.as_bytes();
    let mut start = c;
    while start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
        start -= 1;
    }
    (src[start..c].to_string(), start)
}

fn find_var_let_edit(
    src: &str,
    fn_span: Option<&IdeSpan>,
    var_name: &str,
) -> Option<TextEditPatch> {
    let nodes = index_ast_spans(src);
    let min_b = fn_span.map(|s| s.start_byte).unwrap_or(0);
    let max_b = fn_span.map(|s| s.end_byte).unwrap_or(u32::MAX);
    let let_node = nodes
        .iter()
        .rfind(|n| n.kind == "let" && n.name == var_name && n.span.start_byte >= min_b && n.span.end_byte <= max_b)?;
    // Find `let` keyword right before `let_node.span.start_byte`
    let before = &src[..let_node.span.start_byte as usize];
    let let_start = before.rfind("let")?;
    Some(TextEditPatch {
        start_byte: let_start,
        end_byte: let_start + 3,
        new_text: "var".to_string(),
    })
}

fn find_add_effects_edit(
    src: &str,
    f: &FnDef,
    missing: &[String],
) -> Option<TextEditPatch> {
    if missing.is_empty() {
        return None;
    }
    let ls = LineStarts::new(src);
    let fn_line_sp = ls.line_span(src, f.line as u32);
    let start = fn_line_sp.start_byte as usize;
    let tail = &src[start..];
    let brace_rel = tail.find('{')?;
    let header = &tail[..brace_rel];
    if let Some(with_rel) = header.find("with ") {
        let insert_at = start + brace_rel;
        let trimmed_end = src[start + with_rel..insert_at].trim_end().len();
        let patch_at = start + with_rel + trimmed_end;
        return Some(TextEditPatch {
            start_byte: patch_at,
            end_byte: patch_at,
            new_text: format!(", {}", missing.join(", ")),
        });
    }
    let insert_at = start + header.trim_end().len();
    Some(TextEditPatch {
        start_byte: insert_at,
        end_byte: insert_at,
        new_text: format!(" with {}", missing.join(", ")),
    })
}

fn type_matches_param(arg_ty: &str, param_ty: &str) -> bool {
    let a = strip_type_wrappers(arg_ty);
    let p = strip_type_wrappers(param_ty);
    if a.is_empty() || p.is_empty() || a == "_" {
        return false;
    }
    if a == p {
        return true;
    }
    // Normalized string alias
    if (a == "Str" && p == "String") || (a == "String" && p == "Str") {
        return true;
    }
    false
}

fn is_context_type(ty: &str) -> bool {
    strip_type_wrappers(ty) == "Context"
}

fn expected_type_in_context(
    src: &str,
    cursor_byte: usize,
    locals: &[LocalTypeInfo],
    enclosing_fn: Option<&FnDef>,
    world: &WorldView,
) -> Option<String> {
    let prefix = src[..cursor_byte.min(src.len())].trim_end();
    // Case 1: `return <CURSOR>`
    if prefix.ends_with("return") || prefix.ends_with("return ") {
        return enclosing_fn.and_then(|f| f.ret.as_ref()).map(format_type);
    }
    // Case 2: `let x: Type = <CURSOR>`
    if let Some(eq_idx) = prefix.rfind('=') {
        let lhs = prefix[..eq_idx].trim_end();
        if !lhs.ends_with('=') && !lhs.ends_with('!') && !lhs.ends_with('<') && !lhs.ends_with('>') {
            if let Some(colon_idx) = lhs.rfind(':') {
                let ty_part = lhs[colon_idx + 1..].trim();
                if !ty_part.is_empty() && ty_part.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                    return Some(ty_part.to_string());
                }
            }
        }
    }
    // Case 3: `if x == <CURSOR>` or `x != <CURSOR>`
    for op in ["==", "!="] {
        if let Some(before_op) = prefix.strip_suffix(op) {
            let lhs = before_op.trim_end();
            let ident: String = lhs
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            if let Some(l) = locals.iter().rfind(|l| l.name == ident) {
                return Some(l.ty.clone());
            }
        }
    }
    // Case 4: `fn_name(arg0, <CURSOR>)`
    let bytes = prefix.as_bytes();
    let mut depth = 0usize;
    let mut commas = 0usize;
    let mut i = bytes.len();
    while i > 0 {
        i -= 1;
        match bytes[i] {
            b')' => depth += 1,
            b'(' => {
                if depth == 0 {
                    let before_paren = prefix[..i].trim_end();
                    let fn_name: String = before_paren
                        .chars()
                        .rev()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .collect::<String>()
                        .chars()
                        .rev()
                        .collect();
                    if let Some(callee) = world.find_fn(&fn_name) {
                        return callee.params.get(commas).map(|p| format_type(&p.ty));
                    }
                    break;
                }
                depth -= 1;
            }
            b',' if depth == 0 => commas += 1,
            b';' | b'{' | b'}' if depth == 0 => break,
            _ => {}
        }
    }
    None
}

pub fn complete_at(src: &str, file_path: Option<&str>, line1: u32, col1: u16) -> CompleteResult {
    let ls = LineStarts::new(src);
    let cursor_byte = ls.line_col_to_byte(src, line1, col1) as usize;
    let parsed = parse_for_ide(src, cursor_byte);
    let prog = parsed.prog.clone().unwrap_or_else(empty_program);
    let world = load_world_view(src, file_path, prog);
    let (partial_ident, partial_start) = parse_partial_prefix(src, cursor_byte);

    let enclosing_fn = parsed
        .hole
        .as_ref()
        .and_then(|h| h.enclosing_fn.as_deref())
        .and_then(|name| world.current_prog.fns.iter().find(|f| f.name == name))
        .or_else(|| {
            let nodes = index_ast_spans(src);
            nodes
                .iter()
                .filter(|n| n.kind == "fn" && n.span.line <= line1 && line1 <= n.span.end_line)
                .next_back()
                .and_then(|n| world.current_prog.fns.iter().find(|f| f.name == n.name))
        });

    let locals: Vec<LocalTypeInfo> = enclosing_fn
        .map(|f| collect_fn_locals_in(f, &world, Some(line1 as usize)))
        .unwrap_or_default();

    let fn_span = enclosing_fn.and_then(|f| {
        index_ast_spans(src)
            .into_iter()
            .find(|n| n.kind == "fn" && n.name == f.name)
            .map(|n| n.span)
    });

    let mut items = Vec::new();
    let mut context_summary;

    match parsed.hole.as_ref().map(|h| &h.kind) {
        Some(IdeHoleKind::Variant {
            scrutinee_expr,
            covered_variants,
        }) => {
            let is_match = !is_in_is_pattern(src, cursor_byte);
            let scrut_ty = resolve_expr_str_type(scrutinee_expr, &locals, &world)
                .unwrap_or_else(|| scrutinee_expr.clone());
            let plain_ty = strip_type_wrappers(&scrut_ty).to_string();
            context_summary = format!("variant completion for `{}: {}`", scrutinee_expr, scrut_ty);

            let mut remaining_snippets = Vec::new();
            let covered_set: HashSet<&str> = covered_variants.iter().map(String::as_str).collect();

            if let Some(edef) = world.find_enum(&plain_ty) {
                let mut rem_count = 0usize;
                for (idx, (vname, payloads)) in edef.variants.iter().enumerate() {
                    let covered = covered_set.contains(vname.as_str());
                    let snip = variant_arm_snippet(Some(&edef.name), vname, payloads, is_match);
                    let mut badges = Vec::new();
                    let prio = if covered {
                        badges.push("already matched".to_string());
                        9000 + idx as u32
                    } else {
                        rem_count += 1;
                        if rem_count == 1 {
                            badges.push("next missing variant".to_string());
                        }
                        remaining_snippets.push(snip.clone());
                        10 + idx as u32
                    };
                    let replace_span = if let Some(before_cc) = src[..partial_start].strip_suffix("::") {
                        let mut p_start = before_cc.len();
                        let bytes = before_cc.as_bytes();
                        while p_start > 0
                            && (bytes[p_start - 1].is_ascii_alphanumeric() || bytes[p_start - 1] == b'_')
                        {
                            p_start -= 1;
                        }
                        Some((p_start, cursor_byte))
                    } else if !partial_ident.is_empty() {
                        Some((partial_start, cursor_byte))
                    } else {
                        None
                    };
                    items.push(CompleteItem {
                        label: format!("{}::{}", edef.name, vname),
                        kind: CompleteKind::Variant,
                        detail: format!(
                            "enum {} variant{}",
                            edef.name,
                            if payloads.is_empty() {
                                String::new()
                            } else {
                                format!(
                                    "({})",
                                    payloads
                                        .iter()
                                        .map(format_type)
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                )
                            }
                        ),
                        doc: None,
                        insert_text: snip,
                        is_snippet: true,
                        sort_priority: prio,
                        replace_span,
                        additional_edits: Vec::new(),
                        badges,
                    });
                }
                // Foreign error enum E0506 reminder
                if is_match
                    && world.is_error_enum(&edef.name)
                    && world.enum_owner_pkg(&edef.name) != Some(world.current_pkg.as_str())
                    && !covered_set.contains("_")
                {
                    let wild = "_ => $0,".to_string();
                    remaining_snippets.push(wild.clone());
                    items.push(CompleteItem {
                        label: "_ => ... (foreign error catch-all E0506)".to_string(),
                        kind: CompleteKind::Variant,
                        detail: "catch-all arm required for foreign impl Error enum".to_string(),
                        doc: None,
                        insert_text: wild,
                        is_snippet: true,
                        sort_priority: 48,
                        replace_span: None,
                        additional_edits: Vec::new(),
                        badges: vec!["E0506 foreign error".to_string()],
                    });
                }
                if is_match && remaining_snippets.len() > 1 {
                    let indent = line_indent_at(src, cursor_byte);
                    let batch = remaining_snippets.join(&format!("\n{}", indent));
                    items.push(CompleteItem {
                        label: format!(
                            "[Fill all {} remaining {} arms]",
                            remaining_snippets.len(),
                            edef.name
                        ),
                        kind: CompleteKind::BatchAction,
                        detail: format!("insert all remaining {} match arms", edef.name),
                        doc: None,
                        insert_text: batch,
                        is_snippet: true,
                        sort_priority: 50 + remaining_snippets.len() as u32,
                        replace_span: None,
                        additional_edits: Vec::new(),
                        badges: vec!["batch fill".to_string()],
                    });
                }
            } else if plain_ty == "Option" {
                let elem = extract_generic_args(&scrut_ty)
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| "T".to_string());
                for (idx, (vname, snip)) in [
                    ("Some", if is_match { "Some(val) => $0," } else { "Some(val)" }),
                    ("None", if is_match { "None => $0," } else { "None" }),
                ]
                .into_iter()
                .enumerate()
                {
                    let covered = covered_set.contains(vname);
                    if !covered {
                        remaining_snippets.push(snip.to_string());
                    }
                    items.push(CompleteItem {
                        label: vname.to_string(),
                        kind: CompleteKind::Variant,
                        detail: format!("Option[{}]", elem),
                        doc: None,
                        insert_text: snip.to_string(),
                        is_snippet: true,
                        sort_priority: if covered { 9000 + idx as u32 } else { 10 + idx as u32 },
                        replace_span: None,
                        additional_edits: Vec::new(),
                        badges: if covered {
                            vec!["already matched".to_string()]
                        } else {
                            vec!["next missing variant".to_string()]
                        },
                    });
                }
            } else if plain_ty == "Result" {
                let args = extract_generic_args(&scrut_ty);
                let err_ty = args.first().cloned().unwrap_or_else(|| "E".to_string());
                let ok_ty = args.get(1).cloned().unwrap_or_else(|| "T".to_string());
                let ok_covered = covered_set.contains("Ok");
                let err_covered = covered_set.contains("Err");
                items.push(CompleteItem {
                    label: "Ok".to_string(),
                    kind: CompleteKind::Variant,
                    detail: format!("Result[{}, {}] Ok({})", err_ty, ok_ty, ok_ty),
                    doc: None,
                    insert_text: if is_match { "Ok(val) => $0," } else { "Ok(val)" }.to_string(),
                    is_snippet: true,
                    sort_priority: if ok_covered { 9001 } else { 10 },
                    replace_span: None,
                    additional_edits: Vec::new(),
                    badges: if ok_covered {
                        vec!["already matched".to_string()]
                    } else {
                        vec!["next missing variant".to_string()]
                    },
                });
                items.push(CompleteItem {
                    label: "Err".to_string(),
                    kind: CompleteKind::Variant,
                    detail: format!("Result[{}, {}] Err({})", err_ty, ok_ty, err_ty),
                    doc: None,
                    insert_text: if is_match { "Err(err) => $0," } else { "Err(err)" }.to_string(),
                    is_snippet: true,
                    sort_priority: if err_covered { 9002 } else { 11 },
                    replace_span: None,
                    additional_edits: Vec::new(),
                    badges: if err_covered {
                        vec!["already matched".to_string()]
                    } else {
                        vec!["next missing variant".to_string()]
                    },
                });
                if let Some(err_enum) = world.find_enum(&err_ty) {
                    for (idx, (vname, payloads)) in err_enum.variants.iter().enumerate() {
                        let inner = variant_arm_snippet(Some(&err_enum.name), vname, payloads, false);
                        let snip = if is_match {
                            format!("Err({}) => $0,", inner)
                        } else {
                            format!("Err({})", inner)
                        };
                        items.push(CompleteItem {
                            label: format!("Err({}::{})", err_enum.name, vname),
                            kind: CompleteKind::Variant,
                            detail: format!("inner error variant of {}", err_enum.name),
                            doc: None,
                            insert_text: snip,
                            is_snippet: true,
                            sort_priority: 20 + idx as u32,
                            replace_span: None,
                            additional_edits: Vec::new(),
                            badges: vec!["nested error variant".to_string()],
                        });
                    }
                    if is_match
                        && world.is_error_enum(&err_enum.name)
                        && world.enum_owner_pkg(&err_enum.name) != Some(world.current_pkg.as_str())
                    {
                        items.push(CompleteItem {
                            label: "Err(_)".to_string(),
                            kind: CompleteKind::Variant,
                            detail: "foreign error enum catch-all (E0506)".to_string(),
                            doc: None,
                            insert_text: "Err(_) => $0,".to_string(),
                            is_snippet: true,
                            sort_priority: 49,
                            replace_span: None,
                            additional_edits: Vec::new(),
                            badges: vec!["E0506 foreign error".to_string()],
                        });
                    }
                }
            }
        }
        Some(IdeHoleKind::Path { prefix }) => {
            context_summary = format!("path completion for `{}::`", prefix);
            if let Some(edef) = world.find_enum(prefix) {
                for (idx, (vname, payloads)) in edef.variants.iter().enumerate() {
                    let snip = if payloads.is_empty() {
                        vname.clone()
                    } else {
                        let ph: Vec<String> = (1..=payloads.len()).map(|i| format!("${}", i)).collect();
                        format!("{}({})", vname, ph.join(", "))
                    };
                    items.push(CompleteItem {
                        label: vname.clone(),
                        kind: CompleteKind::Variant,
                        detail: format!(
                            "{}::{}({})",
                            edef.name,
                            vname,
                            payloads
                                .iter()
                                .map(format_type)
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                        doc: None,
                        insert_text: snip,
                        is_snippet: !payloads.is_empty(),
                        sort_priority: 10 + idx as u32,
                        replace_span: if !partial_ident.is_empty() {
                            Some((partial_start, cursor_byte))
                        } else {
                            None
                        },
                        additional_edits: Vec::new(),
                        badges: Vec::new(),
                    });
                }
            }
        }
        Some(IdeHoleKind::Field {
            type_name,
            filled_fields,
        }) => {
            context_summary = format!("struct literal completion for `{}`", type_name);
            let filled_set: HashSet<&str> = filled_fields.iter().map(String::as_str).collect();
            if world.is_opaque_to_current(type_name).is_some() {
                context_summary = format!("`{}` is opaque (E0706): fields hidden", type_name);
            } else if let Some((sdef, _)) = world.find_struct(type_name) {
                let mut unfilled = Vec::new();
                for (idx, (fname, fty)) in sdef.fields.iter().enumerate() {
                    if filled_set.contains(fname.as_str()) {
                        continue;
                    }
                    let fty_str = format_type(fty);
                    unfilled.push((fname.clone(), fty_str.clone()));
                    items.push(CompleteItem {
                        label: fname.clone(),
                        kind: CompleteKind::Field,
                        detail: format!("{}: {}", fname, fty_str),
                        doc: None,
                        insert_text: format!("{}: $0", fname),
                        is_snippet: true,
                        sort_priority: 100 + idx as u32,
                        replace_span: if !partial_ident.is_empty() {
                            Some((partial_start, cursor_byte))
                        } else {
                            None
                        },
                        additional_edits: Vec::new(),
                        badges: Vec::new(),
                    });
                }
                if unfilled.len() > 1 {
                    let batch = unfilled
                        .iter()
                        .enumerate()
                        .map(|(i, (f, _))| format!("{}: ${}", f, i + 1))
                        .collect::<Vec<_>>()
                        .join(", ");
                    items.push(CompleteItem {
                        label: format!("[Fill all {} remaining {} fields]", unfilled.len(), sdef.name),
                        kind: CompleteKind::BatchAction,
                        detail: format!("fill remaining fields of {}", sdef.name),
                        doc: None,
                        insert_text: batch,
                        is_snippet: true,
                        sort_priority: 150,
                        replace_span: None,
                        additional_edits: Vec::new(),
                        badges: vec!["batch fill".to_string()],
                    });
                }
            }
        }
        Some(IdeHoleKind::Dot { base_expr }) => {
            // Check if `base_expr` is an imported module qualifier (`m.`)
            if let Some(imp) = world.imports.iter().find(|m| m.qual == *base_expr) {
                context_summary = format!("module `{}` exports", imp.qual);
                let exposed = imp.manifest.as_ref().map(|mf| &mf.exposes);
                for (idx, f) in imp.prog.fns.iter().enumerate() {
                    if is_plain_fn_name(&f.name) && is_exposed_item(exposed, &f.name) {
                        items.push(CompleteItem {
                            label: f.name.clone(),
                            kind: CompleteKind::Symbol,
                            detail: format_fn_signature(f),
                            doc: imp.docs.get(&f.name).cloned(),
                            insert_text: if f.params.is_empty() {
                                format!("{}()", f.name)
                            } else {
                                format!("{}($1)", f.name)
                            },
                            is_snippet: !f.params.is_empty(),
                            sort_priority: 100 + idx as u32,
                            replace_span: if !partial_ident.is_empty() {
                                Some((partial_start, cursor_byte))
                            } else {
                                None
                            },
                            additional_edits: Vec::new(),
                            badges: vec![format!("module {}", imp.qual)],
                        });
                    }
                }
            } else {
                let resolved_ty = resolve_expr_str_type(base_expr, &locals, &world)
                    .unwrap_or_else(|| "_".to_string());
                let plain_ty = strip_type_wrappers(&resolved_ty).to_string();
                let local_binding = locals.iter().rfind(|l| l.name == *base_expr);
                let is_unclosed_resource = is_resource_type_in(&world, &resolved_ty)
                    && !enclosing_fn.is_some_and(|f| {
                        resource_closed_before_line(f, base_expr, line1 as usize)
                    });
                context_summary = format!("dot completion on `{}: {}`", base_expr, resolved_ty);

                // Tier 1: Linear resource closers
                if is_unclosed_resource {
                    let mut tier1_names = vec!["close"];
                    if let Some((sdef, _)) = world.find_struct(&plain_ty) {
                        let _ = sdef;
                    }
                    // Also elevate any inherent/trait/UFCS commit or rollback on this resource
                    for ti in world
                        .current_prog
                        .trait_impls
                        .iter()
                        .chain(world.imports.iter().flat_map(|m| m.prog.trait_impls.iter()))
                    {
                        if ti.type_name == plain_ty {
                            for m in &ti.methods {
                                if matches!(m.as_str(), "commit" | "rollback" | "close")
                                    && !tier1_names.contains(&m.as_str())
                                {
                                    tier1_names.push(m.as_str());
                                }
                            }
                        }
                    }
                    for (idx, mname) in tier1_names.iter().enumerate() {
                        let closes = world
                            .find_struct(&plain_ty)
                            .and_then(|(s, _)| s.closes.as_deref())
                            .unwrap_or("IoError");
                        items.push(CompleteItem {
                            label: (*mname).to_string(),
                            kind: CompleteKind::LinearAction,
                            detail: format!("fn {}(self): Result[{}, Unit]", mname, closes),
                            doc: Some("Close this linear resource before scope exit (R-OWN-7).".to_string()),
                            insert_text: format!("{}()", mname),
                            is_snippet: false,
                            sort_priority: 10 + idx as u32,
                            replace_span: if !partial_ident.is_empty() {
                                Some((partial_start, cursor_byte))
                            } else {
                                None
                            },
                            additional_edits: Vec::new(),
                            badges: vec!["must-close linear resource".to_string()],
                        });
                    }
                }

                // Tier 2: Visible struct fields (strictly respecting E0706 opaque boundary)
                let opaque_owner = world.is_opaque_to_current(&plain_ty).map(str::to_string);
                if opaque_owner.is_none() {
                    if let Some((sdef, _)) = world.find_struct(&plain_ty) {
                        for (idx, (fname, fty)) in sdef.fields.iter().enumerate() {
                            let fty_str = format_type(fty);
                            let badges = if is_classified_type(&fty_str)
                                || world.classified_fields.contains(fname)
                            {
                                vec!["Classified PII".to_string()]
                            } else {
                                Vec::new()
                            };
                            items.push(CompleteItem {
                                label: fname.clone(),
                                kind: CompleteKind::Field,
                                detail: fty_str,
                                doc: None,
                                insert_text: fname.clone(),
                                is_snippet: false,
                                sort_priority: 100 + idx as u32,
                                replace_span: if !partial_ident.is_empty() {
                                    Some((partial_start, cursor_byte))
                                } else {
                                    None
                                },
                                additional_edits: Vec::new(),
                                badges,
                            });
                        }
                    }
                }

                // Tier 3 & 4: Builtin / trait methods (with mode & effect adaptation)
                add_builtin_and_trait_methods(
                    src,
                    cursor_byte,
                    partial_start,
                    &partial_ident,
                    base_expr,
                    &resolved_ty,
                    &plain_ty,
                    local_binding,
                    enclosing_fn,
                    fn_span.as_ref(),
                    &world,
                    &mut items,
                );

                // Tier 5: UFCS package function discovery (and opaque-safe accessors!)
                let dot_byte = parsed
                    .hole
                    .as_ref()
                    .map(|h| h.span.start_byte as usize)
                    .unwrap_or(cursor_byte);
                add_ufcs_functions(
                    src,
                    cursor_byte,
                    dot_byte,
                    base_expr,
                    &resolved_ty,
                    &plain_ty,
                    opaque_owner.as_deref(),
                    local_binding,
                    &locals,
                    enclosing_fn,
                    fn_span.as_ref(),
                    &world,
                    &mut items,
                );
            }
        }
        None => {
            context_summary = "scope symbol completion".to_string();
            let expected = expected_type_in_context(src, cursor_byte, &locals, enclosing_fn, &world);
            if let Some(ref exp_ty) = expected {
                let plain_exp = strip_type_wrappers(exp_ty);
                if let Some(edef) = world.find_enum(plain_exp) {
                    context_summary = format!("expected enum `{}`", edef.name);
                    for (idx, (vname, payloads)) in edef.variants.iter().enumerate() {
                        let snip = if payloads.is_empty() {
                            format!("{}::{}", edef.name, vname)
                        } else {
                            let ph: Vec<String> =
                                (1..=payloads.len()).map(|i| format!("${}", i)).collect();
                            format!("{}::{}({})", edef.name, vname, ph.join(", "))
                        };
                        items.push(CompleteItem {
                            label: format!("{}::{}", edef.name, vname),
                            kind: CompleteKind::Variant,
                            detail: format!("enum {} variant", edef.name),
                            doc: None,
                            insert_text: snip,
                            is_snippet: !payloads.is_empty(),
                            sort_priority: 10 + idx as u32,
                            replace_span: if !partial_ident.is_empty() {
                                Some((partial_start, cursor_byte))
                            } else {
                                None
                            },
                            additional_edits: Vec::new(),
                            badges: vec![format!("expected {}", edef.name)],
                        });
                    }
                }
            }
            for (idx, l) in locals.iter().enumerate() {
                if items.iter().any(|it| it.label == l.name) {
                    continue;
                }
                items.push(CompleteItem {
                    label: l.name.clone(),
                    kind: CompleteKind::Symbol,
                    detail: l.ty.clone(),
                    doc: None,
                    insert_text: l.name.clone(),
                    is_snippet: false,
                    sort_priority: 500 + idx as u32,
                    replace_span: if !partial_ident.is_empty() {
                        Some((partial_start, cursor_byte))
                    } else {
                        None
                    },
                    additional_edits: Vec::new(),
                    badges: if l.is_classified {
                        vec!["Classified PII".to_string()]
                    } else {
                        Vec::new()
                    },
                });
            }
            for (idx, (f, pkg_name, _, doc)) in world.all_fns().into_iter().enumerate() {
                if !is_plain_fn_name(&f.name) {
                    continue;
                }
                items.push(CompleteItem {
                    label: f.name.clone(),
                    kind: CompleteKind::Symbol,
                    detail: format_fn_signature(f),
                    doc: doc.map(str::to_string),
                    insert_text: if f.params.is_empty() {
                        format!("{}()", f.name)
                    } else {
                        format!("{}($1)", f.name)
                    },
                    is_snippet: !f.params.is_empty(),
                    sort_priority: 600 + idx as u32,
                    replace_span: if !partial_ident.is_empty() {
                        Some((partial_start, cursor_byte))
                    } else {
                        None
                    },
                    additional_edits: Vec::new(),
                    badges: if pkg_name != world.current_pkg {
                        vec![format!("pkg {}", pkg_name)]
                    } else {
                        Vec::new()
                    },
                });
            }
            for (idx, (s, _, _)) in world.all_structs().into_iter().enumerate() {
                items.push(CompleteItem {
                    label: s.name.clone(),
                    kind: CompleteKind::Symbol,
                    detail: if s.resource {
                        format!("resource type {}", s.name)
                    } else {
                        format!("struct {}", s.name)
                    },
                    doc: None,
                    insert_text: s.name.clone(),
                    is_snippet: false,
                    sort_priority: 700 + idx as u32,
                    replace_span: if !partial_ident.is_empty() {
                        Some((partial_start, cursor_byte))
                    } else {
                        None
                    },
                    additional_edits: Vec::new(),
                    badges: Vec::new(),
                });
            }
            for (idx, (e, _, _)) in world.all_enums().into_iter().enumerate() {
                items.push(CompleteItem {
                    label: e.name.clone(),
                    kind: CompleteKind::Symbol,
                    detail: format!("enum {}", e.name),
                    doc: None,
                    insert_text: e.name.clone(),
                    is_snippet: false,
                    sort_priority: 750 + idx as u32,
                    replace_span: if !partial_ident.is_empty() {
                        Some((partial_start, cursor_byte))
                    } else {
                        None
                    },
                    additional_edits: Vec::new(),
                    badges: Vec::new(),
                });
            }
        }
    }

    if !partial_ident.is_empty() {
        let needle = partial_ident.to_ascii_lowercase();
        let after_cc = src[..partial_start].ends_with("::");
        items.retain(|it| {
            if it.kind == CompleteKind::BatchAction {
                return true;
            }
            let short = it.label.rsplit("::").next().unwrap_or(&it.label);
            if after_cc {
                short.to_ascii_lowercase().starts_with(&needle)
            } else {
                short.to_ascii_lowercase().contains(&needle)
                    || it.label.to_ascii_lowercase().contains(&needle)
            }
        });
    }

    items.sort_by(|a, b| {
        a.sort_priority
            .cmp(&b.sort_priority)
            .then_with(|| a.label.cmp(&b.label))
    });

    CompleteResult {
        items,
        context_summary,
    }
}

#[allow(clippy::too_many_arguments)]
fn add_builtin_and_trait_methods(
    src: &str,
    cursor_byte: usize,
    partial_start: usize,
    partial_ident: &str,
    base_expr: &str,
    resolved_ty: &str,
    plain_ty: &str,
    local_binding: Option<&LocalTypeInfo>,
    enclosing_fn: Option<&FnDef>,
    fn_span: Option<&IdeSpan>,
    world: &WorldView,
    items: &mut Vec<CompleteItem>,
) {
    let rep = if !partial_ident.is_empty() {
        Some((partial_start, cursor_byte))
    } else {
        None
    };

    // Built-in receiver methods
    match plain_ty {
        "Handle" => {
            let elem = extract_generic_args(resolved_ty)
                .into_iter()
                .next()
                .unwrap_or_else(|| "T".to_string());
            let mut additional_edits = Vec::new();
            let mut badges = vec!["adds with Suspend".to_string()];
            let mut prio = 200;
            if let Some(ef) = enclosing_fn {
                let caller_known: Option<&[String]> = match &ef.effects {
                    Some(v) => Some(v.as_slice()),
                    None if ef.is_pub => Some(&[]),
                    None => None,
                };
                if let Some(effs) = caller_known {
                    if !effs.iter().any(|e| e == "Suspend") {
                        prio = 310;
                        if let Some(patch) = find_add_effects_edit(src, ef, &["Suspend".to_string()]) {
                            additional_edits.push(patch);
                        }
                    } else {
                        badges.clear();
                    }
                } else {
                    badges.clear();
                }
            }
            items.push(CompleteItem {
                label: "join".to_string(),
                kind: CompleteKind::Method,
                detail: format!("fn join(self): {} with Suspend", elem),
                doc: Some("Wait for the spawned riverflow to finish (R-SCP-1).".to_string()),
                insert_text: "join()".to_string(),
                is_snippet: false,
                sort_priority: prio,
                replace_span: rep,
                additional_edits,
                badges,
            });
        }
        "Sender" => {
            items.push(CompleteItem {
                label: "clone".to_string(),
                kind: CompleteKind::Method,
                detail: format!("fn clone(self): {}", resolved_ty),
                doc: Some("Clone a channel sender handle (R-CHN-3).".to_string()),
                insert_text: "clone()".to_string(),
                is_snippet: false,
                sort_priority: 200,
                replace_span: rep,
                additional_edits: Vec::new(),
                badges: Vec::new(),
            });
        }
        "Cell" => {
            let elem = extract_generic_args(resolved_ty)
                .into_iter()
                .next()
                .unwrap_or_else(|| "T".to_string());
            items.push(CompleteItem {
                label: "get".to_string(),
                kind: CompleteKind::Method,
                detail: format!("fn get(self): {}", elem),
                doc: None,
                insert_text: "get()".to_string(),
                is_snippet: false,
                sort_priority: 200,
                replace_span: rep,
                additional_edits: Vec::new(),
                badges: Vec::new(),
            });
            items.push(CompleteItem {
                label: "set".to_string(),
                kind: CompleteKind::Method,
                detail: format!("fn set(self, val: {})", elem),
                doc: None,
                insert_text: "set($1)".to_string(),
                is_snippet: true,
                sort_priority: 201,
                replace_span: rep,
                additional_edits: Vec::new(),
                badges: Vec::new(),
            });
        }
        _ => {}
    }

    // Trait methods on `dyn Trait` or concrete `impl Trait for Type`
    let mut candidate_methods: Vec<(&FnDef, &str)> = Vec::new();
    if let Some((_, tr_name)) = resolved_ty.split_once("dyn ") {
        if let Some(tr) = world.find_trait(tr_name.trim()) {
            for m in &tr.methods {
                candidate_methods.push((m, m.name.as_str()));
            }
        }
    }
    for ti in world
        .current_prog
        .trait_impls
        .iter()
        .chain(world.imports.iter().flat_map(|m| m.prog.trait_impls.iter()))
    {
        if ti.type_name == plain_ty {
            for mname in &ti.methods {
                let full = format!("{}::{}[{}]", ti.trait_name, mname, plain_ty);
                if let Some(f) = world.find_fn(&full) {
                    candidate_methods.push((f, mname.as_str()));
                }
            }
        }
    }

    for (idx, (m, mname)) in candidate_methods.into_iter().enumerate() {
        let mut prio = 210 + idx as u32;
        let mut badges = Vec::new();
        let mut additional_edits = Vec::new();
        if let Some(first_p) = m.params.first() {
            let (pmode, _) = param_mode_and_ty(first_p, world);
            if pmode == "var" {
                if let Some(lb) = local_binding {
                    if !lb.is_mutable_var && lb.kind == "binding" {
                        prio = 320 + idx as u32;
                        badges.push("requires var".to_string());
                        if let Some(patch) = find_var_let_edit(src, fn_span, base_expr) {
                            additional_edits.push(patch);
                        }
                    }
                }
            }
        }
        if let Some(ef) = enclosing_fn {
            let caller_known: Option<&[String]> = match &ef.effects {
                Some(v) => Some(v.as_slice()),
                None if ef.is_pub => Some(&[]),
                None => None,
            };
            if let (Some(callee_fx), Some(caller_fx)) = (&m.effects, caller_known) {
                let missing: Vec<String> = callee_fx
                    .iter()
                    .filter(|e| !caller_fx.contains(e))
                    .cloned()
                    .collect();
                if !missing.is_empty() {
                    prio = 330 + idx as u32;
                    badges.push(format!("adds with {}", missing.join(", ")));
                    if let Some(patch) = find_add_effects_edit(src, ef, &missing) {
                        additional_edits.push(patch);
                    }
                }
            }
        }
        let arg_cnt = m.params.len().saturating_sub(1);
        let snip = if arg_cnt == 0 {
            format!("{}()", mname)
        } else {
            let ph: Vec<String> = (1..=arg_cnt).map(|i| format!("${}", i)).collect();
            format!("{}({})", mname, ph.join(", "))
        };
        items.push(CompleteItem {
            label: mname.to_string(),
            kind: CompleteKind::Method,
            detail: format_fn_signature(m),
            doc: world.current_docs.get(&m.name).cloned(),
            insert_text: snip,
            is_snippet: arg_cnt > 0,
            sort_priority: prio,
            replace_span: rep,
            additional_edits,
            badges,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn add_ufcs_functions(
    src: &str,
    cursor_byte: usize,
    dot_byte: usize,
    base_expr: &str,
    resolved_ty: &str,
    plain_ty: &str,
    opaque_owner: Option<&str>,
    local_binding: Option<&LocalTypeInfo>,
    locals: &[LocalTypeInfo],
    enclosing_fn: Option<&FnDef>,
    fn_span: Option<&IdeSpan>,
    world: &WorldView,
    items: &mut Vec<CompleteItem>,
) {
    let before_dot = &src[..dot_byte.min(src.len())];
    let trimmed_before_dot = before_dot.trim_end();
    let base_start = trimmed_before_dot
        .rfind(base_expr)
        .unwrap_or(dot_byte);
    let ctx_binding = locals.iter().rfind(|l| is_context_type(&l.ty));
    let mut seen_names = HashSet::new();

    for (idx, (f, pkg_name, _, doc)) in world.all_fns().into_iter().enumerate() {
        if f.params.is_empty() || !seen_names.insert(f.name.clone()) {
            continue;
        }
        // Skip internal `_` helpers from other packages
        if pkg_name != world.current_pkg && f.name.starts_with('_') {
            continue;
        }

        // Check direct 1st param match OR `(ctx: Context, x: typeof(base_expr), ...)`
        let p0_ty = format_type(&f.params[0].ty);
        let (matched_idx, injects_ctx) = if type_matches_param(resolved_ty, &p0_ty) {
            (0usize, false)
        } else if f.params.len() >= 2
            && is_context_type(&p0_ty)
            && ctx_binding.is_some()
            && type_matches_param(resolved_ty, &format_type(&f.params[1].ty))
        {
            (1usize, true)
        } else {
            continue;
        };

        let mut prio = 400 + idx as u32;
        let mut badges = vec!["UFCS rewrite".to_string()];
        let mut additional_edits = Vec::new();
        let is_opaque_accessor = opaque_owner == Some(pkg_name);
        if is_opaque_accessor {
            prio = 150 + idx as u32;
            badges.push("opaque-safe accessor".to_string());
        }

        // Mode adaptation (`let x` -> `var x`)
        let matched_param = &f.params[matched_idx];
        let (pmode, _) = param_mode_and_ty(matched_param, world);
        if pmode == "var" {
            if let Some(lb) = local_binding {
                if !lb.is_mutable_var && lb.kind == "binding" {
                    prio = 340 + idx as u32;
                    badges.push("requires var".to_string());
                    if let Some(patch) = find_var_let_edit(src, fn_span, base_expr) {
                        additional_edits.push(patch);
                    }
                }
            }
        }

        // Effect adaptation (`adds with ...`)
        let callee_fx = f
            .effects
            .as_ref()
            .or_else(|| world.inferred_effects.get(&f.name));
        if let (Some(ef), Some(cfx)) = (enclosing_fn, callee_fx) {
            let caller_known: Option<&[String]> = match &ef.effects {
                Some(v) => Some(v.as_slice()),
                None if ef.is_pub => Some(&[]),
                None => None,
            };
            if let Some(caller_fx) = caller_known {
                let missing: Vec<String> = cfx
                    .iter()
                    .filter(|e| !caller_fx.contains(e))
                    .cloned()
                    .collect();
                if !missing.is_empty() {
                    prio = 350 + idx as u32;
                    badges.push(format!("adds with {}", missing.join(", ")));
                    if let Some(patch) = find_add_effects_edit(src, ef, &missing) {
                        additional_edits.push(patch);
                    }
                }
            }
        }

        let mut call_args = Vec::new();
        if injects_ctx {
            if let Some(cb) = ctx_binding {
                call_args.push(cb.name.clone());
            }
        }
        call_args.push(base_expr.to_string());
        let extra_start = matched_idx + 1;
        for (i, _p) in f.params.iter().skip(extra_start).enumerate() {
            call_args.push(format!("${}", i + 1));
        }
        let insert_text = format!("{}({})", f.name, call_args.join(", "));
        items.push(CompleteItem {
            label: f.name.clone(),
            kind: CompleteKind::UfcsFunction,
            detail: format_fn_signature(f),
            doc: doc.map(str::to_string),
            insert_text,
            is_snippet: f.params.len() > extra_start,
            sort_priority: prio,
            replace_span: Some((base_start, cursor_byte)),
            additional_edits,
            badges,
        });
    }

    // Also add builtin Vec/Bytes/Str UFCS helpers when applicable
    add_builtin_ufcs(
        src,
        cursor_byte,
        base_start,
        base_expr,
        plain_ty,
        local_binding,
        fn_span,
        items,
    );
}

#[allow(clippy::too_many_arguments)]
fn add_builtin_ufcs(
    src: &str,
    cursor_byte: usize,
    base_start: usize,
    base_expr: &str,
    plain_ty: &str,
    local_binding: Option<&LocalTypeInfo>,
    fn_span: Option<&IdeSpan>,
    items: &mut Vec<CompleteItem>,
) {
    let builtins: &[(&str, &str, &str, bool)] = match plain_ty {
        "Vec" => &[
            ("vec_len", "vec_len(v: borrow Vec[T]): Int", "vec_len({base})", false),
            ("vec_push", "vec_push(v: var Vec[T], x: T): Bool", "vec_push({base}, $1)", true),
            ("vec_pop", "vec_pop(v: var Vec[T]): Option[T]", "vec_pop({base})", true),
            ("vec_clear", "vec_clear(v: var Vec[T])", "vec_clear({base})", true),
            ("vec_swap", "vec_swap(v: var Vec[T], i: Int, j: Int): Bool", "vec_swap({base}, $1, $2)", true),
        ],
        "Bytes" => &[
            ("bytes_len", "bytes_len(b: borrow Bytes): Int", "bytes_len({base})", false),
            ("str_from_bytes", "str_from_bytes(b: borrow Bytes): Result[ConvertError, Str]", "str_from_bytes({base})", false),
            ("bytes_clear", "bytes_clear(b: var Bytes)", "bytes_clear({base})", true),
            ("bytes_truncate", "bytes_truncate(b: var Bytes, len: Int)", "bytes_truncate({base}, $1)", true),
        ],
        "Str" | "String" => &[
            ("len", "len(s: Str): Int", "len({base})", false),
            ("bytes_from_str", "bytes_from_str(s: Str): Bytes", "bytes_from_str({base})", false),
            ("parse_int", "parse_int(s: Str): Result[ConvertError, Int]", "parse_int({base})", false),
        ],
        _ => &[],
    };
    for (idx, &(name, sig, tpl, needs_var)) in builtins.iter().enumerate() {
        let mut badges = vec!["UFCS rewrite".to_string()];
        let mut additional_edits = Vec::new();
        let mut prio = 430 + idx as u32;
        if needs_var {
            if let Some(lb) = local_binding {
                if !lb.is_mutable_var && lb.kind == "binding" {
                    prio = 360 + idx as u32;
                    badges.push("requires var".to_string());
                    if let Some(patch) = find_var_let_edit(src, fn_span, base_expr) {
                        additional_edits.push(patch);
                    }
                }
            }
        }
        let insert_text = tpl.replace("{base}", base_expr);
        items.push(CompleteItem {
            label: name.to_string(),
            kind: CompleteKind::UfcsFunction,
            detail: sig.to_string(),
            doc: None,
            is_snippet: insert_text.contains("$1"),
            insert_text,
            sort_priority: prio,
            replace_span: Some((base_start, cursor_byte)),
            additional_edits,
            badges,
        });
    }
}

fn is_in_is_pattern(src: &str, cursor_byte: usize) -> bool {
    let prefix = src[..cursor_byte.min(src.len())].trim_end();
    prefix.ends_with("is") || prefix.ends_with("is not")
}

fn line_indent_at(src: &str, byte_off: usize) -> String {
    let prefix = &src[..byte_off.min(src.len())];
    let line = prefix.rsplit('\n').next().unwrap_or("");
    let indent: String = line.chars().take_while(|c| *c == ' ' || *c == '\t').collect();
    if indent.is_empty() {
        "        ".to_string()
    } else {
        indent
    }
}

pub fn synthesize_missing_match_arms(
    prog: &Program,
    enum_name: &str,
    covered: &[String],
    indent: &str,
) -> Option<String> {
    let plain = strip_type_wrappers(enum_name);
    let covered_set: HashSet<&str> = covered.iter().map(String::as_str).collect();
    let mut lines = Vec::new();
    if let Some(edef) = prog.enums.iter().find(|e| e.name == plain) {
        for (vname, payloads) in &edef.variants {
            if covered_set.contains(vname.as_str()) {
                continue;
            }
            let pat = if payloads.is_empty() {
                format!("{}::{}", edef.name, vname)
            } else {
                let mut used = HashSet::new();
                let binders: Vec<String> = payloads
                    .iter()
                    .enumerate()
                    .map(|(i, t)| snake_case_binder(t, i, &mut used))
                    .collect();
                format!("{}::{}({})", edef.name, vname, binders.join(", "))
            };
            lines.push(format!("{}{} => exit(1),", indent, pat));
        }
    } else if plain == "Option" {
        if !covered_set.contains("Some") {
            lines.push(format!("{}Some(val) => exit(1),", indent));
        }
        if !covered_set.contains("None") {
            lines.push(format!("{}None => exit(1),", indent));
        }
    } else if plain == "Result" {
        if !covered_set.contains("Ok") {
            lines.push(format!("{}Ok(val) => exit(1),", indent));
        }
        if !covered_set.contains("Err") {
            lines.push(format!("{}Err(err) => exit(1),", indent));
        }
    }
    if lines.is_empty() {
        None
    } else {
        Some(lines.join("\n"))
    }
}

fn default_value_for_type(ty: &Type) -> String {
    let s = format_type(ty);
    let plain = strip_type_wrappers(&s);
    match plain {
        "Int" | "Int8" | "Int16" | "Int32" | "Int64" | "UInt8" | "UInt16" | "UInt32"
        | "UInt64" => "0".to_string(),
        "Float" => "0.0".to_string(),
        "Bool" => "false".to_string(),
        "Str" | "String" => "\"\"".to_string(),
        "Bytes" => "bytes_new(0)".to_string(),
        "Option" => "None".to_string(),
        "Vec" => "[]".to_string(),
        _ => "0".to_string(),
    }
}

pub fn synthesize_missing_struct_fields(
    prog: &Program,
    struct_name: &str,
    filled: &[String],
) -> Option<String> {
    let plain = strip_type_wrappers(struct_name);
    let sdef = prog.structs.iter().find(|s| s.name == plain)?;
    let filled_set: HashSet<&str> = filled.iter().map(String::as_str).collect();
    let missing: Vec<String> = sdef
        .fields
        .iter()
        .filter(|(f, _)| !filled_set.contains(f.as_str()))
        .map(|(f, t)| format!("{}: {}", f, default_value_for_type(t)))
        .collect();
    if missing.is_empty() {
        None
    } else {
        Some(missing.join(", "))
    }
}

#[allow(dead_code)]
pub fn suggest_missing_variants_for_match(
    src: &str,
    file_path: Option<&str>,
    line1: usize,
) -> Vec<String> {
    let ls = LineStarts::new(src);
    let nodes = index_ast_spans(src);
    let Some(mnode) = nodes
        .iter()
        .find(|n| n.kind == "match" && n.span.line as usize <= line1 && line1 <= n.span.end_line as usize)
    else {
        return Vec::new();
    };
    let parsed = parse_for_ide(src, mnode.span.start_byte as usize);
    let prog = parsed.prog.unwrap_or_else(empty_program);
    let world = load_world_view(src, file_path, prog);
    let enclosing_fn = nodes
        .iter()
        .filter(|n| n.kind == "fn" && n.span.start_byte <= mnode.span.start_byte && mnode.span.end_byte <= n.span.end_byte)
        .next_back()
        .and_then(|n| world.current_prog.fns.iter().find(|f| f.name == n.name));
    let locals = enclosing_fn
        .map(|f| collect_fn_locals_in(f, &world, Some(line1)))
        .unwrap_or_default();
    let scrut_ty = resolve_expr_str_type(&mnode.name, &locals, &world).unwrap_or_default();
    let plain = strip_type_wrappers(&scrut_ty).to_string();
    let Some(edef) = world.find_enum(&plain) else {
        return Vec::new();
    };
    // Extract covered variants in this match block
    let close_b = mnode.body_close_byte.unwrap_or(mnode.span.end_byte) as usize;
    let body_slice = src
        .get(mnode.span.start_byte as usize..close_b.min(src.len()))
        .and_then(|s| s.split_once('{'))
        .map(|(_, b)| b)
        .unwrap_or("");
    let covered: HashSet<String> = ide_ast_covered_variants(body_slice).into_iter().collect();
    let _ = ls;
    edef.variants
        .iter()
        .filter(|(v, _)| !covered.contains(v))
        .map(|(v, payloads)| {
            if payloads.is_empty() {
                format!("{}::{}", edef.name, v)
            } else {
                let pts: Vec<String> = payloads.iter().map(format_type).collect();
                format!("{}::{}({})", edef.name, v, pts.join(", "))
            }
        })
        .collect()
}

#[allow(dead_code)]
fn ide_ast_covered_variants(arm_src: &str) -> Vec<String> {
    let mut covered = Vec::new();
    let mut depth = 0usize;
    let mut at_arm_start = true;
    let Ok(toks) = crate::lexer::lex(arm_src) else {
        return covered;
    };
    let mut i = 0usize;
    while i < toks.len() {
        match toks[i].tok {
            crate::lexer::Tok::LBrace
            | crate::lexer::Tok::LParen
            | crate::lexer::Tok::LBracket => {
                depth += 1;
                i += 1;
            }
            crate::lexer::Tok::RBrace
            | crate::lexer::Tok::RParen
            | crate::lexer::Tok::RBracket => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            crate::lexer::Tok::FatArrow if depth == 0 => {
                at_arm_start = false;
                i += 1;
            }
            crate::lexer::Tok::Comma if depth == 0 => {
                at_arm_start = true;
                i += 1;
            }
            crate::lexer::Tok::Ident(ref name) if depth == 0 && at_arm_start => {
                if matches!(toks.get(i + 1).map(|t| &t.tok), Some(crate::lexer::Tok::ColonColon)) {
                    if let Some(crate::lexer::Tok::Ident(vname)) = toks.get(i + 2).map(|t| &t.tok) {
                        covered.push(vname.clone());
                        i += 3;
                        continue;
                    }
                } else if name != "_" && name.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                    covered.push(name.clone());
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    covered
}

#[allow(dead_code)]
pub fn suggest_opaque_accessors(
    src: &str,
    file_path: Option<&str>,
    type_name: &str,
) -> Vec<String> {
    let parsed = parse_for_ide(src, 0);
    let prog = parsed.prog.unwrap_or_else(empty_program);
    let world = load_world_view(src, file_path, prog);
    let plain = strip_type_wrappers(type_name);
    let owner = world
        .opaque_owners
        .get(plain)
        .map(String::as_str)
        .or_else(|| world.find_struct(plain).map(|(_, pkg)| pkg));
    let mut out = Vec::new();
    for (f, pkg_name, _, _) in world.all_fns() {
        if let Some(own) = owner {
            if pkg_name != own {
                continue;
            }
        }
        let mentions_in_params = f
            .params
            .iter()
            .any(|p| strip_type_wrappers(&format_type(&p.ty)) == plain);
        let mentions_in_ret = f
            .ret
            .as_ref()
            .is_some_and(|r| strip_type_wrappers(&format_type(r)) == plain);
        if mentions_in_params || mentions_in_ret {
            out.push(format!("{}({})", f.name, f.params.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ")));
        }
    }
    out
}

#[allow(dead_code)]
fn edit_distance(a: &str, b: &str) -> usize {
    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    let mut dp = vec![vec![0usize; bc.len() + 1]; ac.len() + 1];
    for i in 0..=ac.len() {
        dp[i][0] = i;
    }
    for j in 0..=bc.len() {
        dp[0][j] = j;
    }
    for i in 1..=ac.len() {
        for j in 1..=bc.len() {
            let cost = usize::from(ac[i - 1] != bc[j - 1]);
            dp[i][j] = (dp[i - 1][j] + 1)
                .min(dp[i][j - 1] + 1)
                .min(dp[i - 1][j - 1] + cost);
        }
    }
    dp[ac.len()][bc.len()]
}

#[allow(dead_code)]
pub fn suggest_similar_members(
    src: &str,
    file_path: Option<&str>,
    line1: usize,
    bad_name: &str,
    max: usize,
) -> Vec<String> {
    let parsed = parse_for_ide(src, 0);
    let prog = parsed.prog.unwrap_or_else(empty_program);
    let world = load_world_view(src, file_path, prog);
    let mut cands: BTreeSet<String> = BTreeSet::new();
    for (s, pkg_name, _) in world.all_structs() {
        if world.opaque_owners.get(&s.name).is_some_and(|o| o != pkg_name && o != &world.current_pkg) {
            continue;
        }
        for (fname, _) in &s.fields {
            cands.insert(fname.clone());
        }
    }
    for (e, _, _) in world.all_enums() {
        for (vname, _) in &e.variants {
            cands.insert(format!("{}::{}", e.name, vname));
            cands.insert(vname.clone());
        }
    }
    for (f, _, _, _) in world.all_fns() {
        if is_plain_fn_name(&f.name) {
            cands.insert(f.name.clone());
        }
    }
    let nodes = index_ast_spans(src);
    if let Some(fn_node) = nodes
        .iter()
        .find(|n| n.kind == "fn" && n.span.line as usize <= line1 && line1 <= n.span.end_line as usize)
    {
        if let Some(f) = world.current_prog.fns.iter().find(|f| f.name == fn_node.name) {
            for l in collect_fn_locals_in(f, &world, Some(line1)) {
                cands.insert(l.name);
            }
        }
    }
    let bad_lower = bad_name.to_ascii_lowercase();
    let mut scored: Vec<(usize, String)> = cands
        .into_iter()
        .filter(|c| c != bad_name)
        .map(|c| {
            let short = c.rsplit("::").next().unwrap_or(&c).to_ascii_lowercase();
            (edit_distance(&bad_lower, &short), c)
        })
        .collect();
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    scored
        .into_iter()
        .filter(|(d, _)| *d <= bad_name.len().max(4))
        .take(max)
        .map(|(_, c)| c)
        .collect()
}

pub(crate) fn jstr(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

pub fn complete_result_to_json(res: &CompleteResult) -> String {
    let items_json: Vec<String> = res
        .items
        .iter()
        .map(|it| {
            let doc = it.doc.as_deref().map_or("null".to_string(), jstr);
            let rep = match it.replace_span {
                Some((s, e)) => format!("[{}, {}]", s, e),
                None => "null".to_string(),
            };
            let edits: Vec<String> = it
                .additional_edits
                .iter()
                .map(|p| {
                    format!(
                        "{{\"start_byte\": {}, \"end_byte\": {}, \"new_text\": {}}}",
                        p.start_byte,
                        p.end_byte,
                        jstr(&p.new_text)
                    )
                })
                .collect();
            let badges: Vec<String> = it.badges.iter().map(|b| jstr(b)).collect();
            format!(
                "{{\"label\": {}, \"kind\": {}, \"detail\": {}, \"doc\": {}, \"insert_text\": {}, \"is_snippet\": {}, \"sort_priority\": {}, \"replace_span\": {}, \"additional_edits\": [{}], \"badges\": [{}]}}",
                jstr(&it.label),
                jstr(it.kind.as_str()),
                jstr(&it.detail),
                doc,
                jstr(&it.insert_text),
                it.is_snippet,
                it.sort_priority,
                rep,
                edits.join(", "),
                badges.join(", ")
            )
        })
        .collect();
    format!(
        "{{\"context_summary\": {}, \"items\": [{}]}}",
        jstr(&res.context_summary),
        items_json.join(", ")
    )
}

fn parse_file_line_col(arg: &str) -> Option<(String, u32, u16)> {
    let (head, col_s) = arg.rsplit_once(':')?;
    let col: u16 = col_s.parse().ok()?;
    let (file, line_s) = head.rsplit_once(':')?;
    let line: u32 = line_s.parse().ok()?;
    Some((file.to_string(), line, col))
}

/// CLI: `complete <file.cm>:<line>:<col> [--json] [--stdin]` (also accepts `<file.cm> --line <L> --col <C>` and `--batch`).
pub fn complete_cli(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "--batch") {
        return run_batch_mode();
    }
    let mut json = false;
    let mut use_stdin = false;
    let mut file: Option<String> = None;
    let mut line: Option<u32> = None;
    let mut col: Option<u16> = None;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => json = true,
            "--stdin" => use_stdin = true,
            "--line" => {
                i += 1;
                line = args.get(i).and_then(|s| s.parse().ok());
            }
            "--col" => {
                i += 1;
                col = args.get(i).and_then(|s| s.parse().ok());
            }
            other => {
                if let Some((f, l, c)) = parse_file_line_col(other) {
                    file = Some(f);
                    line = Some(l);
                    col = Some(c);
                } else if other == "-" || !other.starts_with('-') {
                    file = Some(other.to_string());
                }
            }
        }
        i += 1;
    }

    let (Some(line1), Some(col1)) = (line, col) else {
        eprintln!("usage: caiman-proto complete <file.cm>:<line>:<col> [--json] [--stdin]");
        return ExitCode::from(2);
    };

    let src = if use_stdin {
        let mut buf = String::new();
        if let Err(e) = std::io::stdin().read_to_string(&mut buf) {
            eprintln!("error: cannot read stdin: {}", e);
            return ExitCode::from(2);
        }
        buf
    } else if let Some(ref f) = file {
        match std::fs::read_to_string(f) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("error: cannot read {}: {}", f, e);
                return ExitCode::from(2);
            }
        }
    } else {
        eprintln!("usage: caiman-proto complete <file.cm>:<line>:<col> [--json] [--stdin]");
        return ExitCode::from(2);
    };

    let file_opt = file.as_deref().filter(|f| *f != "-");
    let res = complete_at(&src, file_opt, line1, col1);
    if json {
        println!("{}", complete_result_to_json(&res));
    } else {
        println!("{}", res.context_summary);
        for it in &res.items {
            println!("{:?}\t{}\t{}", it.kind, it.label, it.detail);
        }
    }
    ExitCode::SUCCESS
}

/// High-throughput batch mode for recovery fuzzing & golden corpus verification:
/// reads `REQ <line1> <col1> <byte_len>\n<exact byte_len bytes>` from stdin.
fn run_batch_mode() -> ExitCode {
    let stdin = std::io::stdin();
    let mut reader = std::io::BufReader::new(stdin.lock());
    loop {
        let mut header = String::new();
        match reader.read_line(&mut header) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) => {
                eprintln!("error: batch read: {}", e);
                return ExitCode::from(2);
            }
        }
        let parts: Vec<&str> = header.split_whitespace().collect();
        if parts.is_empty() {
            continue;
        }
        if parts[0] != "REQ" || parts.len() != 4 {
            eprintln!("error: bad batch header: {}", header.trim());
            return ExitCode::from(2);
        }
        let line1: u32 = parts[1].parse().unwrap_or(1);
        let col1: u16 = parts[2].parse().unwrap_or(1);
        let byte_len: usize = parts[3].parse().unwrap_or(0);
        let mut buf = vec![0u8; byte_len];
        if let Err(e) = reader.read_exact(&mut buf) {
            eprintln!("error: batch payload: {}", e);
            return ExitCode::from(2);
        }
        let src = String::from_utf8_lossy(&buf).into_owned();
        let ls = LineStarts::new(&src);
        let byte = ls.line_col_to_byte(&src, line1, col1);
        let _ = ls.byte_to_lsp(&src, byte);
        let _ = ide_ast::index_ast_spans(&src);
        let _ = ide_ast::ident_at_byte(&src, byte as usize);
        let parsed = parse_for_ide(&src, byte as usize);
        let res = complete_at(&src, None, line1, col1);
        let hole_kind = match parsed.hole.as_ref().map(|h| &h.kind) {
            Some(IdeHoleKind::Dot { .. }) => "dot",
            Some(IdeHoleKind::Path { .. }) => "path",
            Some(IdeHoleKind::Variant { .. }) => "variant",
            Some(IdeHoleKind::Field { .. }) => "field",
            None => "none",
        };
        println!("OK {} {} {}", hole_kind, res.items.len(), parsed.prog.is_some());
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_missing_enum_variant_ranks_first_in_declaration_order() {
        let src = "enum PaymentState {\n    Created,\n    Authorized(AuthCode, Money128),\n    Captured(ReceiptId),\n    Refunded(ReasonCode),\n}\nstruct AuthCode { code: Int }\nstruct Money128 { cents: Int }\nstruct ReceiptId { id: Int }\nstruct ReasonCode { why: Int }\nfn step(state: PaymentState): Int {\n    match state {\n        PaymentState::Created => 0,\n        \n    }\n}\n";
        let res = complete_at(src, None, 14, 9);
        assert_eq!(res.items[0].label, "PaymentState::Authorized");
        assert_eq!(res.items[0].insert_text, "PaymentState::Authorized(auth_code, money128) => $0,");
        assert_eq!(res.items[1].label, "PaymentState::Captured");
        assert_eq!(res.items[2].label, "PaymentState::Refunded");
        assert_eq!(res.items[3].kind, CompleteKind::BatchAction);
        assert_eq!(res.items.last().unwrap().label, "PaymentState::Created");
        assert!(res.items.last().unwrap().badges.contains(&"already matched".to_string()));
    }

    #[test]
    fn linear_resource_closer_ranks_first_on_dot() {
        let src = "enum DbErr { Closed }\nimpl Error for DbErr { code: \"E_DB\", retryable: false, personal: false }\nresource type Tx closes DbErr {\n    id: Int,\n    on_unwind(self) { discard self.close(); }\n}\nfn work(t: Tx): Result[DbErr, Unit] {\n    t.\n    Ok(())\n}\n";
        let res = complete_at(src, None, 8, 7);
        assert_eq!(res.items[0].kind, CompleteKind::LinearAction);
        assert_eq!(res.items[0].label, "close");
        assert!(res.items[0].badges.contains(&"must-close linear resource".to_string()));
    }

    #[test]
    fn ufcs_and_mode_effect_adaptation() {
        let src = "struct Conn { fd: Int }\nfn pg_exec(c: borrow Conn, sql: Str): Int with Net {\n    c.fd\n}\npub fn handler(c: Conn): Int {\n    c.\n}\n";
        let res = complete_at(src, None, 6, 7);
        let pg = res.items.iter().find(|it| it.label == "pg_exec").expect("pg_exec found");
        assert_eq!(pg.kind, CompleteKind::UfcsFunction);
        assert_eq!(pg.insert_text, "pg_exec(c, $1)");
        assert!(pg.badges.iter().any(|b| b.contains("UFCS rewrite")));
        assert!(pg.badges.iter().any(|b| b.contains("adds with Net")));
        assert!(!pg.additional_edits.is_empty());
    }

    #[test]
    fn struct_literal_ranks_only_unfilled_fields() {
        let src = "struct Order { id: Int, total: Int, tag: Str }\nfn mk(): Order {\n    Order { id: 1,  }\n}\n";
        let res = complete_at(src, None, 3, 19);
        let labels: Vec<&str> = res
            .items
            .iter()
            .filter(|i| i.kind == CompleteKind::Field)
            .map(|i| i.label.as_str())
            .collect();
        assert_eq!(labels, vec!["total", "tag"]);
    }

    #[test]
    fn infer_type_at_resolves_locals_and_effects() {
        let src = "fn helper(): Int with Clock = 1;\nfn main(): Int {\n    let x = helper();\n    var y = x + 1;\n    y\n}\n";
        let res = infer_type_at(src, None, 4, Some(9));
        assert!(res.found);
        assert_eq!(res.fn_name.as_deref(), Some("main"));
        assert!(res.inferred_effects.contains(&"Clock".to_string()));
        assert!(res.items.iter().any(|l| l.name == "y" && l.is_mutable_var));
    }
}
