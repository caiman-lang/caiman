//! The in-memory loader: the world of `prototype/src/loader.rs` built from the embedded `std` snapshot
//! ([`crate::vfs`]) and one program text, with no file system at all.
//!
//! It mirrors `loader::load_world` and `loader::load_program` step for step (directives, import resolution, the
//! manifest of each package, the dependency closure of the manifests, the virtual line space, the resolver, the
//! package rules and the join), so a program gets the same diagnostics, the same line numbers and the same joined
//! program as a program loaded from a checkout. The paths are synthetic (`/playground/...`): nothing of the host
//! ever reaches a diagnostic, the emitted C or the allocation report.
//!
//! What differs from the file loader, on purpose:
//!
//! * there is no upward walk for a `std` import: the snapshot is the toolchain's `std` root;
//! * `caiman-lint.toml` and the size baseline are not read (there is no directory above the entry), so the lint
//!   limits are the defaults and no violation is committed;
//! * `allocs::set_file_packages` is crate-private in the prototype, so the allocation report names the default
//!   package for every site instead of the real one.

use crate::loader::{self, Directive, LoadError, Loaded};
use crate::pkg::{self, Import, Limits, Manifest, SrcFile, World};
use super::vfs;
use std::collections::{BTreeMap, BTreeSet};

/// The synthetic root every path of the sandbox sits under.
pub const ROOT: &str = "/playground";
/// The synthetic `std` root: the snapshot of [`crate::vfs`] lives here.
pub const STD_ROOT: &str = "/playground/std";
/// The path of the program the request carries.
pub const ENTRY: &str = "/playground/main.cm";
/// The manifest file name (`pkg::MANIFEST` is crate-private in the prototype).
const MANIFEST: &str = "caiman.toml";

/// What one in-memory load builds up: the world, the files read so far (path -> index), the manifest of each
/// package directory, and the text of the entry file.
struct Loading {
    world: World,
    seen: BTreeMap<String, usize>,
    by_manifest: BTreeMap<String, String>,
    entry: String,
}

/// The text of a file of the sandbox: the entry program, or a file of the `std` snapshot.
fn read_file(path: &str, entry: &str) -> Option<String> {
    if path == ENTRY {
        return Some(entry.to_string());
    }
    let rel = path.strip_prefix(STD_ROOT)?.strip_prefix('/')?;
    vfs::read(rel).map(str::to_string)
}

/// Whether the sandbox holds a file at `path`.
fn has_file(path: &str) -> bool {
    path.strip_prefix(STD_ROOT).and_then(|r| r.strip_prefix('/')).is_some_and(|rel| vfs::has(rel))
}

/// Whether this target can read a file system at all. A host answers a path that cannot exist with `NotFound`; a
/// target without a file system (`wasm32-unknown-unknown`) answers every call with `ErrorKind::Unsupported`.
pub fn file_system_available() -> bool {
    match std::fs::symlink_metadata("caiman-playground-file-system-probe") {
        Err(e) => e.kind() != std::io::ErrorKind::Unsupported,
        Ok(_) => true,
    }
}

/// Whether an `error[E1502]` line is an I/O failure of the package lock check. `pkg::lock_errors` (pkg.rs:2070-2096)
/// formats every line as `error[E1502]: package `<pkg>`: <what>`, and an I/O failure is the only `<what>` that starts
/// with `cannot read`; every other E1502 (`uses ... which is not in its depends`, `imports ...`, the foreign library
/// rules) is a rule of the in-memory analysis.
pub fn lock_io_error_line(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("error[E1502]: package ") else { return false };
    match rest.split_once(": ") {
        Some((_, what)) => what.starts_with("cannot read"),
        None => false,
    }
}

/// The manifest of the nearest directory above `file` that has one.
fn find_manifest(file: &str) -> Option<String> {
    let mut dir = parent_of(file);
    while let Some(d) = dir {
        let cand = join_path(d, MANIFEST);
        if has_file(&cand) {
            return Some(cand);
        }
        dir = parent_of(d);
    }
    None
}

/// The directory of a path (`/playground/std` for `/playground/std/iter.cm`): `None` for the root and for a path
/// with no `/`, so an upward walk always ends.
fn parent_of(path: &str) -> Option<&str> {
    let (dir, _) = path.rsplit_once('/')?;
    if dir.is_empty() {
        if path == "/" {
            None
        } else {
            Some("/")
        }
    } else {
        Some(dir)
    }
}

/// `dir` joined with `name`, with `/` separators.
fn join_path(dir: &str, name: &str) -> String {
    if dir == "/" {
        format!("/{}", name)
    } else {
        format!("{}/{}", dir, name)
    }
}

/// The path a file is shown under: relative to the `std` root or to the sandbox root, never an absolute path, so a
/// diagnostic, the emitted C and the allocation report name no host directory (the shape of `canonical_shown`).
fn shown_path(canon: &str) -> String {
    if let Some(rel) = canon.strip_prefix(STD_ROOT).and_then(|r| r.strip_prefix('/')) {
        return format!("std/{}", rel);
    }
    if let Some(rel) = canon.strip_prefix(ROOT).and_then(|r| r.strip_prefix('/')) {
        return rel.to_string();
    }
    let name = canon.rsplit('/').next().unwrap_or(canon);
    format!("ext/{:08x}/{}", fnv32(canon), name)
}

/// FNV-1a 32 of a path, for the `ext/<hash>/<name>` fallback of [`shown_path`].
fn fnv32(s: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in s.as_bytes() {
        h ^= *b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// The file a relative import name refers to: searched from the directory of `from` up to the root.
fn find_file(from: &str, name: &str) -> Option<String> {
    let mut dir = parent_of(from);
    while let Some(d) = dir {
        let cand = join_path(d, name);
        if has_file(&cand) {
            return Some(cand);
        }
        dir = parent_of(d);
    }
    None
}

/// The file a `std` import names, under the snapshot only (`std.a.b` is `std/a/b.cm`).
fn find_std_file(segs: &[String]) -> Option<String> {
    if segs.len() < 2 {
        return None;
    }
    let cand = join_path(STD_ROOT, &format!("{}.cm", segs[1..].join("/")));
    has_file(&cand).then_some(cand)
}

/// Lane 351 (D1 b): only the directory that ships with the compiler may use the name `std`.
fn refuse_claimed_std(mp: &str, m: &Manifest) -> Result<(), String> {
    if m.name != "std" {
        return Ok(());
    }
    if parent_of(mp) == Some(STD_ROOT) {
        return Ok(());
    }
    Err(format!(
        "error[E1501]: the manifest {} says `package = \"std\"`, but package std is the toolchain's: only the std directory that ships with the compiler may use the name; rename the package",
        shown_path(mp)
    ))
}

/// Reads `file` and, depth first in directive order, the files it names. Returns the index of `file` in
/// `world.files`; a file already read keeps its index, so a second import or a cycle does not read it again.
fn load_file(l: &mut Loading, file: &str, depth: usize) -> Result<usize, String> {
    if depth > 16 {
        return Err(format!("import nesting too deep at {}", file));
    }
    if let Some(&idx) = l.seen.get(file) {
        return Ok(idx);
    }
    let text = read_file(file, &l.entry).ok_or_else(|| format!("cannot read {}", file))?;
    let idx = l.world.files.len();
    l.seen.insert(file.to_string(), idx);
    let (pkg, dir) = match find_manifest(file) {
        None => (pkg::DEFAULT_PKG.to_string(), None),
        Some(mp) => {
            let dir = parent_of(&mp).map(str::to_string);
            if let Some(name) = l.by_manifest.get(&mp) {
                (name.clone(), dir)
            } else {
                let mt = vfs::read(mp.strip_prefix(STD_ROOT).and_then(|r| r.strip_prefix('/')).unwrap_or("")).unwrap_or("");
                let m = pkg::parse_manifest(mt).map_err(|e| format!("{}: {}", mp, e))?;
                refuse_claimed_std(&mp, &m)?;
                // Lane 390 (D2, ref): the package rules find a package by its name, so a program loads one manifest per name.
                if let Some((first, _)) = l.by_manifest.iter().find(|(_, n)| **n == m.name) {
                    return Err(format!(
                        "error[E1502]: package `{}` is declared by two manifests that this program loads: {} and {}; the foreign-library, lock and fan-in checks find a package by its name, so a program needs one manifest per name",
                        m.name,
                        shown_path(first),
                        shown_path(&mp)
                    ));
                }
                l.by_manifest.insert(mp.clone(), m.name.clone());
                let name = m.name.clone();
                l.world.manifests.push(m);
                (name, dir)
            }
        }
    };
    let shown = shown_path(file);
    // Each directive line becomes an empty line, so the lines of the text are the lines of the file.
    let mut body = String::new();
    let mut found = Vec::new();
    let mut item_seen = false;
    for (n, line) in text.lines().enumerate() {
        let n = n + 1;
        match loader::directive(line).map_err(|e| format!("{}: line {}: {}", shown, n, e))? {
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
    l.world.files.push(SrcFile { path: file.to_string(), pkg, text: body, dir, shown, ..Default::default() });
    for (d, line) in found {
        let Directive::Import(segs) = &d;
        let (name, qual, path) = (format!("{}.cm", segs.join("/")), segs[segs.len() - 1].clone(), segs.join("."));
        let target = if segs[0] == "std" { find_std_file(segs) } else { find_file(file, &name) };
        let target = target.ok_or_else(|| format!("{}: import {} not found", file, path))?;
        let target = load_file(l, &target, depth + 1)?;
        l.world.files[idx].imports.push(Import { qual, path, file: target, line });
    }
    Ok(idx)
}

/// Lane 390 (DECISIONS 117.390 D1, D3): adds the manifests that a `depends` of the program resolves to, and no
/// other. The candidates are the manifest of the parent of each loaded package directory and the manifests of that
/// parent's children, over the snapshot instead of a directory listing.
fn add_known_packages(world: &mut World, loaded: &BTreeMap<String, String>) -> Result<Vec<String>, String> {
    let mut paths: Vec<String> = Vec::new();
    let mut listed: BTreeSet<String> = BTreeSet::new();
    let dirs: BTreeSet<String> = loaded.keys().filter_map(|m| parent_of(m).and_then(parent_of).map(str::to_string)).collect();
    for parent in dirs {
        // The parent's own manifest first, then its children in sorted path order (the first candidate wins a name).
        let mut cands = vec![join_path(&parent, MANIFEST)];
        let mut kids: Vec<String> = Vec::new();
        for (dir, _) in vfs::manifests() {
            // A child of `parent` in the snapshot: `<parent>/<child>/caiman.toml`.
            let abs = if dir.is_empty() { join_path(STD_ROOT, MANIFEST) } else { join_path(STD_ROOT, &join_path(dir, MANIFEST)) };
            if let Some(rest) = abs.strip_prefix(&format!("{}/", parent)) {
                if rest.ends_with(&format!("/{}", MANIFEST)) && rest.matches('/').count() == 1 {
                    kids.push(abs);
                }
            }
        }
        kids.sort();
        cands.extend(kids);
        for c in cands {
            if has_file(&c) && !loaded.contains_key(&c) && listed.insert(c.clone()) {
                paths.push(c);
            }
        }
    }
    let mut skipped: Vec<String> = Vec::new();
    let mut pending: Vec<(String, Manifest)> = Vec::new();
    for mp in paths {
        let text = vfs::read(mp.strip_prefix(STD_ROOT).and_then(|r| r.strip_prefix('/')).unwrap_or("")).unwrap_or("");
        match pkg::parse_manifest(text) {
            Ok(m) => {
                refuse_claimed_std(&mp, &m)?;
                pending.push((mp, m));
            }
            Err(why) => skipped.push(format!("help: the manifest {} was skipped: {}", shown_path(&mp), why)),
        }
    }
    let mut known: BTreeSet<String> = world.manifests.iter().map(|m| m.name.clone()).collect();
    loop {
        let wanted: BTreeSet<&String> = world.manifests.iter().flat_map(|m| m.depends.iter()).collect();
        let Some(i) = pending.iter().position(|(_, m)| !known.contains(&m.name) && wanted.contains(&m.name)) else {
            break;
        };
        let name = pending[i].1.name.clone();
        if let Some(j) = pending.iter().enumerate().skip(i + 1).find_map(|(k, (_, m))| (m.name == name).then_some(k)) {
            return Err(format!(
                "error[E1502]: package `{}` is declared by two manifests that this program loads: {} and {}; the foreign-library, lock and fan-in checks find a package by its name, so a program needs one manifest per name",
                name,
                shown_path(&pending[i].0),
                shown_path(&pending[j].0)
            ));
        }
        let (_, m) = pending.remove(i);
        known.insert(m.name.clone());
        world.manifests.push(m);
    }
    Ok(skipped)
}

/// The per-file programs joined into one: every list in the order of the files (the `join` of `loader.rs`).
fn join(parts: Vec<crate::parser::Program>) -> crate::parser::Program {
    let mut out = crate::parser::Program {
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
        let crate::parser::Program { fns, impls, converts, traits, trait_impls, structs, enums, statics, tests, examples, benches, registries, .. } = p;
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


/// Strips `import` directives from `text`, replacing each with an empty line (the `strip_directives` of
/// `loader.rs`, which is private there).
fn strip_directives(text: &str) -> Result<String, String> {
    let mut body = String::with_capacity(text.len());
    let mut item_seen = false;
    for (n, line) in text.lines().enumerate() {
        match loader::directive(line).map_err(|e| format!("line {}: {}", n + 1, e))? {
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

/// The absolute sandbox path of a snapshot key.
fn abs_of(key: &str) -> String {
    join_path(STD_ROOT, key)
}

/// The snapshot key of an absolute sandbox path under the `std` root.
fn key_of(abs: &str) -> Option<&str> {
    // The `std` root itself is the empty key: `/playground/std` is the package directory of the root package.
    match abs.strip_prefix(STD_ROOT) {
        Some("") => Some(""),
        Some(rest) => rest.strip_prefix('/'),
        None => None,
    }
}

/// The `.cm` files of the snapshot under the package directory `dir` (a snapshot key) that this load did not read,
/// parsed: the snapshot twin of `loader::walk_unloaded_pkg_files`.
fn walk_unloaded_pkg_files(dir: &str, loaded: &BTreeSet<String>, visit: &mut dyn FnMut(crate::parser::Program)) {
    fn walk(dir: &str, is_root: bool, loaded: &BTreeSet<String>, visited: &mut BTreeSet<String>, visit: &mut dyn FnMut(crate::parser::Program)) {
        if !visited.insert(dir.to_string()) {
            return;
        }
        // A subdirectory with its own manifest is another package.
        if !is_root && vfs::has(&join_path(dir, MANIFEST)) {
            return;
        }
        let prefix = if dir.is_empty() { String::new() } else { format!("{}/", dir) };
        let mut entries: Vec<&'static str> = vfs::VFS
            .iter()
            .map(|(p, _)| *p)
            .filter(|p| p.starts_with(&prefix) && !p[prefix.len()..].contains('/'))
            .collect();
        entries.sort();
        for path in entries {
            let name = path.rsplit('/').next().unwrap_or(path);
            if name.starts_with('.') {
                continue;
            }
            let is_dir = vfs::VFS.iter().any(|(p, _)| p.starts_with(&format!("{}/", path)));
            if is_dir {
                walk(path, false, loaded, visited, visit);
            } else if name.ends_with(".cm") && !name.ends_with("_test.cm") {
                if loaded.contains(&abs_of(path)) {
                    continue;
                }
                let Some(text) = vfs::read(path) else { continue };
                let Ok(body) = strip_directives(text) else { continue };
                if let Ok((prog, _)) = crate::parser::parse_from(&body, 1, 0) {
                    visit(prog);
                }
            }
        }
    }
    let mut visited = BTreeSet::new();
    walk(dir, true, loaded, &mut visited, visit);
}

/// The ADT names the package `pkg` defines in files this load did not read (the snapshot twin of
/// `loader::unloaded_pkg_adts`).
fn unloaded_pkg_adts(world: &World, pkg: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Some(dir) = package_dir(world, pkg) else { return out };
    let loaded: BTreeSet<String> = world.files.iter().filter(|f| f.pkg == pkg).map(|f| f.path.clone()).collect();
    walk_unloaded_pkg_files(&dir, &loaded, &mut |prog| {
        out.extend(prog.structs.into_iter().map(|s| s.name));
        out.extend(prog.enums.into_iter().map(|e| e.name));
    });
    out
}

/// The top-level struct field names the package `pkg` defines in files this load did not read (the snapshot twin of
/// `loader::unloaded_pkg_struct_fields`).
fn unloaded_pkg_struct_fields(world: &World, pkg: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Some(dir) = package_dir(world, pkg) else { return out };
    let loaded: BTreeSet<String> = world.files.iter().filter(|f| f.pkg == pkg).map(|f| f.path.clone()).collect();
    walk_unloaded_pkg_files(&dir, &loaded, &mut |prog| {
        for s in prog.structs {
            out.extend(s.fields.into_iter().map(|(f, _)| f));
        }
    });
    out
}

/// The snapshot directory of the package `pkg`, from the files of the world.
fn package_dir(world: &World, pkg: &str) -> Option<String> {
    let dir = world.files.iter().find(|f| f.pkg == pkg)?.dir.as_deref()?;
    key_of(dir).map(str::to_string)
}

/// Drops the E1506 lines the file loader answers from the package's directory. The package rules check a name of
/// `opaque`, `aggregates` or `classified_fields` against the files of the world and then against the `.cm` files of
/// the package's directory it did not read; in the sandbox those files are the snapshot, so the same rule is applied
/// here, against [`vfs`] instead of a directory listing. Nothing else is filtered: an `exposes` name is checked
/// against the loaded files in both loaders.
fn drop_snapshot_e1506(world: &World, errors: Vec<String>) -> Vec<String> {
    let mut adts: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut fields: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    errors
        .into_iter()
        .filter(|line| {
            let Some(rest) = line.strip_prefix("error[E1506]: package `") else { return true };
            let Some((pkg, rest)) = rest.split_once("` lists `") else { return true };
            let Some((name, rest)) = rest.split_once("` in `") else { return true };
            let Some(key) = rest.split('`').next() else { return true };
            match key {
                "opaque" | "aggregates" => !adts.entry(pkg.to_string()).or_insert_with(|| unloaded_pkg_adts(world, pkg)).contains(name),
                "classified_fields" => !fields.entry(pkg.to_string()).or_insert_with(|| unloaded_pkg_struct_fields(world, pkg)).contains(name),
                _ => true,
            }
        })
        .collect()
}

/// An E1501/E1502 line of the package rules ends in `... at line N of <path>` with the file's absolute path; the same
/// line with the path the sandbox shows (the `shown_pkg_err` of `loader.rs`).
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

/// Loads the program `src` against the `std` snapshot: the files, the name resolution, the first parse error, the
/// package rules (warnings returned, errors as `Fatal`), the diagnostics of the resolver, and the join of the
/// per-file programs in join order. It also sets the line map and the names of this thread's display, before any
/// diagnostic is returned.
pub fn load(src: &str) -> Result<(Loaded, Vec<String>), LoadError> {
    let mut l = Loading { world: World::default(), seen: BTreeMap::new(), by_manifest: BTreeMap::new(), entry: src.to_string() };
    load_file(&mut l, ENTRY, 0).map_err(LoadError::Fatal)?;
    let Loading { mut world, by_manifest, .. } = l;
    let skipped = add_known_packages(&mut world, &by_manifest).map_err(LoadError::Fatal)?;
    let limits = Limits::default();
    // File i owns the virtual lines base+1 ..= base+lines+1: its lines, then one spare line for its end-of-file token.
    let mut base = 0;
    for f in world.files.iter_mut() {
        f.base = base;
        base += f.text.lines().count() + 1;
    }
    let mut res = loader::resolve_world(&world);
    let map = loader::line_map(&world);
    crate::cgen::set_source_map(map.clone());
    loader::set_display(map.clone());
    loader::set_names(res.display.clone());
    // A file that does not parse first: the package rules would only see its items as missing (E1506), which hides the
    // parse error that names the fix.
    if let Some((_, e)) = res.parse_errors.first() {
        return Err(LoadError::Diags(vec![e.clone()]));
    }
    let mut a = pkg::analyze_resolved(&world, &res, &limits);
    let typed = std::mem::take(&mut a.typed);
    let warnings = std::mem::take(&mut a.warnings);
    let mut errors = drop_snapshot_e1506(&world, std::mem::take(&mut a.errors));
    // The lock check of a package reads its directory with `std::fs` (pkg.rs:2081 `symlink_metadata`). A target
    // without a file system answers every read with `ErrorKind::Unsupported`, which the check reports as an E1502
    // I/O failure instead of the "no lock" the read-only snapshot means: the snapshot ships no `caiman.lock` and no
    // `vendor/`, so the check has nothing to check and passes. Those lines go here, at the loader boundary; no other
    // E1502 and no other line is touched.
    if !file_system_available() {
        errors.retain(|line| !lock_io_error_line(line));
    }
    if !errors.is_empty() {
        let mut errors: Vec<String> = errors.iter().map(|e| shown_pkg_err(e, &world)).collect();
        // Lane 390 (D3): a broken manifest next door is named exactly when it might be the cause of an E1507.
        if errors.iter().any(|e| e.starts_with("error[E1507]")) {
            errors.extend(skipped);
        }
        return Err(LoadError::Fatal(errors.join("\n")));
    }
    // Lane 221: when the package rules pass, cgen gets the `(lib, header)` of each `[foreign.X]` section.
    let lib_headers: Vec<(String, String)> = pkg::foreign_libs(&world).into_iter().map(|l| (l.name, l.header)).collect();
    crate::cgen::set_foreign_lib_headers(lib_headers);
    // Lane 393: the entry package's `stack_mb` goes to cgen on every load.
    crate::cgen::set_stack_mb(pkg::entry_stack_mb(&world));
    if !res.errors.is_empty() {
        return Err(LoadError::Diags(std::mem::take(&mut res.errors)));
    }
    let mut parts = Vec::new();
    for i in loader::join_order(&world) {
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
    // Lane 192 (A5): the files after the entry start at the first virtual line of `files[1]`.
    prog.imported_from = world.files.get(1).map_or(0, |f| f.base + 1);
    Ok((Loaded { prog, map, world, limits, typed }, warnings))
}
