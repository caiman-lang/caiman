//! The import resolver (lane 158, piece B2; DECISIONS 116.157 V1; docs/design/VISIBILITY_IMPORT_DESIGN.md sections 4.1,
//! 4.2 and 5).
//!
//! Each file of a world is parsed on its own (`loader::join_order` order, its own virtual lines). Then every use of a
//! top-level name is bound to the module and item it names: a file sees its own items and the items of the modules it
//! imports directly (imports are not transitive, design 4.1). A bare name that two visible modules define is E1402
//! with the fix `m.name`; `m.name` is the qualified form, `m` the last segment of an import path or the file's stem.
//! An item gets an internal name (`acct$open`) only when two modules of the program define its name, or a builtin's name
//! is needed by a file that sees no definer (`builtin`), so the joined program the checker and the back ends take has
//! unique names; messages print `acct.open` (`loader::show_lines`). The entry file keeps its plain names, unless the
//! builtin rule renames them.

use crate::parser::{self, BinOp, Block, EachSet, ExRow, ExamplesDef, Expr, ExprKind, FnDef, Pat, Program, RegistryDef, Stmt, Type, Want};
use crate::pkg::World;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// A use of a top-level item of a module, bound by the resolver. Package checks read these.
#[derive(Debug, Clone, PartialEq)]
pub struct Ref {
    /// The World file of the use.
    pub file: usize,
    /// The World file that defines the item.
    pub def_file: usize,
    /// The plain name of the item, as defined.
    pub item: String,
    /// The virtual line of the use (the line `line - base` of its file).
    pub line: usize,
    /// The name of the function whose body holds the use; None in signatures, item types and non-fn items. It is the
    /// name the function has in the joined program (`Trait::m[Type]` for a method).
    pub in_fn: Option<String>,
}

/// The result of resolving a world. `progs` are the per-file programs with their renames applied.
#[derive(Debug, Default)]
pub struct Resolution {
    /// Per World file: its program after the renames, or None when the file does not parse.
    pub progs: Vec<Option<Program>>,
    /// (file, error) of the files that do not parse, in join order.
    pub parse_errors: Vec<(usize, String)>,
    /// The E1402 diagnostics of the resolver, with virtual lines.
    pub errors: Vec<String>,
    /// Every use of a top-level item, bound to its module (design 5, the binding rule).
    pub refs: Vec<Ref>,
    /// The uses that fail visibility in a migrated program (`|V| == 0`, the E1402 "does not import" case) whose name has
    /// exactly one definer in the program: `def_file` is that module. The import rewriter (`rewrite_imports`) reads them
    /// as the uses the file needs an import for.
    pub missing: Vec<Ref>,
    /// Per World file: the plain names of its top-level items (fns that are plain identifiers, structs, enums, statics,
    /// traits and registries).
    pub defs: Vec<BTreeSet<String>>,
    /// Internal name to display name (`acct$open` to `acct.open`), for `loader::show_lines` (design 5, internal names).
    pub display: Vec<(String, String)>,
    /// Internal name to (module, plain name) of the renamed items. The program is renamed, so `lookup` and `plain` read
    /// this map to get back the module and the name the source writes.
    pub renamed: BTreeMap<String, (usize, String)>,
}

impl Resolution {
    /// The plain name of a name of the joined program: an internal name gives the name the source writes.
    pub fn plain<'a>(&'a self, name: &'a str) -> &'a str {
        self.renamed.get(name).map_or(name, |(_, p)| p.as_str())
    }

    /// The module that defines `name` as seen from `file`: the unique module the file sees (its own and the modules it
    /// imports directly) that defines it.
    pub fn lookup(&self, world: &World, file: usize, name: &str) -> Option<usize> {
        if let Some((m, _)) = self.renamed.get(name) {
            return Some(*m);
        }
        let ms: Vec<usize> = (0..self.defs.len()).filter(|&m| self.defs[m].contains(name)).collect();
        let vis = visible(world, file);
        let v: Vec<usize> = ms.into_iter().filter(|m| vis.contains(m)).collect();
        if let [m] = v.as_slice() {
            Some(*m)
        } else {
            None
        }
    }
}

/// The modules a file sees: itself and the modules it imports directly (design 4.1).
fn visible(world: &World, f: usize) -> BTreeSet<usize> {
    std::iter::once(f).chain(world.files[f].imports.iter().map(|i| i.file)).collect()
}

/// The file stem of a path: `acct` for `dir/acct.cm`. The qualifier of a file (design 4.1).
fn stem(path: &str) -> String {
    Path::new(path).file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string()
}

/// The plain top-level names of a parsed file: fns whose name is a plain identifier (the derived names `Trait::m[T]`,
/// `convert[A,B]`, `on_unwind[T]` and `R$call` are not items), then structs, enums, statics, traits and registries.
fn plain_items(p: &Program) -> BTreeSet<String> {
    let plain = |n: &str| !n.contains(|c: char| matches!(c, '[' | ':' | '#' | '$'));
    let mut out: BTreeSet<String> = p.fns.iter().filter(|f| plain(&f.name)).map(|f| f.name.clone()).collect();
    out.extend(p.structs.iter().map(|s| s.name.clone()));
    out.extend(p.enums.iter().map(|e| e.name.clone()));
    out.extend(p.statics.iter().map(|s| s.name.clone()));
    out.extend(p.traits.iter().map(|t| t.name.clone()));
    out.extend(p.registries.iter().map(|r| r.name.clone()));
    out
}

/// The import path of module `m` as seen from `f` (design 5): the dotted path from the nearest ancestor directory of
/// `f` under which the loader finds `m`. Else the shown path of `m`; an in-memory world has none, so its path without
/// `.cm`.
pub(crate) fn import_path(world: &World, f: usize, m: usize) -> String {
    let from = Path::new(&world.files[f].path);
    let target = Path::new(&world.files[m].path);
    for d in from.ancestors().skip(1) {
        let Ok(rest) = target.strip_prefix(d) else { continue };
        let rest = rest.to_string_lossy().replace('\\', "/");
        let Some(name) = rest.strip_suffix(".cm") else { continue };
        let segs: Vec<&str> = name.split('/').collect();
        if segs.iter().all(|s| crate::loader::is_ident(s)) && crate::loader::find_file(from, &format!("{}.cm", name)).as_deref() == Some(target) {
            return segs.join(".");
        }
    }
    let shown = &world.files[m].shown;
    if shown.is_empty() {
        world.files[m].path.trim_end_matches(".cm").to_string()
    } else {
        shown.clone()
    }
}

/// `a`, `b` and `c` (or `or` as the conjunction): the list a message names its alternatives with.
fn list(items: &[String], conj: &str) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [init @ .., last] => format!("{} {} {}", init.join(", "), conj, last),
    }
}

/// The variants of the prelude enums `Option` and `Result`: a bare name is never a type arm of one of them (R2).
const PRELUDE_VARIANTS: &[&str] = &["Some", "None", "Ok", "Err"];

/// Whether `name` is a builtin or a text conversion (`checker::is_builtin_name`, `is_conversion`). A program may define
/// its own function of such a name, and then the definition is the one called (DECISIONS 70.13). A use of the builtin
/// with no visible definer is the builtin, never E1402 (design 5, R4).
fn builtin(name: &str) -> bool {
    crate::checker::is_builtin_name(name) || crate::checker::is_conversion(name)
}

/// Whether `text` holds `word` as a whole identifier: the text of a file, comments and strings included (R4).
fn mentions(text: &str, word: &str) -> bool {
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(word).any(|(i, _)| !text[..i].chars().next_back().is_some_and(ident) && !text[i + word.len()..].chars().next().is_some_and(ident))
}

/// The names a pattern binds in the scope it opens (design 5, the lane 132 rule): its payload binders, or a bare name
/// (`Hidden => ..`) with no payload. A type arm (`Circle(c)`) binds its payload only.
fn pat_binders(p: &Pat) -> Vec<String> {
    match p {
        Pat::Wild | Pat::Lit(..) => vec![],
        Pat::Bind(n) => vec![n.clone()],
        Pat::Variant { ty, name, binds } if ty.is_empty() && binds.is_empty() => vec![name.clone()],
        Pat::Variant { binds, .. } => binds.clone(),
        // Not yet flat (the resolver runs before `patlower.rs`): the names of the slots, or of the first alternative.
        Pat::Nest { subs, .. } => subs.iter().flat_map(|s| match s {
            Pat::Variant { binds, .. } => binds.clone(),
            other => pat_binders(other),
        }).collect(),
        Pat::Or(alts) => alts.first().map_or_else(Vec::new, pat_binders),
    }
}

/// The names `x is P(a)` binds where the condition `e` holds (LANGUAGE_GUIDE 4b): the `is` of `e`, or of a conjunct of
/// it (`x is P(a) && y`), since the binders are in scope to the right of `&&` and in the then-block.
fn pos_binders(e: &Expr) -> Vec<String> {
    match &e.kind {
        ExprKind::Is { pat, negated: false, .. } => pat_binders(pat),
        ExprKind::Binary { op: BinOp::And, lhs, rhs, .. } => pos_binders(lhs).into_iter().chain(pos_binders(rhs)).collect(),
        _ => vec![],
    }
}

/// The names `x is not P(a)` binds where the condition `e` is false: the else-block (LANGUAGE_GUIDE 4b).
fn neg_binders(e: &Expr) -> Vec<String> {
    match &e.kind {
        ExprKind::Is { pat, negated: true, .. } => pat_binders(pat),
        _ => vec![],
    }
}

/// The names a statement adds to its block after itself: those of `if x is not P(a) { .. }` with no `else` (lane 919, B-2191:
/// with an `else` the names are bound in the `else` block only, as in checker.rs and types.rs). The guide has them after
/// the `if` only when its block ends in `return`, `break` or `continue`. This over-approximates to every such `if`, so a
/// name used after a block that falls through is taken as the local here; types.rs refuses that `if` with E1414.
fn after_binders(s: &Stmt) -> Vec<String> {
    match s {
        Stmt::Expr(Expr { kind: ExprKind::If { cond, els: None, .. }, .. }) => neg_binders(cond),
        _ => vec![],
    }
}

/// The shared facts of the walk: the modules, what each file sees and its qualifiers, and the internal names.
struct Cx<'a> {
    world: &'a World,
    /// Per file: the plain names of its items.
    defs: &'a [BTreeSet<String>],
    /// Plain name to the modules that define it, in World order (the set D of the binding rule).
    modules_of: BTreeMap<String, Vec<usize>>,
    /// Per file: the modules it sees (`visible`).
    visible: Vec<BTreeSet<usize>>,
    /// Per file: qualifier to module (the import qualifiers, then the file's own stem unless an import uses it).
    quals: Vec<BTreeMap<String, usize>>,
    /// (module, plain name) to the internal name, for the items of the modules that define a clashing name (design 5).
    internal: BTreeMap<(usize, String), String>,
    /// Internal name to display name (design 5).
    display: Vec<(String, String)>,
    /// Per file: the plain names of its structs. A type arm names one (design 5, patterns).
    structs_of: Vec<BTreeSet<String>>,
    /// Per file: the plain names of the variants of its enums.
    variants_of: Vec<BTreeSet<String>>,
    /// Per file: the plain names of its traits.
    traits_of: Vec<BTreeSet<String>>,
    /// Per file: the plain names of its structs, enums and traits.
    types_of: Vec<BTreeSet<String>>,
    constants: Vec<BTreeMap<String, parser::Lit>>,
}

impl Cx<'_> {
    /// The plain names of the items of module `m`.
    fn defs_of(&self, m: usize) -> &BTreeSet<String> {
        &self.defs[m]
    }

    /// The qualifier that writes module `m` in file `f`: its stem when the file maps it, else another qualifier of it.
    fn qual_as_seen(&self, f: usize, m: usize) -> String {
        let st = stem(&self.world.files[m].path);
        if self.quals[f].get(&st) == Some(&m) {
            return st;
        }
        self.quals[f].iter().find(|(_, &v)| v == m).map(|(k, _)| k.clone()).unwrap_or(st)
    }
}

/// Builds the shared facts. Returns them with the E1402 diagnostics of the import lines (two imports that end in one
/// qualifier, design 5).
fn context<'a>(world: &'a World, defs: &'a [BTreeSet<String>], progs: &[Option<Program>]) -> (Cx<'a>, Vec<String>) {
    let n = world.files.len();
    let mut modules_of: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (m, d) in defs.iter().enumerate() {
        for name in d {
            modules_of.entry(name.clone()).or_default().push(m);
        }
    }
    let mut errors = Vec::new();
    let mut quals = Vec::with_capacity(n);
    for (f, file) in world.files.iter().enumerate() {
        let mut q: BTreeMap<String, (usize, String)> = BTreeMap::new();
        for imp in &file.imports {
            match q.get(&imp.qual) {
                None => {
                    q.insert(imp.qual.clone(), (imp.file, imp.path.clone()));
                }
                Some((m, first)) if *m != imp.file => errors.push(format!(
                    "error[E1402]: two imports of this file end in `{}`: `{}` and `{}` (R-TYP-2) at line {}\nhelp: `import` has no `as`; rename one of the module files",
                    imp.qual,
                    first,
                    imp.path,
                    file.base + imp.line
                )),
                Some(_) => {}
            }
        }
        let mut map: BTreeMap<String, usize> = q.into_iter().map(|(k, (m, _))| (k, m)).collect();
        map.entry(stem(&file.path)).or_insert(f);
        quals.push(map);
    }
    // Section 4: an item of a name two modules define gets an internal name, except the entry's (file 0). A builtin's
    // name that a file which sees no definer mentions is needed as the builtin (R4): then every definer gets one, the
    // entry's too, so that the builtin keeps its plain name in that file.
    let visible: Vec<BTreeSet<usize>> = (0..n).map(|f| visible(world, f)).collect();
    let mut internal = BTreeMap::new();
    let mut display = Vec::new();
    let mut mod_prefixes: Vec<Option<String>> = vec![None; n];
    for (name, ms) in &modules_of {
        let needed = builtin(name) && (0..n).any(|f| !ms.iter().any(|m| visible[f].contains(m)) && mentions(&world.files[f].text, name));
        if ms.len() < 2 && !needed {
            continue;
        }
        let renamed: Vec<usize> = ms.iter().copied().filter(|&g| needed || g != 0).collect();
        for &g in &renamed {
            let st = stem(&world.files[g].path);
            let shares = (0..n).any(|h| h != g && stem(&world.files[h].path) == st);
            let iname = if shares { format!("{}{}${}", st, g, name) } else { format!("{}${}", st, name) };
            let prefix = if shares {
                mod_prefixes[g].get_or_insert_with(|| disambiguated_mod_prefix(world, g, &st)).clone()
            } else {
                st
            };
            display.push((iname.clone(), format!("{}.{}", prefix, name)));
            internal.insert((g, name.clone()), iname);
        }
    }
    let mut structs_of = vec![BTreeSet::new(); n];
    let mut variants_of = vec![BTreeSet::new(); n];
    let mut traits_of = vec![BTreeSet::new(); n];
    let mut types_of = vec![BTreeSet::new(); n];
    let mut constants = vec![BTreeMap::new(); n];
    for (m, p) in progs.iter().enumerate() {
        let Some(p) = p else { continue };
        constants[m].extend(p.statics.iter()
            .filter(|s| !s.mutable && !matches!(s.value, parser::Lit::Float(_)))
            .map(|s| (s.name.clone(), s.value.clone())));
        structs_of[m].extend(p.structs.iter().map(|s| s.name.clone()));
        variants_of[m].extend(p.enums.iter().flat_map(|e| e.variants.iter().map(|(v, _)| v.clone())));
        traits_of[m].extend(p.traits.iter().map(|t| t.name.clone()));
        types_of[m].extend(p.structs.iter().map(|s| s.name.clone()));
        types_of[m].extend(p.enums.iter().map(|e| e.name.clone()));
        types_of[m].extend(p.traits.iter().map(|t| t.name.clone()));
    }
    (Cx { world, defs, modules_of, visible, quals, internal, display, structs_of, variants_of, traits_of, types_of, constants }, errors)
}

/// The walk over one file's program (design 5). It binds the uses, collects the refs and the E1402s, and
/// rewrites each use that has an internal name, and each qualified form, in place. The locals are scoped as the blocks
/// of the language are (`scopes`): a use before or outside the scope of a binding is a use of the item.
struct Walk<'c, 'a> {
    cx: &'c Cx<'a>,
    file: usize,
    /// The local scopes of the current function, test or row, innermost last (design 5, the block rule).
    scopes: Vec<BTreeSet<String>>,
    /// The type parameters of the current function.
    tparams: BTreeSet<String>,
    /// The name of the function whose body is walked.
    in_fn: Option<String>,
    /// The virtual line of the current node.
    line: usize,
    refs: Vec<Ref>,
    /// The uses that fail visibility with one definer in the program (`Resolution::missing`).
    missing: Vec<Ref>,
    errors: Vec<String>,
    /// Derived fn names (`Trait::m[Type]`, `convert[A,B]`, `on_unwind[T]`) before and after the renames.
    derived: BTreeMap<String, String>,
}

impl<'c, 'a> Walk<'c, 'a> {
    fn new(cx: &'c Cx<'a>, file: usize) -> Self {
        Walk { cx, file, scopes: vec![], tparams: BTreeSet::new(), in_fn: None, line: 0, refs: vec![], missing: vec![], errors: vec![], derived: BTreeMap::new() }
    }

    /// Opens a scope that holds `names`.
    fn push(&mut self, names: impl IntoIterator<Item = String>) {
        self.scopes.push(names.into_iter().collect());
    }

    /// Closes the innermost scope.
    fn pop(&mut self) {
        self.scopes.pop();
    }

    /// Binds a local in the innermost scope: a `let`, a `var` or a pattern binder, once its value is walked.
    fn bind(&mut self, n: &str) {
        if let Some(s) = self.scopes.last_mut() {
            s.insert(n.to_string());
        }
    }

    /// Whether `n` is a local here: an open scope holds it.
    fn is_local(&self, n: &str) -> bool {
        self.scopes.iter().any(|s| s.contains(n))
    }

    /// Records a use of `def_file`'s item `item` at the current line.
    fn record(&mut self, def_file: usize, item: &str) {
        self.refs.push(Ref { file: self.file, def_file, item: item.to_string(), line: self.line, in_fn: self.in_fn.clone() });
    }

    /// A use of a top-level name (design 5): records the Ref, rewrites the name to its internal name when it has one,
    /// and reports E1402 when no module the file sees defines it, or two do.
    fn use_name(&mut self, name: &mut String) {
        let cx = self.cx;
        let Some(ms) = cx.modules_of.get(name.as_str()) else { return };
        let vis: Vec<usize> = ms.iter().copied().filter(|m| cx.visible[self.file].contains(m)).collect();
        match vis.as_slice() {
            [m] => {
                let m = *m;
                self.record(m, name);
                if let Some(i) = cx.internal.get(&(m, name.clone())) {
                    *name = i.clone();
                }
            }
            [] => {
                // No visible module defines a builtin's name: the use is the builtin (R4), never E1402 and never an import.
                if builtin(name.as_str()) {
                    return;
                }
                if let [m] = ms.as_slice() {
                    self.missing.push(Ref { file: self.file, def_file: *m, item: name.clone(), line: self.line, in_fn: self.in_fn.clone() });
                }
                let x = import_path(cx.world, self.file, ms[0]);
                self.errors.push(format!(
                    "error[E1402]: `{}` is defined in module `{}`, which this file does not import (R-TYP-2) at line {}\nhelp: add `import {};` before the first item; imports are not transitive",
                    name, x, self.line, x
                ));
            }
            _ => {
                let mods: Vec<String> = vis.iter().map(|&m| format!("`{}`", import_path(cx.world, self.file, m))).collect();
                let fixes: Vec<String> = vis.iter().map(|&m| format!("`{}.{}`", cx.qual_as_seen(self.file, m), name)).collect();
                let help = format!("write {}", list(&fixes, "or"));
                self.errors.push(format!("error[E1402]: `{}` is defined by modules {} (R-TYP-2) at line {}\nhelp: {}", name, list(&mods, "and"), self.line, help));
            }
        }
    }

    /// Keep type and value lookup distinct. The recorded reference always names
    /// the defining module, even when several imports export the same spelling.
    fn use_type_name(&mut self, name: &mut String) {
        if name.contains('[') && name.ends_with(']') {
            let mut t = crate::mono::data::head(name);
            self.ty(&mut t);
            *name = crate::mono::type_text(&t);
            return;
        }
        let Some((q, item)) = name.split_once('.') else {
            self.use_name(name);
            return;
        };
        let Some(&m) = self.cx.quals[self.file].get(q) else {
            self.errors.push(format!("error[E1402]: unknown module qualifier `{q}` at line {}", self.line));
            return;
        };
        if !self.cx.types_of[m].contains(item) {
            self.errors.push(format!("error[E1402]: module `{q}` defines no type `{item}` at line {}", self.line));
            return;
        }
        self.record(m, item);
        *name = self.cx.internal.get(&(m, item.to_owned())).cloned().unwrap_or_else(|| item.to_owned());
    }

    /// Resolve an immutable static before opening the pattern's binder scope.
    /// An unrelated bare name remains a variant or a new local.
    fn const_pat(&mut self, name: &str) -> Option<Pat> {
        let cx = self.cx;
        let (m, item) = if let Some((q, n)) = name.split_once('.') {
            let Some(&m) = cx.quals[self.file].get(q) else {
                self.errors.push(format!("error[E1402]: unknown module qualifier `{q}` at line {}", self.line));
                return None;
            };
            if !cx.constants[m].contains_key(n) {
                self.errors.push(format!("error[E1402]: module `{q}` defines no matchable constant `{n}` at line {}", self.line));
                return None;
            }
            (m, n)
        } else {
            if self.is_local(name) {
                return None;
            }
            let mut visible = cx.modules_of.get(name)?.iter().copied().filter(|m| cx.visible[self.file].contains(m));
            let m = visible.next()?;
            if let Some(other) = visible.next() {
                if [m, other].into_iter().chain(visible).any(|k| cx.constants[k].contains_key(name)) {
                    self.use_name(&mut name.to_owned());
                }
                return None;
            }
            (m, name)
        };
        let lit = cx.constants[m].get(item)?.clone();
        self.record(m, item);
        Some(Pat::Lit(lit, parser::int_site()))
    }

    /// A type (design 5): its name is a use unless it is a type parameter or `Self`; then its arguments.
    fn ty(&mut self, t: &mut Type) {
        if !self.tparams.contains(&t.name) && t.name != "Self" {
            self.use_type_name(&mut t.name);
        }
        for a in t.args.iter_mut() {
            self.ty(a);
        }
    }

    /// A pattern's uses (design 5): the names it writes as types. Its binders are the caller's (`pat_binders`), in the
    /// scope the caller opens. The parser writes a bare uppercase name as `Variant` with no qualifier: a type arm with a
    /// payload (`Circle(c) =>`) names its struct, while a bare name (`Hidden => ..`) is a binder (lane 132, `ref_1_ok_*`).
    /// A type arm of a trait (`Shape::Sq(s)`) names its struct too (R2).
    fn pat(&mut self, p: &mut Pat) {
        let folded = match p {
            Pat::Variant { ty, name, binds } if ty.is_empty() && binds.is_empty() => self.const_pat(name),
            Pat::Bind(name) => self.const_pat(name),
            _ => None,
        };
        if let Some(literal) = folded {
            *p = literal;
            return;
        }
        match p {
            Pat::Wild | Pat::Bind(_) | Pat::Lit(..) => {}
            Pat::Variant { ty, name, binds } => {
                if !ty.is_empty() {
                    let of_trait = self.is_trait(ty.as_str());
                    self.use_type_name(ty);
                    if of_trait {
                        self.use_name(name);
                    }
                } else if !binds.is_empty() && (name.contains('.') || self.type_arm(name.as_str())) {
                    self.use_type_name(name);
                }
            }
            Pat::Nest { ty, name, subs } => {
                if !ty.is_empty() {
                    let of_trait = self.is_trait(ty.as_str());
                    self.use_type_name(ty);
                    if of_trait {
                        self.use_name(name);
                    }
                } else if !subs.is_empty() && (name.contains('.') || self.type_arm(name.as_str())) {
                    self.use_type_name(name);
                }
                for sub in subs.iter_mut() {
                    self.pat(sub);
                }
            }
            Pat::Or(alts) => {
                for alt in alts.iter_mut() {
                    self.pat(alt);
                }
            }
        }
    }

    /// Whether `name`, as this file sees it, is a trait: its one visible definer defines a trait of that name (R2).
    fn is_trait(&self, name: &str) -> bool {
        let cx = self.cx;
        if let Some((q, item)) = name.split_once('.') {
            return cx.quals[self.file].get(q).is_some_and(|&m| cx.traits_of[m].contains(item));
        }
        let vis = &cx.visible[self.file];
        let defs: Vec<usize> = cx.modules_of.get(name).map_or_else(Vec::new, |ms| ms.iter().copied().filter(|m| vis.contains(m)).collect());
        matches!(defs.as_slice(), [m] if cx.traits_of[*m].contains(name))
    }

    /// Whether a bare name with a payload is a type arm (`Sq(s)`, R2): a struct of a module this file sees, and no variant
    /// of a visible enum or of the prelude of that name.
    fn type_arm(&self, name: &str) -> bool {
        let cx = self.cx;
        let vis = &cx.visible[self.file];
        let is_struct = vis.iter().any(|&m| cx.structs_of[m].contains(name));
        let is_variant = PRELUDE_VARIANTS.contains(&name) || vis.iter().any(|&m| cx.variants_of[m].contains(name));
        is_struct && !is_variant
    }

    /// A function (design 5): its signature (types, bounds) with no function in scope, then its body with the function's
    /// name in scope.
    fn provider_name(&mut self, name: &mut String) {
        let Some((module, item)) = name.split_once('.') else {
            self.use_name(name);
            return;
        };
        if let Some(&m) = self.cx.quals[self.file].get(module) {
            if self.cx.defs_of(m).contains(item) {
                self.record(m, item);
                *name = self.cx.internal.get(&(m, item.to_owned())).cloned().unwrap_or_else(|| item.to_owned());
                return;
            }
        }
        self.errors.push(format!("error[E0601]: unknown provider `{name}` at line {}", self.line));
    }

    fn fn_def(&mut self, f: &mut FnDef) {
        self.line = f.line;
        for attr in &mut f.attrs {
            if !matches!(attr.name.as_str(), "wire" | "wire_test" | "wire_root") { continue; }
            for arg in &mut attr.args {
                match &mut arg.value {
                    parser::AttrVal::Providers(items) => for (key, target) in items {
                        if let Some(value) = target {
                            self.use_type_name(key);
                            self.provider_name(value);
                        } else {
                            self.provider_name(key);
                        }
                    },
                    parser::AttrVal::Path(path) if matches!(arg.key.as_deref(), Some("base" | "bind")) => {
                        let mut name = path.join(".");
                        if arg.key.as_deref() == Some("base") { self.provider_name(&mut name); }
                        else { self.use_type_name(&mut name); }
                        *path = vec![name];
                    }
                    _ => {}
                }
            }
        }
        self.tparams.extend(f.tparams.iter().map(|t| t.name.clone()));
        self.in_fn = None;
        for p in f.params.iter_mut() {
            self.ty(&mut p.ty);
        }
        if let Some(r) = f.ret.as_mut() {
            self.ty(r);
        }
        for tp in f.tparams.iter_mut() {
            for b in tp.bounds.iter_mut() {
                self.use_type_name(b);
            }
        }
        let params: Vec<String> = f.params.iter().map(|p| p.name.clone()).collect();
        self.in_fn = Some(f.name.clone());
        self.body(&params, &mut f.body);
        self.in_fn = None;
        self.tparams.clear();
    }

    /// A body (design 5): one scope with the parameters (`self` among them), then the block.
    fn body(&mut self, params: &[String], b: &mut Block) {
        self.scopes = vec![params.iter().cloned().collect()];
        self.block(b);
        self.scopes.clear();
    }

    /// A block (design 5): a scope, its statements in order (each walked before the names it binds are added), then its
    /// tail. The names of an `if x is not P(a)` statement stay in scope for the statements after it (`after_binders`).
    fn block(&mut self, b: &mut Block) {
        self.scopes.push(BTreeSet::new());
        for s in b.stmts.iter_mut() {
            self.stmt(s);
            for n in after_binders(s) {
                self.bind(&n);
            }
        }
        if let Some(t) = b.tail.as_mut() {
            self.expr(t);
        }
        self.scopes.pop();
    }

    fn stmt(&mut self, s: &mut Stmt) {
        match s {
            Stmt::Let { name, ty, value, line } | Stmt::Var { name, ty, value, line } => {
                self.line = *line;
                if let Some(t) = ty.as_mut() {
                    self.ty(t);
                }
                self.expr(value);
                self.bind(name);
            }
            Stmt::Expr(e) | Stmt::Discard(e) => self.expr(e),
            Stmt::Return(e, line) => {
                self.line = *line;
                self.expr(e);
            }
            Stmt::Assign { value, line, .. } | Stmt::SetVar { value, line, .. } => {
                self.line = *line;
                self.expr(value);
            }
            Stmt::IndexAssign { index, value, line, .. } => {
                self.line = *line;
                self.expr(index);
                self.expr(value);
            }
            Stmt::LetPair { tx, rx, value, line } => {
                self.line = *line;
                self.expr(value);
                self.bind(tx);
                self.bind(rx);
            }
            Stmt::LetFields { ty, fields, value, line, .. } => {
                self.line = *line;
                self.use_type_name(ty);
                self.expr(value);
                for f in fields.iter() {
                    self.bind(f);
                }
            }
            Stmt::While { cond, body, line } => {
                self.line = *line;
                self.expr(cond);
                // The binders of `while x is P(a)` are in scope in the body (LANGUAGE_GUIDE 4b).
                self.push(pos_binders(cond));
                self.block(body);
                self.pop();
            }
            Stmt::Break(_) | Stmt::Continue(_) => {}
        }
    }

    /// An expression at its own line. A qualified form (`m.f(..)`, `m.x`) is written as the item (design 5).
    fn expr(&mut self, e: &mut Expr) {
        let outer = std::mem::replace(&mut self.line, e.line);
        if !self.qualified(e) {
            self.expr_kind(&mut e.kind);
        }
        self.line = outer;
    }

    /// The qualified form Q(q, n) (design 5): a method call or a field access whose receiver is a qualifier of the file
    /// and not a local. Returns true when it wrote the expression as the item, with its arguments walked. A qualifier
    /// that names no item of its module, while the name is an item of the program (the value `R` of `R.call(..)`), is
    /// the plain use of that item; otherwise it is E1402.
    fn qualified(&mut self, e: &mut Expr) -> bool {
        let cx = self.cx;
        let (q, n) = match &e.kind {
            ExprKind::Method { recv, name, .. } => match &recv.kind {
                ExprKind::Var(q) => (q.clone(), name.clone()),
                _ => return false,
            },
            ExprKind::Field { base, name } => match &base.kind {
                ExprKind::Var(q) => (q.clone(), name.clone()),
                _ => return false,
            },
            _ => return false,
        };
        if self.is_local(&q) {
            return false;
        }
        let Some(&m) = cx.quals[self.file].get(&q) else { return false };
        if !cx.defs_of(m).contains(&n) {
            if !cx.modules_of.contains_key(&q) {
                let x = import_path(cx.world, self.file, m);
                self.errors.push(format!("error[E1402]: module `{}` defines no `{}` (R-TYP-2) at line {}", x, n, self.line));
            }
            return false;
        }
        self.record(m, &n);
        let resolved = cx.internal.get(&(m, n.clone())).cloned().unwrap_or_else(|| n.clone());
        e.kind = match std::mem::replace(&mut e.kind, ExprKind::Bool(false)) {
            ExprKind::Method { args, .. } => ExprKind::Call { name: resolved, args, inst: parser::inst_site() },
            _ => ExprKind::Var(resolved),
        };
        if let ExprKind::Call { args, .. } = &mut e.kind {
            for a in args.iter_mut() {
                self.expr(a);
            }
        }
        true
    }

    fn expr_kind(&mut self, k: &mut ExprKind) {
        match k {
            ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) => {}
            ExprKind::Var(n) => {
                if !self.is_local(n.as_str()) {
                    self.use_name(n);
                }
            }
            ExprKind::Call { name, args, inst } => {
                self.use_name(name);
                if let Some(ts) = inst.borrow_mut().as_mut() {
                    for t in ts {
                        self.ty(t);
                    }
                }
                for a in args.iter_mut() {
                    self.expr(a);
                }
            }
            ExprKind::Spawn { name, args } => {
                self.use_name(name);
                for a in args.iter_mut() {
                    self.expr(a);
                }
            }
            ExprKind::Binary { op, lhs, rhs, .. } => {
                self.expr(lhs);
                // The binders of `x is P(a)` are in scope to the right of `&&` (LANGUAGE_GUIDE 4b).
                if matches!(op, BinOp::And) {
                    self.push(pos_binders(lhs));
                    self.expr(rhs);
                    self.pop();
                } else {
                    self.expr(rhs);
                }
            }
            ExprKind::Neg(x, _) | ExprKind::BitNot(x, _) | ExprKind::Not(x) | ExprKind::Try(x, _) => self.expr(x),
            ExprKind::If { cond, then, els } => {
                self.expr(cond);
                // `x is P(a)` binds in the then-block, `x is not P(a)` in the else-block (LANGUAGE_GUIDE 4b).
                self.push(pos_binders(cond));
                self.block(then);
                self.pop();
                if let Some(b) = els.as_mut() {
                    self.push(neg_binders(cond));
                    self.block(b);
                    self.pop();
                }
            }
            ExprKind::Block(b) | ExprKind::TryBlock(b) => self.block(b),
            // Lane 156's `with name = value { body }` (train T21): the value in the outer scope, `name` bound in the body.
            ExprKind::With { name, value, body, .. } => {
                self.expr(value);
                self.push([name.clone()]);
                self.block(body);
                self.pop();
            }
            ExprKind::StructLit { name, fields } => {
                self.use_type_name(name);
                for (_, x) in fields.iter_mut() {
                    self.expr(x);
                }
            }
            ExprKind::Field { base, .. } => self.expr(base),
            ExprKind::Arena { budget, block, .. } => {
                if let Some(b) = budget.as_mut() {
                    self.expr(b);
                }
                self.block(block);
            }
            ExprKind::NewIn { ty, fields, .. } => {
                self.use_type_name(ty);
                for (_, x) in fields.iter_mut() {
                    self.expr(x);
                }
            }
            ExprKind::Decode { target, arg } => {
                self.ty(target);
                self.expr(arg);
            }
            ExprKind::Method { recv, args, .. } => {
                self.expr(recv);
                for a in args.iter_mut() {
                    self.expr(a);
                }
            }
            // `T::m(args)`: `ty` is a type parameter, not a name to resolve (lane 283).
            ExprKind::StaticCall { args, .. } => {
                for a in args.iter_mut() {
                    self.expr(a);
                }
            }
            ExprKind::Variant { ty, args, .. } => {
                if !ty.is_empty() {
                    self.use_type_name(ty);
                }
                for a in args.iter_mut() {
                    self.expr(a);
                }
            }
            ExprKind::Match { scrut, arms } => {
                self.expr(scrut);
                for arm in arms.iter_mut() {
                    let outer = std::mem::replace(&mut self.line, arm.line);
                    self.pat(&mut arm.pat);
                    self.push(pat_binders(&arm.pat));
                    self.expr(&mut arm.body);
                    self.pop();
                    self.line = outer;
                }
            }
            ExprKind::Select { arms, .. } => {
                for arm in arms.iter_mut() {
                    let outer = std::mem::replace(&mut self.line, arm.line);
                    match &mut arm.kind {
                        crate::parser::SelectArmKind::Recv { chan, .. } => self.expr(chan),
                        crate::parser::SelectArmKind::Send { chan, val } => {
                            self.expr(chan);
                            self.expr(val);
                        }
                        crate::parser::SelectArmKind::CtxDone { ctx, .. } => self.expr(ctx),
                        crate::parser::SelectArmKind::After(ms) => self.expr(ms),
                        crate::parser::SelectArmKind::Default => {}
                    }
                    self.line = outer;
                }
                for arm in arms.iter_mut() {
                    let outer = std::mem::replace(&mut self.line, arm.line);
                    let mut binds = Vec::new();
                    if let crate::parser::SelectArmKind::Recv { bind, .. }
                    | crate::parser::SelectArmKind::CtxDone { bind, .. } = &arm.kind
                    {
                        if bind != "_" {
                            binds.push(bind.clone());
                        }
                    }
                    self.push(binds);
                    self.expr(&mut arm.body);
                    self.pop();
                    self.line = outer;
                }
            }
            ExprKind::Is { scrut, pat, .. } => {
                self.expr(scrut);
                self.pat(pat);
            }
            ExprKind::VecLit(xs) => {
                for x in xs.iter_mut() {
                    self.expr(x);
                }
            }
            ExprKind::Index { base, index } => {
                self.expr(base);
                self.expr(index);
            }
        }
    }

    /// The items of the file, its tests and its examples (design 5).
    fn program(&mut self, p: &mut Program) {
        let mut enclosing = BTreeMap::new();
        for ti in p.trait_impls.iter().filter(|ti| !ti.tparams.is_empty()) {
            for method in &ti.methods {
                enclosing.insert(format!("{}::{method}[{}]", ti.trait_name, ti.type_name), &ti.tparams);
            }
        }
        for s in p.structs.iter().filter(|s| !s.tparams.is_empty()) {
            if let Some(u) = &s.unwind {
                enclosing.insert(u.fn_name.clone(), &s.tparams);
            }
        }
        for f in p.fns.iter_mut() {
            if let Some(params) = enclosing.get(&f.name) {
                self.tparams.extend(params.iter().map(|p| p.name.clone()));
            }
            self.fn_def(f);
        }
        for i in p.impls.iter_mut() {
            self.line = i.line;
            self.use_type_name(&mut i.type_name);
        }
        for c in p.converts.iter_mut() {
            self.line = c.line;
            let old = (c.from.clone(), c.to.clone());
            self.use_type_name(&mut c.from);
            self.use_type_name(&mut c.to);
            self.derived.insert(format!("convert[{},{}]", old.0, old.1), format!("convert[{},{}]", c.from, c.to));
        }
        for t in p.traits.iter_mut() {
            self.line = t.line;
            for m in t.methods.iter_mut() {
                self.tparams.extend(t.tparams.iter().map(|p| p.name.clone()));
                self.fn_def(m);
            }
        }
        for ti in p.trait_impls.iter_mut() {
            self.line = ti.line;
            let old = (ti.trait_name.clone(), ti.type_name.clone());
            self.use_type_name(&mut ti.trait_name);
            self.use_type_name(&mut ti.type_name);
            self.tparams.extend(ti.tparams.iter().map(|p| p.name.clone()));
            for ty in ti.trait_args.iter_mut().chain(ti.for_ty.args.iter_mut()) {
                self.ty(ty);
            }
            self.tparams.clear();
            for m in &ti.methods {
                self.derived.insert(format!("{}::{}[{}]", old.0, m, old.1), format!("{}::{}[{}]", ti.trait_name, m, ti.type_name));
            }
        }
        for s in p.structs.iter_mut() {
            self.line = s.line;
            self.tparams.extend(s.tparams.iter().map(|p| p.name.clone()));
            for (_, t) in s.fields.iter_mut() {
                self.ty(t);
            }
            self.tparams.clear();
            if let Some(c) = s.closes.as_mut() {
                self.use_type_name(c);
            }
            if s.unwind.is_some() {
                let new = self.cx.internal.get(&(self.file, s.name.clone())).cloned().unwrap_or_else(|| s.name.clone());
                self.derived.insert(format!("on_unwind[{}]", s.name), format!("on_unwind[{}]", new));
            }
        }
        for e in p.enums.iter_mut() {
            self.line = e.line;
            self.tparams.extend(e.tparams.iter().map(|p| p.name.clone()));
            for (_, ts) in e.variants.iter_mut() {
                for t in ts.iter_mut() {
                    self.ty(t);
                }
            }
            self.tparams.clear();
        }
        for s in p.statics.iter_mut() {
            self.line = s.line;
            self.ty(&mut s.ty);
        }
        for t in p.tests.iter_mut() {
            self.line = t.line;
            self.in_fn = None;
            self.body(&[], &mut t.body);
        }
        for x in p.examples.iter_mut().chain(p.benches.iter_mut()) {
            self.examples(x);
        }
        for r in p.registries.iter_mut() {
            self.registry(r);
        }
    }

    /// An `examples` or `bench` item: the function under test, then each row.
    fn examples(&mut self, x: &mut ExamplesDef) {
        self.line = x.line;
        self.in_fn = None;
        self.use_name(&mut x.func);
        for r in x.rows.iter_mut() {
            self.row(r);
        }
    }

    /// A row (design 5): one scope with the variables of its `each` cells and the binders of its `want` pattern, then its
    /// uses.
    fn row(&mut self, r: &mut ExRow) {
        self.line = r.line;
        let mut names: Vec<String> = r.each.iter().map(|(_, c)| c.var.clone()).collect();
        if let Want::Is(p) = &r.want {
            names.extend(pat_binders(p));
        }
        self.scopes = vec![names.into_iter().collect()];
        self.row_parts(r);
        self.scopes.clear();
    }

    fn row_parts(&mut self, r: &mut ExRow) {
        for (_, c) in r.each.iter_mut() {
            self.line = c.line;
            if let Some(g) = c.guard.as_mut() {
                self.use_name(g);
            }
            if let EachSet::List(xs) = &mut c.set {
                for x in xs.iter_mut() {
                    self.expr(x);
                }
            }
        }
        for x in r.cells.iter_mut() {
            self.expr(x);
        }
        match &mut r.want {
            Want::Value(e) => self.expr(e),
            Want::Is(p) => self.pat(p),
            Want::Panics(_) | Want::Nothing => {}
        }
    }

    /// A registry: its key, function type and entries (each entry's function is a use).
    fn registry(&mut self, r: &mut RegistryDef) {
        self.line = r.line;
        self.in_fn = None;
        self.ty(&mut r.key);
        for p in r.params.iter_mut() {
            self.ty(p);
        }
        self.ty(&mut r.ret);
        for (_, f, line) in r.entries.iter_mut() {
            self.line = *line;
            self.use_name(f);
        }
    }
}

/// Resolves a world (design 4.1, 4.2 and 5). The package checks read the result (`pkg::analyze_resolved`), and
/// `loader::load_program` joins the programs. The files are parsed in join order, so the `for` counter of the joined
/// program is the one a single parse gives.
pub fn resolve_world(world: &World) -> Resolution {
    let n = world.files.len();
    let mut progs: Vec<Option<Program>> = (0..n).map(|_| None).collect();
    let mut parse_errors = Vec::new();
    let mut for_count = 0;
    for i in crate::loader::join_order(world) {
        let f = &world.files[i];
        match parser::parse_from(&f.text, f.base + 1, for_count) {
            Ok((p, next)) => {
                for_count = next;
                progs[i] = Some(p);
            }
            Err(e) => parse_errors.push((i, e)),
        }
    }
    let defs: Vec<BTreeSet<String>> = progs.iter().map(|p| p.as_ref().map(plain_items).unwrap_or_default()).collect();
    let (cx, mut errors) = context(world, &defs, &progs);
    let mut refs = Vec::new();
    let mut missing = Vec::new();
    let mut derived: Vec<BTreeMap<String, String>> = vec![BTreeMap::new(); n];
    for (f, derived_f) in derived.iter_mut().enumerate() {
        let Some(mut prog) = progs[f].take() else { continue };
        let mut w = Walk::new(&cx, f);
        w.program(&mut prog);
        refs.append(&mut w.refs);
        missing.append(&mut w.missing);
        errors.append(&mut w.errors);
        *derived_f = std::mem::take(&mut w.derived);
        progs[f] = Some(prog);
    }
    // Section 4: the definitions take their internal names, the derived names follow their parts, and the refs name
    // their function as the joined program does.
    let mut fn_renames: BTreeMap<(usize, String), String> = BTreeMap::new();
    for (g, slot) in progs.iter_mut().enumerate() {
        let Some(prog) = slot.as_mut() else { continue };
        let ren = |n: &str| cx.internal.get(&(g, n.to_string())).cloned();
        for s in prog.structs.iter_mut() {
            if let Some(new) = ren(&s.name) {
                s.name = new;
            }
        }
        for e in prog.enums.iter_mut() {
            if let Some(new) = ren(&e.name) {
                e.name = new;
            }
        }
        for s in prog.statics.iter_mut() {
            if let Some(new) = ren(&s.name) {
                s.name = new;
            }
        }
        for t in prog.traits.iter_mut() {
            if let Some(new) = ren(&t.name) {
                t.name = new;
            }
        }
        for r in prog.registries.iter_mut() {
            if let Some(new) = ren(&r.name) {
                r.name = new;
            }
        }
        // Mark only the functions of this manifest. The internal marker cannot be written in source.
        if world.manifests.iter().any(|m| m.pure_domain && m.name == world.files[g].pkg) {
            for f in &mut prog.fns {
                f.attrs.push(parser::Attr { name: "#pure_domain".into(), args: vec![], line: f.line });
            }
        }
        for f in prog.fns.iter_mut() {
            let old = f.name.clone();
            if let Some(new) = derived[g].get(&old).cloned().or_else(|| ren(&old)) {
                fn_renames.insert((g, old), new.clone());
                f.name = new;
            }
        }
        for s in prog.structs.iter_mut() {
            if let Some(u) = s.unwind.as_mut() {
                if let Some(new) = derived[g].get(&u.fn_name) {
                    u.fn_name = new.clone();
                }
            }
        }
    }
    for r in refs.iter_mut().chain(missing.iter_mut()) {
        if let Some(old) = r.in_fn.clone() {
            if let Some(new) = fn_renames.get(&(r.file, old)) {
                r.in_fn = Some(new.clone());
            }
        }
    }
    let display = cx.display.clone();
    let renamed = cx.internal.iter().map(|((m, n), i)| (i.clone(), (*m, n.clone()))).collect();
    Resolution { progs, parse_errors, errors, refs, missing, defs, display, renamed }
}

/// Normalized path segments of a file's display/source path: strips `.cm`, normalizes `\` to `/`,
/// and resolves `.` and `..` segments.
fn path_segs(raw: &str) -> Vec<String> {
    let s = raw.strip_suffix(".cm").unwrap_or(raw).replace('\\', "/");
    let mut out = Vec::new();
    for seg in s.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            _ => out.push(seg.to_string()),
        }
    }
    out
}

/// Canonical path segments of `path` (falling back to lexical normalization when `path` is synthetic / not on disk).
fn canon_path_segs(path: &str) -> Vec<String> {
    let resolved = std::fs::canonicalize(path)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path.to_string());
    path_segs(&resolved)
}

/// Shortest distinguishing dotted module prefix for file `g` when multiple files in `world.files` share stem `st`
/// (B-866). Uses `world.files[h].shown` (stripping `.cm`, normalizing `\` to `/`, resolving `.` / `..`), falling back to
/// canonical `world.files[h].path` segments when `shown` is empty or still ambiguous, and falling back to `{st}{g}` only
/// when two synthetic files have identical paths.
fn disambiguated_mod_prefix(world: &World, g: usize, st: &str) -> String {
    let sharing: Vec<usize> = (0..world.files.len()).filter(|&h| stem(&world.files[h].path) == st).collect();
    let Some(idx) = sharing.iter().position(|&h| h == g) else {
        return st.to_string();
    };
    let mut segs: Vec<Vec<String>> = Vec::with_capacity(sharing.len());
    let mut used_canon: Vec<bool> = Vec::with_capacity(sharing.len());
    for &h in &sharing {
        let s = path_segs(&world.files[h].shown);
        if s.is_empty() {
            segs.push(canon_path_segs(&world.files[h].path));
            used_canon.push(true);
        } else {
            segs.push(s);
            used_canon.push(false);
        }
    }
    loop {
        let to_upgrade: Vec<usize> = (0..sharing.len())
            .filter(|&i| !used_canon[i] && (0..sharing.len()).any(|j| j != i && segs[i] == segs[j]))
            .collect();
        if to_upgrade.is_empty() {
            break;
        }
        for i in to_upgrade {
            segs[i] = canon_path_segs(&world.files[sharing[i]].path);
            used_canon[i] = true;
        }
    }
    if segs[idx].is_empty() || (0..sharing.len()).any(|j| j != idx && segs[j] == segs[idx]) {
        return format!("{}{}", st, g);
    }
    let max_k = segs.iter().map(|s| s.len()).max().unwrap_or(1);
    for k in 1..=max_k {
        let cand = &segs[idx][segs[idx].len().saturating_sub(k)..];
        if (0..sharing.len()).all(|j| j == idx || &segs[j][segs[j].len().saturating_sub(k)..] != cand) {
            return cand.join(".");
        }
    }
    format!("{}{}", st, g)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pkg::SrcFile;

    #[test]
    fn list_joins_alternatives() {
        let v = |xs: &[&str]| xs.iter().map(|s| s.to_string()).collect::<Vec<String>>();
        assert_eq!(list(&v(&["`a`"]), "and"), "`a`");
        assert_eq!(list(&v(&["`a`", "`b`"]), "and"), "`a` and `b`");
        assert_eq!(list(&v(&["`a`", "`b`", "`c`"]), "or"), "`a`, `b` or `c`");
    }

    fn src(path: &str, shown: &str, text: &str) -> SrcFile {
        SrcFile { path: path.to_string(), shown: shown.to_string(), text: text.to_string(), ..Default::default() }
    }

    fn display_map(res: &Resolution) -> BTreeMap<String, String> {
        res.display.iter().cloned().collect()
    }

    #[test]
    fn b866_disambiguates_two_and_three_same_stem_modules() {
        let world = World {
            manifests: vec![],
            files: vec![
                src("main.cm", "main.cm", "pub fn main() {}\n"),
                src("a/util.cm", "a/util.cm", "pub fn open(): Int { 1 }\n"),
                src("b/util.cm", "b/util.cm", "pub fn open(): Int { 2 }\n"),
                src("c/a/util.cm", "c/a/util.cm", "pub fn open(): Int { 3 }\n"),
            ],
        };
        let d = display_map(&resolve_world(&world));
        assert_eq!(d.get("util1$open").map(String::as_str), Some("a.util.open"));
        assert_eq!(d.get("util2$open").map(String::as_str), Some("b.util.open"));
        assert_eq!(d.get("util3$open").map(String::as_str), Some("c.a.util.open"));
    }

    #[test]
    fn b866_entry_file_and_sub_module_sharing_stem() {
        // Non-builtin clash: entry file 0 keeps plain name; file 1 gets disambiguated suffix `sub.util.open`.
        let world = World {
            manifests: vec![],
            files: vec![
                src("util.cm", "util.cm", "pub fn open(): Int { 1 }\n"),
                src("sub/util.cm", "sub/util.cm", "pub fn open(): Int { 2 }\n"),
            ],
        };
        let d = display_map(&resolve_world(&world));
        assert_eq!(d.get("util1$open").map(String::as_str), Some("sub.util.open"));

        // Needed builtin clash: entry file 0 and file 1 are both renamed and must stay distinct.
        let world_builtin = World {
            manifests: vec![],
            files: vec![
                src("util.cm", "util.cm", "pub fn bytes_len(x: Bytes): Int { 1 }\n"),
                src("sub/util.cm", "sub/util.cm", "pub fn bytes_len(x: Bytes): Int { 2 }\n"),
                src("other.cm", "other.cm", "pub fn g(): Int { bytes_len(bytes_new(1)) }\n"),
            ],
        };
        let db = display_map(&resolve_world(&world_builtin));
        assert_eq!(db.get("util0$bytes_len").map(String::as_str), Some("util.bytes_len"));
        assert_eq!(db.get("util1$bytes_len").map(String::as_str), Some("sub.util.bytes_len"));
    }

    #[test]
    fn b866_normalizes_separators_dot_segments_and_falls_back_cleanly() {
        // Relative `..` and `\` in `shown` when still distinct.
        let w1 = World {
            manifests: vec![],
            files: vec![
                src("main.cm", "main.cm", "pub fn main() {}\n"),
                src("../a/util.cm", "../a/util.cm", "pub fn open(): Int { 1 }\n"),
                src("../b/util.cm", "..\\b\\util.cm", "pub fn open(): Int { 2 }\n"),
            ],
        };
        let d1 = display_map(&resolve_world(&w1));
        assert_eq!(d1.get("util1$open").map(String::as_str), Some("a.util.open"));
        assert_eq!(d1.get("util2$open").map(String::as_str), Some("b.util.open"));

        // Ambiguous `shown` after stripping `.`/`..` falls back to `path` segments.
        let w2 = World {
            manifests: vec![],
            files: vec![
                src("main.cm", "main.cm", "pub fn main() {}\n"),
                src("/repo/x/a/util.cm", "../a/util.cm", "pub fn open(): Int { 1 }\n"),
                src("/repo/y/a/util.cm", "a/util.cm", "pub fn open(): Int { 2 }\n"),
            ],
        };
        let d2 = display_map(&resolve_world(&w2));
        assert_eq!(d2.get("util1$open").map(String::as_str), Some("x.a.util.open"));
        assert_eq!(d2.get("util2$open").map(String::as_str), Some("y.a.util.open"));

        // Empty `shown` falls back to `path` segments.
        let w3 = World {
            manifests: vec![],
            files: vec![
                src("main.cm", "main.cm", "pub fn main() {}\n"),
                src("p1/util.cm", "", "pub fn open(): Int { 1 }\n"),
                src("p2/util.cm", "", "pub fn open(): Int { 2 }\n"),
            ],
        };
        let d3 = display_map(&resolve_world(&w3));
        assert_eq!(d3.get("util1$open").map(String::as_str), Some("p1.util.open"));
        assert_eq!(d3.get("util2$open").map(String::as_str), Some("p2.util.open"));

        // Identical synthetic `shown` and `path` fall back to `{st}{g}.{name}`.
        let w4 = World {
            manifests: vec![],
            files: vec![
                src("util.cm", "util.cm", "pub fn open(): Int { 1 }\n"),
                src("util.cm", "util.cm", "pub fn open(): Int { 2 }\n"),
            ],
        };
        let d4 = display_map(&resolve_world(&w4));
        assert_eq!(d4.get("util1$open").map(String::as_str), Some("util1.open"));
    }
}
