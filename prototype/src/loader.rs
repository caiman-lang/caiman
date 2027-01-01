//! The source loader (lane 158; DECISIONS 116.157 V1; docs/design/VISIBILITY_IMPORT_DESIGN.md sections 4.1 and 5).
//!
//! A program is a set of files: the entry file and every file it names with `import a.b;` (the file `a/b.cm`, found
//! from the importing file's directory up to the root). `include` is gone: its line is an error that names the import.
//! Each file is read and parsed on its own, at its own range of one dense virtual line space: the entry file first, so
//! its virtual lines are its own lines. The per-file programs are joined in the order the textual include expansion
//! gave (`join_order`). The line map tells each virtual line its file and its line in that file, so a diagnostic can
//! name the file of a line outside the entry file (`show_lines`). No name is resolved here: every name stays global
//! until the import resolver (piece B2).

use crate::allocs::LineMap;
use crate::parser::Program;
use crate::pkg::{self, Import, Limits, Manifest, SrcFile, World};
pub use crate::resolve::{resolve_world, Resolution};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// The loader's directive words. A line that starts with one is handled on the text before lexing, so they are not
/// parser keywords. tools/complexity_ratchet.py counts this table. `include` is not a word of it: its line is refused
/// by `directive` with the import to write (lane 158).
pub const DIRECTIVES: &[&str] = &["import"];

/// A directive line: `import a.b;` (the segments of the path).
#[derive(Debug, Clone, PartialEq)]
pub enum Directive {
    Import(Vec<String>),
}

/// The directive a line holds, if it holds one. A line that starts with `import` and whitespace must be `import a.b;`,
/// and a malformed one is an error. A line `include "x";` is refused: `include` is gone (lane 158).
pub fn directive(line: &str) -> Result<Option<Directive>, String> {
    let t = line.trim();
    if let Some(name) = t.strip_prefix("include").map(str::trim_start).and_then(|r| r.strip_prefix('"')) {
        return Err(format!("`include` is gone: write `import {};`", gone_path(name)));
    }
    if !DIRECTIVES.contains(&t.split_whitespace().next().unwrap_or("")) {
        return Ok(None);
    }
    if let Some(rest) = t.strip_prefix("import").filter(|r| r.starts_with(char::is_whitespace)) {
        let segs: Vec<&str> = rest.trim().strip_suffix(';').map(|p| p.trim_end().split('.').collect()).unwrap_or_default();
        if segs.is_empty() || !segs.iter().all(|s| is_ident(s)) {
            return Err(format!("malformed import `{}`: write `import a.b;`", t));
        }
        return Ok(Some(Directive::Import(segs.into_iter().map(String::from).collect())));
    }
    Ok(None)
}

/// The import path a retired `include "x";` converts to, from the text after its opening quote: `std/data.cm` is
/// `std.data`. A name that does not convert gives the generic `a.b`.
fn gone_path(name: &str) -> String {
    let stem = name.trim_end().trim_end_matches(';').trim_end().strip_suffix('"').and_then(|n| n.strip_suffix(".cm"));
    match stem {
        Some(s) if s.split('/').all(|p| is_ident(p)) => s.replace('/', "."),
        _ => "a.b".to_string(),
    }
}

/// A name segment of an import path: `[A-Za-z_][A-Za-z0-9_]*`.
pub(crate) fn is_ident(s: &str) -> bool {
    let mut cs = s.chars();
    matches!(cs.next(), Some(c) if c.is_ascii_alphabetic() || c == '_') && cs.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The relative file name a directive looks for, and the `qual` and `path` it records. An import names identifiers
/// only (lane 068, finding S1-2: a path or a `..` cannot be written), so the name stays inside the tree.
fn relative_name(d: &Directive) -> (String, String, String) {
    match d {
        Directive::Import(segs) => (format!("{}.cm", segs.join("/")), segs[segs.len() - 1].clone(), segs.join(".")),
    }
}

/// The file a relative name refers to: searched from the directory of `from` up to the root.
pub(crate) fn find_file(from: &Path, name: &str) -> Option<PathBuf> {
    let mut dir = from.parent();
    while let Some(d) = dir {
        let cand = d.join(name);
        if cand.is_file() {
            return Some(cand);
        }
        dir = d.parent();
    }
    None
}

static STD_ROOT_OVERRIDE: std::sync::RwLock<Option<PathBuf>> = std::sync::RwLock::new(None);
static RUNTIME_ROOT_OVERRIDE: std::sync::RwLock<Option<PathBuf>> = std::sync::RwLock::new(None);

/// Sets or clears the process-wide `--std-root` CLI override.
pub fn set_std_root_override(path: Option<PathBuf>) {
    if let Ok(mut guard) = STD_ROOT_OVERRIDE.write() {
        *guard = path;
    }
}

/// Sets or clears the process-wide `--runtime-root` CLI override.
pub fn set_runtime_root_override(path: Option<PathBuf>) {
    if let Ok(mut guard) = RUNTIME_ROOT_OVERRIDE.write() {
        *guard = path;
    }
}

/// Returns the active `--std-root` CLI override, if set.
pub fn std_root_override() -> Option<PathBuf> {
    STD_ROOT_OVERRIDE.read().ok().and_then(|g| g.clone())
}

/// Returns the active `--runtime-root` CLI override, if set.
pub fn runtime_root_override() -> Option<PathBuf> {
    RUNTIME_ROOT_OVERRIDE.read().ok().and_then(|g| g.clone())
}

fn is_std_manifest_dir(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let mp = dir.join(pkg::MANIFEST);
    std::fs::read_to_string(&mp)
        .ok()
        .and_then(|t| pkg::parse_manifest(&t).ok())
        .is_some_and(|m| m.name == "std")
}

fn dir_has_cm_sources(dir: &Path, max_depth: usize) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else { return false };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("cm") {
            return true;
        }
        if max_depth > 0 && p.is_dir() && dir_has_cm_sources(&p, max_depth - 1) {
            return true;
        }
    }
    false
}

fn validate_explicit_std_dir(dir: &Path, source: &str) -> Result<PathBuf, String> {
    let canon = std::fs::canonicalize(dir)
        .map_err(|e| format!("invalid {} `{}`: {}", source, dir.display(), e))?;
    if !canon.is_dir() {
        return Err(format!("invalid {} `{}`: not a directory", source, dir.display()));
    }
    let mp = canon.join(pkg::MANIFEST);
    if mp.is_file() {
        let text = std::fs::read_to_string(&mp)
            .map_err(|e| format!("invalid {} `{}`: cannot read {}: {}", source, dir.display(), mp.display(), e))?;
        let m = pkg::parse_manifest(&text)
            .map_err(|e| format!("invalid {} `{}`: {}: {}", source, dir.display(), mp.display(), e))?;
        if m.name != "std" {
            return Err(format!(
                "invalid {} `{}`: {} declares package `{}`, expected `std`",
                source,
                dir.display(),
                mp.display(),
                m.name
            ));
        }
        return Ok(canon);
    }
    if dir_has_cm_sources(&canon, 2) {
        return Ok(canon);
    }
    Err(format!(
        "invalid {} `{}`: missing `caiman.toml` declaring `package = \"std\"`",
        source,
        dir.display()
    ))
}

fn is_runtime_dir(dir: &Path) -> bool {
    dir.is_dir() && (dir.join("rt.h").is_file() || dir.join("rt_main.h").is_file())
}

fn validate_explicit_runtime_dir(dir: &Path, source: &str) -> Result<PathBuf, String> {
    let canon = std::fs::canonicalize(dir)
        .map_err(|e| format!("invalid {} `{}`: {}", source, dir.display(), e))?;
    if !is_runtime_dir(&canon) {
        return Err(format!(
            "invalid {} `{}`: expected a directory containing `rt.h` or `rt_main.h`",
            source,
            dir.display()
        ));
    }
    Ok(canon)
}

fn canon_exe_dir() -> Result<PathBuf, String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("cannot determine current executable path: {}", e))?;
    let canon = std::fs::canonicalize(&exe)
        .map_err(|e| format!("cannot canonicalize executable path {}: {}", exe.display(), e))?;
    canon
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| "executable path has no parent directory".to_string())
}

fn is_in_checkout_build_tree(exe_dir: &Path, repo_root: &Path) -> bool {
    exe_dir.starts_with(repo_root.join("prototype")) || exe_dir.starts_with(repo_root.join("target"))
}

fn discover_std_from_exe() -> Result<PathBuf, String> {
    static EXE_STD: std::sync::OnceLock<Result<PathBuf, String>> = std::sync::OnceLock::new();
    EXE_STD
        .get_or_init(|| {
            let exe_dir = canon_exe_dir()?;
            // Tier 3: Installed SDK relative layout `<exe_dir>/../share/caiman/std`
            let sdk_cand = exe_dir.join("..").join("share").join("caiman").join("std");
            if is_std_manifest_dir(&sdk_cand) {
                if let Ok(canon) = std::fs::canonicalize(&sdk_cand) {
                    return Ok(canon);
                }
            }
            // Tier 4: Monorepo developer checkout fallback (`../../../std` and `../../../../std`)
            let mut anc = exe_dir.as_path();
            for step in 1..=5 {
                let Some(parent) = anc.parent() else { break };
                anc = parent;
                if step >= 2 {
                    if let Ok(canon_repo) = std::fs::canonicalize(anc) {
                        if is_in_checkout_build_tree(&exe_dir, &canon_repo) {
                            let std_cand = canon_repo.join("std");
                            if is_std_manifest_dir(&std_cand) {
                                if let Ok(canon_std) = std::fs::canonicalize(&std_cand) {
                                    return Ok(canon_std);
                                }
                            }
                        }
                    }
                }
            }
            Err("the toolchain's std directory is missing (checked --std-root, CAIMAN_STD_ROOT, ../share/caiman/std, and developer checkout)".to_string())
        })
        .clone()
}

fn discover_runtime_from_exe() -> Result<PathBuf, String> {
    static EXE_RT: std::sync::OnceLock<Result<PathBuf, String>> = std::sync::OnceLock::new();
    EXE_RT
        .get_or_init(|| {
            let exe_dir = canon_exe_dir()?;
            // Tier 3: Installed SDK relative layout `<exe_dir>/../share/caiman/runtime`
            let sdk_cand = exe_dir.join("..").join("share").join("caiman").join("runtime");
            if is_runtime_dir(&sdk_cand) {
                if let Ok(canon) = std::fs::canonicalize(&sdk_cand) {
                    return Ok(canon);
                }
            }
            // Tier 4: Monorepo developer checkout fallback (`../../../runtime` and `../../../../runtime`)
            let mut anc = exe_dir.as_path();
            for step in 1..=5 {
                let Some(parent) = anc.parent() else { break };
                anc = parent;
                if step >= 2 {
                    if let Ok(canon_repo) = std::fs::canonicalize(anc) {
                        if is_in_checkout_build_tree(&exe_dir, &canon_repo) {
                            let rt_cand = canon_repo.join("runtime");
                            if is_runtime_dir(&rt_cand) {
                                if let Ok(canon_rt) = std::fs::canonicalize(&rt_cand) {
                                    return Ok(canon_rt);
                                }
                            }
                        }
                    }
                }
            }
            Err("the toolchain's runtime directory is missing (checked --runtime-root, CAIMAN_RUNTIME_ROOT, ../share/caiman/runtime, and developer checkout)".to_string())
        })
        .clone()
}

/// Deterministic 4-tier `std` root discovery (`B-2531`):
/// 1. Explicit `cli_override` (`--std-root <dir>` CLI flag or process override).
/// 2. `CAIMAN_STD_ROOT` environment variable (when set and non-empty).
/// 3. Installed SDK layout `<exe_dir>/../share/caiman/std` (with `caiman.toml` declaring `package = "std"`).
/// 4. Developer checkout fallback `<exe_dir>/../../../std` or `<exe_dir>/../../../../std` (zero compile-time path tether).
pub fn resolve_std_root(cli_override: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = cli_override {
        return validate_explicit_std_dir(p, "--std-root");
    }
    if let Some(p) = std_root_override() {
        return validate_explicit_std_dir(&p, "--std-root");
    }
    if let Some(v) = std::env::var_os("CAIMAN_STD_ROOT").filter(|v| !v.is_empty()) {
        return validate_explicit_std_dir(Path::new(&v), "CAIMAN_STD_ROOT");
    }
    discover_std_from_exe()
}

/// Deterministic 4-tier `runtime` root discovery (`B-2531`):
/// 1. Explicit `cli_override` (`--runtime-root <dir>` CLI flag or process override).
/// 2. `CAIMAN_RUNTIME_ROOT` environment variable (when set and non-empty).
/// 3. Installed SDK layout `<exe_dir>/../share/caiman/runtime` (containing `rt.h` or `rt_main.h`).
/// 4. Developer checkout fallback `<exe_dir>/../../../runtime` or `<exe_dir>/../../../../runtime` (zero compile-time path tether).
pub fn resolve_runtime_root(cli_override: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = cli_override {
        return validate_explicit_runtime_dir(p, "--runtime-root");
    }
    if let Some(p) = runtime_root_override() {
        return validate_explicit_runtime_dir(&p, "--runtime-root");
    }
    if let Some(v) = std::env::var_os("CAIMAN_RUNTIME_ROOT").filter(|v| !v.is_empty()) {
        return validate_explicit_runtime_dir(Path::new(&v), "CAIMAN_RUNTIME_ROOT");
    }
    discover_runtime_from_exe()
}

/// Lane 351 (DECISIONS 117.351 D1, note 342a-1; upgraded in B-2531): the toolchain's canonical std root.
/// Dynamically respects `--std-root` (`set_std_root_override`), `CAIMAN_STD_ROOT`, `../share/caiman/std`,
/// and the in-tree developer checkout fallback without any compile-time build-host path tether.
pub(crate) fn std_root() -> Option<PathBuf> {
    resolve_std_root(None).ok()
}

/// `p` relative to `root`, with `..` steps when `p` is not under it: the manifest a claim refusal names, never absolute.
fn relative_shown(root: &Path, p: &Path) -> String {
    if let Ok(rest) = p.strip_prefix(root) {
        return rest.to_string_lossy().replace('\\', "/");
    }
    let (rc, pc): (Vec<_>, Vec<_>) = (root.components().collect(), p.components().collect());
    let common = rc.iter().zip(pc.iter()).take_while(|(a, b)| a == b).count();
    let mut parts: Vec<String> = vec!["..".to_string(); rc.len() - common];
    parts.extend(pc[common..].iter().map(|c| c.as_os_str().to_string_lossy().into_owned()));
    parts.join("/")
}

/// Lane 351 (D1 b): a manifest whose package is `std` and whose directory is not the std root is E1501, whichever way the loader
/// reads it (the file's own manifest, a parent or sibling manifest of the lane 340 pass, an own `std/` above an importer).
fn refuse_claimed_std(root: &Path, mp: &Path, m: &Manifest) -> Result<(), String> {
    if m.name != "std" {
        return Ok(());
    }
    let dir = mp.parent().and_then(|d| std::fs::canonicalize(d).ok());
    if dir.is_some() && dir == std_root() {
        return Ok(());
    }
    Err(format!(
        "error[E1501]: the manifest {} says `package = \"std\"`, but package std is the toolchain's: only the std directory that ships with the compiler may use the name; rename the package",
        relative_shown(root, mp)
    ))
}

/// Lane 351 (D1 a): the file a std import names, under the std root only; the upward walk is not used, so an own `std/`
/// directory cannot shadow the toolchain's std and a program with no `std/` above it can import it. The nearest `std/` directory
/// above the importer, when it is not the root (a symbolic link included, compared after canonicalization), is refused when its
/// manifest claims std (D1 b) and ignored otherwise.
fn find_std_file(l: &Loading, from: &Path, segs: &[String]) -> Result<Option<PathBuf>, String> {
    let root = std_root();
    let mut dir = from.parent();
    while let Some(d) = dir {
        let own = d.join("std");
        if own.is_dir() {
            // The nearest `std/` above the importer, the one the old upward walk used: the root, a claim, or ignored.
            if let Ok(canon) = std::fs::canonicalize(&own) {
                if Some(&canon) != root.as_ref() {
                    let mp = canon.join(pkg::MANIFEST);
                    if let Some(m) = std::fs::read_to_string(&mp).ok().and_then(|t| pkg::parse_manifest(&t).ok()) {
                        refuse_claimed_std(&l.root, &own.join(pkg::MANIFEST), &m)?;
                    }
                }
            }
            break;
        }
        dir = d.parent();
    }
    let Some(root) = root else { return Ok(None) };
    if segs.len() < 2 {
        return Ok(None);
    }
    let cand = root.join(format!("{}.cm", segs[1..].join("/")));
    Ok(cand.is_file().then_some(cand))
}

/// The manifest of the nearest directory above `file` that has one.
fn find_manifest(file: &Path) -> Option<PathBuf> {
    let mut dir = file.parent();
    while let Some(d) = dir {
        let cand = d.join(pkg::MANIFEST);
        if cand.is_file() {
            return Some(cand);
        }
        dir = d.parent();
    }
    None
}

/// Canonicalize a loaded file's `shown` path so emitted C, `--audit`, and diagnostics are independent
/// of `CAIMAN_STD_ROOT`, `cwd`, and build-host directory prefixes (B-2397).
fn canonical_shown(root: &Path, canon: &Path, pkg: &str, dir: Option<&str>) -> String {
    if let Some(std_dir) = std_root() {
        if let Ok(rel) = canon.strip_prefix(&std_dir) {
            let rel_slash = rel.to_string_lossy().replace('\\', "/");
            return if rel_slash.is_empty() { "std".to_string() } else { format!("std/{}", rel_slash) };
        }
    }
    if let Ok(rel) = canon.strip_prefix(root) {
        return rel.to_string_lossy().replace('\\', "/");
    }
    if let Some(pkg_dir) = dir {
        if let Ok(rel) = canon.strip_prefix(Path::new(pkg_dir)) {
            let rel_slash = rel.to_string_lossy().replace('\\', "/");
            return if pkg != pkg::DEFAULT_PKG && !pkg.is_empty() {
                format!("{}/{}", pkg, rel_slash)
            } else {
                rel_slash
            };
        }
    }
    let rel = relative_shown(root, canon);
    let mut h: u32 = 0x811c_9dc5;
    for b in rel.as_bytes() {
        h ^= *b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    let fname = canon.file_name().and_then(|n| n.to_str()).unwrap_or("file.cm");
    format!("ext/{:08x}/{}", h, fname)
}

/// `p` as `SrcFile.shown` shows a file: relative to the repository root, with `/` separators.
fn shown_path(root: &Path, p: &Path) -> String {
    p.strip_prefix(root).unwrap_or(p).to_string_lossy().replace('\\', "/")
}

/// The root that file names are shown relative to: the nearest ancestor of the entry with a `.git`, else the entry's
/// directory. Site ids do not depend on where the checkout lives.
fn repo_root(entry: &Path) -> PathBuf {
    let mut dir = entry.parent();
    while let Some(d) = dir {
        if d.join(".git").exists() {
            return d.to_path_buf();
        }
        dir = d.parent();
    }
    entry.parent().map(Path::to_path_buf).unwrap_or_default()
}

/// What one load builds up: the world, the files read so far (canonical path -> index in `world.files`), the
/// manifest of each package directory, and the root that file names are shown relative to.
struct Loading {
    world: World,
    seen: BTreeMap<PathBuf, usize>,
    by_manifest: BTreeMap<PathBuf, String>,
    root: PathBuf,
}

/// Reads `file` and, depth first in directive order, the files it names. Returns the index of `file` in
/// `world.files`; a file already read keeps its index, so a second import or a cycle does not read it again.
fn load_file(l: &mut Loading, file: &Path, depth: usize) -> Result<usize, String> {
    if depth > 16 {
        return Err(format!("import nesting too deep at {}", file.display()));
    }
    let canon = std::fs::canonicalize(file).map_err(|e| format!("cannot read {}: {}", file.display(), e))?;
    if let Some(&idx) = l.seen.get(&canon) {
        return Ok(idx);
    }
    let text = std::fs::read_to_string(&canon).map_err(|e| format!("cannot read {}: {}", file.display(), e))?;
    let idx = l.world.files.len();
    l.seen.insert(canon.clone(), idx);
    let (pkg, dir) = match find_manifest(&canon) {
        None => (pkg::DEFAULT_PKG.to_string(), None),
        Some(mp) => {
            let dir = mp.parent().map(|d| d.display().to_string());
            if let Some(name) = l.by_manifest.get(&mp) {
                (name.clone(), dir)
            } else {
                let mt = std::fs::read_to_string(&mp).map_err(|e| format!("cannot read {}: {}", mp.display(), e))?;
                let m = pkg::parse_manifest(&mt).map_err(|e| format!("{}: {}", mp.display(), e))?;
                refuse_claimed_std(&l.root, &mp, &m)?;
                // Lane 390 (D2, B-996): the package rules find a package by its name, so a program loads one manifest per name.
                if let Some((first, _)) = l.by_manifest.iter().find(|(_, n)| **n == m.name) {
                    return Err(format!(
                        "error[E1502]: package `{}` is declared by two manifests that this program loads: {} and {}; the foreign-library, lock and fan-in checks find a package by its name, so a program needs one manifest per name",
                        m.name,
                        shown_path(&l.root, first),
                        shown_path(&l.root, &mp)
                    ));
                }
                l.by_manifest.insert(mp, m.name.clone());
                let name = m.name.clone();
                l.world.manifests.push(m);
                (name, dir)
            }
        }
    };
    let shown = canonical_shown(&l.root, &canon, &pkg, dir.as_deref());
    // Each directive line becomes an empty line, so the lines of the text are the lines of the file.
    let mut body = String::new();
    let mut found = Vec::new();
    let mut item_seen = false;
    for (n, line) in text.lines().enumerate() {
        let n = n + 1;
        match directive(line).map_err(|e| format!("{}: line {}: {}", shown, n, e))? {
            Some(d) => {
                if item_seen {
                    return Err(format!("{}: line {}: `import` must come before the first item", shown, n));
                }
                found.push((d, n));
                body.push('\n');
            }
            None => {
                let t = line.trim();
                item_seen |= !t.is_empty() && !t.starts_with("//");
                body.push_str(line);
                body.push('\n');
            }
        }
    }
    l.world.files.push(SrcFile { path: canon.display().to_string(), pkg, text: body, dir, shown, ..Default::default() });
    for (d, line) in found {
        let (name, qual, path) = relative_name(&d);
        let Directive::Import(segs) = &d;
        let target = if segs[0] == "std" { find_std_file(l, &canon, segs)? } else { find_file(&canon, &name) };
        let target = target.ok_or_else(|| {
            if segs[0] == "std" && std_root().is_none() {
                format!("{}: import {} not found: the toolchain's std directory is missing (set CAIMAN_STD_ROOT to it)", file.display(), path)
            } else {
                format!("{}: import {} not found", file.display(), path)
            }
        })?;
        let target = load_file(l, &target, depth + 1)?;
        l.world.files[idx].imports.push(Import { qual, path, file: target, line });
    }
    Ok(idx)
}

/// Strips `import` directives from `text`, replacing each with an empty line (without resolving targets).
fn strip_directives(text: &str) -> Result<String, String> {
    let mut body = String::with_capacity(text.len());
    let mut item_seen = false;
    for (n, line) in text.lines().enumerate() {
        match directive(line).map_err(|e| format!("line {}: {}", n + 1, e))? {
            Some(_) => {
                if item_seen {
                    return Err(format!("line {}: `import` must come before the first item", n + 1));
                }
                body.push('\n');
            }
            None => {
                let t = line.trim();
                item_seen |= !t.is_empty() && !t.starts_with("//");
                body.push_str(line);
                body.push('\n');
            }
        }
    }
    Ok(body)
}

/// B-1966: top-level struct and enum names defined in unloaded `.cm` files belonging directly to manifest directory
/// `dir` (excluding `*_test.cm`, already-loaded files, and child directories that own their own `caiman.toml`).
/// Files that cannot be read or parsed are skipped without pulling unloaded modules into HIR, typechecking, or codegen.
pub(crate) fn unloaded_pkg_adts(dir: &Path, loaded_paths: &BTreeSet<PathBuf>) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    walk_unloaded_pkg_files(dir, loaded_paths, &mut |prog| {
        out.extend(prog.structs.into_iter().map(|s| s.name));
        out.extend(prog.enums.into_iter().map(|e| e.name));
    });
    out
}

/// B-1255: top-level struct field names defined in unloaded `.cm` files belonging directly to manifest directory `dir`.
pub(crate) fn unloaded_pkg_struct_fields(dir: &Path, loaded_paths: &BTreeSet<PathBuf>) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    walk_unloaded_pkg_files(dir, loaded_paths, &mut |prog| {
        for s in prog.structs {
            out.extend(s.fields.into_iter().map(|(f, _)| f));
        }
    });
    out
}

fn walk_unloaded_pkg_files(dir: &Path, loaded_paths: &BTreeSet<PathBuf>, visit: &mut dyn FnMut(crate::parser::Program)) {
    fn walk(cur: &Path, is_root: bool, loaded: &BTreeSet<PathBuf>, visited: &mut BTreeSet<PathBuf>, visit: &mut dyn FnMut(crate::parser::Program)) {
        let Ok(canon_dir) = std::fs::canonicalize(cur) else { return };
        if !visited.insert(canon_dir.clone()) {
            return;
        }
        if !is_root && canon_dir.join(pkg::MANIFEST).is_file() {
            return;
        }
        let Ok(rd) = std::fs::read_dir(&canon_dir) else { return };
        let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
        entries.sort();
        for path in entries {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
            if name.starts_with('.') {
                continue;
            }
            let Ok(md) = std::fs::metadata(&path) else { continue };
            if md.is_dir() {
                walk(&path, false, loaded, visited, visit);
            } else if md.is_file() && name.ends_with(".cm") && !name.ends_with("_test.cm") {
                let canon_file = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                if loaded.contains(&canon_file) || loaded.contains(&path) {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(&canon_file) else { continue };
                let Ok(body) = strip_directives(&text) else { continue };
                if let Ok((prog, _)) = crate::parser::parse_from(&body, 1, 0) {
                    visit(prog);
                }
            }
        }
    }
    let mut visited = BTreeSet::new();
    walk(dir, true, loaded_paths, &mut visited, visit);
}

/// Reads the entry file and every file it imports or includes (the contract of `pkg::load`): the world, with each
/// file's shown path, directives and base in the virtual line space, and the lint limits. A world with no manifest
/// anywhere has only the default package, which `pkg::analyze` does not check.
pub fn load_world(entry: &str) -> Result<(World, Limits), String> {
    let entry_canon = std::fs::canonicalize(entry).map_err(|e| format!("cannot read {}: {}", entry, e))?;
    let mut l = Loading { world: World::default(), seen: BTreeMap::new(), by_manifest: BTreeMap::new(), root: repo_root(&entry_canon) };
    load_file(&mut l, Path::new(entry), 0)?;
    let Loading { mut world, by_manifest, root, .. } = l;
    add_known_packages(&mut world, &by_manifest, &root)?;
    let mut limits = Limits::default();
    let mut dir = entry_canon.parent();
    while let Some(d) = dir {
        let cand = d.join(pkg::LINT_FILE);
        if cand.is_file() {
            let text = std::fs::read_to_string(&cand).map_err(|e| format!("cannot read {}: {}", cand.display(), e))?;
            limits = pkg::parse_limits(&text).map_err(|e| format!("{}: {}", cand.display(), e))?;
            break;
        }
        dir = d.parent();
    }
    limits.baseline = pkg::find_baseline(&entry_canon)?;
    // File i owns the virtual lines base+1 ..= base+lines+1: its lines, then one spare line for its end-of-file token.
    let mut base = 0;
    for f in world.files.iter_mut() {
        f.base = base;
        base += f.text.lines().count() + 1;
    }
    Ok((world, limits))
}

/// Lane 390 (DECISIONS 117.390 D1, D3; B-1183, B-996, B-1136): adds the manifests that a `depends` of the program resolves
/// to, and no other. The candidates are the manifest of the parent of each loaded package directory (lane 340 D7: for
/// `std/h2` that is `std/caiman.toml`) and the manifests of that parent's children. A candidate joins the world when its
/// package name is not already a manifest's in the world and some manifest in the world depends on that name, repeated
/// until nothing more joins (the dependency closure of the loaded packages). The first candidate wins a name (per parent directory: the parent's own manifest, then its children in sorted path
/// order). A candidate that cannot be read or parsed is skipped and noted for `skipped_manifests`; one that nothing
/// depends on is ignored, so it adds no manifest, no W1503 count and no error.
fn add_known_packages(world: &mut World, loaded: &BTreeMap<PathBuf, String>, root: &Path) -> Result<(), String> {
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut listed: BTreeSet<PathBuf> = BTreeSet::new();
    let dirs: BTreeSet<PathBuf> = loaded.keys().filter_map(|m| m.parent()?.parent().map(Path::to_path_buf)).collect();
    for parent in dirs {
        let mut cands = vec![parent.join(pkg::MANIFEST)];
        if let Ok(rd) = std::fs::read_dir(&parent) {
            let mut kids: Vec<PathBuf> = rd.filter_map(|e| e.ok()).map(|e| e.path().join(pkg::MANIFEST)).collect();
            kids.sort();
            cands.extend(kids);
        }
        for c in cands {
            if c.is_file() && !loaded.contains_key(&c) && listed.insert(c.clone()) {
                paths.push(c);
            }
        }
    }
    let mut skipped: Vec<String> = Vec::new();
    let mut pending: Vec<(PathBuf, Manifest)> = Vec::new();
    for mp in paths {
        match std::fs::read_to_string(&mp).map_err(|e| e.to_string()).and_then(|mt| pkg::parse_manifest(&mt)) {
            Ok(m) => {
                // Lane 351 (D1 b): a candidate that claims std is refused even when nothing depends on it.
                refuse_claimed_std(root, &mp, &m)?;
                pending.push((mp, m))
            }
            Err(why) => skipped.push(format!("help: the manifest {} was skipped: {}", shown_path(root, &mp), why)),
        }
    }
    let mut known: BTreeSet<String> = world.manifests.iter().map(|m| m.name.clone()).collect();
    loop {
        let wanted: BTreeSet<&String> = world.manifests.iter().flat_map(|m| m.depends.iter()).collect();
        let Some(i) = pending.iter().position(|(_, m)| !known.contains(&m.name) && wanted.contains(&m.name)) else { break };
        let name = pending[i].1.name.clone();
        if let Some(j) = pending.iter().enumerate().skip(i + 1).find_map(|(k, (_, m))| (m.name == name).then_some(k)) {
            return Err(format!(
                "error[E1502]: package `{}` is declared by two manifests that this program loads: {} and {}; the foreign-library, lock and fan-in checks find a package by its name, so a program needs one manifest per name",
                name,
                shown_path(root, &pending[i].0),
                shown_path(root, &pending[j].0)
            ));
        }
        let (_, m) = pending.remove(i);
        known.insert(m.name.clone());
        world.manifests.push(m);
    }
    SKIPPED.with(|s| *s.borrow_mut() = skipped);
    Ok(())
}

/// The line map (allocs::LineMap) of a world: for each file in order, `(shown, n)` for its lines 1..=lines+1, so that
/// virtual line `base + n` is line `n` of the file.
pub fn line_map(world: &World) -> LineMap {
    let mut map = Vec::new();
    for f in &world.files {
        let shown: Rc<str> = Rc::from(f.shown.as_str());
        for n in 1..=f.text.lines().count() + 1 {
            map.push((shown.clone(), n));
        }
    }
    map
}

/// The order the files join in: depth first, each file after the files it names, the entry last. A file marks itself
/// when it is first entered, so a cycle does not loop. This is the order of the include expansion this loader
/// replaces, when every directive of a file comes before its code. A file no directive reaches (only an in-memory
/// world has one) joins last, in World order.
pub fn join_order(world: &World) -> Vec<usize> {
    fn visit(world: &World, i: usize, marked: &mut [bool], out: &mut Vec<usize>) {
        marked[i] = true;
        for imp in &world.files[i].imports {
            if !marked[imp.file] {
                visit(world, imp.file, marked, out);
            }
        }
        out.push(i);
    }
    let mut out = Vec::new();
    let mut marked = vec![false; world.files.len()];
    if !world.files.is_empty() {
        visit(world, 0, &mut marked, &mut out);
    }
    for i in 0..world.files.len() {
        if !marked[i] {
            visit(world, i, &mut marked, &mut out);
        }
    }
    out
}

/// The per-file programs joined into one: every list in the order of the files.
fn join(parts: Vec<Program>) -> Program {
    let mut out = Program {
        fns: vec![],
        impls: vec![],
        converts: vec![],
        traits: vec![],
        trait_impls: vec![],
        structs: vec![],
        enums: vec![],
        statics: vec![],
        tests: vec![],
        examples: vec![],
        benches: vec![],
        registries: vec![],
        imported_from: 0,
    };
    for p in parts {
        let Program { fns, impls, converts, traits, trait_impls, structs, enums, statics, tests, examples, benches, registries, .. } = p;
        out.fns.extend(fns);
        out.impls.extend(impls);
        out.converts.extend(converts);
        out.traits.extend(traits);
        out.trait_impls.extend(trait_impls);
        out.structs.extend(structs);
        out.enums.extend(enums);
        out.statics.extend(statics);
        out.tests.extend(tests);
        out.examples.extend(examples);
        out.benches.extend(benches);
        out.registries.extend(registries);
    }
    out
}

/// A loaded program: the joined AST, the line map, the world it came from, and the lint limits.
pub struct Loaded {
    pub prog: Program,
    pub map: LineMap,
    pub world: World,
    /// The lint limits the package gate ran with (`doc` reads them for the examples hint).
    pub limits: Limits,
    /// What the package rules read after the type check (lane 447, `pkg::typed_checks`).
    pub typed: pkg::TypedCtx,
}

/// Why a program does not load: a problem with the files (`Fatal`), or diagnostics of the package rules or the parser.
#[derive(Debug)]
pub enum LoadError {
    Fatal(String),
    Diags(Vec<String>),
}

/// A `Fatal` message as the CLI prints it (lane 302, B-854; B-1518): the package gate's text already starts
/// `error[CODE]:`, so it gets no second `error: `; every other message (including a file named `error[E1].cm`) keeps
/// its `error: ` prefix.
pub fn fatal_line(msg: &str) -> String {
    let is_structured = msg
        .strip_prefix("error[")
        .and_then(|r| r.split_once("]:"))
        .is_some_and(|(code, _)| !code.is_empty() && code.bytes().all(|b| b.is_ascii_alphanumeric()));
    if is_structured {
        msg.to_string()
    } else {
        format!("error: {}", msg)
    }
}

/// An E1501/E1502 line of the package rules ends in `... at line N of <path>` with the file's absolute path; the same
/// line with the path shown relative to the repository root, as every other diagnostic (including the typed package pass)
/// shows a file (lane 390 C2, B-1344). Any other line is unchanged.
fn shown_pkg_err(line: &str, world: &World) -> String {
    if !line.starts_with("error[E1501]") && !line.starts_with("error[E1502]") {
        return line.to_string();
    }
    for f in &world.files {
        if let Some(head) = line.strip_suffix(f.path.as_str()).filter(|h| h.ends_with(" of ")) {
            return format!("{}{}", head, f.shown);
        }
    }
    line.to_string()
}

impl LoadError {
    /// The problem as one message: the file error, or the diagnostics joined by newlines.
    pub fn message(&self) -> String {
        match self {
            LoadError::Fatal(e) => e.clone(),
            LoadError::Diags(d) => d.join("\n"),
        }
    }
}

/// Loads the program of `entry`: the files, the name resolution (`resolve_world`), the first parse error, the package
/// rules (warnings to stderr, errors as `Fatal`), then the diagnostics of the resolver, and the join of the per-file
/// programs in join order. It also sets the line map and the names of this thread's display (`show_lines`) and the
/// source map of the C backend, before any diagnostic is returned, so each names its file.
pub fn load_program(entry: &str) -> Result<Loaded, LoadError> {
    let (world, limits) = load_world(entry).map_err(LoadError::Fatal)?;
    let mut res = resolve_world(&world);
    let map = line_map(&world);
    crate::cgen::set_source_map(map.clone());
    crate::allocs::set_file_packages(
        world.files.iter().flat_map(|f| [(f.shown.clone(), f.pkg.clone()), (f.path.clone(), f.pkg.clone())]).collect(),
    );
    set_display(map.clone());
    set_names(res.display.clone());
    // A file that does not parse first: the package rules would only see its items as missing (E1506), which hides the
    // parse error that names the fix (`pub struct` in a package file, for example).
    if let Some((_, e)) = res.parse_errors.first() {
        return Err(LoadError::Diags(vec![e.clone()]));
    }
    let mut a = pkg::analyze_resolved(&world, &res, &limits);
    let typed = std::mem::take(&mut a.typed);
    for w in &a.warnings {
        if DROP_H1607.with(std::cell::Cell::get) && w.contains("hint[H1607]") {
            continue; // lane 433 (B-941): `doc` prints this hint itself
        }
        eprintln!("{}", w);
    }
    if !a.errors.is_empty() {
        let mut errors: Vec<String> = a.errors.iter().map(|e| shown_pkg_err(e, &world)).collect();
        // Lane 390 (D3): a broken manifest next door is named exactly when it might be the cause of an E1507.
        if errors.iter().any(|e| e.starts_with("error[E1507]")) {
            errors.extend(SKIPPED.with(|s| s.borrow().clone()));
        }
        return Err(LoadError::Fatal(errors.join("\n")));
    }
    // Lane 221 (DECISIONS 116.183 D2/D7), moved here from main.rs `package_gate` by train T21: when the package rules
    // pass, cgen gets the `(lib, header)` of each `[foreign.X]` section, and emits `#include`s only for libraries
    // referenced after pruning.
    let lib_headers: Vec<(String, String)> = pkg::foreign_libs(&world).into_iter().map(|l| (l.name, l.header)).collect();
    crate::cgen::set_foreign_lib_headers(lib_headers);
    // Lane 393 (B-478, DECISIONS 117.393 D5), moved here from main.rs `load_or_exit` by lane 560 (B-1404, DECISIONS 117.560 D3):
    // the entry package's `stack_mb` goes to cgen on every load (None when the manifest has no key, so no value stays), so
    // `test` and `bench`, which call this function and not `load_or_exit`, build their C with the manifest budget as well.
    crate::cgen::set_stack_mb(pkg::entry_stack_mb(&world));
    if !res.errors.is_empty() {
        return Err(LoadError::Diags(std::mem::take(&mut res.errors)));
    }
    let mut parts = Vec::new();
    for i in join_order(&world) {
        let Some(mut p) = res.progs[i].take() else {
            return Err(LoadError::Fatal(format!("{}: internal error: the file did not parse", world.files[i].shown)));
        };
        let pkg = world.files[i].pkg.clone();
        for f in &mut p.fns {
            f.pkg = pkg.clone();
        }
        parts.push(p);
    }
    let mut prog = join(parts);
    // Lane 192 (A5): the files after the entry (`files[0]`) start at the first virtual line of `files[1]`.
    prog.imported_from = world.files.get(1).map_or(0, |f| f.base + 1);
    Ok(Loaded { prog, map, world, limits, typed })
}

/// Lane 433 (B-941, DECISIONS 117.433 D3): `doc` asks `load_program` not to print the H1607 hint on stderr, because the doc
/// prints it under the block. Every other warning and every other command is unchanged.
pub fn drop_h1607_warnings(on: bool) {
    DROP_H1607.with(|c| c.set(on));
}

thread_local! {
    /// Whether `load_program` leaves the H1607 hint out of the warnings it prints (set by `doc` only).
    static DROP_H1607: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The line map of the program this thread loaded last; `show_lines` reads it at the output edge.
    static DISPLAY: RefCell<LineMap> = const { RefCell::new(Vec::new()) };
    /// The internal names of that program (`acct$open`) and their display names (`acct.open`).
    static NAMES: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
    /// The `help:` lines for the sibling and parent manifests the last `load_world` on this thread skipped (lane 390, D3).
    static SKIPPED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// The line map of the program this thread loaded last, also when the load ended in diagnostics (the test runner
/// places a compile-fail program's carets with it).
pub fn display_map() -> LineMap {
    DISPLAY.with(|m| m.borrow().clone())
}

/// Sets the line map `show_lines` reads, for this thread.
pub fn set_display(map: LineMap) {
    DISPLAY.with(|m| *m.borrow_mut() = map);
}

/// Sets the display names `show_lines` reads, for this thread: the internal names of the loaded program.
pub fn set_names(names: Vec<(String, String)>) {
    NAMES.with(|n| *n.borrow_mut() = names);
}

/// `msg` with each internal name of the loaded program replaced by its display name (`acct$open` as `acct.open`). The
/// longest names go first, so `xacct$open` is not cut by `acct$open`.
fn show_names(msg: &str) -> String {
    NAMES.with(|n| {
        let mut pairs = n.borrow().clone();
        if pairs.is_empty() {
            return msg.to_string();
        }
        pairs.sort_by_key(|(i, _)| std::cmp::Reverse(i.len()));
        pairs.iter().fold(msg.to_string(), |m, (internal, shown)| m.replace(internal.as_str(), shown))
    })
}

/// `msg` with each ` at line N` that names a line of a file other than the entry file rewritten as
/// ` at line L of F` (L its line in F, F its shown path). A line of the entry file stays, and so does a line already
/// written with its file (` at line N of ...`). With no program loaded on this thread, the message is unchanged.
pub fn show_lines(msg: &str) -> String {
    let named = show_names(msg);
    DISPLAY.with(|m| {
        let m = m.borrow();
        let Some(entry) = m.first().map(|e| e.0.clone()) else {
            return named;
        };
        const AT: &str = " at line ";
        let mut out = String::new();
        let mut rest: &str = &named;
        while let Some(p) = rest.find(AT) {
            let head = p + AT.len();
            let digits = rest[head..].bytes().take_while(u8::is_ascii_digit).count();
            let tail = &rest[head + digits..];
            let other = rest[head..head + digits]
                .parse::<usize>()
                .ok()
                .and_then(|n| n.checked_sub(1))
                .and_then(|i| m.get(i))
                .filter(|(shown, _)| *shown != entry && !tail.starts_with(" of "));
            match other {
                Some((shown, line)) => out.push_str(&format!("{}{}{} of {}", &rest[..p], AT, line, shown)),
                None => out.push_str(&rest[..head + digits]),
            }
            rest = tail;
        }
        out.push_str(rest);
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directive_lines() {
        assert_eq!(directive("  import std.data;").unwrap(), Some(Directive::Import(vec!["std".to_string(), "data".to_string()])));
        assert_eq!(directive("include \"std/data.cm\";").unwrap_err(), "`include` is gone: write `import std.data;`");
        assert_eq!(directive("  include \"a-b/c.cm\";").unwrap_err(), "`include` is gone: write `import a.b;`");
        assert_eq!(directive("// import std.data;").unwrap(), None);
        assert_eq!(directive("importer(x);").unwrap(), None);
        assert!(directive("import a..b;").is_err());
        assert!(directive("import a.b").is_err());
    }

    #[test]
    fn lines_of_other_files_name_their_file() {
        let entry: Rc<str> = Rc::from("main.cm");
        let lib: Rc<str> = Rc::from("lib/h.cm");
        set_display(vec![(entry.clone(), 1), (entry.clone(), 2), (lib.clone(), 1), (lib.clone(), 2)]);
        assert_eq!(show_lines("error: x at line 2 (R-X-1)"), "error: x at line 2 (R-X-1)");
        assert_eq!(show_lines("error: x at line 4"), "error: x at line 2 of lib/h.cm");
        assert_eq!(show_lines("error: x at line 4 of lib/h.cm"), "error: x at line 4 of lib/h.cm");
        set_display(Vec::new());
        assert_eq!(show_lines("error: x at line 4"), "error: x at line 4");
    }

    #[test]
    fn resolve_std_and_runtime_roots_validate_explicit_overrides_and_checkout_discovery() {
        let std_dir = resolve_std_root(None).expect("checkout std root");
        assert!(std_dir.join("caiman.toml").is_file());
        let rt_dir = resolve_runtime_root(None).expect("checkout runtime root");
        assert!(rt_dir.join("rt.h").is_file() || rt_dir.join("rt_main.h").is_file());

        let missing = std::env::temp_dir().join(format!("caiman_missing_root_{}", std::process::id()));
        assert!(resolve_std_root(Some(&missing)).is_err());
        assert!(resolve_runtime_root(Some(&missing)).is_err());
    }
}
