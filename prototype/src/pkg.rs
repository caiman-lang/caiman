//! Packages as bounded contexts (DECISIONS 103.4; PRD 6.11 and D13 option B; ARCHITECTURE G6; docs/spec/PACKAGES.md).
//!
//! A package is a directory with a `caiman.toml` manifest (provisional, a TOML subset):
//! `package = "name"`, `layer = N`, `depends = [..]`, `exposes = [..]` (`"*"` = every top-level item) and
//! `shared = [..]` (packages whose types may appear in an exposed signature). The program is still the joined text
//! of the loader (loader.rs); this module reads the same files one by one and checks the package rules on top:
//! use of a non-exposed item (E1501), undeclared dependency (E1502), dependency cycle (E1503), layer violation
//! (E1504), foreign type in an exposed signature (E1505), exposed item that does not exist (E1506), dependency on
//! an unknown package (E1507). `[foreign.X]` sections declare the C libraries of `@foreign(lib: X)` functions (lane 221),
//! and E1502 also covers a `@foreign(lib: X)` that the package's manifest does not declare, and any in the default package.
//! `opaque = [..]` and `aggregates = [..]` (lane 539, R-VIS-6) name structs and enums of the package that are a name only outside it
//! (E0706, `typed_checks`); an aggregate holds no other aggregate by value (E0706, `analyze_resolved`); a listed name that the package does
//! not define as a struct or enum is E1506, and a listed name is an exposed name.
//! Lints (W15xx) are warnings with configurable thresholds. Files with no manifest
//! belong to the default package `main`, which is unchecked, so existing programs behave as before.
//!
//! References are resolved names (loader.rs and resolve.rs, DECISIONS 116.157 V1): a use of a top-level name is bound to
//! the module and the item it names, so two packages may define the same name, and a local of the same name hides the
//! item only where it is bound (lane 132). The package checks read the references of `resolve::Resolution`.

use crate::lexer::{self, Tok};
use crate::lint_size::{self, Baseline, FileMetrics, SizeLimits, Val};
use crate::parser::{self, Type};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub const DEFAULT_PKG: &str = "main";
pub(crate) const MANIFEST: &str = "caiman.toml";
pub(crate) const LINT_FILE: &str = "caiman-lint.toml";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Manifest {
    pub name: String,
    pub layer: Option<i64>,
    pub role: Option<String>,
    pub pure_domain: bool,
    pub depends: Vec<String>,
    pub exposes: Vec<String>,
    pub shared: Vec<String>,
    /// Per-package size and complexity overrides (`[limits]` section or top-level `strict`), lane 047.
    pub limits: Vec<(String, Val)>,
    /// The `[foreign.X]` sections, lane 221.
    pub foreign: Vec<ForeignLib>,
    /// `max_exposed` under `[limits]` (lane 340, D6): the W1501 limit of this package, in place of the project limit.
    pub max_exposed: Option<usize>,
    /// `stack_mb` at the top level (lane 393, B-478, DECISIONS 117.393 D5): the C stack budget in MiB of the program whose entry
    /// file this package owns; ignored in every other package. `CAIMAN_STACK_MB` overrides it at run time.
    pub stack_mb: Option<u32>,
    /// `warn_non_tail_self_call` under `[limits]` (B-479, DECISIONS 103.68): switches the opt-in lint W1612 on. Off by default
    /// and not part of `strict`.
    pub warn_non_tail_self_call: bool,
    /// `deny_ctx_dropped` under `[limits]` (B-2493, DECISIONS 124.1): promotes W1613 (`ctx_dropped`) to a hard error.
    pub deny_ctx_dropped: bool,
    /// `classified_fields = ["pan", "ssn"]` (lane 342, D7): in this package a struct field of a listed name must have a
    /// `Classified[...]` type. This is the decode check of R-DER-7; a package without the key has no registry.
    pub classified_fields: Vec<String>,
    /// `opaque = ["Account"]` (lane 539, DECISIONS 117.539 D4, R-VIS-6): structs and enums of this package that are a name only outside it.
    pub opaque: Vec<String>,
    /// `aggregates = ["Account"]` (lane 539, D4, D5): opaque, and no field holds another aggregate by value.
    pub aggregates: Vec<String>,
}

/// The error for a `stack_mb` that is not a whole number of MiB from 1 to 1048576 (lane 393, D5).
const STACK_MB_MSG: &str = "manifest key `stack_mb` must be a whole number of MiB from 1 to 1048576";

/// A `[foreign.X]` manifest section (lane 221, DECISIONS 116.183 D7): the C library `X` that the package's `@foreign(lib: X)`
/// functions call. Each `link` entry becomes `-l<name>` after the generated C file (lane 391: the manifest says one library
/// name or a list of them); `header` is required and `#include`d, so cc checks each generated prototype against the library's;
/// `c_sources` are C files of the package compiled in the same cc command.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ForeignLib {
    pub name: String,
    /// The library names in written order; empty means the section links nothing (`link = "z"` is a list of one).
    pub link: Vec<String>,
    pub header: String,
    /// Paths relative to the manifest's directory as written; `foreign_libs` resolves them.
    pub c_sources: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct SrcFile {
    pub path: String,
    pub pkg: String,
    pub text: String,
    /// The directory of the manifest the file belongs to (lane 180, R-TRT-10). `None` for the default package and
    /// for in-memory worlds, where the package name alone is the owner.
    pub dir: Option<String>,
    /// The path the line map shows: relative to the repository root, `/` separators (lane 158).
    pub shown: String,
    /// The virtual lines before the file's first line: its line `n` is virtual line `base + n` (lane 158).
    pub base: usize,
    /// The `import` directives of the file in order (lane 158).
    pub imports: Vec<Import>,
}

/// A directive of a file: the file it names and where the directive stands (lane 158).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Import {
    /// The last segment of the path: the `m` of `m.name`.
    pub qual: String,
    /// The dotted path as written (`std.data`).
    pub path: String,
    /// The index of the file in `World::files`.
    pub file: usize,
    /// The line of the directive in its file.
    pub line: usize,
}

/// The owner of a file for the sealed-trait rules: its package and its manifest directory (lane 180).
type Owner = (String, Option<String>);

#[derive(Debug, Clone, Default)]
pub struct World {
    pub manifests: Vec<Manifest>,
    pub files: Vec<SrcFile>,
}

/// Lint thresholds (warnings only). Defaults are generous; `caiman-lint.toml` (found upward from the entry file)
/// overrides any of them.
#[derive(Debug, Clone, PartialEq)]
pub struct Limits {
    pub max_exposed: usize,
    pub max_fn_fan_out: usize,
    pub max_pkg_fan_in: usize,
    pub max_pkg_fan_out: usize,
    pub max_pkg_items: usize,
    /// Size and complexity guards (lane 047): the project defaults; a manifest `[limits]` overrides per package.
    pub size: SizeLimits,
    /// Committed violations that are tolerated (the ratchet), found upward from the entry file.
    pub baseline: Option<Baseline>,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            max_exposed: 60,
            max_fn_fan_out: 30,
            max_pkg_fan_in: 8,
            max_pkg_fan_out: 6,
            max_pkg_items: 400,
            size: SizeLimits::default(),
            baseline: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Analysis {
    pub(crate) wiring: Vec<crate::wirelower::Row>,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    /// package name -> (layer, items, exposed count, declared depends)
    pub pkgs: BTreeMap<String, PkgInfo>,
    /// (user package, used package) -> names used
    pub used: BTreeMap<(String, String), BTreeSet<String>>,
    /// What `typed_checks` reads after the type check (lane 447).
    pub typed: TypedCtx,
}

/// Lane 447 (B-868, B-774, DECISIONS 117.447): the package facts that only types show, read after the type check. The
/// context is built by `analyze_resolved` from the resolved world: the files by virtual line, the declared packages
/// with their `depends` and exposed items, and the traits by internal name with their package.
#[derive(Debug, Clone, Default)]
pub struct TypedCtx {
    /// Each file in world order: (base, path, shown, owner). The virtual lines grow with the file index.
    files: Vec<(usize, String, String, Owner)>,
    /// The declared packages (with a manifest): `depends`.
    depends: BTreeMap<String, Vec<String>>,
    /// The items each declared package exposes (plain names).
    exposed: BTreeMap<String, BTreeSet<String>>,
    /// Each user trait by internal name: (owner, plain name, sealed).
    traits: BTreeMap<String, (Owner, String, bool)>,
    /// The opaque types (`opaque` and `aggregates` of every manifest) by internal name: (owner, plain name). Empty without a key.
    opaque: BTreeMap<String, (Owner, String)>,
    /// Original names of declarations, before specialization adds a type suffix.
    declared_adts: BTreeSet<String>,
    /// Packages whose manifest enables `[limits] strict = true`.
    strict_pkgs: BTreeSet<String>,
    /// Packages whose manifest enables `[limits] deny_ctx_dropped = true`.
    deny_ctx_dropped_pkgs: BTreeSet<String>,
    /// A declared package has files: only a file of a declared package is checked as a user.
    active: bool,
}

thread_local! {
    static W1613_WARNS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Replaces pending W1613 (`ctx_dropped`) warnings emitted through `tailcall::warnings`.
pub(crate) fn set_w1613_warnings(warns: Vec<String>) {
    W1613_WARNS.with(|w| *w.borrow_mut() = warns);
}

/// Drains pending W1613 (`ctx_dropped`) warnings once.
pub(crate) fn take_w1613_warnings() -> Vec<String> {
    W1613_WARNS.with(|w| std::mem::take(&mut *w.borrow_mut()))
}

/// Formats one W1613 (`ctx_dropped`) warning or promoted error.
pub(crate) fn format_w1613(is_err: bool, fn_name: &str, trigger: &str, line: usize, path: Option<&str>) -> String {
    let prefix = if is_err { "error[W1613]" } else { "warning[W1613]" };
    let loc = match path {
        Some(p) if !p.is_empty() => format!("at line {} of {}", line, p),
        _ => format!("at line {}", line),
    };
    format!(
        "{}: {} in `{}` {}; forward `ctx`, derive `with sub = ctx_timeout(ctx, ms)?`, or break lineage explicitly with `ctx_detach(ctx, \"reason\")`",
        prefix, trigger, fn_name, loc
    )
}

impl TypedCtx {
    /// Whether the typed pass can report anything: without a declared package every file is the default package's.
    pub fn active(&self) -> bool {
        self.active
    }

    /// The file of a virtual line: its path, its owner and the line in the file.
    fn locate(&self, line: usize) -> Option<(&str, &Owner, usize)> {
        self.files.iter().rev().find(|(base, _, _, _)| *base < line).map(|(base, path, _, owner)| (path.as_str(), owner, line - base))
    }

    /// The checkout-independent display path of a virtual line (`f.shown`), its owner, and the line in the file (B-1344).
    fn locate_shown(&self, line: usize) -> Option<(&str, &Owner, usize)> {
        self.files.iter().rev().find(|(base, _, _, _)| *base < line).map(|(base, _, shown, owner)| (shown.as_str(), owner, line - base))
    }
}

/// Lane 447 (D3): the package rules that need the types, on the facts the type checker recorded. A method call through a
/// trait of another package that its package does not expose is E1501 (the bound `T: Show` is the same reference in
/// `analyze_resolved`), and one through a package its `depends` does not list is E1502; a `match` on a `dyn` of a sealed trait
/// of another package that has no last `_` is E1407. The default package is not checked (B-869). One report per
/// (package, trait) and per `match`.
pub fn typed_checks(ctx: &TypedCtx, facts: &crate::types::PkgFacts) -> Vec<String> {
    let mut errs = Vec::new();
    let mut e1502_done: BTreeSet<(String, String)> = BTreeSet::new();
    let mut e1501_done: BTreeSet<(String, String)> = BTreeSet::new();
    for (line, tr) in &facts.trait_calls {
        let Some((path, (p, _), in_line)) = ctx.locate_shown(*line) else { continue };
        let Some(deps) = ctx.depends.get(p) else { continue }; // the default package is unchecked
        let Some(((q, _), plain, _)) = ctx.traits.get(tr) else { continue };
        if q == p {
            continue;
        }
        if !deps.contains(q) {
            if e1502_done.insert((p.to_string(), q.clone())) {
                errs.push(format!("error[E1502]: package `{}` uses `{}` from package `{}`, which is not in its `depends` at line {} of {}", p, plain, q, in_line, path));
            }
        } else if ctx.depends.contains_key(q) && !ctx.exposed.get(q).is_some_and(|e| e.contains(plain)) && e1501_done.insert((p.to_string(), plain.clone())) {
            errs.push(format!("error[E1501]: `{}` is not exposed by package `{}` (used from package `{}`) at line {} of {}", plain, q, p, in_line, path));
        }
    }
    let mut e1407_done: BTreeSet<(String, usize)> = BTreeSet::new();
    for (line, tr, catch_all) in &facts.dyn_matches {
        if *catch_all {
            continue;
        }
        let Some((path, owner, in_line)) = ctx.locate(*line) else { continue };
        if !ctx.depends.contains_key(&owner.0) {
            continue;
        }
        // The owner is the package and its manifest directory, as in the syntactic pass (a second directory that claims the
        // trait's package name is another owner: retained as defence in depth behind the loader's E1502 check, B-1370).
        let Some((to, _, true)) = ctx.traits.get(tr) else { continue };
        if to != owner && e1407_done.insert((path.to_string(), in_line)) {
            errs.push(format!(
                "error[E1407]: non-exhaustive `match` on a `dyn` of a sealed trait of another package: end it with `_`, since that package may add an implementor (R-TRT-10) at line {} of {}",
                in_line, path
            ));
        }
    }
    // Lane 539 (D1, D2, D6, R-VIS-6): a form of an opaque type in a file of another package, the default package's too. One report per
    // (file, line, type, form, member). Without a key the map is empty and the loop is skipped.
    if !ctx.opaque.is_empty() || !facts.type_uses.is_empty() {
        let mut done: BTreeSet<(String, usize, String, &str, String)> = BTreeSet::new();
        for (line, ty, form, member) in &facts.type_uses {
            if let Some(plain) = ty.strip_prefix("syncx::") {
                let Some((path, user_owner, in_line)) = ctx.locate(*line) else { continue };
                if user_owner.0 == "syncx" || !done.insert((path.to_string(), in_line, ty.clone(), form, member.clone())) {
                    continue;
                }
                let (p, _) = user_owner;
                let what = if member.is_empty() { form.to_string() } else { format!("{} {}", form, member) };
                errs.push(format!(
                    "error[E0706]: `{}` is opaque outside package `syncx`: {} in package `{}` (R-VIS-6); only a function that `syncx` exposes may build or open it at line {} of {}",
                    plain, what, p, in_line, path
                ));
                continue;
            }
            // A specialized type keeps its template's visibility. Both module names
            // and nested type arguments may contain '$', so use the longest declared
            // prefix and always prefer an exact declaration.
            let declared = if ty.contains('$') && !ctx.declared_adts.contains(ty) {
                ty.rmatch_indices('$').map(|(i, _)| &ty[..i]).find(|n| ctx.declared_adts.contains(*n)).unwrap_or(ty)
            } else {
                ty
            };
            let Some((owner, plain)) = ctx.opaque.get(declared) else { continue };
            let Some((path, user_owner, in_line)) = ctx.locate(*line) else { continue };
            if user_owner == owner || !done.insert((path.to_string(), in_line, ty.clone(), form, member.clone())) {
                continue;
            }
            let (owner_pkg, _) = owner;
            let (p, _) = user_owner;
            let what = if member.is_empty() { form.to_string() } else { format!("{} {}", form, member) };
            errs.push(format!(
                "error[E0706]: `{}` is opaque outside package `{}`: {} in package `{}` (R-VIS-6); only a function that `{}` exposes may build or open it at line {} of {}",
                plain, owner_pkg, what, p, owner_pkg, in_line, path
            ));
        }
    }
    // W1613 (R-CTX-DROP-1): promote to error under --lint-deny, `[limits] strict = true`, or `[limits] deny_ctx_dropped = true`.
    let force_deny = crate::lint_size::force_deny();
    let mut w1613_seen: BTreeSet<(String, usize, String)> = BTreeSet::new();
    let mut w1613_warns: Vec<String> = Vec::new();
    for drop in &facts.ctx_drops {
        if !w1613_seen.insert((drop.fn_name.clone(), drop.line, drop.trigger.clone())) {
            continue;
        }
        let Some((path, (p, _), in_line)) = ctx.locate_shown(drop.line) else { continue };
        let deny = force_deny || ctx.strict_pkgs.contains(p) || ctx.deny_ctx_dropped_pkgs.contains(p);
        if deny {
            errs.push(format_w1613(true, &drop.fn_name, &drop.trigger, in_line, Some(path)));
        } else {
            w1613_warns.push(format_w1613(false, &drop.fn_name, &drop.trigger, in_line, Some(path)));
        }
    }
    set_w1613_warnings(w1613_warns);
    errs
}

#[derive(Debug, Clone, Default)]
pub struct PkgInfo {
    pub layer: Option<i64>,
    pub items: usize,
    pub exposed: usize,
    pub depends: Vec<String>,
    pub files: Vec<String>,
    /// Has a manifest (the default package has none and is not checked).
    pub declared: bool,
}

// ---------- manifest and lint-file parsing ----------

/// The text of a manifest line without its comment (lane 568, B-1564, D2): a comment starts at the first `#` that is not inside a
/// double-quoted string. A backslash inside a string escapes the next character, so `\"` does not end it. Single quotes are not
/// part of this reader (`parse_val` takes double quotes only).
fn strip_comment(s: &str) -> &str {
    let (mut in_str, mut escaped) = (false, false);
    for (i, c) in s.char_indices() {
        if in_str {
            match (escaped, c) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => in_str = false,
                _ => {}
            }
        } else if c == '"' {
            in_str = true;
        } else if c == '#' {
            return &s[..i];
        }
    }
    s
}

/// The error for a key written a second time in one section (lane 568, B-1563, D1): `full` is the key as `parse_toml` holds it,
/// `foreign.X.KEY`, `limits.KEY` or a bare key.
fn repeated_key_msg(line: usize, full: &str) -> String {
    match full.strip_prefix("foreign.").and_then(|r| r.split_once('.')) {
        Some((name, key)) => format!("line {}: `{}` of `[foreign.{}]` appears twice", line, key, name),
        None => format!("line {}: `{}` appears twice", line, full),
    }
}

fn parse_toml(text: &str) -> Result<Vec<(String, TomlVal)>, String> {
    let mut out = Vec::new();
    // every full key seen so far; the `foreign.X` section marker is not a key and keeps its own check in `foreign_entry`
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut lines = text.lines().enumerate();
    let mut section = String::new();
    while let Some((n, raw)) = lines.next() {
        let line = strip_comment(raw).trim().to_string();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') && !line.contains('=') {
            // `[limits]` keys come back as `limits.<key>`; `[foreign.X]` keys as `foreign.X.<key>`, after a `foreign.X`
            // marker so that an empty section is still seen (lane 221)
            if let Some(rest) = line.strip_prefix("[foreign").filter(|r| *r == "]" || r.starts_with('.')) {
                let name = rest.strip_prefix('.').and_then(|r| r.strip_suffix(']')).unwrap_or("");
                if !is_ident(name) {
                    return Err(format!("line {}: bad section `{}`: the library name after `foreign.` is one identifier", n + 1, line));
                }
                out.push((format!("foreign.{}", name), TomlVal::Section));
                section = format!("foreign.{}.", name);
                // a header written twice keeps its own error (`foreign_entry`: "section `[foreign.X]` appears twice"): the keys of
                // the second one are not judged against the first one's, so that error is the one the reader reports (lane 568, D1)
                seen.retain(|k| !k.starts_with(&section));
                continue;
            }
            section = match line.as_str() {
                "[limits]" => "limits.".to_string(),
                _ => return Err(format!("line {}: unknown section `{}`", n + 1, line)),
            };
            continue;
        }
        let (k, v) = line.split_once('=').ok_or_else(|| format!("line {}: expected `key = value`", n + 1))?;
        let key = format!("{}{}", section, k.trim());
        if !seen.insert(key.clone()) {
            return Err(repeated_key_msg(n + 1, &key));
        }
        let mut v = v.trim().to_string();
        if v.starts_with('[') {
            while !v.contains(']') {
                let (_, more) = lines
                    .next()
                    .ok_or_else(|| format!("line {}: unterminated list: no `]` closes the value of `{}`", n + 1, key))?;
                v.push(' ');
                v.push_str(strip_comment(more).trim());
            }
        }
        let val = parse_val(&v).ok_or_else(|| match key.strip_prefix("foreign.").and_then(|r| r.strip_suffix(".link")) {
            // an unquoted list element (`link = [1]`) never reaches `foreign_entry`: name the section and the key here (lane 391)
            Some(name) if is_ident(name) => link_value_msg(name),
            _ if key == "stack_mb" => STACK_MB_MSG.to_string(),
            _ => format!("line {}: bad value `{}`", n + 1, v),
        })?;
        out.push((key, val));
    }
    Ok(out)
}

#[derive(Debug, Clone)]
enum TomlVal {
    Str(String),
    Int(i64),
    Bool(bool),
    List(Vec<String>),
    /// A `[foreign.X]` header line (lane 221): the marker that an empty section still leaves.
    Section,
}

/// The scalar value of a size key, if the value is a scalar.
fn size_val(v: &TomlVal) -> Option<Val> {
    match v {
        TomlVal::Str(s) => Some(Val::Str(s.clone())),
        TomlVal::Int(n) => Some(Val::Int(*n)),
        TomlVal::Bool(b) => Some(Val::Bool(*b)),
        TomlVal::List(_) | TomlVal::Section => None,
    }
}

fn parse_val(v: &str) -> Option<TomlVal> {
    let v = v.trim();
    if let Some(inner) = v.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
        let mut items = Vec::new();
        for part in inner.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            items.push(part.strip_prefix('"')?.strip_suffix('"')?.to_string());
        }
        return Some(TomlVal::List(items));
    }
    if let Some(s) = v.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
        return Some(TomlVal::Str(s.to_string()));
    }
    match v {
        "true" => return Some(TomlVal::Bool(true)),
        "false" => return Some(TomlVal::Bool(false)),
        _ => {}
    }
    v.parse::<i64>().ok().map(TomlVal::Int)
}

pub fn parse_manifest(text: &str) -> Result<Manifest, String> {
    let mut m = Manifest::default();
    for (k, v) in parse_toml(text)? {
        match (k.as_str(), v) {
            ("package", TomlVal::Str(s)) => m.name = s,
            ("layer", TomlVal::Int(n)) => m.layer = Some(n),
            ("role", TomlVal::Str(role)) => m.role = Some(role),
            ("role", _) => return Err("manifest key `role` must be a string".to_string()),
            ("pure_domain", TomlVal::Bool(b)) => m.pure_domain = b,
            ("pure_domain", _) => return Err("manifest key `pure_domain` must be true or false".to_string()),
            ("stack_mb", TomlVal::Int(n)) if (1..=1_048_576).contains(&n) => m.stack_mb = Some(n as u32),
            ("stack_mb", _) => return Err(STACK_MB_MSG.to_string()),
            ("depends", TomlVal::List(l)) => m.depends = l,
            ("exposes", TomlVal::List(l)) => m.exposes = l,
            ("shared", TomlVal::List(l)) => m.shared = l,
            ("classified_fields", TomlVal::List(l)) => m.classified_fields = l,
            ("opaque", TomlVal::List(l)) => m.opaque = l,
            ("aggregates", TomlVal::List(l)) => m.aggregates = l,
            ("opaque" | "aggregates", _) => {
                return Err(format!("manifest key `{}` takes a list of names, as in `{} = [\"Account\"]` (R-VIS-6)", k, k));
            }
            (k, v) if k.starts_with("foreign.") => foreign_entry(&mut m.foreign, k, v)?,
            ("limits.max_exposed", TomlVal::Int(n)) if n > 0 => m.max_exposed = Some(n as usize),
            ("limits.max_exposed", _) => {
                return Err("manifest key `limits.max_exposed` must be a positive whole number (the W1501 limit of this package)".to_string())
            }
            ("limits.warn_non_tail_self_call", TomlVal::Bool(b)) => m.warn_non_tail_self_call = b,
            ("limits.warn_non_tail_self_call", _) => {
                return Err("manifest key `limits.warn_non_tail_self_call` must be true or false (the opt-in lint W1612)".to_string())
            }
            ("limits.deny_ctx_dropped", TomlVal::Bool(b)) => m.deny_ctx_dropped = b,
            ("limits.deny_ctx_dropped", _) => {
                return Err("manifest key `limits.deny_ctx_dropped` must be true or false (the lint W1613)".to_string())
            }
            (k, v) => {
                let key = k.strip_prefix("limits.").unwrap_or(k);
                let val = size_val(&v).ok_or_else(|| format!("manifest key `{}` has a bad value", k))?;
                if !SizeLimits::default().apply(key, &val)? {
                    return Err(format!("unknown or mistyped manifest key `{}`", k));
                }
                m.limits.push((key.to_string(), val));
            }
        }
    }
    if m.name.is_empty() {
        return Err("manifest has no `package = \"name\"`".to_string());
    }
    for f in &m.foreign {
        if f.header.is_empty() {
            return Err(format!(
                "`[foreign.{}]` has no `header`: a foreign library names its C header (for example header = \"zlib.h\"), so cc checks each generated prototype against it (DECISIONS 116.183 D7)",
                f.name
            ));
        }
    }
    Ok(m)
}

/// One `foreign.X...` entry of a manifest (lane 221, DECISIONS 116.183 D7): the marker `foreign.X` that a `[foreign.X]`
/// header leaves (its value is `TomlVal::Section`), or a key `foreign.X.KEY` of that section.
fn foreign_entry(libs: &mut Vec<ForeignLib>, k: &str, v: TomlVal) -> Result<(), String> {
    let rest = k.strip_prefix("foreign.").unwrap_or(k);
    let Some((name, key)) = rest.split_once('.') else {
        if !matches!(v, TomlVal::Section) {
            return Err(format!("unknown or mistyped manifest key `{}`", k));
        }
        if libs.iter().any(|l| l.name == rest) {
            return Err(format!("section `[foreign.{}]` appears twice", rest));
        }
        libs.push(ForeignLib { name: rest.to_string(), ..ForeignLib::default() });
        return Ok(());
    };
    let lib = libs.iter_mut().find(|l| l.name == name).ok_or_else(|| format!("unknown or mistyped manifest key `{}`", k))?;
    match (key, v) {
        ("link", TomlVal::Str(s)) => lib.link = link_names(name, vec![s])?,
        ("link", TomlVal::List(l)) => lib.link = link_names(name, l)?,
        ("link", _) => return Err(link_value_msg(name)),
        ("header", TomlVal::Str(s)) => {
            if !valid_header(&s) {
                return Err(format!("`header` of `[foreign.{}]` must be a header path such as \"zlib.h\"", name));
            }
            lib.header = s;
        }
        ("c_sources", TomlVal::List(l)) => {
            if let Some(bad) = l.iter().find(|e| !valid_c_source(e)) {
                return Err(format!("`c_sources` of `[foreign.{}]` lists `{}`: each entry is a .c file inside the package directory", name, bad));
            }
            lib.c_sources = l;
        }
        ("header" | "c_sources", _) => return Err(format!("`{}` of `[foreign.{}]` has a bad value", key, name)),
        (other, _) => return Err(format!("unknown key `{}` in `[foreign.{}]` (it takes `link`, `header` and `c_sources`)", other, name)),
    }
    Ok(())
}

/// The `link` entries of `[foreign.name]`: each one a library name, none repeated, at least one (lane 391).
fn link_names(name: &str, names: Vec<String>) -> Result<Vec<String>, String> {
    if names.is_empty() {
        return Err(format!("`link` of `[foreign.{}]` is an empty list: leave the key out", name));
    }
    for (i, n) in names.iter().enumerate() {
        if !valid_link(n) {
            return Err(format!("`link` of `[foreign.{}]` must be a library name such as \"z\" (passed to cc as -l<name>)", name));
        }
        if names[..i].contains(n) {
            return Err(format!("`link` of `[foreign.{}]` lists `{}` twice", name, n));
        }
    }
    Ok(names)
}

/// The manifest error for a `link` of `[foreign.name]` that is neither a string nor a list of strings (lane 391).
fn link_value_msg(name: &str) -> String {
    format!("`link` of `[foreign.{}]` must be a library name or a list of library names", name)
}

/// A `link` value, passed to cc as `-l<link>`: a library name, never an option (lane 221).
fn valid_link(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('-') && s.chars().all(|c| c.is_ascii_alphanumeric() || "_.+-".contains(c))
}

/// A `header` value: a header path with no whitespace, brackets, quotes or backslashes (lane 221).
fn valid_header(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(|c| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\\'))
}

/// A `c_sources` entry: a `.c` file inside the package directory, relative, with no `..` component (lane 221).
fn valid_c_source(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('/') && s.ends_with(".c") && !s.chars().any(char::is_whitespace) && !s.split('/').any(|p| p == "..")
}

/// Whether `s` is one identifier: an ASCII letter or `_`, then ASCII alphanumerics or `_` (the name in `[foreign.X]`).
fn is_ident(s: &str) -> bool {
    let mut cs = s.chars();
    matches!(cs.next(), Some(c) if c.is_ascii_alphabetic() || c == '_') && cs.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

pub fn parse_limits(text: &str) -> Result<Limits, String> {
    let mut l = Limits::default();
    for (k, v) in parse_toml(text)? {
        if k.starts_with("foreign.") {
            return Err(format!("unknown lint key `{}` (`[foreign.X]` belongs in the package's caiman.toml)", k));
        }
        let key = k.strip_prefix("limits.").unwrap_or(&k);
        if let Some(val) = size_val(&v) {
            if l.size.apply(key, &val)? {
                continue;
            }
        }
        let n = match v {
            TomlVal::Int(n) if n >= 0 => n as usize,
            _ => return Err(format!("lint key `{}` needs a non-negative integer", k)),
        };
        match key {
            "max_exposed" => l.max_exposed = n,
            "max_fn_fan_out" => l.max_fn_fan_out = n,
            "max_pkg_fan_in" => l.max_pkg_fan_in = n,
            "max_pkg_fan_out" => l.max_pkg_fan_out = n,
            "max_pkg_items" => l.max_pkg_items = n,
            _ => return Err(format!("unknown lint key `{}`", k)),
        }
    }
    Ok(l)
}

/// Reads the entry file and everything it imports or includes; returns the world and the lint limits. The reading is
/// the loader's (loader.rs, `load_world`). A world with no manifest anywhere has only the default package, which
/// `analyze` finds nothing to report in.
pub fn load(entry: &str) -> Result<(World, Limits), String> {
    let (world,limits) = crate::loader::load_world(entry)?;
    // Context export has no type-checking stage. Refuse an invalid wiring
    // graph here so it cannot be printed as a verified composition.
    if world.files.iter().any(|f| f.text.contains("@wire")) {
        let loaded = crate::loader::load_program(entry).map_err(|e| e.message())?;
        crate::front_end_loaded(loaded.prog, &loaded.typed).map_err(|errors| errors.join("\n"))?;
    }
    Ok((world,limits))
}

/// The foreign libraries of the packages that own a file of the program, in manifest order, with `c_sources` joined to the
/// manifest's directory when it is known (lane 221; main.rs passes them to cgen and cc).
pub fn foreign_libs(world: &World) -> Vec<ForeignLib> {
    let mut out = Vec::new();
    for m in &world.manifests {
        let Some(f) = world.files.iter().find(|f| f.pkg == m.name) else { continue };
        for lib in &m.foreign {
            let mut lib = lib.clone();
            if let Some(dir) = &f.dir {
                lib.c_sources = lib.c_sources.iter().map(|c| Path::new(dir).join(c).display().to_string()).collect();
            }
            out.push(lib);
        }
    }
    out
}

/// Filters `libs` to only those foreign libraries actually referenced by surviving `@foreign` functions or
/// `@foreign` handles in a pruned `Program`.
pub fn used_foreign_libs(libs: &[ForeignLib], prog: &parser::Program) -> Vec<ForeignLib> {
    let mut used: BTreeSet<&str> = BTreeSet::new();
    for f in &prog.fns {
        if let Some(lib) = f.foreign_lib() {
            used.insert(lib);
        }
    }
    for s in &prog.structs {
        if s.is_handle() {
            if let Some(lib) = s.foreign_lib() {
                used.insert(lib);
            }
        }
    }
    libs.iter().filter(|l| used.contains(l.name.as_str())).cloned().collect()
}

/// The C stack budget in MiB that the manifest of the package owning the entry file (`files[0]`) asks for (lane 393, B-478,
/// DECISIONS 117.393 D5); `None` without a manifest or without the key. A dependency package's `stack_mb` is ignored.
pub fn entry_stack_mb(world: &World) -> Option<u32> {
    let entry = world.files.first()?;
    world.manifests.iter().find(|m| m.name == entry.pkg).and_then(|m| m.stack_mb)
}

/// The cc arguments that link a program's foreign libraries (lane 302, B-856; lane 221, DECISIONS 116.183 D7; FFI_DESIGN.md
/// section 9): the `c_sources` of the `[foreign.X]` sections (de-duplicated), then one `-l<name>` per `link` entry (in manifest
/// order and written order, a flag already present not repeated), then `-lm`
/// (R-FLT-7: sqrt is libm). The sources come after the generated file and the `-l` flags after the sources, so a linker that
/// drops unused libraries (`--as-needed`) still sees each library after its user. `--run-c`, `caiman test` and `caiman bench`
/// all build their cc command from this one list.
pub fn link_args(libs: &[ForeignLib]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for c in libs.iter().flat_map(|l| l.c_sources.iter()) {
        if !out.contains(c) {
            out.push(c.clone());
        }
    }
    let mut links: Vec<String> = Vec::new();
    for l in libs.iter().flat_map(|l| l.link.iter()) {
        let flag = format!("-l{}", l);
        if !links.contains(&flag) {
            links.push(flag);
        }
    }
    out.extend(links);
    out.push("-lm".to_string());
    out
}

/// The directory holding the nearest `caiman-lint.toml` above `canon`.
pub fn lint_dir(canon: &Path) -> Option<String> {
    let mut dir = canon.parent();
    while let Some(d) = dir {
        if d.join(LINT_FILE).is_file() {
            return Some(d.display().to_string());
        }
        dir = d.parent();
    }
    None
}

/// The committed baseline file (lint_size::BASELINE_FILE) in the nearest directory above the entry file.
pub fn find_baseline(canon: &Path) -> Result<Option<Baseline>, String> {
    let mut dir = canon.parent();
    while let Some(d) = dir {
        let cand = d.join(lint_size::BASELINE_FILE);
        if cand.is_file() {
            let text = std::fs::read_to_string(&cand).map_err(|e| format!("cannot read {}: {}", cand.display(), e))?;
            return Baseline::parse(&d.display().to_string(), &text).map(Some).map_err(|e| format!("{}: {}", cand.display(), e));
        }
        dir = d.parent();
    }
    Ok(None)
}

// ---------- analysis ----------

fn type_names(t: &Type, out: &mut Vec<String>) {
    out.push(t.name.clone());
    for a in &t.args {
        type_names(a, out);
    }
}

/// A type or trait by identity (lane 158 review R3): the file that defines it (its module) and its plain name.
type Ident = (usize, String);

/// The identity of the type or trait `name` as file `f` writes it: the module it resolves to, and the plain name (an
/// internal name gives back the name the source writes).
fn identity(world: &World, res: &crate::loader::Resolution, f: usize, name: &str) -> Option<Ident> {
    let name = name.split_once('[').map_or(name, |(base, _)| base);
    res.lookup(world, f, name).map(|m| (m, res.plain(name).to_string()))
}

/// The words of E0602 (R-TRT-2) about the type of an orphan `impl`, and the fix sentence that follows (B-926, lane 460 D3):
/// the package of the type when `identity` found one; "a builtin type" for a builtin name; and for any other name, which
/// `identity` also answers `None` for, that the type is not visible in the file (not imported there, or misspelled).
fn orphan_type_part(type_name: &str, pkg: Option<&String>, lead: &str) -> (String, String) {
    match pkg {
        Some(p) => (format!("{} package `{}`", lead, p), String::new()),
        None if crate::types::builtin_impl_type(type_name) => (format!("{} a builtin type", lead), String::new()),
        None => (
            format!("the type `{}` is not visible in this file (not imported here, or misspelled)", type_name),
            format!("; import the module that defines `{}`, or check the spelling", type_name),
        ),
    }
}

/// An `impl Trait for Type` item of a file (lane 180, lane 158 review R3): its owner, its trait and type as written, the
/// identities of both, and its line in the file.
struct ImplItem {
    owner: Owner,
    path: String,
    line: usize,
    trait_name: String,
    type_name: String,
    trait_id: Option<Ident>,
    type_id: Option<Ident>,
}

/// The package rules of a world: the references are resolved first (`loader::resolve_world`).
pub fn analyze(world: &World, limits: &Limits) -> Analysis {
    analyze_resolved(world, &crate::loader::resolve_world(world), limits)
}

/// The `@foreign(lib: X)` declarations of a file's tokens, as (X, line of the `@`) (lane 221, R-CTX-2). Only `lib:` at
/// depth 1 of the parenthesis group counts; a declaration without `lib:` is left to the checker (E0707).
fn foreign_uses(toks: &[lexer::Token]) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    for i in 0..toks.len() {
        let head = toks[i].tok == Tok::At
            && matches!(toks.get(i + 1).map(|t| &t.tok), Some(Tok::Ident(w)) if w == "foreign")
            && toks.get(i + 2).map(|t| &t.tok) == Some(&Tok::LParen);
        if !head {
            continue;
        }
        let mut depth = 0usize;
        let mut lib = None;
        for j in i + 2..toks.len() {
            match &toks[j].tok {
                Tok::LParen => depth += 1,
                Tok::RParen => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                Tok::Ident(w) if w == "lib" && depth == 1 && lib.is_none() => {
                    if let (Some(Tok::Colon), Some(Tok::Ident(x))) = (toks.get(j + 1).map(|t| &t.tok), toks.get(j + 2).map(|t| &t.tok)) {
                        lib = Some(x.clone());
                    }
                }
                _ => {}
            }
        }
        if let Some(x) = lib {
            out.push((x, toks[i].line));
        }
    }
    out
}

/// The restricted intrinsics, in one list (lane 342 D4; lane 351, DECISIONS 117.351 D1 c): the raw unwrap of `Classified[T]` and
/// the refusing send of the audited reveal (D2). Only std/classified.cm of the toolchain's std may name them.
pub(crate) const RESTRICTED_INTRINSICS: &[&str] = &["__cls_unwrap", "__cls_audit_send"];

/// Whether a file is `classified.cm` of package `std`, the one file that may name a restricted intrinsic. Since lane 351 (D1 b)
/// the loader refuses a manifest that says `package = "std"` outside the toolchain's std root (E1501), so a loaded file of
/// package std is a file under that root; the in-memory worlds of the Rust tests keep this package-name test.
fn is_classified_cm(f: &SrcFile) -> bool {
    f.pkg == "std" && std::path::Path::new(&f.path).file_name().is_some_and(|n| n == "classified.cm")
}

/// Lane 572 (DECISIONS 117.572 D1): a name that starts with two underscores is reserved for the code the compiler writes (`__unit`,
/// `__bench`, `__unit_<id>`, `__f`, `__key`, ...). A name with one underscore (`_`, `_x`) or `__` inside it (`a__b`) is ordinary.
/// The two restricted intrinsics are reserved too, but keep their own text and their std/classified.cm exception.
fn is_reserved_name(w: &str) -> bool {
    w.starts_with("__")
}

fn is_ctx_intrinsic(w: &str) -> bool {
    w.starts_with("__rt_ctx_") || w.starts_with("__rt_drain_")
}

fn is_syncx_intrinsic(w: &str) -> bool {
    w.starts_with("__syncx_")
}

/// The package rules on a resolved world (`res` is `loader::resolve_world(world)`). A reference is a resolved use of an
/// item of another module, so a package may define a name that another package defines (design 4.1, 4.2).
pub fn analyze_resolved(world: &World, res: &crate::loader::Resolution, limits: &Limits) -> Analysis {
    let mut a = Analysis::default();
    let mut manifests: BTreeMap<String, &Manifest> = BTreeMap::new();
    for m in &world.manifests {
        manifests.insert(m.name.clone(), m);
    }
    let highest = world.manifests.iter().filter_map(|m| m.layer).max();
    for (file, prog) in world.files.iter().zip(&res.progs) {
        let (Some(m), Some(p)) = (manifests.get(&file.pkg), prog) else { continue };
        if matches!(m.role.as_deref(), Some("app" | "test")) || file.path.ends_with("_t.cm")
            || (m.role.is_none() && m.layer.is_some() && m.layer == highest) { continue; }
        for f in &p.fns {
            if f.attrs.iter().any(|a| matches!(a.name.as_str(), "wire_root" | "wire_test")) {
                a.errors.push(format!("error[E1504]: wiring root `{}` belongs in an application or test package at line {}", f.name, f.line));
            }
        }
    }
    match crate::wirelower::evidence(res.progs.iter().flatten().flat_map(|p| &p.fns)) {
        Ok(rows) => a.wiring = rows,
        Err(e) => a.errors.push(e),
    }
    // Items per package (the plain names of each file's resolved items); signatures kept for the exposed-signature check.
    let mut items: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut sigs: Vec<(usize, String, usize, Vec<String>)> = Vec::new(); // file, item, in-file line, type names
    let mut bound_sigs: Vec<(usize, String, usize, Vec<String>)> = Vec::new(); // B-1345: generic fn trait bounds
    // Lane 180 (B-657, R-TRT-10) and lane 158 review R3: the sealed traits by identity, each owned by the package and the
    // manifest directory of its file; the impls with their trait and type by identity; the type arms of each `match`
    // (qualifier and variant as the resolved program writes them, with the file) and a catch-all flag; and the enum
    // variant names of the program. All come from the parsed files: `load_program` reports a file that does not parse first.
    let mut sealed_defs: BTreeMap<Ident, Owner> = BTreeMap::new();
    let mut impls: Vec<ImplItem> = Vec::new();
    let mut arms: Vec<(Owner, usize, String, Vec<(String, String)>, bool, usize)> = Vec::new(); // owner, file, path, (qualifier, name), catch-all, line
    let mut enum_variants: Vec<(Ident, BTreeSet<String>)> = Vec::new(); // lane 239 (R-RES-6): with the identity of the enum
    let mut error_enums: BTreeSet<Ident> = BTreeSet::new(); // the types with an `impl Error for X`, by identity (lane 239, R-RES-6)
    let mut error_impls: Vec<(Owner, String, usize, String, Option<Ident>)> = Vec::new(); // `impl Error for X`: owner, path, line, X, identity of X
    // The traits of each file: a trait is not a type of the exposed-signature rule (E1505), as it was not before the
    // references were resolved (`dyn Shape` in a signature is not a foreign type).
    let mut trait_items: BTreeSet<(usize, String)> = BTreeSet::new();
    // Lane 539 (D4, D5): the structs and enums of the program by identity, each with its internal name, its line in its file and the
    // types of each field (a struct) or payload (an enum, labelled by the variant).
    let mut adts: BTreeMap<Ident, (String, usize, Vec<(String, Vec<Type>)>)> = BTreeMap::new();
    for (fi, f) in world.files.iter().enumerate() {
        let owner: Owner = (f.pkg.clone(), f.dir.clone());
        a.pkgs.entry(f.pkg.clone()).or_default().files.push(f.path.clone());
        items.entry(f.pkg.clone()).or_default();
        for n in &res.defs[fi] {
            items.entry(f.pkg.clone()).or_default().insert(n.clone());
        }
        let Some(prog) = &res.progs[fi] else { continue };
        for t in prog.traits.iter().filter(|t| t.sealed) {
            sealed_defs.entry((fi, res.plain(&t.name).to_string())).or_insert_with(|| owner.clone());
        }
        for ti in &prog.trait_impls {
            impls.push(ImplItem {
                owner: owner.clone(),
                path: f.path.clone(),
                line: ti.line.saturating_sub(f.base),
                trait_name: res.plain(&ti.trait_name).to_string(),
                type_name: res.plain(&ti.type_name).to_string(),
                trait_id: identity(world, res, fi, &ti.trait_name),
                type_id: identity(world, res, fi, &ti.type_name),
            });
        }
        for t in &prog.traits {
            trait_items.insert((fi, res.plain(&t.name).to_string()));
        }
        for e in &prog.enums {
            enum_variants.push(((fi, res.plain(&e.name).to_string()), e.variants.iter().map(|(v, _)| v.clone()).collect()));
        }
        error_enums.extend(prog.impls.iter().filter_map(|ei| identity(world, res, fi, &ei.type_name)));
        error_impls.extend(prog.impls.iter().map(|ei| {
            (owner.clone(), f.path.clone(), ei.line.saturating_sub(f.base), res.plain(&ei.type_name).to_string(), identity(world, res, fi, &ei.type_name))
        }));
        // The arms of the program are read from a copy: the visitor rewrites. The names are as the resolved program writes
        // them (an internal name for a renamed struct or trait); `identity` resolves them in this file.
        struct Matches<'a> {
            owner: &'a Owner,
            file: usize,
            path: &'a str,
            base: usize,
            out: &'a mut Vec<(Owner, usize, String, Vec<(String, String)>, bool, usize)>,
        }
        impl crate::testlower::Visit for Matches<'_> {
            fn expr(&mut self, e: &mut parser::Expr) {
                fn flatten_or<'a>(p: &'a parser::Pat, out: &mut Vec<&'a parser::Pat>) {
                    match p {
                        parser::Pat::Or(alts) => {
                            for alt in alts {
                                flatten_or(alt, out);
                            }
                        }
                        other => out.push(other),
                    }
                }
                fn collect_groups(
                    pats: &[&parser::Pat],
                    outer_catch_all: bool,
                    line: usize,
                    owner: &Owner,
                    file: usize,
                    path: &str,
                    out: &mut Vec<(Owner, usize, String, Vec<(String, String)>, bool, usize)>,
                ) {
                    let mut flat: Vec<&parser::Pat> = Vec::new();
                    for p in pats {
                        flatten_or(p, &mut flat);
                    }
                    let catch_all = outer_catch_all
                        || flat.iter().any(|p| matches!(p, parser::Pat::Wild | parser::Pat::Bind(_)));
                    let mut pairs: Vec<(String, String)> = Vec::new();
                    let mut nested_ctors: Vec<(String, String, usize)> = Vec::new();
                    for p in &flat {
                        match p {
                            parser::Pat::Variant { ty, name, .. } => pairs.push((ty.clone(), name.clone())),
                            parser::Pat::Nest { ty, name, subs } => {
                                pairs.push((ty.clone(), name.clone()));
                                if let Some(entry) = nested_ctors.iter_mut().find(|(t, n, _)| t == ty && n == name) {
                                    entry.2 = entry.2.max(subs.len());
                                } else {
                                    nested_ctors.push((ty.clone(), name.clone(), subs.len()));
                                }
                            }
                            _ => {}
                        }
                    }
                    if !pairs.is_empty() {
                        out.push((owner.clone(), file, path.to_string(), pairs, catch_all, line));
                    }
                    for (cty, cname, max_len) in nested_ctors {
                        for idx in 0..max_len {
                            let mut slot_pats: Vec<&parser::Pat> = Vec::new();
                            let mut slot_catch_all = catch_all;
                            for p in &flat {
                                match p {
                                    parser::Pat::Nest { ty, name, subs } if ty == &cty && name == &cname => {
                                        if let Some(sub) = subs.get(idx) {
                                            slot_pats.push(sub);
                                        }
                                    }
                                    parser::Pat::Variant { ty, name, binds }
                                        if ty == &cty && name == &cname && idx < binds.len() =>
                                    {
                                        slot_catch_all = true;
                                    }
                                    _ => {}
                                }
                            }
                            if !slot_pats.is_empty() {
                                collect_groups(&slot_pats, slot_catch_all, line, owner, file, path, out);
                            }
                        }
                    }
                }
                if let parser::ExprKind::Match { arms, .. } = &e.kind {
                    let pats: Vec<&parser::Pat> = arms.iter().map(|a| &a.pat).collect();
                    let line = e.line.saturating_sub(self.base);
                    collect_groups(&pats, false, line, self.owner, self.file, self.path, self.out);
                }
            }
        }
        let mut copy = prog.clone();
        let mut m = Matches { owner: &owner, file: fi, path: &f.path, base: f.base, out: &mut arms };
        for d in copy.fns.iter_mut() {
            crate::testlower::walk_block(&mut d.body, &mut m);
        }
        for t in copy.tests.iter_mut() {
            crate::testlower::walk_block(&mut t.body, &mut m);
        }
        // Signatures of the plain items: functions, structs, enums and statics (a derived fn name is no item).
        let in_file = |line: usize| line.saturating_sub(f.base);
        let plain_item = |n: &str| res.defs[fi].contains(res.plain(n)).then(|| res.plain(n).to_string());
        for d in &prog.fns {
            if let Some(name) = plain_item(&d.name) {
                let mut tys = Vec::new();
                for p in &d.params {
                    type_names(&p.ty, &mut tys);
                }
                if let Some(r) = &d.ret {
                    type_names(r, &mut tys);
                }
                sigs.push((fi, name.clone(), in_file(d.line), tys));
                if !d.tparams.is_empty() {
                    let bounds: Vec<String> = d.tparams.iter().flat_map(|tp| tp.bounds.iter().cloned()).collect();
                    if !bounds.is_empty() {
                        bound_sigs.push((fi, name, in_file(d.line), bounds));
                    }
                }
            }
        }
        for s in &prog.structs {
            if let Some(name) = plain_item(&s.name) {
                let mut tys = Vec::new();
                for (_, t) in &s.fields {
                    type_names(t, &mut tys);
                }
                adts.insert((fi, name.clone()), (s.name.clone(), in_file(s.line), s.fields.iter().map(|(n, t)| (n.clone(), vec![t.clone()])).collect()));
                sigs.push((fi, name, in_file(s.line), tys));
            }
        }
        for e in &prog.enums {
            if let Some(name) = plain_item(&e.name) {
                let mut tys = Vec::new();
                for (_, ts) in &e.variants {
                    for t in ts {
                        type_names(t, &mut tys);
                    }
                }
                adts.insert((fi, name.clone()), (e.name.clone(), in_file(e.line), e.variants.clone()));
                sigs.push((fi, name, in_file(e.line), tys));
            }
        }
        for s in &prog.statics {
            if let Some(name) = plain_item(&s.name) {
                sigs.push((fi, name, in_file(s.line), vec![]));
            }
        }
        // Lane 447 (B-867, D1): the method signatures of a trait and the function type of a registry, as for a function. The
        // trait is the item of each method's entry; the registry's key is `Int` and names no type.
        for t in &prog.traits {
            if let Some(name) = plain_item(&t.name) {
                for m in &t.methods {
                    let mut tys = Vec::new();
                    for p in &m.params {
                        type_names(&p.ty, &mut tys);
                    }
                    if let Some(r) = &m.ret {
                        type_names(r, &mut tys);
                    }
                    sigs.push((fi, name.clone(), in_file(m.line), tys));
                }
            }
        }
        for r in &prog.registries {
            if let Some(name) = plain_item(&r.name) {
                let mut tys = Vec::new();
                for p in &r.params {
                    type_names(p, &mut tys);
                }
                type_names(&r.ret, &mut tys);
                sigs.push((fi, name, in_file(r.line), tys));
            }
        }
    }
    // Exposed sets and package info.
    let mut exposed: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (p, its) in &items {
        let ex: BTreeSet<String> = match manifests.get(p) {
            Some(m) if m.exposes.iter().any(|e| e == "*") => its.clone(),
            // Lane 539 (D4): a listed type is an exposed name, counted once.
            Some(m) => m.exposes.iter().chain(&m.opaque).chain(&m.aggregates).cloned().collect(),
            None => its.clone(), // the default package exposes everything and is not checked
        };
        let info = a.pkgs.entry(p.clone()).or_default();
        info.items = its.len();
        info.exposed = ex.len();
        info.declared = manifests.contains_key(p);
        info.layer = manifests.get(p).and_then(|m| m.layer);
        info.depends = manifests.get(p).map(|m| m.depends.clone()).unwrap_or_default();
        exposed.insert(p.clone(), ex);
    }
    // E1506 / E1507: manifest hygiene.
    for m in &world.manifests {
        let its = items.get(&m.name).cloned().unwrap_or_default();
        let loaded = items.contains_key(&m.name); // a sibling package with no included file has no items to check
        for e in &m.exposes {
            if loaded && e != "*" && !its.contains(e) {
                a.errors.push(format!("error[E1506]: package `{}` exposes `{}`, which it does not define", m.name, e));
            }
        }
        // Lane 539 (D4) and B-1966: a name in `opaque` or `aggregates` is a struct or enum that the package defines
        // (either in a loaded file or in an unloaded `.cm` file belonging directly to the package's manifest directory).
        let mut unloaded_adts: Option<BTreeSet<String>> = None;
        for (key, list) in [("opaque", &m.opaque), ("aggregates", &m.aggregates)] {
            for e in list {
                let mut is_type = adts.keys().any(|(fi, n)| n == e && world.files[*fi].pkg == m.name);
                if loaded && !is_type {
                    let extra = unloaded_adts.get_or_insert_with(|| {
                        let Some(dir) = world.files.iter().find(|f| f.pkg == m.name).and_then(|f| f.dir.as_deref()) else {
                            return BTreeSet::new();
                        };
                        let loaded_paths: BTreeSet<PathBuf> = world
                            .files
                            .iter()
                            .filter(|f| f.pkg == m.name)
                            .map(|f| std::fs::canonicalize(&f.path).unwrap_or_else(|_| PathBuf::from(&f.path)))
                            .collect();
                        crate::loader::unloaded_pkg_adts(Path::new(dir), &loaded_paths)
                    });
                    is_type = extra.contains(e);
                }
                if loaded && !is_type {
                    a.errors.push(format!("error[E1506]: package `{}` lists `{}` in `{}`, which is not a struct or enum it defines", m.name, e, key));
                }
            }
        }
        // B-1255: every field name listed in `classified_fields` must appear on a struct defined by the package
        // (either in a loaded file or in an unloaded `.cm` file belonging directly to the package's manifest directory).
        if loaded && !m.classified_fields.is_empty() {
            let mut struct_fields: BTreeSet<String> = world
                .files
                .iter()
                .enumerate()
                .filter(|(_, f)| f.pkg == m.name)
                .filter_map(|(fi, _)| res.progs[fi].as_ref())
                .flat_map(|p| p.structs.iter())
                .flat_map(|s| s.fields.iter().map(|(field, _)| field.clone()))
                .collect();
            if m.classified_fields.iter().any(|cf| !struct_fields.contains(cf)) {
                if let Some(dir) = world.files.iter().find(|f| f.pkg == m.name).and_then(|f| f.dir.as_deref()) {
                    let loaded_paths: BTreeSet<PathBuf> = world
                        .files
                        .iter()
                        .filter(|f| f.pkg == m.name)
                        .map(|f| std::fs::canonicalize(&f.path).unwrap_or_else(|_| PathBuf::from(&f.path)))
                        .collect();
                    struct_fields.extend(crate::loader::unloaded_pkg_struct_fields(Path::new(dir), &loaded_paths));
                }
                for cf in &m.classified_fields {
                    if !struct_fields.contains(cf) {
                        a.errors.push(format!(
                            "error[E1506]: package `{}` lists `{}` in `classified_fields`, which no struct it defines has as a field",
                            m.name, cf
                        ));
                    }
                }
            }
        }
        for d in &m.depends {
            if !manifests.contains_key(d) && d != DEFAULT_PKG {
                a.errors.push(format!("error[E1507]: package `{}` depends on `{}`, which is not a declared package", m.name, d));
            }
        }
    }
    // References between packages (E1501, E1502), on the resolved uses (design 4.2).
    let mut e1502_done: BTreeSet<(String, String)> = BTreeSet::new();
    let mut e1501_done: BTreeSet<(String, String)> = BTreeSet::new();
    for r in &res.refs {
        let pf = &world.files[r.file].pkg;
        let q = &world.files[r.def_file].pkg;
        if pf == q {
            continue;
        }
        a.used.entry((pf.clone(), q.clone())).or_default().insert(r.item.clone());
        let Some(m) = manifests.get(pf) else { continue }; // the default package is unchecked
        let line = r.line.saturating_sub(world.files[r.file].base);
        let path = &world.files[r.file].path;
        let std_to_ctx = pf == "std" && q == "ctx" && manifests.contains_key("ctx");
        if !m.depends.contains(q) && !std_to_ctx {
            if e1502_done.insert((pf.clone(), q.clone())) {
                a.errors.push(format!("error[E1502]: package `{}` uses `{}` from package `{}`, which is not in its `depends` at line {} of {}", pf, r.item, q, line, path));
            }
        } else if manifests.contains_key(q) && !exposed.get(q).is_some_and(|e| e.contains(&r.item)) && e1501_done.insert((pf.clone(), r.item.clone())) {
            a.errors.push(format!("error[E1501]: `{}` is not exposed by package `{}` (used from package `{}`) at line {} of {}", r.item, q, pf, line, path));
        }
    }
    // E1502 on an import (design 4.1): an imported file of a package its `depends` does not list. An import on line 0 is
    // a model import of an in-memory world (the tests' worlds), which no directive writes.
    for f in &world.files {
        let Some(m) = manifests.get(&f.pkg) else { continue };
        for imp in f.imports.iter().filter(|i| i.line > 0) {
            let q = &world.files[imp.file].pkg;
            let std_to_ctx = f.pkg == "std" && q == "ctx" && manifests.contains_key("ctx");
            if *q != f.pkg && !m.depends.contains(q) && !std_to_ctx && e1502_done.insert((f.pkg.clone(), q.clone())) {
                a.errors.push(format!("error[E1502]: package `{}` imports `{}` from package `{}`, which is not in its `depends` at line {} of {}", f.pkg, imp.path, q, imp.line, f.path));
            }
        }
    }
    // Lane 221 (DECISIONS 116.183 D4, R-CTX-2): a `@foreign(lib: X)` needs a `[foreign.X]` section in the manifest of its
    // package. The default package has no manifest and declares no foreign library, so it may not declare one. Every file
    // is checked, the default package's too.
    // B-1000: a `with Foreign[X]` clause on a function, trait method, or registry is also checked against `[foreign.X]`
    // sections in the package's own manifest or its transitive `depends` (or any loaded manifest when `main` imports a
    // package; standalone default-package files with no manifests remain unchecked).
    // Train T21: lane 158's rules read the parsed files, so each file's text is lexed here for the declarations.
    for (fi, f) in world.files.iter().enumerate() {
        let Ok(toks) = lexer::lex(&f.text) else { continue };
        // Lane 342 (D4): the raw unwrap of a Classified wrapper is written in std/classified.cm and nowhere else. Any use of the
        // name (a call, the name as a value, a function of that name) in another file is E1501, the default package's too.
        // Lane 572 (DECISIONS 117.572 D1): every other name that starts with `__` is reserved for the code the compiler writes
        // and is E1501 in every file, std/classified.cm included. Generated code is built as syntax trees and never passes here.
        for t in &toks {
            if let Tok::Ident(w) = &t.tok {
                if RESTRICTED_INTRINSICS.contains(&w.as_str()) {
                    if !is_classified_cm(f) {
                        a.errors.push(format!(
                            "error[E1501]: {} is only available inside package std; use cls_reveal_str or cls_reveal_int at line {} of {}",
                            w, t.line, f.path
                        ));
                    }
                } else if (is_ctx_intrinsic(w) && f.pkg == "ctx") || (is_syncx_intrinsic(w) && f.pkg == "syncx") {
                    // Runtime intrinsics gated solely to std/ctx and std/syncx.
                } else if is_reserved_name(w) {
                    a.errors.push(format!(
                        "error[E1501]: `{}` is reserved for the code the compiler writes: a source file may not use a name that starts with `__` at line {} of {}",
                        w, t.line, f.path
                    ));
                }
            }
        }
        let mut reported_attr_libs: BTreeSet<String> = BTreeSet::new();
        for (lib, line) in foreign_uses(&toks) {
            if f.pkg == DEFAULT_PKG {
                reported_attr_libs.insert(lib.clone());
                a.errors.push(format!(
                    "error[E1502]: `@foreign(lib: {})` in the default package `main`: only a package whose `caiman.toml` declares `[foreign.{}]` may declare foreign functions (R-CTX-2) at line {} of {}",
                    lib, lib, line, f.path
                ));
            } else if !manifests.get(&f.pkg).is_some_and(|m| m.foreign.iter().any(|l| l.name == lib)) {
                reported_attr_libs.insert(lib.clone());
                a.errors.push(format!(
                    "error[E1502]: package `{}` uses the foreign library `{}`, which its manifest does not declare: add a `[foreign.{}]` section to its `caiman.toml` (R-CTX-2) at line {} of {}",
                    f.pkg, lib, lib, line, f.path
                ));
            }
        }
        if f.pkg == DEFAULT_PKG && world.manifests.is_empty() {
            continue;
        }
        let allowed_foreign: BTreeSet<String> = if f.pkg == DEFAULT_PKG {
            world.manifests.iter().flat_map(|m| m.foreign.iter().map(|l| l.name.clone())).collect()
        } else {
            let mut libs = BTreeSet::new();
            let mut seen = BTreeSet::new();
            let mut queue = vec![f.pkg.as_str()];
            while let Some(p) = queue.pop() {
                if !seen.insert(p) {
                    continue;
                }
                if let Some(m) = manifests.get(p) {
                    for l in &m.foreign {
                        libs.insert(l.name.clone());
                    }
                    for d in &m.depends {
                        queue.push(d.as_str());
                    }
                }
            }
            libs
        };
        if let Some(prog) = &res.progs[fi] {
            let mut seen_with: BTreeSet<(usize, String)> = BTreeSet::new();
            let mut check_effs = |effs: &[String], vline: usize| {
                let in_line = vline.saturating_sub(f.base);
                for e in effs {
                    if !crate::checker::is_foreign_effect(e) {
                        continue;
                    }
                    let Some(lib) = e.strip_prefix("Foreign[").and_then(|s| s.strip_suffix(']')) else { continue };
                    if allowed_foreign.contains(lib) || reported_attr_libs.contains(lib) {
                        continue;
                    }
                    if !seen_with.insert((in_line, lib.to_string())) {
                        continue;
                    }
                    if f.pkg == DEFAULT_PKG {
                        a.errors.push(format!(
                            "error[E1502]: `with Foreign[{}]` in the default package `main` names a foreign library not declared by any loaded package manifest (R-CTX-2) at line {} of {}",
                            lib, in_line, f.path
                        ));
                    } else {
                        a.errors.push(format!(
                            "error[E1502]: package `{}` uses `Foreign[{}]` in a `with` clause, which neither its manifest nor its `depends` declare: add a `[foreign.{}]` section to its `caiman.toml` (R-CTX-2) at line {} of {}",
                            f.pkg, lib, lib, in_line, f.path
                        ));
                    }
                }
            };
            for func in &prog.fns {
                if let Some(effs) = &func.effects {
                    check_effs(effs, func.line);
                }
            }
            for tr in &prog.traits {
                for m in &tr.methods {
                    if let Some(effs) = &m.effects {
                        check_effs(effs, m.line);
                    }
                }
            }
            for reg in &prog.registries {
                check_effs(&reg.effects, reg.line);
            }
        }
    }
    // Lane 342 (D7, R-DER-7): in a package whose manifest lists `classified_fields`, a struct field of a listed name must have a
    // `Classified[...]` type, so a decode target (or any record) cannot hold such a value as a plain `Int` or `Str`. A package
    // without the key has no registry, and the default package has no manifest. A policy violation reuses E1401.
    for (fi, f) in world.files.iter().enumerate() {
        let Some(m) = manifests.get(&f.pkg).filter(|m| !m.classified_fields.is_empty()) else { continue };
        let Some(prog) = &res.progs[fi] else { continue };
        for st in &prog.structs {
            for (field, ty) in &st.fields {
                if m.classified_fields.iter().any(|n| n == field) && !(ty.name == "Classified" && ty.args.len() == 1) {
                    a.errors.push(format!(
                        "error[E1401]: field `{}` of `{}` is listed in `classified_fields` of the manifest caiman.toml of package `{}`, so its type must be `Classified[Int]` or `Classified[Str]`, found `{}` at line {} of {}",
                        field,
                        res.plain(&st.name),
                        f.pkg,
                        crate::mir_hir::show_ty(ty),
                        st.line.saturating_sub(f.base),
                        f.path
                    ));
                }
            }
        }
    }
    // E0608 (lane 180, B-657, R-TRT-10, review 2026-10-21): a sealed trait is implemented only by its owner (the package
    // and the manifest directory that declare it), and only for types of that package. Both are compared by identity
    // (lane 158 review R3): the trait and the type of an impl are the modules they resolve to in the impl's file.
    for im in &impls {
        let Some(to) = im.trait_id.as_ref().and_then(|tr| sealed_defs.get(tr)) else { continue };
        let (io, path, line) = (&im.owner, &im.path, im.line);
        let (tr, ty) = (&im.trait_name, &im.type_name);
        if !(manifests.contains_key(&io.0) || manifests.contains_key(&to.0)) {
            continue;
        }
        if io != to {
            let place = if io.0 == to.0 {
                format!("package `{}` at directory `{}`", io.0, io.1.as_deref().unwrap_or("(none)"))
            } else {
                format!("package `{}`", io.0)
            };
            let owner_of_trait = if io.0 == to.0 {
                format!("package `{}` at directory `{}`", to.0, to.1.as_deref().unwrap_or("(none)"))
            } else {
                format!("package `{}`", to.0)
            };
            a.errors.push(format!(
                "error[E0608]: `impl {} for {}` is in {}, but sealed trait `{}` belongs to {}; only that owner may implement it (R-TRT-10) at line {} of {}",
                tr, ty, place, tr, owner_of_trait, line, path
            ));
        }
        if let Some((tm, _)) = &im.type_id {
            let q = &world.files[*tm].pkg;
            if q != &io.0 {
                a.errors.push(format!(
                    "error[E0608]: `impl {} for {}` at line {} of {}: the implementing type '{}' belongs to package '{}'; a sealed trait's implementors must be types of its own package '{}' (R-TRT-10)",
                    tr, ty, line, path, ty, q, to.0
                ));
            }
        }
    }
    // E0602 (lane 239, F4, R-TRT-2): the orphan rule. An `impl` of a package with a manifest is allowed only in the package
    // that defines the trait or in the one that defines the type; a builtin type belongs to no package. A sealed trait is
    // E0608's, a trait that does not resolve is the checker's, and the default package is not checked. `impl Error for X`
    // is an impl of the builtin `Error`, so X must be of the impl's package.
    for im in &impls {
        let Some(tr) = im.trait_id.as_ref().filter(|tr| !sealed_defs.contains_key(*tr)) else { continue };
        let ip = &im.owner.0;
        let (tp, yp) = (&world.files[tr.0].pkg, im.type_id.as_ref().map(|(m, _)| &world.files[*m].pkg));
        if manifests.contains_key(ip) && tp != ip && yp != Some(ip) {
            let (ty_part, fix) = orphan_type_part(&im.type_name, yp, "the type to");
            a.errors.push(format!(
                "error[E0602]: `impl {} for {}` in package `{}` is an orphan: the trait belongs to package `{}` and {}; an impl is allowed only in the package of the trait or of the type (R-TRT-2){} at line {} of {}",
                im.trait_name, im.type_name, ip, tp, ty_part, fix, im.line, im.path
            ));
        }
    }
    for (owner, path, line, ty, type_id) in &error_impls {
        let ip = &owner.0;
        let yp = type_id.as_ref().map(|(m, _)| &world.files[*m].pkg);
        if manifests.contains_key(ip) && yp != Some(ip) {
            let (ty_part, fix) = orphan_type_part(ty, yp, "the type belongs to");
            a.errors.push(format!(
                "error[E0602]: `impl Error for {}` in package `{}` is an orphan: the trait `Error` is builtin and {}; an impl is allowed only in the package of the trait or of the type (R-TRT-2){} at line {} of {}",
                ty, ip, ty_part, fix, line, path
            ));
        }
    }
    for (io, fi, path, pairs, catch_all, line) in &arms {
        if *catch_all || !manifests.contains_key(&io.0) {
            continue;
        }
        if enum_variants.iter().any(|(_, vs)| pairs.iter().all(|(_, n)| vs.contains(res.plain(n)))) {
            continue; // the arms name the variants of one enum of this program, not of a sealed trait
        }
        // An arm is unqualified, or qualified by a sealed trait of this file's view (`Shape::Circle(c)`): its struct is
        // the identity the arm resolves to in this file.
        let mut arm_types: Vec<Ident> = Vec::new();
        for (q, n) in pairs {
            let sealed_trait = !q.is_empty() && identity(world, res, *fi, q).is_some_and(|tr| sealed_defs.contains_key(&tr));
            if q.is_empty() || sealed_trait {
                arm_types.extend(identity(world, res, *fi, n));
            }
        }
        let foreign = impls.iter().any(|im| {
            let (Some(ty), Some(tr)) = (&im.type_id, &im.trait_id) else { return false };
            arm_types.contains(ty) && sealed_defs.get(tr).is_some_and(|to| to != io && im.owner == *to)
        });
        if foreign {
            a.errors.push(format!(
                "error[E1407]: non-exhaustive `match` on a `dyn` of a sealed trait of another package: end it with `_`, since that package may add an implementor (R-TRT-10) at line {} of {}",
                line, path
            ));
        }
    }
    // E0506 (lane 239, F4, R-RES-6): an error enum is non-exhaustive outside its package, as its owner may add a variant. A
    // `match` of a package with a manifest that has no `_` and names the variants of an error enum (`impl Error for E`) of
    // another package is rejected even when it lists them all (E1407 reports the missing ones). The enum is the one a
    // qualified arm names, or else the only enum of the program that has every arm name as a variant; the default package
    // is not checked. A match whose bare arm names a top-level item (a type arm) is skipped.
    for (io, fi, path, pairs, catch_all, line) in &arms {
        if *catch_all || !manifests.contains_key(&io.0) {
            continue;
        }
        // A bare arm name that is a top-level item of the program (a struct: a type arm of a `dyn` match) is not a variant;
        // such a match is not this check's (review B1, lane 239). Conservative: a variant that shares a name with an item is
        // not checked either.
        if pairs.iter().any(|(q, n)| q.is_empty() && res.defs.iter().any(|d| d.contains(res.plain(n)))) {
            continue;
        }
        let named = |id: &Ident, vs: &BTreeSet<String>| {
            pairs.iter().all(|(q, n)| vs.contains(res.plain(n)) && (q.is_empty() || identity(world, res, *fi, q).as_ref() == Some(id)))
        };
        let found: Vec<&Ident> = enum_variants.iter().filter(|(id, vs)| named(id, vs)).map(|(id, _)| id).collect();
        if let [e] = found.as_slice() {
            if error_enums.contains(*e) && world.files[e.0].pkg != io.0 {
                a.errors.push(format!(
                    "error[E0506]: non-exhaustive `match` on the error enum `{}` of package `{}`: end it with `_`, since that package may add a variant (R-RES-6) at line {} of {}",
                    e.1, world.files[e.0].pkg, line, path
                ));
            }
        }
    }
    // E1503: cycle in the declared dependency graph.
    let graph: BTreeMap<&str, Vec<&str>> = manifests
        .iter()
        .map(|(n, m)| (n.as_str(), m.depends.iter().map(String::as_str).filter(|d| manifests.contains_key(*d)).collect()))
        .collect();
    if let Some(cycle) = find_cycle(&graph) {
        a.errors.push(format!("error[E1503]: dependency cycle between packages: {}", cycle.join(" -> ")));
    }
    // E1504: layer violation (a package depends only on strictly lower layers when both declare one).
    for m in &world.manifests {
        let Some(l) = m.layer else { continue };
        for d in &m.depends {
            if let Some(dl) = manifests.get(d).and_then(|x| x.layer) {
                if dl >= l {
                    a.errors.push(format!(
                        "error[E1504]: package `{}` (layer {}) depends on `{}` (layer {}); a package may depend only on a lower layer",
                        m.name, l, d, dl
                    ));
                }
            }
        }
    }
    // E1505 (design 4.2): a foreign type in the signature of an exposed item (anti-corruption rule), and a type of its
    // own package that the package does not expose. The type of a name is the module the file sees for it.
    for (fi, item, line, tys) in &sigs {
        let f = &world.files[*fi];
        let pkg = &f.pkg;
        let Some(m) = manifests.get(pkg) else { continue };
        if !exposed[pkg].contains(item) {
            continue;
        }
        let mut reported = BTreeSet::new();
        for t in tys {
            let Some(mo) = res.lookup(world, *fi, t) else { continue };
            let shown = res.plain(t);
            if trait_items.contains(&(mo, shown.to_string())) {
                continue;
            }
            let q = &world.files[mo].pkg;
            let std_to_ctx = pkg == "std" && q == "ctx" && manifests.contains_key("ctx");
            if q != pkg && !std_to_ctx && !m.shared.contains(q) && reported.insert(t.clone()) {
                a.errors.push(format!(
                    "error[E1505]: exposed item `{}` of package `{}` has the type `{}` of package `{}` in its signature; translate at the boundary or list `{}` in `shared` at line {} of {}",
                    item, pkg, shown, q, q, line, f.path
                ));
            } else if q == pkg && !m.exposes.iter().any(|e| e == "*") && !exposed[pkg].contains(shown) && reported.insert(t.clone()) {
                a.errors.push(format!(
                    "error[E1505]: exposed item `{}` of package `{}` has the type `{}` in its signature, which `{}` does not expose; list `{}` in `exposes` at line {} of {}",
                    item, pkg, shown, pkg, shown, line, f.path
                ));
            }
        }
    }
    // B-1345: an exposed generic function with a bound on a private trait of its own package is E1505.
    for (fi, item, line, bounds) in &bound_sigs {
        let f = &world.files[*fi];
        let pkg = &f.pkg;
        let Some(m) = manifests.get(pkg) else { continue };
        if !exposed[pkg].contains(item) || m.exposes.iter().any(|e| e == "*") {
            continue;
        }
        let mut reported = BTreeSet::new();
        for b in bounds {
            let Some(mo) = res.lookup(world, *fi, b) else { continue };
            let shown = res.plain(b);
            if !trait_items.contains(&(mo, shown.to_string())) {
                continue;
            }
            if &world.files[mo].pkg == pkg && !exposed[pkg].contains(shown) && reported.insert(b.clone()) {
                a.errors.push(format!(
                    "error[E1505]: exposed item `{}` of package `{}` has the trait `{}` in its signature, which `{}` does not expose; list `{}` in `exposes` at line {} of {}",
                    item, pkg, shown, pkg, shown, line, f.path
                ));
            }
        }
    }
    // Lane 539 (D5, R-VIS-6): an aggregate holds no other aggregate by value. The aggregate set is the program's. Each field or payload type of an
    // aggregate A is walked through its type arguments and through the fields of the structs and the payloads of the enums that are not
    // aggregates (a visited set; a `dyn` and a type parameter name no struct); reaching an aggregate other than A is E0706 once per
    // (A, field), at A's declaration (a field has no line of its own). A may hold itself.
    let aggs: BTreeSet<Ident> =
        adts.keys().filter(|(fi, n)| manifests.get(&world.files[*fi].pkg).is_some_and(|m| m.aggregates.contains(n))).cloned().collect();
    for id in &aggs {
        let (_, line, fields) = &adts[id];
        let f = &world.files[id.0];
        for (label, tys) in fields {
            let mut seen: BTreeSet<Ident> = BTreeSet::new();
            let mut todo: Vec<(usize, Type)> = tys.iter().map(|t| (id.0, t.clone())).collect();
            let mut hit: Option<Ident> = None;
            while let Some((from, t)) = todo.pop() {
                let mut names = Vec::new();
                type_names(&t, &mut names);
                for n in names {
                    let Some(b) = identity(world, res, from, &n).filter(|b| adts.contains_key(b)) else { continue };
                    if aggs.contains(&b) {
                        if b != *id && hit.is_none() {
                            hit = Some(b);
                        }
                    } else if seen.insert(b.clone()) {
                        todo.extend(adts[&b].2.iter().flat_map(|(_, ts)| ts.iter().map(|t| (b.0, t.clone()))).collect::<Vec<_>>());
                    }
                }
            }
            if let Some(b) = hit {
                a.errors.push(format!(
                    "error[E0706]: aggregate `{}` holds aggregate `{}` by value through field `{}` at line {} of {}",
                    id.1, b.1, label, line, f.path
                ));
            }
        }
    }
    // Lane 340 (DECISIONS 117.340): the hash lock of each package that has a directory (an in-memory world has none).
    let mut checked: BTreeSet<&str> = BTreeSet::new();
    for m in &world.manifests {
        let Some((f, dir)) = world.files.iter().find(|f| f.pkg == m.name).and_then(|f| f.dir.as_deref().map(|d| (f, d))) else { continue };
        if checked.insert(dir) {
            a.errors.extend(lock_errors(&m.name, dir, &lock_shown_dir(dir, f), m).1);
        }
    }
    // Lane 447: the context of the typed pass (`typed_checks`).
    let declared_with_files: BTreeSet<&str> = world.files.iter().map(|f| f.pkg.as_str()).filter(|p| manifests.contains_key(*p)).collect();
    a.typed = TypedCtx {
        files: world.files.iter().map(|f| (f.base, f.path.clone(), f.shown.clone(), (f.pkg.clone(), f.dir.clone()))).collect(),
        depends: manifests.iter().map(|(n, m)| (n.clone(), m.depends.clone())).collect(),
        exposed: exposed.iter().filter(|(p, _)| manifests.contains_key(*p)).map(|(p, e)| (p.clone(), e.clone())).collect(),
        traits: world
            .files
            .iter()
            .enumerate()
            .filter_map(|(fi, f)| res.progs[fi].as_ref().map(|prog| (f, prog)))
            .flat_map(|(f, prog)| prog.traits.iter().map(move |t| (t.name.clone(), ((f.pkg.clone(), f.dir.clone()), res.plain(&t.name).to_string(), t.sealed))))
            .collect(),
        declared_adts: adts.values().map(|(internal, _, _)| internal.clone()).collect(),
        opaque: adts
            .iter()
            .filter(|((fi, n), _)| manifests.get(&world.files[*fi].pkg).is_some_and(|m| m.opaque.contains(n) || m.aggregates.contains(n)))
            .map(|((fi, n), (internal, _, _))| (internal.clone(), ((world.files[*fi].pkg.clone(), world.files[*fi].dir.clone()), n.clone())))
            .collect(),
        strict_pkgs: world
            .manifests
            .iter()
            .filter(|m| m.limits.iter().any(|(k, v)| k == "strict" && *v == Val::Bool(true)))
            .map(|m| m.name.clone())
            .collect(),
        deny_ctx_dropped_pkgs: world.manifests.iter().filter(|m| m.deny_ctx_dropped).map(|m| m.name.clone()).collect(),
        active: !declared_with_files.is_empty(),
    };
    lints(world, res, limits, &mut a);
    a
}

fn find_cycle(graph: &BTreeMap<&str, Vec<&str>>) -> Option<Vec<String>> {
    // 0 = new, 1 = on the stack, 2 = done
    fn visit<'a>(
        n: &'a str,
        graph: &BTreeMap<&'a str, Vec<&'a str>>,
        state: &mut BTreeMap<&'a str, u8>,
        stack: &mut Vec<&'a str>,
    ) -> Option<Vec<String>> {
        state.insert(n, 1);
        stack.push(n);
        for &d in graph.get(n).map(Vec::as_slice).unwrap_or(&[]) {
            match state.get(d).copied().unwrap_or(0) {
                1 => {
                    let at = stack.iter().position(|x| *x == d).unwrap();
                    let mut c: Vec<String> = stack[at..].iter().map(|s| s.to_string()).collect();
                    c.push(d.to_string());
                    return Some(c);
                }
                0 => {
                    if let Some(c) = visit(d, graph, state, stack) {
                        return Some(c);
                    }
                }
                _ => {}
            }
        }
        stack.pop();
        state.insert(n, 2);
        None
    }
    let mut state = BTreeMap::new();
    for &n in graph.keys() {
        if state.get(n).copied().unwrap_or(0) == 0 {
            if let Some(c) = visit(n, graph, &mut state, &mut Vec::new()) {
                return Some(c);
            }
        }
    }
    None
}

// ---------- lints (warnings, DECISIONS 103.4: spaghetti is measured) ----------

/// The name a function is written with: `m` for the method `Trait::m[Type]`, `convert` for `convert[A,B]`.
fn source_name(name: &str) -> &str {
    let last = name.rsplit("::").next().unwrap_or(name);
    last.split('[').next().unwrap_or(last)
}

fn lints(world: &World, res: &crate::loader::Resolution, limits: &Limits, a: &mut Analysis) {
    for (name, info) in &a.pkgs.clone() {
        if !world.manifests.iter().any(|m| &m.name == name) {
            continue; // the default package is not linted
        }
        // Lane 340 (D6): a package's own `max_exposed` under `[limits]` replaces the project limit for that package.
        let max_exposed = world.manifests.iter().find(|m| &m.name == name).and_then(|m| m.max_exposed).unwrap_or(limits.max_exposed);
        if info.exposed > max_exposed {
            a.warnings.push(format!("warning[W1501]: package `{}` exposes {} items (limit {})", name, info.exposed, max_exposed));
        }
        if info.items > limits.max_pkg_items {
            a.warnings.push(format!("warning[W1505]: package `{}` has {} top-level items (limit {})", name, info.items, limits.max_pkg_items));
        }
        if info.depends.len() > limits.max_pkg_fan_out {
            a.warnings.push(format!("warning[W1504]: package `{}` depends on {} packages (fan-out limit {})", name, info.depends.len(), limits.max_pkg_fan_out));
        }
        let fan_in = world.manifests.iter().filter(|m| m.depends.contains(name)).count();
        if fan_in > limits.max_pkg_fan_in {
            a.warnings.push(format!("warning[W1503]: package `{}` is depended on by {} packages (fan-in limit {})", name, fan_in, limits.max_pkg_fan_in));
        }
    }
    size_lints(world, limits, a);
    // Function fan-out (W1502): the distinct items a function body uses, from the resolved refs of its body; the
    // function itself does not count.
    let mut uses: BTreeMap<(usize, String), BTreeSet<(usize, String)>> = BTreeMap::new();
    for r in &res.refs {
        if let Some(f) = &r.in_fn {
            uses.entry((r.file, f.clone())).or_default().insert((r.def_file, r.item.clone()));
        }
    }
    for (fi, f) in world.files.iter().enumerate() {
        if !world.manifests.iter().any(|m| m.name == f.pkg) {
            continue;
        }
        let Some(prog) = &res.progs[fi] else { continue };
        for d in &prog.fns {
            let Some(used) = uses.get(&(fi, d.name.clone())) else { continue };
            let own = source_name(res.plain(&d.name));
            let n = used.iter().filter(|(df, item)| !(*df == fi && item == own)).count();
            if n > limits.max_fn_fan_out {
                a.warnings.push(format!(
                    "warning[W1502]: function `{}` in package `{}` references {} distinct items (fan-out limit {}) at line {} of {}",
                    own,
                    f.pkg,
                    n,
                    limits.max_fn_fan_out,
                    d.line.saturating_sub(f.base),
                    f.path
                ));
            }
        }
    }
}

/// Metrics of every file of a package that has a manifest (the default package is not checked, except for `all`; its
/// malformed `// allow:` directives are still errors, see `size_lints`).
pub fn measure_world(world: &World, all: bool) -> Vec<FileMetrics> {
    world
        .files
        .iter()
        .filter(|f| all || world.manifests.iter().any(|m| m.name == f.pkg))
        .filter_map(|f| lint_size::measure(&f.path, &f.pkg, &f.text))
        .collect()
}

/// The size limits of a package: project defaults, then the package manifest's `[limits]`.
pub fn size_limits_of(world: &World, limits: &Limits, pkg: &str) -> SizeLimits {
    let mut l = limits.size.clone();
    if let Some(m) = world.manifests.iter().find(|m| m.name == pkg) {
        for (k, v) in &m.limits {
            let _ = l.apply(k, v); // validated when the manifest was parsed
        }
    }
    l
}

fn size_lints(world: &World, limits: &Limits, a: &mut Analysis) {
    let files = measure_world(world, false);
    let mut vs = lint_size::violations(&files, &|p| size_limits_of(world, limits, p));
    let (w, e) = lint_size::diagnostics(&files, &mut vs, limits.baseline.as_ref(), &|p| size_limits_of(world, limits, p));
    a.warnings.extend(w);
    a.errors.extend(e);
    // The limits and the orphan warning stay off for a file of the default package, but a malformed `// allow:` is an
    // error in every package (E1606, lane 359, B-726).
    let default_files = world.files.iter().filter(|f| !world.manifests.iter().any(|m| m.name == f.pkg));
    a.errors.extend(lint_size::directive_errors(default_files.map(|f| (f.path.as_str(), f.text.as_str()))));
}

// ---------- the hash lock (lane 340, DECISIONS 117.340, docs/design/PACKAGES_V1_DESIGN.md section 3) ----------

/// The lock file next to a package's `caiman.toml`: `sha256sum` output, so `sha256sum -c caiman.lock` verifies it.
pub const LOCK_FILE: &str = "caiman.lock";
const LOCK_HEADER: &str = "# caiman-lock 1";
/// A file the lock covers may not be larger than this (256 MiB).
const LOCK_MAX_BYTES: u64 = 268_435_456;

/// A path as the lock writes it: `/` separators, no `.` and no empty component.
fn lock_rel(s: &str) -> String {
    s.split('/').filter(|p| !p.is_empty() && *p != ".").collect::<Vec<_>>().join("/")
}

fn is_c_source_or_header(rel: &str) -> bool {
    matches!(
        Path::new(rel).extension().and_then(|e| e.to_str()),
        Some("c" | "h" | "cc" | "cpp" | "cxx" | "hh" | "hpp")
    )
}

fn strip_c_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let (mut in_block, mut in_str, mut in_char) = (false, false, false);
    while let Some(c) = chars.next() {
        if in_block {
            if c == '*' && chars.peek() == Some(&'/') {
                chars.next();
                in_block = false;
                out.push(' ');
            } else if c == '\n' {
                out.push('\n');
            }
            continue;
        }
        if in_str {
            out.push(c);
            if c == '\\' {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            } else if c == '"' || c == '\n' {
                in_str = false;
            }
            continue;
        }
        if in_char {
            out.push(c);
            if c == '\\' {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            } else if c == '\'' || c == '\n' {
                in_char = false;
            }
            continue;
        }
        if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            in_block = true;
        } else if c == '/' && chars.peek() == Some(&'/') {
            while let Some(&n) = chars.peek() {
                if n == '\n' {
                    break;
                }
                chars.next();
            }
        } else {
            if c == '"' {
                in_str = true;
            } else if c == '\'' {
                in_char = true;
            }
            out.push(c);
        }
    }
    out
}

fn check_c_includes(dir: &Path, rel: &str) -> Result<(), String> {
    if !is_c_source_or_header(rel) {
        return Ok(());
    }
    let Some((at, md)) = lock_walk(dir, rel)? else {
        return Ok(());
    };
    if !md.is_file() || md.len() > LOCK_MAX_BYTES {
        return Ok(());
    }
    let Ok(text) = std::fs::read_to_string(&at) else {
        return Ok(());
    };
    let parent_parts: Vec<String> = Path::new(rel)
        .parent()
        .into_iter()
        .flat_map(|p| p.iter())
        .filter_map(|s| s.to_str().map(str::to_string))
        .filter(|s| !s.is_empty() && s != ".")
        .collect();
    for line in strip_c_comments(&text).lines() {
        let t = line.trim_start();
        let Some(after_hash) = t.strip_prefix('#') else { continue };
        let after_hash = after_hash.trim_start();
        let Some(after_inc) = after_hash.strip_prefix("include") else { continue };
        if !after_inc.starts_with(|c: char| c.is_whitespace() || c == '"' || c == '<') {
            continue;
        }
        let arg = after_inc.trim_start();
        if let Some(rest) = arg.strip_prefix('"') {
            let Some((inc, _)) = rest.split_once('"') else { continue };
            if inc.is_empty() || inc.starts_with('/') || inc.contains('\\') {
                return Err(format!(
                    "`{}` includes `\"{}\"`, which is outside `vendor/`: vendored headers must use relative paths under `vendor/`",
                    rel, inc
                ));
            }
            let mut parts = parent_parts.clone();
            for seg in inc.split('/') {
                match seg {
                    "" | "." => {}
                    ".." => {
                        if parts.pop().is_none() {
                            return Err(format!(
                                "`{}` includes `\"{}\"`, which escapes the package directory (outside `vendor/`): move vendored headers under `vendor/`",
                                rel, inc
                            ));
                        }
                    }
                    s => parts.push(s.to_string()),
                }
            }
            let target = parts.join("/");
            if !target.starts_with("vendor/") {
                return Err(format!(
                    "`{}` includes `\"{}\"` (`{}`), which is outside `vendor/`: move vendored headers under `vendor/` so the lock pins them",
                    rel, inc, target
                ));
            }
        } else if let Some(rest) = arg.strip_prefix('<') {
            let Some((inc, _)) = rest.split_once('>') else { continue };
            if inc.starts_with('/') || inc.split('/').any(|p| p == "..") {
                return Err(format!(
                    "`{}` includes `<{}>`, which reaches outside standard system include names (outside `vendor/`)",
                    rel, inc
                ));
            }
        }
    }
    Ok(())
}

/// The files a lock covers for the package in `dir`: every `c_sources` file and every regular file under `vendor/`,
/// by lock path. The value is whether the path is under `vendor/` (the files the lock is required for). A symbolic link or
/// another special file under `vendor/` is an error: a link could point outside the tree. So is a symbolic link at any
/// component of a `c_sources` path, listed in the lock or not (lane 392, B-1184): cc would compile what the link points to.
/// A case-variant `Vendor/` directory is refused so locking behaves consistently across case-sensitive and case-insensitive
/// filesystems, and quoted `#include` directives in covered C files must stay inside `vendor/` (B-1184).
fn lock_covered(m: &Manifest, dir: &Path) -> Result<BTreeMap<String, bool>, String> {
    let mut out: BTreeMap<String, bool> = BTreeMap::new();
    for c in m.foreign.iter().flat_map(|l| l.c_sources.iter()) {
        let rel = lock_rel(c);
        if let Some(first) = rel.split('/').next().filter(|p| p.eq_ignore_ascii_case("vendor") && *p != "vendor") {
            return Err(format!(
                "`{}` uses `{}` instead of lowercase `vendor/`: rename it to `vendor/` or another directory name so locking is consistent across filesystems",
                rel, first
            ));
        }
        lock_walk(dir, &rel)?;
        let in_vendor = rel.starts_with("vendor/");
        out.insert(rel, in_vendor);
    }
    if let Ok(rd) = std::fs::read_dir(dir) {
        let mut names: Vec<String> = rd.filter_map(|e| e.ok()).filter_map(|e| e.file_name().into_string().ok()).collect();
        names.sort();
        if let Some(bad) = names.into_iter().find(|n| n.eq_ignore_ascii_case("vendor") && n != "vendor") {
            return Err(format!(
                "`{}` has the same name as `vendor` up to letter case: rename it to `vendor` (lowercase) or another directory name so locking is consistent across filesystems",
                bad
            ));
        }
    }
    fn walk(dir: &Path, rel: &str, out: &mut BTreeMap<String, bool>) -> Result<(), String> {
        let mut names: Vec<std::ffi::OsString> = std::fs::read_dir(dir.join(rel))
            .map_err(|e| format!("cannot read the directory `{}`: {}", rel, e))?
            .filter_map(|e| e.ok())
            .map(|e| e.file_name())
            .collect();
        names.sort();
        for n in names {
            let n = n.to_str().ok_or_else(|| format!("a file name under `{}` is not UTF-8", rel))?;
            let r = format!("{}/{}", rel, n);
            let md = std::fs::symlink_metadata(dir.join(&r)).map_err(|e| format!("cannot read `{}`: {}", r, e))?;
            if md.file_type().is_symlink() {
                return Err(format!("`{}` is a symbolic link: a link under vendor/ could point outside the package, so the lock refuses it", r));
            } else if md.is_dir() {
                walk(dir, &r, out)?;
            } else if md.is_file() {
                out.insert(r, true);
            } else {
                return Err(format!("`{}` is not a regular file", r));
            }
        }
        Ok(())
    }
    match std::fs::symlink_metadata(dir.join("vendor")) {
        Ok(md) if md.file_type().is_symlink() => return Err("`vendor` is a symbolic link: the lock refuses it".to_string()),
        Ok(md) if md.is_dir() => walk(dir, "vendor", &mut out)?,
        _ => {}
    }
    for rel in out.keys() {
        check_c_includes(dir, rel)?;
    }
    Ok(out)
}

/// Walks the components of lock path `rel` below `dir` with `symlink_metadata` and returns the path and the metadata of the
/// last one, or `Ok(None)` at the first component that does not exist. A symbolic link at any component (the file or a
/// directory above it) is an error, and nothing above `dir` is examined (lane 392, D1: the one walk of `lock_covered` and
/// `lock_hash`).
fn lock_walk(dir: &Path, rel: &str) -> Result<Option<(PathBuf, std::fs::Metadata)>, String> {
    let mut at = dir.to_path_buf();
    let mut last = None;
    for part in rel.split('/') {
        at.push(part);
        let md = match std::fs::symlink_metadata(&at) {
            Ok(md) => md,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("cannot read `{}`: {}", rel, e)),
        };
        if md.file_type().is_symlink() {
            return Err(format!("`{}` is (or lies below) a symbolic link: the lock refuses it", rel));
        }
        last = Some(md);
    }
    Ok(last.map(|md| (at, md)))
}

/// The SHA-256 of the file at lock path `rel` in `dir`; `Ok(None)` when it does not exist. A symbolic link (the file or a
/// directory above it), a file that is not regular, one over 256 MiB and an unreadable one are errors.
fn lock_hash(dir: &Path, rel: &str) -> Result<Option<String>, String> {
    let Some((at, md)) = lock_walk(dir, rel)? else { return Ok(None) };
    if !md.is_file() {
        return Err(format!("`{}` is not a regular file", rel));
    }
    if md.len() > LOCK_MAX_BYTES {
        return Err(format!("`{}` is {} bytes, over the lock's limit of {} bytes", rel, md.len(), LOCK_MAX_BYTES));
    }
    let bytes = std::fs::read(&at).map_err(|e| format!("cannot read `{}`: {}", rel, e))?;
    Ok(Some(crate::sha256::sha256_hex(&bytes)))
}

/// The entries `(hash, path)` of a lock text, or why it is malformed (the first problem only). A reason is a clause that
/// reads after "is malformed: ": `the file ...` for the whole text, `line N: ...` for a line (lane 392, D4, B-1180).
pub(crate) fn lock_parse(bytes: &[u8]) -> Result<Vec<(String, String)>, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "the file is not UTF-8 text".to_string())?;
    if text.is_empty() {
        return Err("the file is empty (the first line must be `# caiman-lock 1`)".to_string());
    }
    if text.starts_with('\u{feff}') {
        return Err("the file starts with a byte order mark".to_string());
    }
    if text.contains('\r') {
        return Err("the file has a carriage return: line ends must be LF".to_string());
    }
    if !text.ends_with('\n') {
        return Err("the file has no final newline".to_string());
    }
    let mut lines = text[..text.len() - 1].split('\n');
    if lines.next() != Some(LOCK_HEADER) {
        return Err(format!("line 1 must be exactly `{}`", LOCK_HEADER));
    }
    let mut out: Vec<(String, String)> = Vec::new();
    for (i, line) in lines.enumerate() {
        let n = i + 2;
        let (Some(hash), Some(rest)) = (line.get(..64), line.get(64..)) else {
            return Err(format!("line {}: the hash must be 64 lowercase hex digits", n));
        };
        if !hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
            return Err(format!("line {}: the hash must be 64 lowercase hex digits", n));
        }
        let Some(path) = rest.strip_prefix("  ") else {
            return Err(format!("line {}: the hash is followed by exactly two spaces, then the path", n));
        };
        if path.is_empty() || path.starts_with(' ') || path.starts_with('/') || path.contains('\\') || path.contains('\t') || path != lock_rel(path) {
            return Err(format!("line {}: `{}` is not a relative path with `/` separators", n, path));
        }
        if path.split('/').any(|p| p == "..") {
            return Err(format!("line {}: `{}` has a `..` component", n, path));
        }
        match out.last() {
            Some((_, prev)) if prev == path => return Err(format!("line {}: `{}` is listed twice", n, path)),
            Some((_, prev)) if prev.as_str() > path => return Err(format!("line {}: `{}` is not in sorted order (bytewise)", n, path)),
            _ => {}
        }
        out.push((hash.to_string(), path.to_string()));
    }
    Ok(out)
}

/// The directory a lock message shows for the package in `dir` (lane 392, D3, B-1181): relative to the repository root with
/// `/` separators, so the text depends neither on the checkout nor on the working directory. The root is the absolute path
/// of a file of the package without its `shown` path (the loader sets `shown` relative to the root); when that does not
/// fit, `dir` as it is.
pub(crate) fn lock_shown_dir(dir: &str, file: &SrcFile) -> String {
    let root = match file.path.strip_suffix(file.shown.as_str()) {
        Some(r) if !file.shown.is_empty() => r.trim_end_matches('/'),
        _ => return dir.to_string(),
    };
    if root.is_empty() {
        return dir.to_string();
    }
    match Path::new(dir).strip_prefix(root) {
        Ok(rel) if rel.as_os_str().is_empty() => ".".to_string(),
        Ok(rel) => rel.to_string_lossy().replace('\\', "/"),
        Err(_) => dir.to_string(),
    }
}

fn quote_cli_arg(s: &str) -> String {
    if s.chars().any(char::is_whitespace) {
        format!("'{}'", s.replace('\'', "'\\''"))
    } else {
        s.to_string()
    }
}

fn lock_io_hint(e: &str, fix: &str) -> String {
    if e.contains("symbolic link") {
        format!("{}; remove or replace the symbolic link with a regular file or directory", e)
    } else {
        format!("{}; {}", e, fix)
    }
}

/// The check of one package (D2): the number of lock entries and the `error[E1502]` lines (none when it passes). A package
/// that needs no lock (nothing under `vendor/`) and has none passes with 0 entries. The files are read in `dir`; the
/// messages show `shown_dir`.
fn lock_errors(pkg: &str, dir: &str, shown_dir: &str, m: &Manifest) -> (usize, Vec<String>) {
    let arg_dir = quote_cli_arg(shown_dir);
    let fix = format!("if the change is intended run caiman-proto --lock-write {} and review the diff", arg_dir);
    let err = |what: String| format!("error[E1502]: package `{}`: {}", pkg, what);
    let root = Path::new(dir);
    let covered = match lock_covered(m, root) {
        Ok(c) => c,
        Err(e) => return (0, vec![err(lock_io_hint(&e, &fix))]),
    };
    let lock_path = root.join(LOCK_FILE);
    let shown = format!("{}/{}", shown_dir.trim_end_matches('/'), LOCK_FILE);
    let bytes = match std::fs::symlink_metadata(&lock_path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return match covered.iter().find(|(_, v)| **v) {
                Some((first, _)) => {
                    let more = covered.values().filter(|v| **v).count() - 1;
                    (0, vec![err(format!("`{}`{} vendored but there is no {}: run caiman-proto --lock-write {} and commit the lock", first, if more > 0 { format!(" and {} more file(s) are", more) } else { " is".to_string() }, shown, arg_dir))])
                }
                None => (0, vec![]),
            };
        }
        Err(e) => return (0, vec![err(format!("cannot read {}: {}", shown, e))]),
        Ok(md) if md.file_type().is_symlink() => return (0, vec![err(format!("{} is a symbolic link: the lock refuses it; remove or replace the symbolic link with a regular file", shown))]),
        Ok(md) if !md.is_file() => return (0, vec![err(format!("{} is not a regular file; remove it and run caiman-proto --lock-write {}", shown, arg_dir))]),
        Ok(_) => match std::fs::read(&lock_path) {
            Ok(b) => b,
            Err(e) => return (0, vec![err(format!("cannot read {}: {}", shown, e))]),
        },
    };
    let entries = match lock_parse(&bytes) {
        Ok(e) => e,
        Err(why) => return (0, vec![err(format!("{} is malformed: {}; fix it or run caiman-proto --lock-write {}", shown, why, arg_dir))]),
    };
    let mut errors = Vec::new();
    for (want, path) in &entries {
        // A lock may list only what it can pin: a `c_sources` file or a file under vendor/.
        if !covered.contains_key(path) && !path.starts_with("vendor/") {
            errors.push(err(format!("{} lists `{}`, which is neither a c_sources file nor under vendor/; {}", shown, path, fix)));
            continue;
        }
        match lock_hash(root, path) {
            Ok(Some(got)) if got == *want => {}
            Ok(Some(got)) => errors.push(err(format!("{} does not match `{}` (expected {}, found {}); {}", shown, path, want, got, fix))),
            Ok(None) => errors.push(err(format!("{} lists `{}`, which no longer exists (expected {}); {}", shown, path, want, fix))),
            Err(e) => errors.push(err(lock_io_hint(&e, &fix))),
        }
    }
    for (path, in_vendor) in &covered {
        if *in_vendor && !entries.iter().any(|(_, p)| p == path) {
            match lock_hash(root, path) {
                Ok(found) => errors.push(err(format!(
                    "`{}` is not listed in {} (found {}); {}",
                    path,
                    shown,
                    found.unwrap_or_else(|| "no file".to_string()),
                    fix
                ))),
                Err(e) => errors.push(err(lock_io_hint(&e, &fix))),
            }
        }
    }
    (entries.len(), errors)
}

/// `caiman-proto --lock-check DIR`: the number of files the lock pins, or the errors.
pub fn lock_check_dir(dir: &str) -> Result<usize, Vec<String>> {
    let (m, shown) = lock_manifest(dir).map_err(|e| vec![e])?;
    let (n, errors) = lock_errors(&m.name, &shown, &shown, &m);
    if errors.is_empty() { Ok(n) } else { Err(errors) }
}

fn lock_manifest(dir: &str) -> Result<(Manifest, String), String> {
    let mp = Path::new(dir).join(MANIFEST);
    let text = std::fs::read_to_string(&mp).map_err(|e| format!("error: {} is not a package directory: cannot read {}: {}", dir, mp.display(), e))?;
    let m = parse_manifest(&text).map_err(|e| format!("error: {}: {}", mp.display(), e))?;
    Ok((m, dir.to_string()))
}

/// `caiman-proto --lock-write DIR`: writes `DIR/caiman.lock` (a temporary file, then a rename) and returns the lines
/// written. It refuses a directory without a `caiman.toml`, a symbolic link, a missing `c_sources` file, a file over
/// 256 MiB and a file name the `sha256sum` format cannot carry; nothing is written then.
pub fn lock_write(dir: &str) -> Result<Vec<String>, String> {
    let (m, _) = lock_manifest(dir)?;
    let root = Path::new(dir);
    let covered = lock_covered(&m, root).map_err(|e| format!("error: package `{}`: {}", m.name, e))?;
    let mut lines = vec![LOCK_HEADER.to_string()];
    for path in covered.keys() {
        if path.chars().any(|c| c == '\\' || c.is_control()) {
            return Err(format!("error: package `{}`: the file name `{}` has a backslash or a control character, which the sha256sum format cannot carry", m.name, path));
        }
        match lock_hash(root, path).map_err(|e| format!("error: package `{}`: {}", m.name, e))? {
            Some(h) => lines.push(format!("{}  {}", h, path)),
            None => return Err(format!("error: package `{}`: the c_sources file `{}` does not exist", m.name, path)),
        }
    }
    let target = root.join(LOCK_FILE);
    if std::fs::symlink_metadata(&target).is_ok_and(|md| !md.is_file()) {
        return Err(format!("error: {} exists and is not a regular file", target.display()));
    }
    let tmp = root.join(format!("{}.tmp{}", LOCK_FILE, std::process::id()));
    let body = lines.join("\n") + "\n";
    // `create_new` is O_EXCL: it fails on an existing path, a planted symbolic link included, instead of following it.
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .and_then(|mut f| std::io::Write::write_all(&mut f, body.as_bytes()))
        .and_then(|_| std::fs::rename(&tmp, &target));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("error: cannot write {}: {}", target.display(), e));
    }
    Ok(lines)
}

// ---------- --emit-contexts ----------

/// Text form of the package graph: one block per package, then the used edges.
pub fn emit_text(a: &Analysis) -> String {
    let mut s = String::new();
    for (name, p) in &a.pkgs {
        let fan_in = a.pkgs.values().filter(|q| q.depends.contains(name)).count();
        s.push_str(&format!(
            "package {}: layer {}, {} items, {} exposed, fan-in {}, fan-out {}, {} files\n",
            name,
            p.layer.map_or("-".to_string(), |l| l.to_string()),
            p.items,
            p.exposed,
            fan_in,
            p.depends.len(),
            p.files.len()
        ));
        for d in &p.depends {
            let n = a.used.get(&(name.clone(), d.clone())).map_or(0, |u| u.len());
            s.push_str(&format!("  depends {} ({} names used{})\n", d, n, if n == 0 { ", unused" } else { "" }));
        }
    }
    for ((from, to), names) in &a.used {
        if from != DEFAULT_PKG || a.pkgs.len() > 1 {
            s.push_str(&format!("uses {} -> {}: {}\n", from, to, names.iter().cloned().collect::<Vec<_>>().join(", ")));
        }
    }
    for r in &a.wiring {
        s.push_str(&format!("wire {}: {} lifetime={} lazy={} bind={} dependencies={}\n",
            r.root,r.provider,r.lifetime,r.lazy,r.bind.as_deref().unwrap_or("-"),r.dependencies.join(",")));
    }
    s
}

/// JSON form (`--emit-contexts --json`, lane 023): the same data as the text and DOT forms, for tools/graph.py.
/// Sorted maps only, so the output is deterministic.
pub fn emit_json(a: &Analysis) -> String {
    use crate::allocs::jstr;
    let list = |v: &[String]| v.iter().map(|x| jstr(x)).collect::<Vec<_>>().join(", ");
    // Files relative to the repository root (nearest ancestor with `.git`), so the output does not depend on the checkout.
    let rel = |v: &[String]| -> Vec<String> {
        v.iter()
            .map(|f| {
                let p = std::path::Path::new(f);
                let root = p.ancestors().skip(1).find(|d| d.join(".git").exists());
                root.and_then(|r| p.strip_prefix(r).ok()).map_or(f.clone(), |r| r.to_string_lossy().to_string())
            })
            .collect()
    };
    let mut s = String::from("{\n  \"schema\": \"caiman-contexts/1\",\n  \"packages\": [\n");
    let n = a.pkgs.len();
    for (i, (name, p)) in a.pkgs.iter().enumerate() {
        let fan_in = a.pkgs.values().filter(|q| q.depends.contains(name)).count();
        s.push_str(&format!(
            "    {{\"name\": {}, \"layer\": {}, \"items\": {}, \"exposed\": {}, \"declared\": {}, \"fan_in\": {}, \"depends\": [{}], \"files\": [{}]}}{}\n",
            jstr(name),
            p.layer.map_or("null".to_string(), |l| l.to_string()),
            p.items,
            p.exposed,
            p.declared,
            fan_in,
            list(&p.depends),
            list(&rel(&p.files)),
            if i + 1 < n { "," } else { "" }
        ));
    }
    s.push_str("  ],\n  \"uses\": [\n");
    let m = a.used.len();
    for (i, ((from, to), names)) in a.used.iter().enumerate() {
        let declared = a.pkgs.get(from).is_some_and(|p| p.depends.contains(to));
        s.push_str(&format!(
            "    {{\"from\": {}, \"to\": {}, \"declared\": {}, \"names\": [{}]}}{}\n",
            jstr(from),
            jstr(to),
            declared,
            names.iter().map(|x| jstr(x)).collect::<Vec<_>>().join(", "),
            if i + 1 < m { "," } else { "" }
        ));
    }
    if !a.wiring.is_empty() {
        s.push_str("  ],\n  \"wire\": [\n");
        for (i,r) in a.wiring.iter().enumerate() {
            if i>0 { s.push_str(",\n"); }
            s.push_str(&format!("    {{\"root\":{},\"provider\":{},\"lifetime\":{},\"lazy\":{},\"bind\":{},\"dependencies\":[{}]}}",
                jstr(&r.root),jstr(&r.provider),jstr(&r.lifetime),r.lazy,r.bind.as_deref().map(jstr).unwrap_or_else(||"null".into()),list(&r.dependencies)));
        }
        s.push('\n');
    }
    s.push_str("  ]\n}\n");
    s
}

/// DOT form: declared dependencies as solid edges, used-but-undeclared edges dashed red.
pub fn emit_dot(a: &Analysis) -> String {
    let mut s = String::from("digraph contexts {\n  rankdir=BT;\n");
    for (name, p) in &a.pkgs {
        s.push_str(&format!("  \"{}\" [label=\"{}\\nlayer {}, {} exposed\"];\n", name, name, p.layer.map_or("-".to_string(), |l| l.to_string()), p.exposed));
    }
    for (name, p) in &a.pkgs {
        for d in &p.depends {
            let n = a.used.get(&(name.clone(), d.clone())).map_or(0, |u| u.len());
            s.push_str(&format!("  \"{}\" -> \"{}\" [label=\"{}\"];\n", name, d, n));
        }
    }
    for ((from, to), names) in &a.used {
        let declared = a.pkgs.get(from).is_some_and(|p| p.depends.contains(to));
        if !declared && a.pkgs.get(from).is_some_and(|p| p.declared) {
            s.push_str(&format!("  \"{}\" -> \"{}\" [style=dashed,color=red,label=\"{}\"];\n", from, to, names.len()));
        }
    }
    s.push_str("}\n");
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    const MSG: &str = "manifest key `stack_mb` must be a whole number of MiB from 1 to 1048576";

    fn world(entry_pkg: &str, manifests: &[&str]) -> World {
        let file = SrcFile { path: "main.cm".into(), pkg: entry_pkg.into(), ..SrcFile::default() };
        World { manifests: manifests.iter().map(|t| parse_manifest(t).expect("manifest")).collect(), files: vec![file] }
    }

    #[test]
    fn stack_mb_is_a_whole_number_of_mib_in_range() {
        assert_eq!(parse_manifest("package = \"a\"\nstack_mb = 2\n").unwrap().stack_mb, Some(2));
        assert_eq!(parse_manifest("package = \"a\"\nstack_mb = 1\n").unwrap().stack_mb, Some(1));
        assert_eq!(parse_manifest("package = \"a\"\nstack_mb = 1048576\n").unwrap().stack_mb, Some(1_048_576));
        assert_eq!(parse_manifest("package = \"a\"\n").unwrap().stack_mb, None);
        for bad in ["0", "-3", "1048577", "\"128MiB\"", "2.5", "true"] {
            assert_eq!(parse_manifest(&format!("package = \"a\"\nstack_mb = {}\n", bad)).unwrap_err(), MSG, "value {}", bad);
        }
        // Only the top level carries it: under `[limits]` it is an unknown limit.
        assert!(parse_manifest("package = \"a\"\n[limits]\nstack_mb = 2\n").is_err());
    }

    #[test]
    fn only_the_entry_package_budget_counts() {
        let w = world("app", &["package = \"app\"\nstack_mb = 7\n", "package = \"dep\"\nstack_mb = 2\n"]);
        assert_eq!(entry_stack_mb(&w), Some(7));
        let w = world("app", &["package = \"app\"\n", "package = \"dep\"\nstack_mb = 2\n"]);
        assert_eq!(entry_stack_mb(&w), None);
        assert_eq!(entry_stack_mb(&world(DEFAULT_PKG, &[])), None);
    }

    /// Lane 500 (DECISIONS 117.500, B-1688): a `match` on a `dyn` of a foreign sealed trait is E1407 when it sits inside the
    /// value of an index assignment, as it is in a `let`. The tree is `lib` (the sealed trait) and `app` (the entry).
    fn e1407_of(name: &str, main_src: &str) -> bool {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().expect("the repository root").join("scratch").join("walk_index_assign_pkg").join(name);
        let _ = std::fs::remove_dir_all(&dir);
        let put = |p: &str, t: &str| {
            std::fs::create_dir_all(dir.join(p).parent().expect("a parent")).expect("create the directory");
            std::fs::write(dir.join(p), t).expect("write the file");
        };
        put("lib/caiman.toml", "package = \"lib\"\nlayer = 1\nexposes = [\"Shape\", \"Sq\", \"Ci\", \"mk\"]\n");
        put(
            "lib/lib.cm",
            "sealed trait Shape { fn area(borrow self): Int; }\nstruct Sq { n: Int }\nstruct Ci { r: Int }\n\
             impl Shape for Sq { fn area(borrow self): Int { self.n } }\nimpl Shape for Ci { fn area(borrow self): Int { self.r } }\n\
             pub fn mk(n: Int): dyn Shape { Sq { n: n } }\n",
        );
        put("app/caiman.toml", "package = \"app\"\nlayer = 2\ndepends = [\"lib\"]\nexposes = [\"main\"]\n");
        put("app/main.cm", &format!("import lib.lib;\nfn id(n: Int): Int {{ n }}\n{main_src}\n"));
        let entry = dir.join("app/main.cm");
        let (world, limits) = load(entry.to_str().expect("a UTF-8 path")).expect("the tree loads");
        let a = analyze(&world, &limits);
        let _ = std::fs::remove_dir_all(&dir);
        a.errors.iter().any(|e| e.starts_with("error[E1407]: non-exhaustive `match` on a `dyn` of a sealed trait of another package"))
    }

    #[test]
    fn walk_index_assign_a_hidden_foreign_sealed_match_in_the_value_is_e1407_like_the_let_form() {
        let arms = "match d { Sq(s) => s.n, Ci(c) => c.r }";
        let plain = format!("pub fn main() {{ let d = mk(1); let n = id({arms}); print(n); }}");
        let hidden = format!("pub fn main() {{ var v = [0]; let d = mk(1); v[0] = id({arms}); print(v[0]); }}");
        let index = format!("pub fn main() {{ var v = [0, 1]; let d = mk(1); v[id({arms})] = 3; print(v[0]); }}");
        assert!(e1407_of("let_form", &plain), "the control: the let form is E1407");
        assert!(e1407_of("value", &hidden), "the match in the value of an index assignment is E1407");
        assert!(e1407_of("index", &index), "the match in the index of an index assignment is E1407");
    }

    struct TempTree(PathBuf);
    impl Drop for TempTree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn b1966_tree(name: &str, files: &[(&str, &str)]) -> TempTree {
        let dir = std::env::temp_dir().join(format!("caiman_b1966_{}_{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (rel, body) in files {
            let p = dir.join(rel);
            std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
            std::fs::write(&p, body).expect("write");
        }
        TempTree(dir)
    }

    #[test]
    fn b1966_opaque_and_aggregates_accept_unloaded_package_submodules_and_ignore_child_manifests() {
        let tree = b1966_tree(
            "submodules",
            &[
                (
                    "mylib/caiman.toml",
                    "package = \"mylib\"\nlayer = 1\nopaque = [\"SecretToken\", \"Deep\"]\naggregates = [\"Account\"]\nexposes = [\"*\"]\n",
                ),
                ("mylib/used.cm", "pub fn ping(): Int { 1 }\n"),
                (
                    "mylib/acl.cm",
                    "import mylib.used;\nstruct SecretToken { raw: Int }\nenum Account { Open(Int), Closed }\npub fn acl_helper(): Int { 2 }\ntrait Rule { fn check(borrow self): Bool; }\n",
                ),
                ("mylib/sub/nested.cm", "struct Deep { x: Int }\n"),
                ("mylib/acl_test.cm", "struct TestOnly { t: Int }\n"),
                ("mylib/broken.cm", "this is not valid caiman syntax\n"),
                ("mylib/child/caiman.toml", "package = \"child\"\nlayer = 1\nexposes = [\"*\"]\n"),
                ("mylib/child/child.cm", "struct ChildOnly { v: Int }\n"),
                ("app/caiman.toml", "package = \"app\"\nlayer = 2\ndepends = [\"mylib\"]\nexposes = [\"main\"]\n"),
                ("app/main.cm", "import mylib.used;\npub fn main() { print(ping()); }\n"),
            ],
        );
        let entry = tree.0.join("app/main.cm");
        let (world, limits) = load(entry.to_str().expect("utf8")).expect("loads");
        let a = analyze(&world, &limits);
        assert!(a.errors.is_empty(), "unexpected package errors: {:?}", a.errors);

        // Nonexistent type, non-ADT (fn/trait) in unloaded file, _test.cm struct, and child-package struct must still E1506.
        for (key, bad) in [
            ("opaque", "NoSuchType"),
            ("opaque", "acl_helper"),
            ("opaque", "Rule"),
            ("opaque", "TestOnly"),
            ("opaque", "ChildOnly"),
            ("aggregates", "NoSuchAgg"),
            ("aggregates", "ChildOnly"),
        ] {
            let mut w = world.clone();
            let m = w.manifests.iter_mut().find(|m| m.name == "mylib").expect("mylib manifest");
            if key == "opaque" {
                m.opaque.push(bad.to_string());
            } else {
                m.aggregates.push(bad.to_string());
            }
            let a = analyze(&w, &limits);
            let want = format!("error[E1506]: package `mylib` lists `{bad}` in `{key}`, which is not a struct or enum it defines");
            assert!(a.errors.iter().any(|e| e == &want), "missing E1506 for {bad} in {key}: {:?}", a.errors);
        }
    }

    #[test]
    fn b1966_std_manifest_listing_std_acl_types_gives_no_e1506_without_importing_std_acl() {
        let tree = b1966_tree(
            "std_acl",
            &[("app.cm", "import std.data;\npub fn main() { print(1); }\n")],
        );
        let entry = tree.0.join("app.cm");
        let (mut world, limits) = load(entry.to_str().expect("utf8")).expect("loads");
        assert!(
            !world.files.iter().any(|f| f.path.ends_with("/acl.cm")),
            "precondition: std.acl is not loaded"
        );
        let std_m = world.manifests.iter_mut().find(|m| m.name == "std").expect("std manifest loaded");
        std_m.opaque = vec!["Principal".to_string(), "Granted".to_string()];
        std_m.aggregates = vec!["Approval".to_string(), "Denied".to_string()];
        let a = analyze(&world, &limits);
        assert!(a.errors.is_empty(), "std manifest listing std/acl types without importing std.acl gave errors: {:?}", a.errors);

        // Nonexistent type and std/crypto type (own child caiman.toml) still E1506.
        for bad in ["DoesNotExist", "CryptoError"] {
            let mut w = world.clone();
            w.manifests.iter_mut().find(|m| m.name == "std").unwrap().opaque.push(bad.to_string());
            let a = analyze(&w, &limits);
            assert!(
                a.errors.iter().any(|e| e.starts_with("error[E1506]:") && e.contains(bad)),
                "expected E1506 for {bad}, got {:?}",
                a.errors
            );
        }
    }
}
