//! Static allocation-site report (`caiman-proto --emit-allocs`, lane 019, DECISIONS 103.6).
//!
//! Walks the checked AST and lists every place where the generated program allocates, copies, zeroes or converts
//! memory: Bytes buffers, frames of state machines, arenas, boxes, channels, `Cell` boxes. It never emits C and
//! never touches the runtime text; the C output of `--emit-c` is unchanged. The ids are designed to be passed into
//! generated C as constants later (lane 020), so they are stable: FNV-1a 64 of `package.function:kind:ordinal`, where the
//! ordinal counts sites of the same kind in the same function in source order (DECISIONS 103.9), so an edit above a
//! function, or a move of it, does not change its ids.
//!
//! Facts per site: kind, effects (alloc, zero, copy, charge, convert), source file and line (include expansion is
//! mapped back to the included file), function, package, loop depth, whether the function is called from a loop or runs
//! as a spawned riverflow (the hot-path flags), and the levers that may avoid the site. Levers are candidates from
//! syntactic patterns, not proofs; `tools/alloc_report.py` turns them into findings.

use crate::checker::is_builtin_name;
use crate::parser::{Block, Expr, ExprKind, FnDef, Pat, Program, Stmt, Type};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Maps a line of the include-expanded source back to (file, line in that file).
pub type LineMap = Vec<(std::rc::Rc<str>, usize)>;

/// A site kind. `name` is the stable spelling in both outputs and in the report schema.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    BytesNew,
    BytesWithCap,
    BytesFromStr,
    BytesGrow,
    BytesCopy,
    HostRead,
    HostWrite,
    Arena,
    ArenaBytes,
    ArenaValue,
    Frame,
    Task,
    Box,
    Chan,
    IntStr,
    StrCat,
    Own,
    Convert,
    Decode,
}

pub const ALL_KINDS: [Kind; 19] = [
    Kind::BytesNew,
    Kind::BytesWithCap,
    Kind::BytesFromStr,
    Kind::BytesGrow,
    Kind::BytesCopy,
    Kind::HostRead,
    Kind::HostWrite,
    Kind::Arena,
    Kind::ArenaBytes,
    Kind::ArenaValue,
    Kind::Frame,
    Kind::Task,
    Kind::Box,
    Kind::Chan,
    Kind::IntStr,
    Kind::StrCat,
    Kind::Own,
    Kind::Convert,
    Kind::Decode,
];

impl Kind {
    /// The kind has a run-time event the profile build counts (the others stay in the static list only).
    pub fn has_runtime_event(self) -> bool {
        !matches!(self, Kind::ArenaValue | Kind::Own | Kind::Convert | Kind::Decode | Kind::StrCat)
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::BytesNew => "bytes_new",
            Kind::BytesWithCap => "bytes_with_cap",
            Kind::BytesFromStr => "bytes_from_str",
            Kind::BytesGrow => "bytes_grow",
            Kind::BytesCopy => "bytes_copy",
            Kind::HostRead => "host_read",
            Kind::HostWrite => "host_write",
            Kind::Arena => "arena",
            Kind::ArenaBytes => "arena_bytes",
            Kind::ArenaValue => "arena_value",
            Kind::Frame => "frame",
            Kind::Task => "task",
            Kind::Box => "box",
            Kind::Chan => "chan",
            Kind::IntStr => "int_str",
            Kind::StrCat => "str_cat",
            Kind::Own => "own",
            Kind::Convert => "convert",
            Kind::Decode => "decode",
        }
    }

    /// What the site does to memory: `alloc` (a heap block or frame), `zero` (the block is cleared), `copy` (bytes are
    /// moved), `charge` (an arena budget charge, no heap block), `convert` (a conversion; may copy), `grow` (allocates
    /// only when the buffer is full).
    pub fn effects(self) -> &'static [&'static str] {
        match self {
            Kind::BytesNew => &["alloc", "zero"],
            Kind::BytesWithCap => &["alloc"],
            Kind::BytesFromStr => &["alloc", "zero", "copy"],
            Kind::BytesGrow => &["grow", "copy"],
            Kind::BytesCopy => &["copy"],
            Kind::HostRead | Kind::HostWrite => &["copy"],
            Kind::Arena => &["alloc"],
            Kind::ArenaBytes => &["alloc", "zero", "charge"],
            Kind::ArenaValue => &["charge"],
            Kind::Frame => &["alloc", "zero"],
            Kind::Task | Kind::Box | Kind::Chan | Kind::IntStr => &["alloc"],
            Kind::StrCat => &["alloc", "copy"],
            Kind::Own | Kind::Convert | Kind::Decode => &["convert"],
        }
    }

    /// The runtime counter this kind feeds today (`rt_st_site`), or "" when the runtime has no per-site counter.
    pub fn counter(self) -> &'static str {
        match self {
            Kind::BytesNew | Kind::ArenaBytes | Kind::BytesFromStr => "bytes",
            Kind::BytesWithCap => "bytes_cap",
            Kind::BytesGrow => "grow",
            Kind::Frame => "frame",
            Kind::Arena | Kind::Task | Kind::Box | Kind::Chan | Kind::IntStr => "block",
            _ => "",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Site {
    pub id: u64,
    pub kind: Kind,
    pub file: String,
    pub line: usize,
    /// The line in the include-expanded source (what the AST carries); the profile build matches sites by it.
    pub xline: usize,
    pub ordinal: usize,
    pub func: String,
    pub package: String,
    pub loop_depth: usize,
    /// The function is called, directly or through other calls, from inside a `while` loop.
    pub called_in_loop: bool,
    /// The function is a spawn target or reachable by calls from one: it runs once per spawned riverflow.
    pub in_spawned: bool,
    /// A size or count that is a literal, when the source gives one (`bytes_new(64)`: "64").
    pub size: Option<String>,
    /// For a frame or task: the callee. For a grow or copy: nothing.
    pub callee: Option<String>,
    pub levers: Vec<&'static str>,
    pub note: String,
}

impl Site {
    pub fn hot(&self) -> bool {
        self.loop_depth > 0 || self.called_in_loop || self.in_spawned
    }
}

/// A function of the program, for the call graph the core-map check walks.
#[derive(Clone, Debug)]
pub struct FnFact {
    pub name: String,
    pub file: String,
    pub line: usize,
    pub package: String,
    /// A call of it makes a frame (state machine).
    pub frame: bool,
    /// User functions it calls or spawns, sorted, without duplicates.
    pub calls: Vec<String>,
}

pub struct Report {
    pub sites: Vec<Site>,
    pub functions: Vec<FnFact>,
}

// ----- stable ids -----

fn fnv1a(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

thread_local! {
    /// File path (`f.shown` or canonical `f.path`) -> package name from the loaded `World` (B-240).
    static FILE_PKGS: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
}

pub(crate) fn set_file_packages(map: HashMap<String, String>) {
    FILE_PKGS.with(|m| *m.borrow_mut() = map);
}

fn manifest_pkg(file: &str) -> String {
    let p = Path::new(file);
    let candidate: Option<PathBuf> = if p.is_absolute() {
        Some(p.to_path_buf())
    } else if p.exists() || p.parent().is_some_and(|d| !d.as_os_str().is_empty() && d.exists()) {
        std::env::current_dir().ok().map(|cwd| cwd.join(p))
    } else {
        std::env::current_dir().ok().and_then(|cwd| {
            let mut anc = cwd.as_path();
            loop {
                let c = anc.join(p);
                if c.exists() || c.parent().is_some_and(|d| d.exists()) {
                    break Some(c);
                }
                anc = anc.parent()?;
            }
        })
    };
    let Some(cand) = candidate else {
        return crate::pkg::DEFAULT_PKG.to_string();
    };
    let mut dir = cand.parent();
    while let Some(d) = dir {
        let mp = d.join(crate::pkg::MANIFEST);
        if mp.is_file() {
            if let Ok(text) = std::fs::read_to_string(&mp) {
                if let Ok(m) = crate::pkg::parse_manifest(&text) {
                    return m.name;
                }
            }
        }
        if d.join(".git").exists() {
            break;
        }
        dir = d.parent();
    }
    crate::pkg::DEFAULT_PKG.to_string()
}

/// The real package of a source file from the loaded `World` / nearest `caiman.toml` manifest, or `main` for the
/// default package (B-240).
pub(crate) fn package_of(file: &str) -> String {
    if file.is_empty() || file == "?" {
        return crate::pkg::DEFAULT_PKG.to_string();
    }
    if let Some(pkg) = FILE_PKGS.with(|m| m.borrow().get(file).cloned()) {
        return pkg;
    }
    manifest_pkg(file)
}

// ----- classification of state machines (mirror of cgen.rs Cg::new; a test compares the two) -----

#[derive(Default)]
struct Edges {
    calls: Vec<(String, bool)>, // callee name, call site inside a loop
    spawns: Vec<String>,
    base: bool,
}

fn edges_of_fn(f: &FnDef) -> Edges {
    let mut e = Edges::default();
    edges_block(&f.body, 0, &mut e);
    e
}

fn edges_block(b: &Block, depth: usize, e: &mut Edges) {
    for st in &b.stmts {
        match st {
            Stmt::Let { value, .. }
            | Stmt::Var { value, .. }
            | Stmt::LetPair { value, .. }
            | Stmt::LetFields { value, .. }
            | Stmt::SetVar { value, .. }
            | Stmt::Assign { value, .. } => edges_expr(value, depth, e),
            Stmt::IndexAssign { index, value, .. } => {
                edges_expr(index, depth, e);
                edges_expr(value, depth, e);
            }
            Stmt::Expr(x) | Stmt::Discard(x) | Stmt::Return(x, _) => edges_expr(x, depth, e),
            Stmt::While { cond, body, .. } => {
                edges_expr(cond, depth + 1, e);
                edges_block(body, depth + 1, e);
            }
            Stmt::Break(_) | Stmt::Continue(_) => {}
        }
    }
    if let Some(t) = &b.tail {
        edges_expr(t, depth, e);
    }
}

fn edges_expr(x: &Expr, d: usize, e: &mut Edges) {
    match &x.kind {
        ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::Var(_) => {}
        ExprKind::Index { base, index } => {
            edges_expr(base, d, e);
            edges_expr(index, d, e);
        }
        ExprKind::VecLit(elems) => elems.iter().for_each(|a| edges_expr(a, d, e)),
        ExprKind::Call { name, args, .. } => {
            match name.as_str() {
                "send" | "__cls_audit_send" | "recv" | "yield" | "cancel" | "tcp_accept" | "tcp_connect" | "tcp_connect_to" | "tcp_read" | "stdin_read" | "tcp_write" | "tcp_sendfile" => e.base = true,
                "race" => {
                    e.base = true;
                    for a in args {
                        if let ExprKind::Var(n) = &a.kind {
                            e.spawns.push(n.clone());
                        }
                    }
                }
                "retry" => {
                    if let Some(Expr { kind: ExprKind::Var(f), .. }) = args.first() {
                        e.calls.push((f.clone(), d > 0));
                    }
                }
                _ => e.calls.push((name.clone(), d > 0)),
            }
            for a in args {
                edges_expr(a, d, e);
            }
        }
        ExprKind::Spawn { name, args } => {
            e.spawns.push(name.clone());
            for a in args {
                edges_expr(a, d, e);
            }
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            edges_expr(lhs, d, e);
            edges_expr(rhs, d, e);
        }
        ExprKind::Neg(a, _) | ExprKind::Not(a) | ExprKind::BitNot(a, _) => edges_expr(a, d, e),
        ExprKind::Try(a, site) => {
            if let Some(c) = site.borrow().clone() {
                e.calls.push((c, d > 0));
            }
            edges_expr(a, d, e);
        }
        ExprKind::If { cond, then, els } => {
            edges_expr(cond, d, e);
            edges_block(then, d, e);
            if let Some(b) = els {
                edges_block(b, d, e);
            }
        }
        ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => edges_block(b, d, e),
        ExprKind::With { value, body, .. } => {
            edges_expr(value, d, e);
            edges_block(body, d, e);
        }
        ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => {
            for (_, a) in fields {
                edges_expr(a, d, e);
            }
        }
        ExprKind::Variant { args, .. } | ExprKind::StaticCall { args, .. } => {
            for a in args {
                edges_expr(a, d, e);
            }
        }
        ExprKind::Field { base, .. } => edges_expr(base, d, e),
        ExprKind::Is { .. } => unreachable!("`is` is lowered to `match` before this pass (lower.rs)"),
        ExprKind::Match { scrut, arms } => {
            edges_expr(scrut, d, e);
            for a in arms {
                edges_expr(&a.body, d, e);
            }
        }
        ExprKind::Select { arms, .. } => {
            for a in arms {
                match &a.kind {
                    crate::parser::SelectArmKind::Recv { chan, .. } => edges_expr(chan, d, e),
                    crate::parser::SelectArmKind::Send { chan, val } => {
                        edges_expr(chan, d, e);
                        edges_expr(val, d, e);
                    }
                    crate::parser::SelectArmKind::CtxDone { ctx, .. } => edges_expr(ctx, d, e),
                    crate::parser::SelectArmKind::After(ms) => edges_expr(ms, d, e),
                    crate::parser::SelectArmKind::Default => {}
                }
                if !matches!(a.kind, crate::parser::SelectArmKind::Default) {
                    e.base = true;
                }
                edges_expr(&a.body, d, e);
            }
        }
        ExprKind::Decode { arg, .. } => edges_expr(arg, d, e),
        ExprKind::Method { recv, name, args, .. } => {
            if name == "join" {
                e.base = true;
            }
            edges_expr(recv, d, e);
            for a in args {
                edges_expr(a, d, e);
            }
        }
    }
}

/// Which functions get a frame per call: the state-machine classification of `cgen.rs`.
pub fn state_machines(prog: &Program) -> Vec<bool> {
    let idx: HashMap<&str, usize> = prog.fns.iter().enumerate().map(|(i, f)| (f.name.as_str(), i)).collect();
    let edges: Vec<Edges> = prog.fns.iter().map(edges_of_fn).collect();
    let mut sm: Vec<bool> = prog.fns.iter().enumerate().map(|(i, f)| edges[i].base || f.name == "main").collect();
    for s in &prog.structs {
        if let Some(u) = &s.unwind {
            if let Some(&i) = idx.get(u.fn_name.as_str()) {
                sm[i] = true;
            }
        }
    }
    let callees = |i: usize| -> Vec<usize> { edges[i].calls.iter().filter_map(|(c, _)| idx.get(c.as_str()).copied()).collect() };
    // A function on a call cycle is a state machine only if it can suspend (decision 103.60 amends 22.3), which the
    // propagation below decides; plain recursion runs on the C stack.
    for e in &edges {
        for n in &e.spawns {
            if let Some(&j) = idx.get(n.as_str()) {
                sm[j] = true;
            }
        }
    }
    loop {
        let mut changed = false;
        for i in 0..sm.len() {
            if !sm[i] && callees(i).iter().any(|&j| sm[j]) {
                sm[i] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    sm
}

// ----- recursion: call-cycle groups for tail calls (lane 065) -----

// Lane 432 (B-1041): the steps of `scc_ids` counted under test, so a test bounds the work and not the time.
#[cfg(test)]
thread_local!(pub(crate) static SCC_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) });

/// The strongly connected component of each function on a call cycle (None for one that does not recurse), from the
/// same call edges as `on_call_cycle`. Two functions with one id can call each other (lane 065, probe (e)): the id is
/// the smallest index in the component.
pub fn scc_ids(prog: &Program) -> Vec<Option<usize>> {
    let idx: HashMap<&str, usize> = prog.fns.iter().enumerate().map(|(i, f)| (f.name.as_str(), i)).collect();
    let adj: Vec<Vec<usize>> = prog.fns.iter().map(|f| edges_of_fn(f).calls.iter().filter_map(|(c, _)| idx.get(c.as_str()).copied()).collect()).collect();
    // Tarjan's algorithm, iterative (lane 432, B-1041: the reach matrix it replaces was quadratic in the chain depth).
    // `order` is the visit number, `UNSEEN` before the visit and `DONE` (above every number) once the component is popped.
    const UNSEEN: usize = usize::MAX;
    const DONE: usize = usize::MAX - 1;
    let n = prog.fns.len();
    let (mut order, mut low, mut stack, mut next) = (vec![UNSEEN; n], vec![0usize; n], Vec::new(), 0usize);
    let mut ids = vec![None; n];
    for root in 0..n {
        // (function, index of the next edge to follow; `UNSEEN` until the function is entered)
        let mut work = if order[root] == UNSEEN { vec![(root, UNSEEN)] } else { Vec::new() };
        while let Some(&(v, k)) = work.last() {
            #[cfg(test)]
            SCC_STEPS.with(|c| c.set(c.get() + 1));
            if k == UNSEEN {
                (order[v], low[v], next) = (next, next, next + 1);
                stack.push(v);
                work.last_mut().expect("work").1 = 0;
            } else if let Some(&w) = adj[v].get(k) {
                work.last_mut().expect("work").1 += 1;
                if order[w] == UNSEEN {
                    work.push((w, UNSEEN));
                } else {
                    low[v] = low[v].min(order[w]);
                }
            } else {
                work.pop();
                if let Some(&(parent, _)) = work.last() {
                    low[parent] = low[parent].min(low[v]);
                }
                if low[v] == order[v] {
                    // `v` roots a component. It is on a call cycle when it has two or more members or calls itself.
                    let comp = stack.split_off(stack.iter().rposition(|&x| x == v).expect("v is on the stack"));
                    let id = (comp.len() > 1 || adj[v].contains(&v)).then(|| comp.iter().copied().min().expect("component"));
                    for &x in &comp {
                        (order[x], ids[x]) = (DONE, id);
                    }
                }
            }
        }
    }
    ids
}

// ----- per-function use facts (for the lever patterns) -----

#[derive(Default, Clone)]
struct Uses {
    reads: usize,
    writes: usize,
    copy_dest: usize,
    returned: bool,
    /// Used as the whole value of a `let`, `var`, assignment: the buffer moves into another name.
    moved: usize,
    /// Written via an offset call (`bytes_set`, `bytes_put_*`, `bytes_copy`, non-zero `bytes_truncate`)
    /// that is not provably sequential from 0 (`off <= filled_len`), so `bytes_with_cap` could hit an `R-BYT-1` hole error.
    scattered_write: bool,
    /// Filled prefix length guaranteed in straight-line code since allocation or `bytes_clear`; `None` after control flow or unknown-length ops.
    seq_len: Option<u64>,
}

const WRITE_FIRST: [&str; 11] = [
    "bytes_set",
    "bytes_copy",
    "bytes_put_i16",
    "bytes_put_i32",
    "bytes_put_i64",
    "bytes_put_be",
    "bytes_put_text_int",
    "bytes_clear",
    "bytes_truncate",
    "bytes_push_be",
    "bytes_push_copy",
];

fn nonneg_int(e: &Expr) -> Option<u64> {
    match &e.kind {
        ExprKind::Int(n, _) if *n >= 0 => Some(*n as u64),
        _ => None,
    }
}

fn invalidate_seq(u: &mut HashMap<String, Uses>) {
    for v in u.values_mut() {
        v.seq_len = None;
    }
}

fn is_fresh_bytes_alloc(e: &Expr, shadowed: &dyn Fn(&str) -> bool) -> bool {
    matches!(&e.kind, ExprKind::Call { name, .. } if matches!(name.as_str(), "bytes_new" | "bytes_with_cap") && !shadowed(name))
}

fn uses_block(b: &Block, u: &mut HashMap<String, Uses>, shadowed: &dyn Fn(&str) -> bool) {
    for st in &b.stmts {
        match st {
            Stmt::Let { name, value, .. } | Stmt::Var { name, value, .. } => {
                if let ExprKind::Var(n) = &value.kind {
                    let e = u.entry(n.clone()).or_default();
                    e.moved += 1;
                    e.seq_len = None;
                } else {
                    uses_expr(value, u, shadowed);
                }
                let seq = if is_fresh_bytes_alloc(value, shadowed) { Some(0) } else { None };
                u.entry(name.clone()).or_default().seq_len = seq;
            }
            Stmt::LetPair { tx, rx, value, .. } => {
                if let ExprKind::Var(n) = &value.kind {
                    let e = u.entry(n.clone()).or_default();
                    e.moved += 1;
                    e.seq_len = None;
                } else {
                    uses_expr(value, u, shadowed);
                }
                u.entry(tx.clone()).or_default().seq_len = None;
                u.entry(rx.clone()).or_default().seq_len = None;
            }
            Stmt::LetFields { fields, value, .. } => {
                if let ExprKind::Var(n) = &value.kind {
                    let e = u.entry(n.clone()).or_default();
                    e.moved += 1;
                    e.seq_len = None;
                } else {
                    uses_expr(value, u, shadowed);
                }
                for f in fields {
                    u.entry(f.clone()).or_default().seq_len = None;
                }
            }
            Stmt::SetVar { name, value, .. } => {
                if let ExprKind::Var(n) = &value.kind {
                    let e = u.entry(n.clone()).or_default();
                    e.moved += 1;
                    e.seq_len = None;
                } else {
                    uses_expr(value, u, shadowed);
                }
                let seq = if is_fresh_bytes_alloc(value, shadowed) { Some(0) } else { None };
                u.entry(name.clone()).or_default().seq_len = seq;
            }
            Stmt::Assign { base, value, .. } => {
                if let ExprKind::Var(n) = &value.kind {
                    let e = u.entry(n.clone()).or_default();
                    e.moved += 1;
                    e.seq_len = None;
                } else {
                    uses_expr(value, u, shadowed);
                }
                u.entry(base.clone()).or_default().seq_len = None;
            }
            Stmt::IndexAssign { index, value, .. } => {
                uses_expr(index, u, shadowed);
                uses_expr(value, u, shadowed);
            }
            Stmt::Expr(x) | Stmt::Discard(x) => uses_expr(x, u, shadowed),
            Stmt::Return(x, _) => {
                if let ExprKind::Var(n) = &x.kind {
                    u.entry(n.clone()).or_default().returned = true;
                }
                uses_expr(x, u, shadowed)
            }
            Stmt::While { cond, body, .. } => {
                invalidate_seq(u);
                uses_expr(cond, u, shadowed);
                uses_block(body, u, shadowed);
                invalidate_seq(u);
            }
            Stmt::Break(_) | Stmt::Continue(_) => {}
        }
    }
    if let Some(t) = &b.tail {
        if let ExprKind::Var(n) = &t.kind {
            u.entry(n.clone()).or_default().returned = true;
        }
        uses_expr(t, u, shadowed);
    }
}

fn uses_expr(x: &Expr, u: &mut HashMap<String, Uses>, sh: &dyn Fn(&str) -> bool) {
    match &x.kind {
        ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) => {}
        ExprKind::Var(n) => u.entry(n.clone()).or_default().reads += 1,
        ExprKind::Call { name, args, .. } => {
            let builtin_write = WRITE_FIRST.contains(&name.as_str()) && !sh(name);
            for (k, a) in args.iter().enumerate() {
                if builtin_write && k == 0 {
                    continue;
                }
                uses_expr(a, u, sh);
            }
            if builtin_write {
                if let Some(a0) = args.first() {
                    if let ExprKind::Var(n) = &a0.kind {
                        let e = u.entry(n.clone()).or_default();
                        e.writes += 1;
                        match name.as_str() {
                            "bytes_copy" => {
                                e.copy_dest += 1;
                                let off = args.get(1).and_then(nonneg_int);
                                let width = args.get(4).and_then(nonneg_int);
                                match (off, e.seq_len) {
                                    (Some(0), cur) => {
                                        e.seq_len = cur.and_then(|c| width.and_then(|w| w.checked_add(0).map(|end| c.max(end))));
                                    }
                                    (Some(o), Some(cur)) if o <= cur => {
                                        e.seq_len = width.and_then(|w| o.checked_add(w)).map(|end| cur.max(end));
                                    }
                                    _ => {
                                        e.scattered_write = true;
                                        e.seq_len = None;
                                    }
                                }
                            }
                            "bytes_set" | "bytes_put_i16" | "bytes_put_i32" | "bytes_put_i64" | "bytes_put_be" | "bytes_put_text_int" => {
                                let off = args.get(1).and_then(nonneg_int);
                                let width = match name.as_str() {
                                    "bytes_set" => Some(1),
                                    "bytes_put_i16" => Some(2),
                                    "bytes_put_i32" => Some(4),
                                    "bytes_put_i64" => Some(8),
                                    "bytes_put_be" => args.get(2).and_then(nonneg_int),
                                    _ => None,
                                };
                                match (off, e.seq_len) {
                                    (Some(0), cur) => {
                                        e.seq_len = cur.and_then(|c| width.map(|w| c.max(w)));
                                    }
                                    (Some(o), Some(cur)) if o <= cur => {
                                        e.seq_len = width.and_then(|w| o.checked_add(w)).map(|end| cur.max(end));
                                    }
                                    _ => {
                                        e.scattered_write = true;
                                        e.seq_len = None;
                                    }
                                }
                            }
                            "bytes_clear" => e.seq_len = Some(0),
                            "bytes_truncate" => {
                                let n_const = args.get(1).and_then(nonneg_int);
                                match (n_const, e.seq_len) {
                                    (Some(0), _) => e.seq_len = Some(0),
                                    (Some(k), Some(cur)) if k <= cur => e.seq_len = Some(k),
                                    _ => {
                                        e.scattered_write = true;
                                        e.seq_len = None;
                                    }
                                }
                            }
                            "bytes_push_be" => {
                                let width = args.get(1).and_then(nonneg_int);
                                e.seq_len = e.seq_len.and_then(|cur| width.and_then(|w| cur.checked_add(w)));
                            }
                            "bytes_push_copy" => {
                                let width = args.get(3).and_then(nonneg_int);
                                e.seq_len = e.seq_len.and_then(|cur| width.and_then(|w| cur.checked_add(w)));
                            }
                            _ => {}
                        }
                    } else {
                        uses_expr(a0, u, sh);
                    }
                }
            } else {
                // Any non-pure/user call taking a Var buffer could mutate its length; drop straight-line prefix knowledge.
                let read_only = !sh(name)
                    && matches!(
                        name.as_str(),
                        "bytes_len"
                            | "bytes_cap"
                            | "bytes_get"
                            | "bytes_get_i16"
                            | "bytes_get_i32"
                            | "bytes_get_i64"
                            | "bytes_get_be"
                            | "bytes_eq"
                            | "bytes_eq_str"
                            | "slice"
                            | "print"
                            | "crc32c"
                            | "str_from_bytes"
                            | "wrapping_add"
                            | "wrapping_sub"
                            | "wrapping_mul"
                            | "bytes_hash64"
                            | "str_hash64"
                    );
                if !read_only {
                    for a in args {
                        if let ExprKind::Var(n) = &a.kind {
                            if let Some(e) = u.get_mut(n) {
                                e.seq_len = None;
                            }
                        }
                    }
                }
            }
        }
        ExprKind::Spawn { args, .. } => {
            for a in args {
                uses_expr(a, u, sh);
            }
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            uses_expr(lhs, u, sh);
            uses_expr(rhs, u, sh);
        }
        ExprKind::Neg(a, _) | ExprKind::Not(a) | ExprKind::BitNot(a, _) | ExprKind::Try(a, _) => uses_expr(a, u, sh),
        ExprKind::If { cond, then, els } => {
            uses_expr(cond, u, sh);
            invalidate_seq(u);
            uses_block(then, u, sh);
            if let Some(b) = els {
                invalidate_seq(u);
                uses_block(b, u, sh);
            }
            invalidate_seq(u);
        }
        ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => {
            invalidate_seq(u);
            uses_block(b, u, sh);
            invalidate_seq(u);
        }
        ExprKind::With { value, body, .. } => {
            uses_expr(value, u, sh);
            invalidate_seq(u);
            uses_block(body, u, sh);
            invalidate_seq(u);
        }
        ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => {
            for (_, a) in fields {
                uses_expr(a, u, sh);
            }
        }
        ExprKind::Variant { args, .. } | ExprKind::StaticCall { args, .. } => {
            for a in args {
                uses_expr(a, u, sh);
            }
        }
        ExprKind::Field { base, .. } => uses_expr(base, u, sh),
        ExprKind::Index { base, index } => {
            uses_expr(base, u, sh);
            uses_expr(index, u, sh);
        }
        ExprKind::VecLit(elems) => elems.iter().for_each(|a| uses_expr(a, u, sh)),
        ExprKind::Is { .. } => unreachable!("`is` is lowered to `match` before this pass (lower.rs)"),
        ExprKind::Match { scrut, arms } => {
            uses_expr(scrut, u, sh);
            for a in arms {
                invalidate_seq(u);
                uses_expr(&a.body, u, sh);
            }
            invalidate_seq(u);
        }
        ExprKind::Select { arms, .. } => {
            for a in arms {
                match &a.kind {
                    crate::parser::SelectArmKind::Recv { chan, .. } => uses_expr(chan, u, sh),
                    crate::parser::SelectArmKind::Send { chan, val } => {
                        uses_expr(chan, u, sh);
                        uses_expr(val, u, sh);
                    }
                    crate::parser::SelectArmKind::CtxDone { ctx, .. } => uses_expr(ctx, u, sh),
                    crate::parser::SelectArmKind::After(ms) => uses_expr(ms, u, sh),
                    crate::parser::SelectArmKind::Default => {}
                }
            }
            for a in arms {
                invalidate_seq(u);
                uses_expr(&a.body, u, sh);
            }
            invalidate_seq(u);
        }
        ExprKind::Decode { arg, .. } => uses_expr(arg, u, sh),
        ExprKind::Method { recv, args, .. } => {
            uses_expr(recv, u, sh);
            for a in args {
                uses_expr(a, u, sh);
            }
        }
    }
}

// ----- the walk -----

struct Raw {
    kind: Kind,
    line: usize,
    func: usize,
    loop_depth: usize,
    size: Option<String>,
    callee: Option<String>,
    bound: Option<String>,
    invariant_size: bool,
    note: String,
}

struct Walk<'a> {
    idx: HashMap<&'a str, usize>,
    sm: &'a [bool],
    cur: usize,
    depth: usize,
    /// Names declared inside a loop body (variant between iterations), one set per nesting level.
    loop_locals: Vec<HashSet<String>>,
    assigned: HashSet<String>,
    raws: Vec<Raw>,
    /// The `Cell` fields of each struct, in declaration order (lane 445, B-831): `new_in` makes one box per such field.
    cell_fields: HashMap<&'a str, usize>,
}

fn strip_mode(t: &Type) -> &Type {
    let mut t = t;
    while matches!(t.name.as_str(), "borrow" | "unique" | "var") && t.args.len() == 1 {
        t = &t.args[0];
    }
    t
}

fn lit_size(e: &Expr) -> Option<String> {
    match &e.kind {
        ExprKind::Int(n, _) => Some(n.to_string()),
        ExprKind::Str(s) => Some(s.len().to_string()),
        _ => None,
    }
}

impl<'a> Walk<'a> {
    fn user_fn(&self, name: &str) -> Option<usize> {
        self.idx.get(name).copied()
    }

    fn shadowed(&self, name: &str) -> bool {
        self.idx.contains_key(name) && is_builtin_name(name)
    }

    fn is_builtin(&self, name: &str) -> bool {
        !self.shadowed(name) && is_builtin_name(name)
    }

    fn push(&mut self, kind: Kind, line: usize, size: Option<String>, callee: Option<String>, bound: Option<String>, invariant: bool, note: &str) {
        self.raws.push(Raw {
            kind,
            line,
            func: self.cur,
            loop_depth: self.depth,
            size,
            callee,
            bound,
            invariant_size: invariant,
            note: note.to_string(),
        });
    }

    fn declare(&mut self, name: &str) {
        if let Some(top) = self.loop_locals.last_mut() {
            top.insert(name.to_string());
        }
    }

    /// A size expression that has the same value on every iteration of the enclosing loops: literals, parameters and
    /// variables declared outside every loop and never reassigned, and arithmetic or `bytes_len` of those.
    fn invariant(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) => true,
            ExprKind::Var(n) => !self.assigned.contains(n) && !self.loop_locals.iter().any(|s| s.contains(n)),
            ExprKind::Binary { lhs, rhs, .. } => self.invariant(lhs) && self.invariant(rhs),
            ExprKind::Field { base, .. } => self.invariant(base),
            ExprKind::Call { name, args, .. } if (name == "bytes_len" || name == "bytes_cap") && !self.shadowed(name) => args.iter().all(|a| self.invariant(a)),
            _ => false,
        }
    }

    fn block(&mut self, b: &'a Block) {
        for st in &b.stmts {
            self.stmt(st);
        }
        if let Some(t) = &b.tail {
            self.expr(t, None);
        }
    }

    fn stmt(&mut self, st: &'a Stmt) {
        match st {
            Stmt::Let { name, value, .. } | Stmt::Var { name, value, .. } => {
                self.expr(value, Some(name));
                self.declare(name);
            }
            Stmt::LetPair { tx, rx, value, .. } => {
                self.expr(value, None);
                self.declare(tx);
                self.declare(rx);
            }
            Stmt::LetFields { fields, value, .. } => {
                self.expr(value, None);
                for f in fields {
                    self.declare(f);
                }
            }
            Stmt::SetVar { value, .. } | Stmt::Assign { value, .. } => self.expr(value, None),
            Stmt::IndexAssign { index, value, .. } => {
                self.expr(index, None);
                self.expr(value, None);
            }
            Stmt::Expr(x) | Stmt::Discard(x) | Stmt::Return(x, _) => self.expr(x, None),
            Stmt::While { cond, body, .. } => {
                self.depth += 1;
                self.loop_locals.push(HashSet::new());
                self.expr(cond, None);
                self.block(body);
                self.loop_locals.pop();
                self.depth -= 1;
            }
            Stmt::Break(_) | Stmt::Continue(_) => {}
        }
    }

    fn expr(&mut self, e: &'a Expr, bound: Option<&String>) {
        let line = e.line;
        let b = bound.cloned();
        match &e.kind {
            ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::Var(_) => {}
            ExprKind::Call { name, args, .. } => {
                for a in args {
                    self.expr(a, None);
                }
                self.call(name, args, line, b);
            }
            ExprKind::Spawn { name, args } => {
                for a in args {
                    self.expr(a, None);
                }
                self.push(Kind::Frame, line, None, Some(name.clone()), None, false, "spawn: frame of the new riverflow");
                self.push(Kind::Task, line, None, Some(name.clone()), None, false, "spawn: task record");
            }
            ExprKind::Binary { op, lhs, rhs, ty } => {
                self.expr(lhs, None);
                self.expr(rhs, None);
                if *op == crate::parser::BinOp::Add && crate::types::is_str_cat_site(ty) {
                    self.push(Kind::StrCat, line, None, None, None, false, "concatenates two Str values into a new heap-allocated Str");
                }
            }
            ExprKind::Neg(a, _) | ExprKind::Not(a) | ExprKind::BitNot(a, _) => self.expr(a, None),
            ExprKind::Try(a, site) => {
                self.expr(a, None);
                if let Some(c) = site.borrow().clone() {
                    self.push(Kind::Convert, line, None, Some(c), None, false, "`?` converts the error with an impl Convert");
                }
            }
            ExprKind::If { cond, then, els } => {
                self.expr(cond, None);
                self.block(then);
                if let Some(x) = els {
                    self.block(x);
                }
            }
            ExprKind::Block(x) | ExprKind::TryBlock(x) => self.block(x),
            ExprKind::With { name, value, body, .. } => {
                self.expr(value, None);
                self.declare(name);
                self.block(body);
            }
            ExprKind::Arena { name, budget, block } => {
                if let Some(bd) = budget {
                    self.expr(bd, None);
                }
                self.push(Kind::Arena, line, None, None, None, false, "arena object; its Bytes and values are freed together at the block end");
                self.declare(name);
                self.block(block);
            }
            ExprKind::NewIn { ty, fields, .. } => {
                for (_, a) in fields {
                    self.expr(a, None);
                }
                self.push(Kind::ArenaValue, line, None, None, None, false, "struct value charged to its arena; no heap block");
                // Lane 445 (B-831): `new_in` makes the box of each `Cell` field with `rt_cell_box_in`, linked into the arena's block
                // list, so the arena's end frees it. One `box` site per Cell field, at the `new_in` line, after the field values.
                for _ in 0..self.cell_fields.get(ty.as_str()).copied().unwrap_or(0) {
                    self.push(Kind::Box, line, None, None, None, false, "new_in boxes each Cell field in the arena's block list; freed with the arena");
                }
            }
            ExprKind::StructLit { fields, .. } => {
                for (_, a) in fields {
                    self.expr(a, None);
                }
            }
            ExprKind::Variant { args, .. } | ExprKind::StaticCall { args, .. } => {
                for a in args {
                    self.expr(a, None);
                }
            }
            ExprKind::Field { base, .. } => self.expr(base, None),
        ExprKind::Index { base, index } => {
            self.expr(base, None);
            self.expr(index, None);
        }
        ExprKind::VecLit(elems) => {
            for a in elems {
                self.expr(a, None);
            }
        }
            ExprKind::Is { .. } => unreachable!("`is` is lowered to `match` before this pass (lower.rs)"),
            ExprKind::Match { scrut, arms } => {
                self.expr(scrut, None);
                for a in arms {
                    if let Pat::Bind(n) = &a.pat {
                        self.declare(n);
                    }
                    self.expr(&a.body, None);
                }
            }
            ExprKind::Select { arms, .. } => {
                for a in arms {
                    match &a.kind {
                        crate::parser::SelectArmKind::Recv { chan, .. } => self.expr(chan, None),
                        crate::parser::SelectArmKind::Send { chan, val } => {
                            self.expr(chan, None);
                            self.expr(val, None);
                        }
                        crate::parser::SelectArmKind::CtxDone { ctx, .. } => self.expr(ctx, None),
                        crate::parser::SelectArmKind::After(ms) => self.expr(ms, None),
                        crate::parser::SelectArmKind::Default => {}
                    }
                }
                for a in arms {
                    match &a.kind {
                        crate::parser::SelectArmKind::Recv { bind, .. }
                        | crate::parser::SelectArmKind::CtxDone { bind, .. } => self.declare(bind),
                        _ => {}
                    }
                    self.expr(&a.body, None);
                }
            }
            ExprKind::Decode { arg, .. } => {
                self.expr(arg, None);
                self.push(Kind::Decode, line, None, None, None, false, "decode builds a typed value from text");
            }
            ExprKind::Method { recv, name, args, .. } => {
                self.expr(recv, None);
                for a in args {
                    self.expr(a, None);
                }
                if name == "set" && args.len() == 1 {
                    self.push(Kind::Box, line, None, None, None, false, "Cell.set boxes the value in a heap block, linked into the arena that owns the box it replaces (freed with it); a cell no arena owns keeps a block the exit frees");
                }
            }
        }
    }

    fn call(&mut self, name: &str, args: &'a [Expr], line: usize, bound: Option<String>) {
        if !self.shadowed(name) {
            let size0 = args.first().and_then(lit_size);
            let inv0 = args.first().map_or(true, |a| self.invariant(a));
            match name {
                "bytes_new" => return self.push(Kind::BytesNew, line, size0, None, bound, inv0, "zeroed buffer, len = cap = n"),
                "bytes_with_cap" => return self.push(Kind::BytesWithCap, line, size0, None, bound, inv0, "unzeroed growable buffer, len 0"),
                "bytes_from_str" => {
                    let s = args.first().and_then(lit_size);
                    return self.push(Kind::BytesFromStr, line, s, None, bound, inv0, "zeroed buffer plus a copy of the text");
                }
                "bytes_new_in" => {
                    let sz = args.get(1).and_then(lit_size);
                    let inv = args.get(1).map_or(true, |a| self.invariant(a));
                    return self.push(Kind::ArenaBytes, line, sz, None, bound, inv, "arena buffer, zeroed, charged to the arena");
                }
                "bytes_push_be" => return self.push(Kind::BytesGrow, line, None, None, None, false, "grows (reallocates) when the buffer is full"),
                "bytes_push_copy" => return self.push(Kind::BytesGrow, line, None, None, None, false, "grows when full; copies the source range"),
                "bytes_copy" => return self.push(Kind::BytesCopy, line, args.get(4).and_then(lit_size), None, None, false, "copies n bytes between buffers"),
                "tcp_read" | "stdin_read" | "file_read_at" => return self.push(Kind::HostRead, line, None, None, None, false, "kernel copy into the buffer"),
                "tcp_write" | "file_append" => return self.push(Kind::HostWrite, line, None, None, None, false, "copy out of the buffer to the kernel"),
                "int_str" => return self.push(Kind::IntStr, line, None, None, None, false, "allocates the text of an integer"),
                "own" => return self.push(Kind::Own, line, None, None, None, false, "conversion borrow to owned; no runtime copy today (cgen: the value moves)"),
                "channel" => return self.push(Kind::Chan, line, None, None, None, false, "channel object and its buffer"),
                "race" => {
                    for a in args {
                        if let ExprKind::Var(n) = &a.kind {
                            self.push(Kind::Frame, line, None, Some(n.clone()), None, false, "race: frame of a raced riverflow");
                            self.push(Kind::Task, line, None, Some(n.clone()), None, false, "race: task record");
                        }
                    }
                    return;
                }
                _ => {}
            }
            if self.is_builtin(name) {
                return;
            }
        }
        if let Some(i) = self.user_fn(name) {
            if self.sm[i] {
                self.push(Kind::Frame, line, None, Some(name.to_string()), None, false, "call of a state-machine function: one heap frame, calloc'ed, freed on return");
            }
        }
    }
}

fn collect_assigned(b: &Block, out: &mut HashSet<String>) {
    for st in &b.stmts {
        match st {
            Stmt::SetVar { name, .. } => {
                out.insert(name.clone());
            }
            Stmt::While { body, .. } => collect_assigned(body, out),
            Stmt::Expr(x) | Stmt::Discard(x) | Stmt::Return(x, _) => assigned_expr(x, out),
            Stmt::Let { value, .. } | Stmt::Var { value, .. } => assigned_expr(value, out),
            _ => {}
        }
    }
    if let Some(t) = &b.tail {
        assigned_expr(t, out);
    }
}

fn assigned_expr(x: &Expr, out: &mut HashSet<String>) {
    match &x.kind {
        ExprKind::If { then, els, .. } => {
            collect_assigned(then, out);
            if let Some(b) = els {
                collect_assigned(b, out);
            }
        }
        ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } | ExprKind::With { body: b, .. } => collect_assigned(b, out),
        ExprKind::Match { arms, .. } => {
            for a in arms {
                assigned_expr(&a.body, out);
            }
        }
        ExprKind::Select { arms, .. } => {
            for a in arms {
                match &a.kind {
                    crate::parser::SelectArmKind::Recv { chan, .. } => assigned_expr(chan, out),
                    crate::parser::SelectArmKind::Send { chan, val } => {
                        assigned_expr(chan, out);
                        assigned_expr(val, out);
                    }
                    crate::parser::SelectArmKind::CtxDone { ctx, .. } => assigned_expr(ctx, out),
                    crate::parser::SelectArmKind::After(ms) => assigned_expr(ms, out),
                    crate::parser::SelectArmKind::Default => {}
                }
                assigned_expr(&a.body, out);
            }
        }
        _ => {}
    }
}

/// Build the report. `lines` maps expanded line numbers to (file, line); `root` is only used for display.
pub fn analyze(prog: &Program, lines: &LineMap) -> Report {
    let sm = state_machines(prog);
    let idx: HashMap<&str, usize> = prog.fns.iter().enumerate().map(|(i, f)| (f.name.as_str(), i)).collect();
    let edges: Vec<Edges> = prog.fns.iter().map(edges_of_fn).collect();

    // Hot-path flags: spawned (reachable from a spawn target by calls) and called from a loop (propagated).
    let n = prog.fns.len();
    let mut spawned = vec![false; n];
    let mut stack: Vec<usize> = Vec::new();
    for e in &edges {
        for s in &e.spawns {
            if let Some(&j) = idx.get(s.as_str()) {
                stack.push(j);
            }
        }
    }
    while let Some(j) = stack.pop() {
        if spawned[j] {
            continue;
        }
        spawned[j] = true;
        for (c, _) in &edges[j].calls {
            if let Some(&k) = idx.get(c.as_str()) {
                stack.push(k);
            }
        }
    }
    let mut in_loop = vec![false; n];
    let mut work: Vec<usize> = Vec::new();
    for (i, e) in edges.iter().enumerate() {
        for (c, l) in &e.calls {
            if *l {
                if let Some(&k) = idx.get(c.as_str()) {
                    work.push(k);
                }
            }
        }
        let _ = i;
    }
    while let Some(j) = work.pop() {
        if in_loop[j] {
            continue;
        }
        in_loop[j] = true;
        for (c, _) in &edges[j].calls {
            if let Some(&k) = idx.get(c.as_str()) {
                work.push(k);
            }
        }
    }

    // The walk.
    let mut w = Walk {
        idx: idx.clone(),
        sm: &sm,
        cur: 0,
        depth: 0,
        loop_locals: Vec::new(),
        assigned: HashSet::new(),
        raws: Vec::new(),
        cell_fields: prog
            .structs
            .iter()
            .map(|s| (s.name.as_str(), s.fields.iter().filter(|(_, t)| strip_mode(t).name == "Cell").count()))
            .collect(),
    };
    let mut uses_by_fn: Vec<HashMap<String, Uses>> = Vec::new();
    for (i, f) in prog.fns.iter().enumerate() {
        w.cur = i;
        // Lane 221 (DECISIONS 116.183): the C backend emits a `@foreign` function as the call of its symbol, never its Caiman
        // body (the interpreter's stand-in or generated stop), so that body has no allocation site in the C program.
        if f.foreign_attr().is_some() {
            uses_by_fn.push(HashMap::new());
            continue;
        }
        w.depth = 0;
        w.loop_locals.clear();
        w.assigned.clear();
        collect_assigned(&f.body, &mut w.assigned);
        let mut u = HashMap::new();
        let sh = |nm: &str| idx.contains_key(nm) && is_builtin_name(nm);
        uses_block(&f.body, &mut u, &sh);
        uses_by_fn.push(u);
        if f.name == "main" {
            w.push(Kind::Frame, f.line, None, Some("main".to_string()), None, false, "root frame of the program");
        }
        w.block(&f.body);
    }

    // Resolve source positions, ordinals, ids, levers.
    let mut sites: Vec<Site> = Vec::new();
    let mut ord: BTreeMap<(usize, &'static str), usize> = BTreeMap::new();
    for r in &w.raws {
        let f = &prog.fns[r.func];
        let (file, line) = match lines.get(r.line.wrapping_sub(1)) {
            Some((f, l)) => (f.to_string(), *l),
            None => ("?".to_string(), r.line),
        };
        let o = ord.entry((r.func, r.kind.name())).or_insert(0);
        let ordinal = *o;
        *o += 1;
        let id = fnv1a(&format!("{}.{}:{}:{}", package_of(&file), f.name, r.kind.name(), ordinal));
        let u = r.bound.as_ref().and_then(|b| uses_by_fn[r.func].get(b)).cloned();
        let mut levers: Vec<&'static str> = Vec::new();
        let hot = r.loop_depth > 0 || in_loop[r.func] || spawned[r.func];
        match r.kind {
            Kind::BytesNew => {
                if let Some(u) = &u {
                    if u.writes > 0 && !u.returned && !u.scattered_write {
                        levers.push("with_cap");
                    }
                    if u.writes == 1 && u.copy_dest == 1 && u.reads > 0 && u.moved == 0 && !u.returned {
                        levers.push("slice");
                    }
                }
            }
            Kind::BytesFromStr => {}
            Kind::Frame => {
                if r.callee.as_deref() != Some("main") && !r.note.starts_with("spawn") && !r.note.starts_with("race") {
                    levers.push("pooled_frame");
                }
            }
            _ => {}
        }
        if matches!(r.kind, Kind::BytesNew | Kind::BytesWithCap | Kind::BytesFromStr | Kind::ArenaBytes) {
            if r.loop_depth > 0 && r.invariant_size {
                levers.push("hoist_reuse");
            }
            if let Some(u) = &u {
                if u.returned && f.ret.as_ref().map_or(false, |t| strip_mode(t).name == "Bytes") && hot {
                    levers.push("var_param");
                }
            }
        }
        sites.push(Site {
            id,
            kind: r.kind,
            file: file.clone(),
            line,
            xline: r.line,
            ordinal,
            func: f.name.clone(),
            package: package_of(&file),
            loop_depth: r.loop_depth,
            called_in_loop: in_loop[r.func],
            in_spawned: spawned[r.func],
            size: r.size.clone(),
            callee: r.callee.clone(),
            levers,
            note: r.note.clone(),
        });
    }
    let mut functions = Vec::new();
    for (i, f) in prog.fns.iter().enumerate() {
        let (file, line) = match lines.get(f.line.wrapping_sub(1)) {
            Some((fl, l)) => (fl.to_string(), *l),
            None => ("?".to_string(), f.line),
        };
        let mut calls: Vec<String> = edges[i]
            .calls
            .iter()
            .map(|(c, _)| c.clone())
            .chain(edges[i].spawns.iter().cloned())
            .filter(|c| idx.contains_key(c.as_str()))
            .collect();
        calls.sort();
        calls.dedup();
        functions.push(FnFact { name: f.name.clone(), package: package_of(&file), file, line, frame: sm[i], calls });
    }
    Report { sites, functions }
}

// ----- output -----

pub fn jstr(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

pub fn site_id_hex(id: u64) -> String {
    format!("{:016x}", id)
}

impl Report {
    /// Allocation sites belonging to `fn_name` in source order (read-only query for `lsp_audit.rs`).
    pub fn sites_for_fn(&self, fn_name: &str) -> Vec<&Site> {
        self.sites.iter().filter(|s| s.func == fn_name).collect()
    }

    /// Counts per kind, in the fixed order of `ALL_KINDS`, zero kinds left out.
    pub fn counts(&self) -> Vec<(&'static str, usize)> {
        ALL_KINDS
            .iter()
            .map(|k| (k.name(), self.sites.iter().filter(|s| s.kind == *k).count()))
            .filter(|(_, c)| *c > 0)
            .collect()
    }

    pub fn to_text(&self) -> String {
        let mut o = String::new();
        o.push_str(&format!("# alloc sites: {} (static; ids are FNV-1a 64 of package.function:kind:ordinal)\n", self.sites.len()));
        for (k, c) in self.counts() {
            o.push_str(&format!("#   {:<15} {}\n", k, c));
        }
        for s in &self.sites {
            let hot = if s.hot() {
                let mut why = Vec::new();
                if s.loop_depth > 0 {
                    why.push(format!("loop{}", s.loop_depth));
                }
                if s.called_in_loop {
                    why.push("called-in-loop".to_string());
                }
                if s.in_spawned {
                    why.push("riverflow".to_string());
                }
                why.join("+")
            } else {
                "cold".to_string()
            };
            let mut line = format!("{} {}:{} {} {} pkg={} {}", site_id_hex(s.id), s.file, s.line, s.func, s.kind.name(), s.package, hot);
            if let Some(sz) = &s.size {
                line.push_str(&format!(" size={}", sz));
            }
            if let Some(c) = &s.callee {
                line.push_str(&format!(" callee={}", c));
            }
            if !s.levers.is_empty() {
                line.push_str(&format!(" levers={}", s.levers.join(",")));
            }
            o.push_str(&line);
            o.push('\n');
        }
        o
    }

    pub fn to_json(&self, program: &str) -> String {
        let mut o = String::new();
        o.push_str("{\n  \"schema\": \"caiman-alloc-sites/1\",\n");
        o.push_str(&format!("  \"program\": {},\n", jstr(program)));
        o.push_str("  \"counts\": {");
        let counts: Vec<String> = self.counts().iter().map(|(k, c)| format!("{}: {}", jstr(k), c)).collect();
        o.push_str(&counts.join(", "));
        o.push_str("},\n  \"sites\": [\n");
        for (i, s) in self.sites.iter().enumerate() {
            let effects: Vec<String> = s.kind.effects().iter().map(|e| jstr(e)).collect();
            let levers: Vec<String> = s.levers.iter().map(|e| jstr(e)).collect();
            o.push_str(&format!(
                "    {{\"id\": {}, \"kind\": {}, \"effects\": [{}], \"counter\": {}, \"file\": {}, \"line\": {}, \"ordinal\": {}, \"function\": {}, \"package\": {}, \"loop_depth\": {}, \"called_in_loop\": {}, \"riverflow\": {}, \"hot\": {}, \"size\": {}, \"callee\": {}, \"levers\": [{}], \"note\": {}}}{}\n",
                jstr(&site_id_hex(s.id)),
                jstr(s.kind.name()),
                effects.join(", "),
                jstr(s.kind.counter()),
                jstr(&s.file),
                s.line,
                s.ordinal,
                jstr(&s.func),
                jstr(&s.package),
                s.loop_depth,
                s.called_in_loop,
                s.in_spawned,
                s.hot(),
                s.size.as_ref().map_or("null".to_string(), |x| x.clone()),
                s.callee.as_ref().map_or("null".to_string(), |x| jstr(x)),
                levers.join(", "),
                jstr(&s.note),
                if i + 1 == self.sites.len() { "" } else { "," }
            ));
        }
        o.push_str("  ],\n  \"functions\": [\n");
        for (i, f) in self.functions.iter().enumerate() {
            let calls: Vec<String> = f.calls.iter().map(|c| jstr(c)).collect();
            o.push_str(&format!(
                "    {{\"name\": {}, \"file\": {}, \"line\": {}, \"package\": {}, \"frame\": {}, \"calls\": [{}]}}{}\n",
                jstr(&f.name),
                jstr(&f.file),
                f.line,
                jstr(&f.package),
                f.frame,
                calls.join(", "),
                if i + 1 == self.functions.len() { "" } else { "," }
            ));
        }
        o.push_str("  ]\n}\n");
        o
    }
}

#[cfg(test)]
mod scc_tests {
    use super::*;

    /// The reach-matrix algorithm `scc_ids` had before lane 432: the reference the linear one is compared with.
    fn scc_ids_reference(prog: &Program) -> Vec<Option<usize>> {
        let idx: HashMap<&str, usize> = prog.fns.iter().enumerate().map(|(i, f)| (f.name.as_str(), i)).collect();
        let edges: Vec<Edges> = prog.fns.iter().map(edges_of_fn).collect();
        let n = prog.fns.len();
        let reach: Vec<Vec<bool>> = (0..n)
            .map(|i| {
                let mut seen = vec![false; n];
                let mut stack: Vec<usize> = edges[i].calls.iter().filter_map(|(c, _)| idx.get(c.as_str()).copied()).collect();
                while let Some(j) = stack.pop() {
                    if !seen[j] {
                        seen[j] = true;
                        stack.extend(edges[j].calls.iter().filter_map(|(c, _)| idx.get(c.as_str()).copied()));
                    }
                }
                seen
            })
            .collect();
        (0..n).map(|i| if !reach[i][i] { None } else { (0..n).find(|&j| reach[i][j] && reach[j][i]) }).collect()
    }

    fn chain(n: usize) -> String {
        let mut s = String::new();
        for i in 1..=n {
            let body = if i == n { "x".to_string() } else { format!("f{}(x + 1)", i + 1) };
            s.push_str(&format!("fn f{}(x: Int): Int {{ {} }}\n", i, body));
        }
        s.push_str("fn main() { print(f1(0)); }\n");
        s
    }

    fn steps_of(prog: &Program) -> (Vec<Option<usize>>, usize) {
        SCC_STEPS.with(|c| c.set(0));
        let ids = scc_ids(prog);
        (ids, SCC_STEPS.with(|c| c.get()))
    }

    /// B-1041: a declared chain of N functions, no cycle. The work must be linear in the functions and edges: the
    /// reach matrix read the callee list of every node reachable from every node (about N*N/2 reads).
    #[test]
    fn scc_ids_work_is_linear_on_a_chain() {
        let prog = crate::parser::parse(&chain(300)).expect("parse");
        let (ids, steps) = steps_of(&prog);
        assert!(ids.iter().all(|x| x.is_none()), "a chain has no call cycle");
        let bound = 4 * prog.fns.len();
        assert!(steps <= bound, "scc_ids did {} steps for {} functions (bound {})", steps, prog.fns.len(), bound);
    }

    /// The ids are the same as the reference on the shapes that matter: a self call, a two-cycle, a three-cycle with a
    /// tail into it, a function that only calls into a cycle, two cycles, a callee that is not a function of the program.
    #[test]
    fn scc_ids_match_the_reach_matrix() {
        let srcs = [
            "fn a(x: Int): Int { a(x) }\nfn b(x: Int): Int { x }",
            "fn a(x: Int): Int { b(x) }\nfn b(x: Int): Int { a(x) }",
            "fn t(x: Int): Int { c(x) }\nfn c(x: Int): Int { d(x) }\nfn d(x: Int): Int { e(x) }\nfn e(x: Int): Int { c(x) }\nfn u(x: Int): Int { x }",
            "fn p(x: Int): Int { q(x) + q(x) }\nfn q(x: Int): Int { r(x) }\nfn r(x: Int): Int { q(x) + p2(x) }\nfn p2(x: Int): Int { x }",
            "fn a(x: Int): Int { b(x) }\nfn b(x: Int): Int { a(x) }\nfn c(x: Int): Int { d(x) }\nfn d(x: Int): Int { c(x) + a(x) }",
            "fn a(x: Int): Int { missing(x) + a(x) }\nfn z(x: Int): Int { z(x) }",
            "fn f3(x: Int): Int { f2(x) }\nfn f2(x: Int): Int { f1(x) }\nfn f1(x: Int): Int { f3(x) }",
            // the DFS enters the cycle at `b` (index 2), the smallest index of the component is `a` (index 1)
            "fn x(x: Int): Int { b(x) }\nfn a(x: Int): Int { b(x) }\nfn b(x: Int): Int { a(x) }",
        ];
        for src in srcs {
            let prog = crate::parser::parse(src).expect("parse");
            assert_eq!(scc_ids(&prog), scc_ids_reference(&prog), "source:\n{}", src);
        }
        let prog = crate::parser::parse(&chain(40)).expect("parse");
        assert_eq!(scc_ids(&prog), scc_ids_reference(&prog));
    }

    #[test]
    fn b240_package_of_reads_manifest_not_top_dir() {
        set_file_packages(HashMap::new());
        assert_eq!(package_of("std/tls/tls.cm"), "tls");
        assert_eq!(package_of("std/data.cm"), "std");
        assert_eq!(package_of("broker/broker.cm"), "broker");
        assert_eq!(package_of("examples/channel_pipeline.cm"), "main");
        assert_eq!(package_of("t.cm"), "main");

        let mut map = HashMap::new();
        map.insert("custom/dir/mod.cm".to_string(), "my_pkg".to_string());
        set_file_packages(map);
        assert_eq!(package_of("custom/dir/mod.cm"), "my_pkg");
        set_file_packages(HashMap::new());
    }
}
