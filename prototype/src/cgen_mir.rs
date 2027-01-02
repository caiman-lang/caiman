//! The MIR-to-C emitter (lane 352, B-350 stage 1, DECISIONS 117.352): `--from-mir` after `--emit-c`, `--emit-c-split` or `--run-c`.
//!
//! A child module of `cgen`: declarations (type layouts, helpers, statics, the entry) come from the checked AST through the same `Cg`
//! the AST emitter uses, function bodies come from the verified MIR (`mir_cli::lowered`). The AST emitter stays the default and the
//! oracle. This emitter covers the forms listed as supported below and refuses every other form by name with
//! `mir-emit: unsupported: <form> (<fn>, line N)` (exit 2); the refused forms are the lines of `prototype/tests/mir_c_scope.txt`.
//! It never falls back to the AST emitter and never writes a partial file.
//!
//! Supported (stage 1): plain functions, the bodies the AST emitter wraps, and state machines (D6: frame locals, `X_step`, the direct-call
//! and `RT_CALL` forms of lane 285, `Send`, `Recv`, `Yield`, `channel`, `spawn`) whose locals are integers, `Float`, `Bool`, `Unit`, `Str`
//! (static text only), channels, handles, `Option` and `Result` of those, and plain by-value records and enums of those; `Check`
//! (overflow), `Branch`, `Switch`, `Goto`, `Return`, `Call`, records, variants, payloads, field reads and writes, `print`.
//! Ownership (D5): an owner is freed by the `Drop` the lowering wrote (`Prov` tells an owner from a borrow), emptied by a `Move`, and freed by the
//! builtin or the borrowing call a `Move` ends in; the builtins that make a heap `Str` are refused, so every `Str` is a literal (no count header,
//! nothing to retain or release); a shape the emitter cannot follow (a destructure, an owner copied, a borrow given to an owner) is refused by name.
//! Types the facts pass left out are inferred in the emitter (`infer`) with the unifier of `Cg`; one that stays open is refused
//! as `local:unknown` (D3).

use super::*;
use crate::mir as m;
use std::cell::RefCell;

thread_local! {
    /// The `--from-mir` modifier (read right after the mode flag in `real_main`). Per thread, like the other emit switches.
    static FROM_MIR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn set_from_mir(on: bool) {
    FROM_MIR.with(|c| c.set(on));
}

pub fn from_mir() -> bool {
    FROM_MIR.with(|c| c.get())
}

/// The refusals of one emission: (form, function, line).
type Refusals = RefCell<Vec<(String, String, u32)>>;

/// The text of a refused emission: one `mir-emit: unsupported: <form> (<fn>, line N)` per refused form and function.
fn refusal_text(r: &[(String, String, u32)]) -> String {
    r.iter().map(|(form, f, line)| format!("mir-emit: unsupported: {} ({}, line {})", form, f, line)).collect::<Vec<_>>().join("\n")
}

fn finish<T>(r: R<T>, refused: Refusals) -> R<T> {
    let refused = refused.into_inner();
    if refused.is_empty() {
        r
    } else {
        Err(refusal_text(&refused))
    }
}

fn proof_check_on() -> bool {
    std::env::var("CAIMAN_PROOF_CHECK").as_deref() == Ok("1")
}

fn collect_mir_fn_refs(mf: &m::MirFn) -> (Vec<String>, Vec<String>, bool, bool) {
    let mut calls: Vec<String> = Vec::new();
    let mut statics: Vec<String> = Vec::new();
    let mut has_check = false;
    let mut push_call = |name: &str| {
        if !calls.iter().any(|c| c == name) {
            calls.push(name.to_string());
        }
    };
    let mut push_static = |name: &str| {
        if !statics.iter().any(|s| s == name) {
            statics.push(name.to_string());
        }
    };
    for bl in &mf.blocks {
        for st in &bl.stmts {
            match &st.kind {
                m::StmtKind::Assign(_, rv) => match rv {
                    m::Rvalue::Builtin { name, .. } => push_call(name),
                    m::Rvalue::Static(s) => push_static(s),
                    m::Rvalue::Bin { checked: true, .. } | m::Rvalue::Neg(_, _, true) => {
                        has_check = true;
                    }
                    _ => {}
                },
                m::StmtKind::Mutate { name, .. } => push_call(name),
                m::StmtKind::Check(_) => has_check = true,
                _ => {}
            }
        }
        if let m::Terminator::Call { callee, .. } = &bl.term {
            push_call(callee);
        }
    }
    (calls, statics, has_back_edge(mf), has_check)
}

fn augment_prog_for_mir<'a>(prog: &'a Program, mir: &m::MirProgram) -> std::borrow::Cow<'a, Program> {
    let existing: HashSet<&str> = prog.fns.iter().map(|f| f.name.as_str()).collect();
    if mir.fns.iter().all(|mf| existing.contains(mf.name.as_str())) {
        return std::borrow::Cow::Borrowed(prog);
    }
    let mut p = prog.clone();
    let mir_by_name: HashMap<&str, &m::MirFn> = mir.fns.iter().map(|mf| (mf.name.as_str(), mf)).collect();
    let mut parent_line_by_helper: HashMap<String, usize> = HashMap::new();
    for f in &mut p.fns {
        if let Some(&mf) = mir_by_name.get(f.name.as_str()) {
            let (calls, _, _, _) = collect_mir_fn_refs(mf);
            for callee in calls {
                if !existing.contains(callee.as_str()) && mir_by_name.contains_key(callee.as_str()) {
                    parent_line_by_helper.entry(callee.clone()).or_insert(f.line);
                    f.body.stmts.push(Stmt::Expr(Expr {
                        line: f.line,
                        kind: ExprKind::Call {
                            name: callee,
                            args: Vec::new(),
                            inst: crate::parser::inst_site(),
                        },
                    }));
                }
            }
        }
    }
    for mf in &mir.fns {
        if existing.contains(mf.name.as_str()) {
            continue;
        }
        let fn_line = parent_line_by_helper.get(&mf.name).copied().unwrap_or(1);
        let mut params = Vec::with_capacity(mf.nparams);
        for i in 0..mf.nparams {
            let mut inner = (**mf.locals[i]
                .ty
                .as_ref()
                .expect("synthesized MirFn param must have ty"))
            .clone();
            while matches!(inner.name.as_str(), "borrow" | "var") && inner.args.len() == 1 {
                inner = inner.args.into_iter().next().unwrap();
            }
            let param_ty = if mf.locals[i].class == m::Class::Borrow && mf.borrowed.get(i).copied().unwrap_or(false) {
                Type { name: "borrow".into(), args: vec![inner], source: None, region: None }
            } else if mf.locals[i].class == m::Class::Borrow {
                Type { name: "var".into(), args: vec![inner], source: None, region: None }
            } else {
                inner
            };
            params.push(crate::parser::Param { name: format!("p{i}"), ty: param_ty, read: false });
        }
        let ret = mf.facts.ret.as_ref().map(|t| (**t).clone()).filter(|t| t.name != "Unit");
        let (calls, statics, has_loop, has_check) = collect_mir_fn_refs(mf);
        let mut stmts = Vec::new();
        for (li, loc) in mf.locals.iter().enumerate() {
            if let Some(t) = &loc.ty {
                if t.name != "?" && t.name != "_" {
                    stmts.push(Stmt::Let {
                        name: format!("_ty{li}"),
                        ty: Some((**t).clone()),
                        value: Expr { line: fn_line, kind: ExprKind::Bool(false) },
                        line: fn_line,
                    });
                }
            }
        }
        let needs_mut_buf = calls
            .iter()
            .any(|c| !existing.contains(c.as_str()) && crate::interp::mutator_buffer(c).is_some());
        if needs_mut_buf {
            stmts.push(Stmt::Let {
                name: "_mut_buf".to_string(),
                ty: None,
                value: Expr { line: fn_line, kind: ExprKind::Bool(false) },
                line: fn_line,
            });
        }
        for callee in calls {
            let args = match (!existing.contains(callee.as_str()), crate::interp::mutator_buffer(&callee)) {
                (true, Some(bi)) => vec![
                    Expr {
                        line: fn_line,
                        kind: ExprKind::Var("_mut_buf".to_string()),
                    };
                    bi + 1
                ],
                _ => Vec::new(),
            };
            stmts.push(Stmt::Expr(Expr {
                line: fn_line,
                kind: ExprKind::Call {
                    name: callee,
                    args,
                    inst: crate::parser::inst_site(),
                },
            }));
        }
        for sname in statics {
            stmts.push(Stmt::Expr(Expr {
                line: fn_line,
                kind: ExprKind::Var(sname),
            }));
        }
        if has_loop {
            stmts.push(Stmt::While {
                cond: Expr { line: fn_line, kind: ExprKind::Bool(false) },
                body: Block { stmts: Vec::new(), tail: None },
                line: fn_line,
            });
        }
        if has_check {
            stmts.push(Stmt::Expr(Expr {
                line: fn_line,
                kind: ExprKind::Binary {
                    op: BinOp::Add,
                    lhs: Box::new(Expr { line: fn_line, kind: ExprKind::Int(0, crate::parser::int_site()) }),
                    rhs: Box::new(Expr { line: fn_line, kind: ExprKind::Int(0, crate::parser::int_site()) }),
                    ty: crate::parser::int_site(),
                },
            }));
        }
        p.fns.push(FnDef {
            name: mf.name.clone(),
            pkg: String::new(),
            read_default: false,
            tparams: Vec::new(),
            is_pub: false,
            idempotent: false,
            nocancel: false,
            params,
            ret,
            infer_ret: false,
            effects: Some(Vec::new()),
            body: Block { stmts, tail: None },
            attrs: Vec::new(),
            bodyless: false,
            impl_method: false,
            line: fn_line,
        });
    }
    std::borrow::Cow::Owned(p)
}

/// `--emit-c --from-mir`: the one-file emission over `mir` (the verified program lowered from `prog`).
pub fn emit(prog: &Program, mir: &m::MirProgram) -> R<String> {
    let prog = augment_prog_for_mir(prog, mir);
    let refused: Refusals = RefCell::new(Vec::new());
    let by_name = index(mir);
    let r = emit_with(&prog, |cg, i| gen_fn(cg, i, &by_name, &refused));
    finish(r, refused)
}

/// `--emit-lib --from-mir` / `--emit-c-lib --from-mir`: freestanding library C + header over `mir`.
pub fn emit_lib(prog: &Program, mir: &m::MirProgram, stem: &str, file_hint: &str) -> R<(String, String)> {
    let prog = augment_prog_for_mir(prog, mir);
    let refused: Refusals = RefCell::new(Vec::new());
    let by_name = index(mir);
    let r = emit_lib_with(&prog, stem, file_hint, |cg, i| gen_fn(cg, i, &by_name, &refused));
    finish(r, refused)
}

/// `--emit-c-split --from-mir`: `rt.h`, `m0.c ..`, `main.c` over `mir`.
pub fn emit_split(prog: &Program, mir: &m::MirProgram, chunk_fns: usize) -> R<Vec<(String, String)>> {
    let prog = augment_prog_for_mir(prog, mir);
    let refused: Refusals = RefCell::new(Vec::new());
    let by_name = index(mir);
    let r = emit_split_with(&prog, chunk_fns, |cg, i| gen_fn(cg, i, &by_name, &refused));
    finish(r, refused)
}

fn index(mir: &m::MirProgram) -> HashMap<&str, &m::MirFn> {
    mir.fns.iter().map(|f| (f.name.as_str(), f)).collect()
}

/// What a finished function body is made of.
struct Done {
    body: String,
    has_goto: bool,
    has_musttail: bool,
    has_loop: bool,
    sm: bool,
    decls: Vec<(Ty, String)>,
    resumes: Vec<usize>,
    direct_resumes: Vec<usize>,
    /// The places of a state machine's frame the cancel drop frees (`FnOut::drops`).
    drops: Vec<String>,
    /// `Some(shared)` when the text mentions `RT_HS_<C name>_` (FnOut::hs).
    hs: Option<bool>,
}

fn gen_fn(cg: &mut Cg<'_>, fi: usize, by_name: &HashMap<&str, &m::MirFn>, refused: &Refusals) -> R<FnOut> {
    cg.cur_fi = fi;
    let def = cg.fns[fi].def;
    let line = def.line as u32;
    let early = |form: &str| refused.borrow_mut().push((form.to_string(), def.name.clone(), line));
    if def.foreign_symbol().is_some() || crate::rodata_lib::is_ro_synthetic_fn(&def.name) {
        return cg.gen_fn_body(fi);
    }
    let mf = match by_name.get(def.name.as_str()) {
        Some(mf) => *mf,
        None => {
            early("fn:missing-from-mir");
            return Ok(dummy(cg, fi));
        }
    };
    if let Some(msg) = crate::mir_verify::complexity_guard_violation(mf) {
        return Err(format!("mir-emit: unsupported: {msg}"));
    }
    let mut g = FnGen::new(cg, mf, fi, refused);
    g.run();
    if g.bad {
        return Ok(dummy(g.cg, fi));
    }
    // A wrapped on_unwind function that owns a buffer, channel/handle, or arena would lose it when the deadline abandons the unwind
    // (the AST emitter keeps it a state machine, `gen_fn`): re-run it as a state machine (`wrap = false`).
    if g.cg.fns[fi].unwinder && g.cg.fns[fi].wrap && (g.used_owning() || g.hs_used || g.used_arenas()) {
        let cg = g.cg;
        cg.fns[fi].wrap = false;
        let mut g2 = FnGen::new(cg, mf, fi, refused);
        g2.run();
        if g2.bad {
            return Ok(dummy(g2.cg, fi));
        }
        let d = g2.finish();
        return Ok(out_of(cg, fi, d));
    }
    let d = g.finish();
    Ok(out_of(cg, fi, d))
}

/// The `FnOut` of a finished function; the parameters are `v1 ..` as in the AST emitter.
fn out_of(cg: &mut Cg<'_>, fi: usize, d: Done) -> FnOut {
    let var = |i: usize| cg.fns[fi].def.params.get(i).is_some_and(|p| p.ty.name == "var");
    let params: Vec<(Ty, String, bool)> = cg.fns[fi].params.iter().enumerate().map(|(i, t)| (t.clone(), format!("v{}", i + 1), var(i))).collect();
    FnOut {
        index: fi,
        sm: d.sm,
        wrap: cg.fns[fi].wrap,
        params,
        decls: d.decls,
        ret: cg.fns[fi].ret.clone(),
        body: d.body,
        resumes: d.resumes,
        direct_resumes: d.direct_resumes,
        drops: d.drops,
        has_goto: d.has_goto,
        has_musttail: d.has_musttail,
        has_loop: d.has_loop,
        hs: d.hs,
        preamble: String::new(),
    }
}

/// A refused function keeps the emission going (so every refusal is collected); its output is never used.
fn dummy(cg: &mut Cg<'_>, fi: usize) -> FnOut {
    let sm = cg.fns[fi].sm && !cg.fns[fi].wrap;
    let body = if sm { "return RT_RET;\n" } else { "__builtin_unreachable();\n" };
    out_of(cg, fi, Done { body: body.to_string(), has_goto: false, has_musttail: false, has_loop: false, sm, decls: Vec::new(), resumes: Vec::new(), direct_resumes: Vec::new(), drops: Vec::new(), hs: None })
}

/// Who owns the value a local holds, for the types that own a buffer (D5, B-952): `Owned` (a fresh value, a moved one, a payload moved out of an
/// owner), `Borrowed` (a parameter that borrows, a read of a place, a view, the result of a call that returns a borrow, anything derived from those by
/// `Use`), or `Mixed` when its definitions disagree (those are refused where it matters). The lowering drops an alias at its scope end like an owner;
/// the emitter frees only `Owned`.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Prov {
    None,
    Owned,
    Borrowed,
    Mixed,
}

fn join(a: Prov, b: Prov) -> Prov {
    match (a, b) {
        (Prov::None, x) | (x, Prov::None) => x,
        (x, y) if x == y => x,
        _ => Prov::Mixed,
    }
}

struct FnGen<'c, 'a> {
    cg: &'c mut Cg<'a>,
    mf: &'c m::MirFn,
    fi: usize,
    refused: &'c Refusals,
    /// Per parameter local: a `var` parameter, a pointer to the caller's slot whose place is `(*vN)` (lane 498, D1).
    var_param: Vec<bool>,
    /// Per local: the local whose address it holds (`_d = take_var _l` of a scalar or plain record); only a call's `var` argument reads it.
    addr: Vec<Option<usize>>,
    /// The function is a state machine (a frame, `f->` places, resume labels); a wrapped body is a plain function.
    sm: bool,
    /// The type of each local: the facts, completed by `infer` (may hold unification variables).
    vt: Vec<Ty>,
    /// Per local: not asked yet, refused, or its resolved plain type.
    tys: Vec<Option<Option<Ty>>>,
    used: Vec<bool>,
    read: Vec<bool>,
    /// Temporaries the emitter makes (named `t<N>` after the locals).
    extra: Vec<(Ty, String)>,
    nstate: usize,
    resumes: Vec<usize>,
    direct: Vec<usize>,
    body: String,
    last_line: u32,
    ticks: bool,
    bad: bool,
    /// Blocks some branch names (they get a label).
    targets: Vec<bool>,
    /// Position of each block in `reverse_postorder`, or `usize::MAX` if unreachable.
    order_pos: Vec<usize>,
    /// Loop headers with 2+ incoming backedges (emits a shared `BL{b}` latch so Clang keeps a single flat inner loop).
    multi_back_header: Vec<bool>,
    /// Latch labels `BL{b}` referenced by `goto(b)` on a backedge.
    latch_targets: Vec<bool>,
    /// The variant (by name) a local is known to hold at the start of a block, from the `Switch` arm that led there.
    known: Vec<HashMap<usize, String>>,
    /// The index of the block after the one being emitted (a `goto` to it is left out).
    next: Option<usize>,
    /// The owned `Bytes` locals the statement being emitted moves out of: each is emptied after it (or freed, when a builtin consumes it).
    moved: Vec<usize>,
    prov: Vec<Prov>,
    /// `(block, stmt)` pairs of `Rvalue::Field(Operand::Copy(x), f)` that take ownership out of `x.f`.
    take_outs: HashSet<(usize, usize)>,
    /// Per `Prov::Mixed` owning local: the C place of its runtime ownership flag (`bool`, 1 when it owns its buffer, 0 when borrowed/moved).
    own_flags: Vec<Option<String>>,
    /// Per `Prov::Mixed` owning local in a state machine: `(type, shadow C place)` registered in `drops` so cancel-drop frees iff owned.
    own_shadows: Vec<Option<(Ty, String)>>,
    /// Liveness at the entry of each block (`Drop` is not a use).
    live_in: Vec<Vec<bool>>,
    /// Per local: true when this local owns a reference count for an `is_rc` type (every `is_rc` local except `borrow` params and `lend_view` temps).
    rc_own: Vec<bool>,
    rc_locals: Vec<usize>,
    rc_slot: Vec<Option<usize>>,
    rc_words: usize,
    hold_locals: Vec<usize>,
    hold_slot: Vec<Option<usize>>,
    is_lend_view: Vec<bool>,
    /// Syntactic liveness at the entry of each block (for implicit RC drops, `Drop` is not a use).
    syn_live_in: Vec<Vec<bool>>,
    /// Compact forward may-hold bitmatrix at block entry (`hold_locals.len() * rc_words` u64 words).
    may_hold_in: Vec<HoldMap>,
    /// Bitset liveness (`rc_words` u64 words per block) for implicit-drop `rc_own` locals (`syn_live_in` expanded by `may_hold_in`).
    rc_live_in: Vec<Vec<u64>>,
    /// Whether each local has an explicit `Drop(l)` in the MIR.
    has_drop_flag: Vec<bool>,
    /// Number of definitions per local, and whether each block is inside a loop (for safe old-value release before overwrite).
    def_count: Vec<usize>,
    in_loop: Vec<bool>,
    /// Locals whose value was already moved/freed by the current statement or terminator (so post-stmt implicit release skips them).
    moved_here: Vec<usize>,
    /// Current `(block, Some(stmt_idx) | None)` position being emitted (for `is_read_after` checks on `Move` of `Class::Unknown` counted locals).
    cur_pos: (usize, Option<usize>),
    /// `RT_HS_<function>_` is used (a handle is detached by a `Drop`): the function defines it, 1 when it may hold copies of a handle.
    hs_used: bool,
    /// The terminator being emitted is a `join`.
    in_join: bool,
    /// Inference (lane 352, fix round 352b): an open integer is defaulted to `Int` only in the one pass that sets `defaulting`, after
    /// every other constraint has been propagated, so the order of the blocks never decides a type.
    defaulting: bool,
    /// The line of the first unification that failed in a reachable block: a type the inference could not settle is refused, never emitted.
    conflict: Option<u32>,
    /// The line and reachability of the block being constrained (for `un`).
    cur_line: u32,
    cur_live: bool,
    reach_infer: Vec<bool>,
    /// Locals assigned by `Rvalue::NewArena` (registered in `drops` as `arena:<place>` in state machines).
    is_arena: Vec<bool>,
    /// Unwind queue guards for `Option[R]` (`uw_opts`) and registered resource places (`uw_regs`) in this state machine (`frame_release`).
    uw_opts: HashMap<String, String>,
    uw_regs: HashMap<String, String>,
    /// True when the plain function holds a lowered mutual tail call (so self-tail calls also lower to `__attribute__((musttail))`).
    self_musttail: bool,
    /// True when a self-tail `goto tc_top;` was emitted in this function.
    tail_used: bool,
    /// True when `__attribute__((musttail)) return ...;` was emitted in this function.
    has_musttail: bool,
    /// Per parameter (`0..mf.nparams`): scratch `Str` slot owning the retained value passed into a `borrow Str` slot across `goto tc_top;`.
    tco: Vec<Option<String>>,
    /// Pending `Cell` field initializers for `Rvalue::Record` consumed by `Rvalue::ArenaCharge` (`B-2308`).
    pending_cells: HashMap<usize, Vec<(String, Ty, Option<String>)>>,
    /// Scratch places holding deferred `Cell` values that need unwind/cancel drop cleanup if `rt_arena_charge` fails.
    extra_drops: Vec<(Ty, String)>,
    /// Pre-assigned payload/error scratch slots for `(select_idx, arm_idx)`.
    sel_recv_slots: HashMap<(usize, usize), String>,
    sel_ctx_slots: HashMap<(usize, usize), String>,
}

#[derive(Clone, PartialEq, Eq, Default)]
struct HoldMap {
    words: usize,
    bits: Vec<u64>,
}

impl HoldMap {
    fn new(rows: usize, words: usize) -> Self {
        Self { words, bits: vec![0u64; rows * words] }
    }

    #[inline]
    fn clear_row(&mut self, row: usize) {
        let start = row * self.words;
        self.bits[start..start + self.words].fill(0);
    }

    fn union_with(&mut self, other: &Self) -> bool {
        let mut changed = false;
        for (a, &b) in self.bits.iter_mut().zip(&other.bits) {
            let nw = *a | b;
            if nw != *a {
                *a = nw;
                changed = true;
            }
        }
        changed
    }
}

/// The variants of an enum-like type in tag order: a user enum, `Result` (Ok 0, Err 1) or `Option` (None 0, Some 1).
fn variant_names(cg: &Cg<'_>, t: &Ty) -> Option<Vec<String>> {
    match t {
        Ty::Named(n) => cg.types.get(n).filter(|i| i.is_enum).map(|i| i.variants.iter().map(|(v, _)| v.clone()).collect()),
        Ty::Res(..) => Some(vec!["Ok".to_string(), "Err".to_string()]),
        Ty::Opt(..) => Some(vec!["None".to_string(), "Some".to_string()]),
        Ty::Syncx(n, _) if n == "OnceAcquire" => Some(vec!["Ready".to_string(), "Init".to_string()]),
        Ty::Syncx(n, _) if n == "PoolAcquire" => Some(vec!["Hit".to_string(), "Init".to_string()]),
        Ty::Syncx(n, _) if n == "SfOutcome" => Some(vec!["Lead".to_string(), "Shared".to_string()]),
        _ => None,
    }
}

/// One linear chain of integer comparisons emitted by lower_lit_match.
/// Only single-entry comparison blocks may be bypassed. All real arm
/// blocks, joins, drops and source evaluations stay in the normal emitter.
struct IntegerSwitch {
    key: usize,
    arms: Vec<(i64, usize, usize)>, // value, target, comparison block
    default: usize,
}

fn integer_switches(mf: &m::MirFn, order: &mut Vec<usize>) -> HashMap<usize, IntegerSwitch> {
    fn case(mf: &m::MirFn, b: usize) -> Option<(usize, i64, usize, usize)> {
        let bl = &mf.blocks[b];
        let m::Terminator::Branch { cond: m::Operand::Move(c), then, els } = &bl.term else { return None };
        let m::StmtKind::Assign(d, m::Rvalue::Bin {
            op: BinOp::Eq, l: m::Operand::Copy(key), r: m::Operand::Const(m::Const::Int(n)), ..
        }) = &bl.stmts.last()?.kind else { return None };
        (d == c && mf.locals[*key].name.starts_with("#lit")).then_some((*key, *n, *then, *els))
    }

    let mut plans = HashMap::new();
    if !mf.locals.iter().any(|l| l.name.starts_with("#lit")) { return plans; }
    let mut incoming = vec![0usize; mf.blocks.len()];
    for &b in order.iter() {
        for t in mf.blocks[b].term.successors() {
            incoming[t] += 1;
        }
    }
    let mut skip = vec![false; mf.blocks.len()];
    for &b in order.iter() {
        if skip[b] { continue; }
        let Some((key, n, target, mut next)) = case(mf, b) else { continue };
        let mut arms = vec![(n, target, b)];
        while next != b && incoming[next] == 1 && mf.blocks[next].stmts.len() == 1 {
            let Some((k, value, t, els)) = case(mf, next) else { break };
            if key != k { break; }
            arms.push((value, t, next));
            next = els;
        }
        if arms.len() >= 3 {
            for &(_, _, bb) in &arms[1..] {
                skip[bb] = true;
            }
            plans.insert(b, IntegerSwitch { key, arms, default: next });
        }
    }
    order.retain(|&b| !skip[b]);
    plans
}

impl<'c, 'a> FnGen<'c, 'a> {
    fn new(cg: &'c mut Cg<'a>, mf: &'c m::MirFn, fi: usize, refused: &'c Refusals) -> Self {
        let ticks = cg.reach.get(fi).copied().unwrap_or(false);
        let sm = cg.fns[fi].sm && !cg.fns[fi].wrap;
        let n = mf.locals.len();
        let var_param = (0..n).map(|l| l < mf.nparams && cg.fns[fi].def.params.get(l).is_some_and(|p| p.ty.name == "var")).collect();
        FnGen {
            cg,
            mf,
            fi,
            refused,
            var_param,
            addr: vec![None; n],
            sm,
            vt: Vec::new(),
            tys: vec![None; n],
            used: vec![false; n],
            read: vec![false; n],
            extra: Vec::new(),
            nstate: 0,
            resumes: Vec::new(),
            direct: Vec::new(),
            body: String::new(),
            last_line: 0,
            ticks,
            bad: false,
            targets: vec![false; mf.blocks.len()],
            order_pos: vec![usize::MAX; mf.blocks.len()],
            multi_back_header: vec![false; mf.blocks.len()],
            latch_targets: vec![false; mf.blocks.len()],
            known: vec![HashMap::new(); mf.blocks.len()],
            next: None,
            moved: Vec::new(),
            prov: vec![Prov::None; n],
            take_outs: HashSet::new(),
            own_flags: vec![None; n],
            own_shadows: vec![None; n],
            live_in: Vec::new(),
            rc_own: vec![false; n],
            rc_locals: Vec::new(),
            rc_slot: vec![None; n],
            rc_words: 0,
            hold_locals: Vec::new(),
            hold_slot: vec![None; n],
            is_lend_view: vec![false; n],
            syn_live_in: Vec::new(),
            may_hold_in: Vec::new(),
            rc_live_in: Vec::new(),
            has_drop_flag: vec![false; n],
            def_count: vec![0; n],
            in_loop: vec![false; mf.blocks.len()],
            moved_here: Vec::new(),
            cur_pos: (0, None),
            hs_used: false,
            in_join: false,
            defaulting: false,
            conflict: None,
            cur_line: 0,
            cur_live: true,
            reach_infer: Vec::new(),
            is_arena: vec![false; n],
            uw_opts: HashMap::new(),
            uw_regs: HashMap::new(),
            self_musttail: false,
            tail_used: false,
            has_musttail: false,
            tco: Vec::new(),
            pending_cells: HashMap::new(),
            extra_drops: Vec::new(),
            sel_recv_slots: HashMap::new(),
            sel_ctx_slots: HashMap::new(),
        }
    }

    fn refuse(&mut self, form: impl Into<String>, line: u32) {
        let form = form.into();
        let name = self.mf.name.clone();
        let mut r = self.refused.borrow_mut();
        if !r.iter().any(|(f, n, _)| *f == form && *n == name) {
            r.push((form, name, line));
        }
        self.bad = true;
    }

    // ----- locals and types -----

    fn pre(&self) -> &'static str {
        if self.sm {
            "f->"
        } else {
            ""
        }
    }

    /// The C place of local `l`: parameters are `v1 ..` (as in the AST emitter), the rest `t<N>`.
    fn local(&mut self, l: usize, write: bool) -> String {
        self.used[l] = true;
        if !write {
            self.read[l] = true;
        }
        self.place_name(l)
    }

    /// A temporary of the emitter's own (the result of a channel send, the address of a constant).
    fn scratch(&mut self, ty: Ty) -> String {
        let name = format!("t{}", self.mf.locals.len() + self.extra.len());
        self.extra.push((ty, name.clone()));
        format!("{}{}", self.pre(), name)
    }

    /// The address a `var` argument passes: the pointer itself when the local is a `var` parameter (the address is forwarded), else `&` of the
    /// caller's slot.
    fn addr_of(&mut self, l: usize) -> String {
        let p = self.local(l, false);
        if self.var_param[l] {
            format!("{}v{}", self.pre(), l + 1)
        } else {
            format!("&{}", p)
        }
    }

    fn new_state(&mut self) -> usize {
        self.nstate += 1;
        self.resumes.push(self.nstate);
        self.nstate
    }

    /// `t` with every unification variable resolved, or `None` when one is open.
    fn resolve(&self, t: &Ty) -> Option<Ty> {
        Some(match self.cg.shallow(t) {
            Ty::Var(_) => return None,
            Ty::Res(e, x) => Ty::Res(Box::new(self.resolve(&e)?), Box::new(self.resolve(&x)?)),
            Ty::Opt(x) => Ty::Opt(Box::new(self.resolve(&x)?)),
            Ty::Vec(x) => Ty::Vec(Box::new(self.resolve(&x)?)),
            Ty::Chan(x) => Ty::Chan(Box::new(self.resolve(&x)?)),
            Ty::Handle(x) => Ty::Handle(Box::new(self.resolve(&x)?)),
            Ty::Cell(x) => Ty::Cell(Box::new(self.resolve(&x)?)),
            Ty::Syncx(n, args) => Ty::Syncx(n, args.iter().map(|a| self.resolve(a)).collect::<Option<Vec<_>>>()?),
            other => other,
        })
    }

    /// The resolved type of local `l`.
    fn lty(&mut self, l: usize, _line: u32) -> Option<Ty> {
        if let Some(c) = &self.tys[l] {
            return c.clone();
        }
        let r = Some(self.resolve(&self.vt[l].clone()).unwrap_or_else(|| self.zonk_ty(&self.vt[l].clone())));
        self.tys[l] = Some(r.clone());
        r
    }

    /// Whether the function may hold copies of a handle (Fx::handle_shared): a handle is copied by a `Use`, or stored in a value.
    fn handle_shared(&self) -> bool {
        let is_h = |l: usize| matches!(self.resolve(&self.vt[l]), Some(Ty::Handle(_)));
        let h_op = |o: &m::Operand| matches!(o, m::Operand::Copy(l) | m::Operand::Move(l) if is_h(*l));
        let holds_h = (0..self.mf.locals.len()).any(|l| {
            self.resolve(&self.vt[l]).is_some_and(|t| !matches!(t, Ty::Handle(_)) && self.cg.holds_handle(&t))
        });
        holds_h
            || self.mf.blocks.iter().any(|b| {
                b.stmts.iter().any(|st| match &st.kind {
                    m::StmtKind::Assign(_, m::Rvalue::Use(m::Operand::Copy(l))) => is_h(*l),
                    m::StmtKind::Assign(_, r @ (m::Rvalue::Record { .. } | m::Rvalue::Variant { .. } | m::Rvalue::Builtin { .. })) => {
                        r.operands().into_iter().any(|o| h_op(o) && !matches!(r, m::Rvalue::Builtin { name, .. } if name == "cancel"))
                    }
                    m::StmtKind::SetPath { value, .. } => h_op(value),
                    _ => false,
                }) || matches!(
                    &b.term,
                    m::Terminator::Suspend { kind: m::SuspendKind::Send, args, .. }
                        if args.iter().skip(1).any(|o| match o {
                            m::Operand::Copy(l) => is_h(*l),
                            m::Operand::Move(l) => is_h(*l) && !self.mf.locals[*l].class.owned(),
                            m::Operand::Const(_) => false,
                        })
                )
            })
    }

    fn ensure_cell_node_ty(&mut self, t: &Ty, seen: &mut HashSet<String>) {
        let t = self.cg.zonk(t).unwrap_or_else(|_| t.clone());
        match &t {
            Ty::Cell(x) => {
                self.ensure_cell_node_ty(x, seen);
                if self.cg.is_node(x) {
                    if let Ty::Named(n) = self.cg.shallow(x) {
                        let key = format!("{:?}", Ty::Cell(Box::new(Ty::Named(n.clone()))));
                        if !self.cg.tynames.contains_key(&key) {
                            let cn = self.cg.type_cn(&n).to_string();
                            if self.cg.fwd_names.insert(format!("T_S_{cn}")) {
                                self.cg.fwds.push(format!("typedef struct S_{cn} S_{cn};\n"));
                            }
                            self.cg.nres += 1;
                            let cname = format!("C{}", self.cg.nres);
                            self.cg.tynames.insert(key, cname.clone());
                            self.cg.tydefs.push(format!("typedef struct {cname} {{ int set; S_{cn}** v; }} {cname};\n"));
                            let _ = self.cg.cty(&Ty::Named(n));
                        }
                    }
                }
            }
            Ty::Named(n) => {
                if seen.insert(n.clone()) {
                    if let Some((fields, variants)) = self.cg.types.get(n).map(|ti| (ti.fields.clone(), ti.variants.clone())) {
                        for (_, ft) in &fields {
                            self.ensure_cell_node_ty(ft, seen);
                        }
                        for (_, vt) in &variants {
                            for pt in vt {
                                self.ensure_cell_node_ty(pt, seen);
                            }
                        }
                    }
                }
            }
            Ty::Res(e, x) => {
                self.ensure_cell_node_ty(e, seen);
                self.ensure_cell_node_ty(x, seen);
            }
            Ty::Opt(x) | Ty::Vec(x) | Ty::Chan(x) | Ty::Handle(x) => {
                self.ensure_cell_node_ty(x, seen);
            }
            _ => {}
        }
    }

    fn ensure_cell_node_tys(&mut self) {
        let mut seen = HashSet::new();
        let params = self.cg.fns[self.fi].params.clone();
        let ret = self.cg.fns[self.fi].ret.clone();
        for p in &params {
            self.ensure_cell_node_ty(p, &mut seen);
        }
        self.ensure_cell_node_ty(&ret, &mut seen);
        for l in 0..self.mf.locals.len() {
            let t = self.resolve(&self.vt[l].clone()).unwrap_or_else(|| self.zonk_ty(&self.vt[l].clone()));
            self.ensure_cell_node_ty(&t, &mut seen);
        }
    }

    fn is_node(&self, t: &Ty) -> bool {
        self.cg.is_node(t)
    }

    fn is_niche(&self, t: &Ty) -> bool {
        self.cg.is_niche(t)
    }

    fn is_ptr(&self, t: &Ty) -> bool {
        self.is_node(t) || self.is_niche(t)
    }

    fn is_rc(&self, t: &Ty) -> bool {
        self.cg.is_rc(t) || self.cg.cs_kind(t).is_some() || self.has_value_chan(t, &mut Vec::new())
    }

    fn is_pin_cs(&self, t: &Ty) -> bool {
        !self.cg.has_chan(t) && self.cg.cs_kind(t).is_some()
    }

    fn has_value_chan(&self, t: &Ty, seen: &mut Vec<String>) -> bool {
        match self.cg.shallow(t) {
            Ty::Chan(_) => true,
            Ty::Opt(a) => self.has_value_chan(&a, seen),
            Ty::Res(a, b) => self.has_value_chan(&a, seen) || self.has_value_chan(&b, seen),
            Ty::Named(n) => {
                if self.cg.group.contains(&n) || seen.contains(&n) {
                    return false;
                }
                seen.push(n.clone());
                self.cg.types.get(&n).is_some_and(|ti| {
                    ti.fields.iter().any(|(_, ft)| self.has_value_chan(ft, seen))
                        || ti.variants.iter().any(|(_, vt)| vt.iter().any(|x| self.has_value_chan(x, seen)))
                })
            }
            _ => false,
        }
    }

    fn manages(&self, t: &Ty) -> bool {
        self.owns_outside(t) || self.is_rc(t)
    }

    /// Whether `t` is a non-`resource`, non-node type that holds `Str` (or `Chan`) outside `Node`s and `Cell`s
    /// (e.g. `unique type CellText { c: Cell[Bytes], label: Str }`, matching `cgen::dyn_owned` / `cgen::owns_cs_outside_nodes`).
    fn owns_cs_field(&self, t: &Ty, seen: &mut Vec<String>) -> bool {
        if self.is_ptr(t) {
            return false;
        }
        match self.cg.shallow(t) {
            Ty::Str | Ty::Chan(_) => true,
            Ty::Cell(_) => false,
            Ty::Opt(x) => self.owns_cs_field(&x, seen),
            Ty::Res(e, x) => self.owns_cs_field(&e, seen) || self.owns_cs_field(&x, seen),
            Ty::Named(n) => {
                if self.cg.group.contains(&n) || seen.contains(&n) {
                    return false;
                }
                seen.push(n.clone());
                self.cg.types.get(&n).is_some_and(|ti| {
                    !ti.resource
                        && (ti.fields.iter().any(|(_, ft)| self.owns_cs_field(ft, seen))
                            || ti.variants.iter().any(|(_, vt)| vt.iter().any(|pt| self.owns_cs_field(pt, seen))))
                })
            }
            _ => false,
        }
    }

    /// Whether `t` owns external buffers (`Bytes`/`Vec`) or non-`resource` `Str`/`Chan` outside `Node`s/`Cell`s and not covered by `is_rc`.
    fn owns_outside(&self, t: &Ty) -> bool {
        self.owns(t, &mut Vec::new()) || (!self.is_rc(t) && self.owns_cs_field(t, &mut Vec::new()))
    }

    fn used_owning(&self) -> bool {
        (0..self.mf.locals.len()).any(|l| self.used[l] && matches!(&self.tys[l], Some(Some(t)) if self.manages(t)))
    }

    fn used_arenas(&self) -> bool {
        (0..self.mf.locals.len()).any(|l| self.used[l] && self.is_arena[l])
    }

    /// Whether a value of `t` owns a `Bytes` or `Vec` buffer outside counted nodes and `Cell` boxes.
    fn owns(&self, t: &Ty, seen: &mut Vec<String>) -> bool {
        match t {
            Ty::Bytes | Ty::Vec(_) => true,
            Ty::Cell(_) => false,
            Ty::Named(n) => {
                if self.cg.group.contains(n) || seen.contains(n) {
                    return false;
                }
                seen.push(n.clone());
                self.cg.types.get(n).is_some_and(|i| i.fields.iter().any(|(_, f)| self.owns(f, seen)) || i.variants.iter().any(|(_, v)| v.iter().any(|p| self.owns(p, seen))))
            }
            Ty::Res(e, x) => self.owns(e, seen) || self.owns(x, seen),
            Ty::Opt(x) => self.owns(x, seen),
            _ => false,
        }
    }

    /// Whether `t` owns any `Bytes` or `Vec` outside counted node pointers (including inside `Cell`; matches `cgen::owns_bytes_outside_nodes`).
    fn owns_outside_nodes(&self, t: &Ty, seen: &mut Vec<String>) -> bool {
        if self.is_ptr(t) {
            return false;
        }
        match t {
            Ty::Bytes | Ty::Vec(_) => true,
            Ty::Cell(x) | Ty::Opt(x) => self.owns_outside_nodes(x, seen),
            Ty::Res(e, x) => self.owns_outside_nodes(e, seen) || self.owns_outside_nodes(x, seen),
            Ty::Named(n) => {
                if seen.contains(n) {
                    return false;
                }
                seen.push(n.clone());
                self.cg.types.get(n).is_some_and(|i| i.fields.iter().any(|(_, f)| self.owns_outside_nodes(f, seen)) || i.variants.iter().any(|(_, v)| v.iter().any(|p| self.owns_outside_nodes(p, seen))))
            }
            _ => false,
        }
    }

    // ----- inference of the types the facts pass left open -----

    /// The type of a facts-typed local that `conv_ty` cannot build whole (an unannotated `Channel`, a `Handle[T]`).
    fn partial_ty(&mut self, t: &crate::parser::Type) -> Ty {
        let mut base = t;
        while matches!(base.name.as_str(), "borrow" | "unique" | "var") && base.args.len() == 1 {
            base = &base.args[0];
        }
        match (base.name.as_str(), base.args.len()) {
            ("Channel" | "Sender" | "Receiver", 0) => Ty::Chan(Box::new(self.cg.fresh())),
            ("Option", 0) => Ty::Opt(Box::new(self.cg.fresh())),
            ("Result", 0) => Ty::Res(Box::new(self.cg.fresh()), Box::new(self.cg.fresh())),
            ("Handle", 1) => {
                let inner = match self.cg.conv_ty(&base.args[0], 0) {
                    Ok(x) => x,
                    Err(_) => self.cg.fresh(),
                };
                Ty::Handle(Box::new(inner))
            }
            (n, ar) if !self.cg.types.contains_key(n) && is_syncx_builtin_c(n, ar) => {
                let args = base.args.iter().map(|a| self.cg.conv_ty(a, 0).unwrap_or_else(|_| self.partial_ty(a))).collect();
                Ty::Syncx(n.to_string(), args)
            }
            _ => self.cg.fresh(),
        }
    }

    /// Binds every remaining open unification variable in `t` to `Unit` (matching `cgen::zonk`).
    fn zonk_ty(&mut self, t: &Ty) -> Ty {
        match self.cg.shallow(t) {
            Ty::Var(i) => {
                self.cg.uf[i] = Some(Ty::Unit);
                Ty::Unit
            }
            Ty::Never => Ty::Unit,
            Ty::Res(e, x) => Ty::Res(Box::new(self.zonk_ty(&e)), Box::new(self.zonk_ty(&x))),
            Ty::Opt(x) => Ty::Opt(Box::new(self.zonk_ty(&x))),
            Ty::Vec(x) => Ty::Vec(Box::new(self.zonk_ty(&x))),
            Ty::Chan(x) => Ty::Chan(Box::new(self.zonk_ty(&x))),
            Ty::Handle(x) => Ty::Handle(Box::new(self.zonk_ty(&x))),
            Ty::Cell(x) => Ty::Cell(Box::new(self.zonk_ty(&x))),
            Ty::Syncx(n, args) => Ty::Syncx(n, args.into_iter().map(|a| self.zonk_ty(&a)).collect()),
            other => other,
        }
    }

    /// Locals (`>= nparams`) whose MIR `ty` comes from a `mir_lower` / `mir_hir` approximation (`Add.Int` on `borrow Str` or untyped
    /// operands, or an unsupported builtin like `file_size`/`dir_create`) so `infer` starts them open instead of falsely conflicting.
    fn open_guess_locals(&self) -> Vec<bool> {
        let mf = self.mf;
        let n = mf.locals.len();
        let mut is_plain_int = vec![false; n];
        for (l, loc) in mf.locals.iter().enumerate().skip(mf.nparams) {
            if let Some(t) = &loc.ty {
                if self.cg.conv_ty(t, 0).ok() == Some(Ty::Int(IntTy::Int)) {
                    is_plain_int[l] = true;
                }
            }
        }
        let mut has_def = vec![false; n];
        let mut has_add = vec![false; n];
        let mut has_unsup_builtin = vec![false; n];
        let mut only_add_or_use = is_plain_int.clone();
        let mut only_unsup_or_use: Vec<bool> = (0..n).map(|l| l >= mf.nparams).collect();
        let mut use_edges: Vec<(usize, usize)> = Vec::new();
        let mut payload_edges: Vec<(usize, usize)> = Vec::new();
        for bl in &mf.blocks {
            for st in &bl.stmts {
                match &st.kind {
                    m::StmtKind::Assign(d, r) => {
                        has_def[*d] = true;
                        match r {
                            m::Rvalue::Bin { op: BinOp::Add, ty: IntTy::Int, .. } => {
                                has_add[*d] = true;
                                only_unsup_or_use[*d] = false;
                            }
                            m::Rvalue::Builtin { name, .. } if matches!(name.as_str(), "file_size" | "file_sync" | "file_truncate" | "dir_create" | "dir_sync" | "file_unlink" | "file_rename" | "file_replace") => {
                                has_unsup_builtin[*d] = true;
                                only_add_or_use[*d] = false;
                            }
                            m::Rvalue::Use(m::Operand::Copy(x) | m::Operand::Move(x)) => {
                                use_edges.push((*d, *x));
                            }
                            m::Rvalue::Payload { of, .. } if is_plain_int[*d] => {
                                only_add_or_use[*d] = false;
                                payload_edges.push((*d, *of));
                            }
                            _ => {
                                only_add_or_use[*d] = false;
                                only_unsup_or_use[*d] = false;
                            }
                        }
                    }
                    m::StmtKind::Mutate { dest, .. } => {
                        has_def[*dest] = true;
                        only_add_or_use[*dest] = false;
                        only_unsup_or_use[*dest] = false;
                    }
                    _ => {}
                }
            }
            if let m::Terminator::Call { dest, .. } | m::Terminator::Suspend { dest, .. } = &bl.term {
                has_def[*dest] = true;
                only_add_or_use[*dest] = false;
                only_unsup_or_use[*dest] = false;
            }
        }
        loop {
            let mut changed = false;
            for &(d, x) in &use_edges {
                if only_add_or_use[d] && !only_add_or_use[x] {
                    only_add_or_use[d] = false;
                    changed = true;
                }
                if only_unsup_or_use[d] && !only_unsup_or_use[x] {
                    only_unsup_or_use[d] = false;
                    changed = true;
                }
            }
            for &(d, of) in &payload_edges {
                if only_unsup_or_use[d] && !only_unsup_or_use[of] {
                    only_unsup_or_use[d] = false;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        let mut from_add: Vec<bool> = (0..n).map(|l| has_def[l] && only_add_or_use[l] && has_add[l]).collect();
        let mut from_unsup: Vec<bool> = (0..n).map(|l| has_def[l] && only_unsup_or_use[l] && has_unsup_builtin[l]).collect();
        loop {
            let mut changed = false;
            for &(d, x) in &use_edges {
                if only_add_or_use[d] && !from_add[d] && from_add[x] {
                    from_add[d] = true;
                    changed = true;
                }
                if only_unsup_or_use[d] && !from_unsup[d] && from_unsup[x] {
                    from_unsup[d] = true;
                    changed = true;
                }
            }
            for &(d, of) in &payload_edges {
                if only_unsup_or_use[d] && !from_unsup[d] && from_unsup[of] {
                    from_unsup[d] = true;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        (0..n).map(|l| from_add[l] || from_unsup[l]).collect()
    }

    fn infer(&mut self) {
        let mf = self.mf;
        let open_guess = self.open_guess_locals();
        let mut vt = Vec::new();
        for (i, l) in mf.locals.iter().enumerate() {
            vt.push(if open_guess[i] {
                self.cg.fresh()
            } else {
                match &l.ty {
                    Some(t) => match self.cg.conv_ty(t, 0) {
                        Ok(x) => x,
                        Err(_) => self.partial_ty(t),
                    },
                    None => self.cg.fresh(),
                }
            });
        }
        for (i, pt) in self.cg.fns[self.fi].params.clone().into_iter().enumerate() {
            if i < vt.len() {
                vt[i] = pt;
            }
        }
        self.vt = vt;
        let reach = reachable(mf);
        self.reach_infer = reach.clone();
        // Propagate to a fixpoint without defaults (a shape of the types is stable once a whole pass leaves every local's resolved shape as it
        // was), then default what is still open to `Int` in one pass, then propagate again, then zonk any still-unconstrained type parameters to
        // `Unit` (matching `cgen::zonk`).
        self.settle(&reach);
        if self.bad {
            return;
        }
        self.defaulting = true;
        self.constrain();
        self.defaulting = false;
        self.settle(&reach);
        if self.bad {
            return;
        }
        for i in 0..self.vt.len() {
            let t = self.vt[i].clone();
            self.vt[i] = self.zonk_ty(&t);
        }
    }

    /// Passes of `constrain` until the resolved types of the locals stop changing; bounded by the program size so deep reversed chains converge.
    fn settle(&mut self, reach: &[bool]) {
        let limit = (self.mf.locals.len() + self.mf.blocks.len()).max(16) * 2;
        let mut last = self.shapes();
        for _ in 0..limit {
            self.compute_known(reach);
            self.constrain();
            let now = self.shapes();
            if now == last {
                return;
            }
            last = now;
        }
        let line = self.cg.fns[self.fi].def.line as u32;
        self.refuse("fn:unresolved", line);
    }

    /// The shape of every local's type with the variable numbers erased (a fresh variable per pass must not look like progress).
    fn shapes(&self) -> Vec<String> {
        let mut out = Vec::new();
        for t in &self.vt {
            let mut s = format!("{:?}", self.deep(t));
            let mut r = String::new();
            while let Some(i) = s.find("Var(") {
                r.push_str(&s[..i]);
                r.push('?');
                let rest = &s[i + 4..];
                s = rest[rest.find(')').map_or(rest.len(), |j| j + 1)..].to_string();
            }
            r.push_str(&s);
            out.push(r);
        }
        out
    }

    /// `t` with every bound variable replaced by what it stands for (open ones stay).
    fn deep(&self, t: &Ty) -> Ty {
        match self.cg.shallow(t) {
            Ty::Res(e, x) => Ty::Res(Box::new(self.deep(&e)), Box::new(self.deep(&x))),
            Ty::Opt(x) => Ty::Opt(Box::new(self.deep(&x))),
            Ty::Vec(x) => Ty::Vec(Box::new(self.deep(&x))),
            Ty::Chan(x) => Ty::Chan(Box::new(self.deep(&x))),
            Ty::Handle(x) => Ty::Handle(Box::new(self.deep(&x))),
            Ty::Cell(x) => Ty::Cell(Box::new(self.deep(&x))),
            Ty::Syncx(n, args) => Ty::Syncx(n, args.into_iter().map(|a| self.deep(&a)).collect()),
            other => other,
        }
    }

    /// Unifies two types. A failure is kept (the first one in a reachable block): the emitter refuses the function by name, because the C that
    /// would follow gives a type-erased place (a channel element, a `Result` payload) a size or a width that the other end does not read.
    fn un(&mut self, a: &Ty, b: &Ty) {
        if self.cg.unify(a, b, 0).is_err() && self.cur_live && self.conflict.is_none() {
            self.conflict = Some(self.cur_line);
        }
    }

    /// The type an operand has, `None` for an integer literal (its width comes from the context).
    fn ot(&self, o: &m::Operand) -> Option<Ty> {
        match o {
            m::Operand::Copy(l) | m::Operand::Move(l) => Some(self.vt[*l].clone()),
            m::Operand::Const(c) => match c {
                m::Const::Int(_) => None,
                m::Const::Float(_) => Some(Ty::Float),
                m::Const::Bool(_) => Some(Ty::Bool),
                m::Const::Unit => Some(Ty::Unit),
                m::Const::Str(_) => Some(Ty::Str),
            },
        }
    }

    /// The type of a payload operand: an integer literal is an open variable (the context gives its width), `Int` only in the defaulting pass.
    fn lit_ty(&mut self, o: &m::Operand) -> (Ty, bool) {
        match self.ot(o) {
            Some(t) => (t, false),
            None => (self.cg.fresh(), true),
        }
    }

    /// The defaulting pass: a literal's type that nothing else settled is `Int`.
    fn lit_default(&mut self, x: &Ty, literal: bool) {
        if literal && self.defaulting && matches!(self.cg.shallow(x), Ty::Var(_)) {
            self.un(x, &Ty::Int(IntTy::Int));
        }
    }

    fn unify_op(&mut self, o: &m::Operand, t: &Ty) {
        if let Some(x) = self.ot(o) {
            self.un(&x, t);
        }
    }

    /// The declared type of the field `path` names below local `l`, once the local's type is known as a record (nested paths walk record fields).
    fn path_ty(&self, l: usize, path: &[String]) -> Option<Ty> {
        let mut t = self.cg.shallow(&self.vt[l]);
        for f in path {
            let Ty::Named(n) = t else { return None };
            let ft = self.cg.types.get(&n)?.fields.iter().find(|(x, _)| x == f)?.1.clone();
            t = self.cg.shallow(&ft);
        }
        Some(t)
    }

    /// Whether `st` is the `Unit` clear of a `Borrow`-class view temporary (`lend_view`, lane 534 / lane 446 F5): the lowering emits
    /// `t = ()` after the call or in-place builtin so the verifier sees the borrow end, while in C `t` is a typed non-owning local
    /// that needs no clear.
    fn is_view_clear(&self, st: &m::Stmt) -> bool {
        matches!(&st.kind, m::StmtKind::Assign(l, m::Rvalue::Use(m::Operand::Const(m::Const::Unit)))
            if !self.mf.locals[*l].user && self.mf.locals[*l].class == m::Class::Borrow)
    }

    fn constrain(&mut self) {
        let mf = self.mf;
        let ret = self.cg.fns[self.fi].ret.clone();
        for (b, bl) in mf.blocks.iter().enumerate() {
            self.cur_live = self.reach_infer.get(b).copied().unwrap_or(true);
            for st in &bl.stmts {
                if self.is_view_clear(st) {
                    continue;
                }
                self.cur_line = st.line;
                match &st.kind {
                    m::StmtKind::Assign(d, r) => {
                        let dt = self.vt[*d].clone();
                        self.constrain_rvalue(b, &dt, r);
                    }
                    // Lane 352 round 352d (validation 352c, D2): a store into a field gives the value the field's type, as a `Record` does for
                    // each of its fields. Without it a channel kept in a field keeps an open element that a literal send defaults to `Int`.
                    m::StmtKind::SetPath { local, path, value } => {
                        if let Some(ft) = self.path_ty(*local, path) {
                            // Lane 892: a store into a `Cell` field is a store of its inner value (the `set` method).
                            let ft = match ft {
                                Ty::Cell(x) => *x,
                                other => other,
                            };
                            self.unify_op(value, &ft);
                        }
                    }
                    m::StmtKind::Mutate { dest, local, path, name, args, .. } => {
                        let dt = self.vt[*dest].clone();
                        let lt = if path.is_empty() {
                            self.vt[*local].clone()
                        } else {
                            let Some(ft) = self.path_ty(*local, path) else { continue };
                            ft
                        };
                        if let Some((ps, ret)) = bytes_sig(name) {
                            self.un(&dt, &ret);
                            for (a, p) in args.iter().zip(ps.iter().skip(1)) {
                                self.unify_op(a, p);
                            }
                        } else if name == "__arvec_push_in" {
                            let elem = self.cg.fresh();
                            self.un(&lt, &Ty::Vec(Box::new(elem.clone())));
                            self.un(&dt, &Ty::Unit);
                            if let Some(a) = args.first() {
                                self.unify_op(a, &Ty::Int(IntTy::Int));
                            }
                            if let Some(v) = args.get(1) {
                                self.unify_op(v, &elem);
                            }
                        } else if name == "vec_push" {
                            let elem = self.cg.fresh();
                            self.un(&lt, &Ty::Vec(Box::new(elem.clone())));
                            self.un(&dt, &Ty::Unit);
                            if let Some(a) = args.first() {
                                self.unify_op(a, &elem);
                            }
                        } else if name == "vec_pop" {
                            let elem = self.cg.fresh();
                            self.un(&lt, &Ty::Vec(Box::new(elem.clone())));
                            self.un(&dt, &Ty::Opt(Box::new(elem)));
                        } else if name == "vec_swap" {
                            let elem = self.cg.fresh();
                            self.un(&lt, &Ty::Vec(Box::new(elem)));
                            self.un(&dt, &Ty::Unit);
                            for a in args.iter().take(2) {
                                self.unify_op(a, &Ty::Int(IntTy::Int));
                            }
                        } else if name == "vec_clear" {
                            let elem = self.cg.fresh();
                            self.un(&lt, &Ty::Vec(Box::new(elem)));
                            self.un(&dt, &Ty::Unit);
                        } else if name == "vec_set" {
                            let elem = self.cg.fresh();
                            self.un(&lt, &Ty::Vec(Box::new(elem.clone())));
                            self.un(&dt, &Ty::Unit);
                            if let Some(idx) = args.first() {
                                self.unify_op(idx, &Ty::Int(IntTy::Int));
                            }
                            if let Some(val) = args.get(1) {
                                if args.len() <= 3 {
                                    self.unify_op(val, &elem);
                                } else {
                                    let mut cur = self.cg.shallow(&elem);
                                    for seg in &args[3..] {
                                        if let (Ty::Named(n), m::Operand::Const(m::Const::Str(f))) = (&cur, seg) {
                                            if let Some(ft) = self.cg.types.get(n).and_then(|i| i.fields.iter().find(|(x, _)| x == f)).map(|(_, t)| t.clone()) {
                                                cur = self.cg.shallow(&ft);
                                                continue;
                                            }
                                        }
                                        cur = Ty::Var(usize::MAX);
                                        break;
                                    }
                                    if !matches!(cur, Ty::Var(usize::MAX)) {
                                        self.unify_op(val, &cur);
                                    }
                                }
                            }
                        } else if name == "file_read_at" {
                            self.un(&lt, &Ty::Bytes);
                            self.un(&dt, &Ty::Res(Box::new(Ty::Named("IoError".to_string())), Box::new(Ty::Int(IntTy::Int))));
                            if let Some(a) = args.first() {
                                self.unify_op(a, &Ty::Named("File".to_string()));
                            }
                            for a in args.iter().skip(1).take(3) {
                                self.unify_op(a, &Ty::Int(IntTy::Int));
                            }
                        } else if name == "tcp_read" {
                            self.un(&lt, &Ty::Bytes);
                            self.un(&dt, &Ty::Res(Box::new(Ty::Named("IoError".to_string())), Box::new(Ty::Int(IntTy::Int))));
                            if let Some(a) = args.first() {
                                self.unify_op(a, &Ty::Named("Conn".to_string()));
                            }
                            for a in args.iter().skip(1).take(2) {
                                self.unify_op(a, &Ty::Int(IntTy::Int));
                            }
                        } else if name == "stdin_read" {
                            self.un(&lt, &Ty::Bytes);
                            self.un(&dt, &Ty::Res(Box::new(Ty::Named("IoError".to_string())), Box::new(Ty::Int(IntTy::Int))));
                            for a in args.iter().take(2) {
                                self.unify_op(a, &Ty::Int(IntTy::Int));
                            }
                        }
                    }
                    // No value flows: `Check` reads operands of the width its `ty` names, `Drop` frees a place, `ArenaEnd` is refused.
                    m::StmtKind::Check(_) | m::StmtKind::Drop(_) | m::StmtKind::ArenaEnd(_) => {}
                }
            }
            self.cur_line = bl.line;
            match &bl.term {
                m::Terminator::Call { dest, callee, args, .. } => {
                    if let Some(&ci) = self.cg.fn_idx.get(callee.as_str()) {
                        let (cr, ps) = (self.cg.fns[ci].ret.clone(), self.cg.fns[ci].params.clone());
                        let dt = self.vt[*dest].clone();
                        self.un(&dt, &cr);
                        for (a, p) in args.iter().zip(ps.iter()) {
                            self.unify_op(a, p);
                        }
                    }
                }
                m::Terminator::Suspend { kind, dest, callee, args, .. } => {
                    let dt = self.vt[*dest].clone();
                    match (kind, args.as_slice()) {
                        (m::SuspendKind::Send, [c, v]) => {
                            if let Some(ct) = self.ot(c) {
                                let (e, lit) = self.lit_ty(v);
                                self.un(&ct, &Ty::Chan(Box::new(e.clone())));
                                self.lit_default(&e, lit);
                            }
                            self.un(&dt, &Ty::Res(Box::new(Ty::Named("Full".to_string())), Box::new(Ty::Unit)));
                        }
                        (m::SuspendKind::Recv, [c]) => {
                            if let Some(ct) = self.ot(c) {
                                self.un(&ct, &Ty::Chan(Box::new(dt)));
                            }
                        }
                        (m::SuspendKind::Yield, _) => self.un(&dt, &Ty::Unit),
                        // Lane 352 round 352d (validation 352c, D3): the result of a join has the element type of the handle, as a receive has
                        // the element type of its channel. `rt_result_copy` copies `sizeof dest` bytes out of the finished task's result.
                        (m::SuspendKind::Join, [h]) => {
                            if let Some(ht) = self.ot(h) {
                                self.un(&ht, &Ty::Handle(Box::new(dt)));
                            }
                        }
                        (m::SuspendKind::Race, args) => {
                            for a in args {
                                if let m::Operand::Const(m::Const::Str(fname)) = a {
                                    if let Some(&ci) = self.cg.fn_idx.get(fname.as_str()) {
                                        let cr = self.cg.fns[ci].ret.clone();
                                        self.un(&dt, &cr);
                                    }
                                }
                            }
                        }
                        (m::SuspendKind::Io, args) => {
                            if callee == "tcp_read" && args.len() == 4 {
                                self.un(&dt, &Ty::Res(Box::new(Ty::Named("IoError".to_string())), Box::new(Ty::Int(IntTy::Int))));
                                self.unify_op(&args[0], &Ty::Named("Conn".to_string()));
                                self.unify_op(&args[1], &Ty::Bytes);
                                self.unify_op(&args[2], &Ty::Int(IntTy::Int));
                                self.unify_op(&args[3], &Ty::Int(IntTy::Int));
                            } else if callee == "stdin_read" && args.len() == 3 {
                                self.un(&dt, &Ty::Res(Box::new(Ty::Named("IoError".to_string())), Box::new(Ty::Int(IntTy::Int))));
                                self.unify_op(&args[0], &Ty::Bytes);
                                self.unify_op(&args[1], &Ty::Int(IntTy::Int));
                                self.unify_op(&args[2], &Ty::Int(IntTy::Int));
                            } else if let Some((ps, ok, _)) = host_sig(callee) {
                                self.un(&dt, &Ty::Res(Box::new(Ty::Named("IoError".to_string())), Box::new(ok.unwrap_or(Ty::Unit))));
                                for (a, p) in args.iter().zip(ps.iter()) {
                                    self.unify_op(a, p);
                                }
                            }
                        }
                        (m::SuspendKind::Select, _) => {
                            self.un(&dt, &Ty::Int(IntTy::Int));
                            if let Some(idx) = callee.strip_prefix("__select_").and_then(|s| s.parse::<usize>().ok()) {
                                if let Some(spec) = self.mf.selects.get(idx) {
                                    for arm in spec.arms.clone() {
                                        match arm.kind {
                                            m::MirSelectArmKind::Recv { chan, .. } => {
                                                let elem = arm.bind.map_or_else(|| self.cg.fresh(), |l| self.vt[l].clone());
                                                self.unify_op(&chan, &Ty::Chan(Box::new(elem)));
                                            }
                                            m::MirSelectArmKind::Send { chan, val } => {
                                                let (vt, lit) = self.lit_ty(&val);
                                                self.unify_op(&chan, &Ty::Chan(Box::new(vt.clone())));
                                                self.lit_default(&vt, lit);
                                            }
                                            m::MirSelectArmKind::CtxDone { ctx } => {
                                                if self.cg.types.contains_key("Context") {
                                                    self.unify_op(&ctx, &Ty::Named("Context".to_string()));
                                                }
                                            }
                                            m::MirSelectArmKind::After { ms } => {
                                                self.unify_op(&ms, &Ty::Int(IntTy::Int));
                                            }
                                            m::MirSelectArmKind::Default => {}
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
                m::Terminator::Return(o) => self.unify_op(o, &ret),
                m::Terminator::Branch { cond, .. } => self.unify_op(cond, &Ty::Bool),
                m::Terminator::Switch { scrut, arms } => {
                    let arm_names: Vec<&str> = arms.iter().filter_map(|(a, _)| a.as_deref()).collect();
                    if !arm_names.is_empty() && matches!(self.cg.shallow(&self.vt[*scrut]), Ty::Var(_)) {
                        let st = self.vt[*scrut].clone();
                        if arm_names.iter().all(|&v| v == "Ok" || v == "Err") {
                            let (e, x) = (self.cg.fresh(), self.cg.fresh());
                            self.un(&st, &Ty::Res(Box::new(e), Box::new(x)));
                        } else if arm_names.iter().all(|&v| v == "Some" || v == "None") {
                            let x = self.cg.fresh();
                            self.un(&st, &Ty::Opt(Box::new(x)));
                        } else if arm_names.iter().all(|&v| v == "Ready" || v == "Init") && !self.cg.types.contains_key("OnceAcquire") {
                            let x = self.cg.fresh();
                            self.un(&st, &Ty::Syncx("OnceAcquire".to_string(), vec![x]));
                        } else if arm_names.iter().all(|&v| v == "Hit" || v == "Init") && !self.cg.types.contains_key("PoolAcquire") {
                            let x = self.cg.fresh();
                            self.un(&st, &Ty::Syncx("PoolAcquire".to_string(), vec![x]));
                        } else if arm_names.iter().all(|&v| v == "Lead" || v == "Shared") && !self.cg.types.contains_key("SfOutcome") {
                            let (v, e) = (self.cg.fresh(), self.cg.fresh());
                            self.un(&st, &Ty::Syncx("SfOutcome".to_string(), vec![v, e]));
                        } else {
                            let matching: Vec<String> = self
                                .cg
                                .types
                                .iter()
                                .filter(|(_, info)| info.is_enum && arm_names.iter().all(|v| info.variants.iter().any(|(vn, _)| vn == v)))
                                .map(|(n, _)| n.clone())
                                .collect();
                            if matching.len() == 1 {
                                self.un(&st, &Ty::Named(matching[0].clone()));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn constrain_rvalue(&mut self, b: usize, dt: &Ty, r: &m::Rvalue) {
        let int = Ty::Int(IntTy::Int);
        match r {
            m::Rvalue::Use(o) => match self.ot(o) {
                Some(t) => {
                    match (self.cg.shallow(dt), self.cg.shallow(&t)) {
                        (Ty::Syncx(dn, da), Ty::Syncx(sn, sa))
                            if ((matches!(dn.as_str(), "WatchTx" | "WatchRx") && sn == "WatchPair")
                                || (matches!(dn.as_str(), "OneshotTx" | "OneshotRx") && sn == "OneshotPair")
                                || (matches!(dn.as_str(), "BroadcastTx" | "BroadcastRx") && sn == "BroadcastPair"))
                                && da.len() == 1
                                && sa.len() == 1 =>
                        {
                            self.un(&da[0], &sa[0]);
                        }
                        _ => self.un(dt, &t),
                    }
                }
                None => {
                    if self.defaulting && matches!(self.cg.shallow(dt), Ty::Var(_)) {
                        self.un(dt, &int);
                    }
                }
            },
            m::Rvalue::Bin { op, ty, l, r, .. } => {
                if matches!(op, BinOp::Eq | BinOp::NotEq | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge) {
                    self.un(dt, &Ty::Bool);
                    if let (Some(a), Some(c)) = (self.ot(l), self.ot(r)) {
                        self.un(&a, &c);
                    }
                } else if *op == BinOp::Add && (self.cg.shallow(dt) == Ty::Str || [l, r].iter().any(|o| self.ot(o).is_some_and(|t| self.cg.shallow(&t) == Ty::Str))) {
                    self.un(dt, &Ty::Str);
                    self.unify_op(l, &Ty::Str);
                    self.unify_op(r, &Ty::Str);
                } else if *op == BinOp::Add && *ty == IntTy::Int && !self.defaulting && [l, r].iter().any(|o| self.ot(o).is_some_and(|t| matches!(self.cg.shallow(&t), Ty::Var(_)))) {
                    // `+` is also string concatenation and `Int` is the width the facts give when they do not know: while an operand is open the
                    // operation says nothing (a later pass or the defaulting pass types it), so an early `Int` never decides a `Str`.
                } else {
                    let nt = num_ty(*ty);
                    self.un(dt, &nt);
                    self.unify_op(l, &nt);
                    if !matches!(op, BinOp::Shl | BinOp::Shr) {
                        self.unify_op(r, &nt);
                    }
                }
            }
            m::Rvalue::Neg(ty, o, _) => {
                let nt = num_ty(*ty);
                self.un(dt, &nt);
                self.unify_op(o, &nt);
            }
            m::Rvalue::Not(o) => {
                self.un(dt, &Ty::Bool);
                self.unify_op(o, &Ty::Bool);
            }
            m::Rvalue::BitNot(ty, o) => {
                let nt = Ty::Int(*ty);
                self.un(dt, &nt);
                self.unify_op(o, &nt);
            }
            m::Rvalue::Field(o, f) => {
                if let Some(t) = self.ot(o) {
                    if let Ty::Named(n) = self.cg.shallow(&t) {
                        if let Some(ft) = self.cg.types.get(&n).and_then(|i| i.fields.iter().find(|(x, _)| x == f)).map(|(_, t)| t.clone()) {
                            self.un(dt, &ft);
                        }
                    }
                }
            }
            m::Rvalue::Record { name, fields } => {
                self.un(dt, &Ty::Named(name.clone()));
                let decl = self.cg.types.get(name).map(|i| i.fields.clone()).unwrap_or_default();
                for (f, o) in fields {
                    if let Some((_, t)) = decl.iter().find(|(x, _)| x == f) {
                        // Lane 892: a value given to a `Cell` field is the cell's inner value.
                        let t = match t {
                            Ty::Cell(x) => (**x).clone(),
                            other => other.clone(),
                        };
                        self.unify_op(o, &t);
                    }
                }
            }
            // Lane 892: `arena` is an `Int` handle (the place of `rt_arena_new`); a charge gives back the record it charges.
            m::Rvalue::NewArena { budget } => {
                self.un(dt, &int);
                if let Some(b) = budget {
                    self.unify_op(b, &int);
                }
            }
            m::Rvalue::ArenaCharge { value, .. } => {
                if let Some(t) = self.ot(value) {
                    self.un(dt, &t);
                }
            }
            m::Rvalue::CellGet(o) => {
                if let Some(t) = self.ot(o) {
                    if let Ty::Cell(x) = self.cg.shallow(&t) {
                        self.un(dt, &x);
                    }
                }
            }
            m::Rvalue::Variant { ty, name, args } => {
                if matches!(ty.as_str(), "OnceAcquire" | "PoolAcquire" | "SfOutcome") && !self.cg.types.contains_key(ty) {
                    let targs: Vec<Ty> = if ty == "SfOutcome" {
                        vec![self.cg.fresh(), self.cg.fresh()]
                    } else {
                        vec![self.cg.fresh()]
                    };
                    let sty = Ty::Syncx(ty.clone(), targs.clone());
                    self.un(dt, &sty);
                    let vars = syncx_enum_variants_c(ty, &targs);
                    if let Some((_, ptys)) = vars.iter().find(|(vn, _)| vn == name) {
                        for (a, p) in args.iter().zip(ptys.iter()) {
                            self.unify_op(a, p);
                        }
                    }
                } else {
                    self.un(dt, &Ty::Named(ty.clone()));
                    let ptys = self.cg.types.get(ty).and_then(|i| i.variants.iter().find(|(n, _)| n == name)).map(|(_, p)| p.clone()).unwrap_or_default();
                    for (a, p) in args.iter().zip(ptys.iter()) {
                        self.unify_op(a, p);
                    }
                }
            }
            m::Rvalue::Payload { of, idx } => {
                // A destructure's take of a record field (B-1699, DECISIONS 117.497 D1): the field's declared type.
                if let Ty::Named(n) = self.cg.shallow(&self.vt[*of].clone()) {
                    if let Some(ft) = self.cg.types.get(&n).filter(|i| !i.is_enum).and_then(|i| i.fields.get(*idx)).map(|(_, t)| t.clone()) {
                        self.un(dt, &ft);
                        return;
                    }
                }
                if let Some(v) = self.known[b].get(of).cloned() {
                    let st = self.cg.shallow(&self.vt[*of].clone());
                    let pt = match (&st, v.as_str()) {
                        (Ty::Res(_, x), "Ok") => Some((**x).clone()),
                        (Ty::Res(e, _), "Err") => Some((**e).clone()),
                        (Ty::Opt(x), "Some") => Some((**x).clone()),
                        (Ty::Named(n), _) => self.cg.types.get(n).and_then(|i| i.variants.iter().find(|(x, _)| *x == v)).and_then(|(_, p)| p.get(*idx)).cloned(),
                        (Ty::Syncx(n, args), _) => syncx_enum_variants_c(n, args)
                            .into_iter()
                            .find(|(x, _)| *x == v)
                            .and_then(|(_, p)| p.get(*idx).cloned()),
                        _ => None,
                    };
                    if let Some(pt) = pt {
                        self.un(dt, &pt);
                    }
                }
            }
            m::Rvalue::Builtin { name, args, .. } => match (name.as_str(), args.as_slice()) {
                ("channel", _) => {
                    let e = self.cg.fresh();
                    self.un(dt, &Ty::Chan(Box::new(e)));
                }
                ("Ok", [a]) => {
                    let e = self.cg.fresh();
                    let (x, lit) = self.lit_ty(a);
                    self.un(dt, &Ty::Res(Box::new(e), Box::new(x.clone())));
                    self.lit_default(&x, lit);
                }
                ("Err", [a]) => {
                    let (e, lit) = self.lit_ty(a);
                    let x = self.cg.fresh();
                    self.un(dt, &Ty::Res(Box::new(e.clone()), Box::new(x)));
                    self.lit_default(&e, lit);
                }
                ("Some", [a]) => {
                    let (x, lit) = self.lit_ty(a);
                    self.un(dt, &Ty::Opt(Box::new(x.clone())));
                    self.lit_default(&x, lit);
                }
                ("None", []) => {
                    let x = self.cg.fresh();
                    self.un(dt, &Ty::Opt(Box::new(x)));
                }
                ("print" | "eprint" | "log", _) => self.un(dt, &Ty::Unit),
                ("raw_line", [b]) => {
                    self.unify_op(b, &Ty::Bytes);
                    self.un(dt, &Ty::Unit);
                }
                ("arg", [a]) => {
                    self.unify_op(a, &int);
                    self.un(dt, &Ty::Str);
                }
                ("exit", [a]) => {
                    self.unify_op(a, &int);
                }
                ("now" | "wall_clock_ms" | "monotonic_ms" | "_par_threads", []) => {
                    self.un(dt, &int);
                }
                ("int_str", [a]) => {
                    self.unify_op(a, &int);
                    self.un(dt, &Ty::Str);
                }
                ("parse_int", [a]) => {
                    self.unify_op(a, &Ty::Str);
                    self.un(dt, &Ty::Res(Box::new(Ty::Named("ConvertError".to_string())), Box::new(int.clone())));
                }
                ("parse_float", [a]) => {
                    self.unify_op(a, &Ty::Str);
                    self.un(dt, &Ty::Res(Box::new(Ty::Named("ConvertError".to_string())), Box::new(Ty::Float)));
                }
                ("float", [a]) => {
                    self.unify_op(a, &int);
                    self.un(dt, &Ty::Float);
                }
                ("to_int", [a]) => {
                    self.unify_op(a, &Ty::Float);
                    self.un(dt, &int);
                }
                ("floor" | "ceil" | "round" | "sqrt" | "abs", [a]) => {
                    self.unify_op(a, &Ty::Float);
                    self.un(dt, &Ty::Float);
                }
                ("float_bits", [a]) => {
                    self.unify_op(a, &Ty::Float);
                    self.un(dt, &int);
                }
                ("float_from_bits", [a]) => {
                    self.unify_op(a, &int);
                    self.un(dt, &Ty::Float);
                }
                ("str_from_bytes", [b]) => {
                    self.unify_op(b, &Ty::Bytes);
                    self.un(dt, &Ty::Res(Box::new(Ty::Named("IoError".to_string())), Box::new(Ty::Str)));
                }
                ("bytes_parse_float", [b, off, n]) => {
                    self.unify_op(b, &Ty::Bytes);
                    self.unify_op(off, &int);
                    self.unify_op(n, &int);
                    self.un(dt, &Ty::Opt(Box::new(Ty::Float)));
                }
                ("vec_new", []) => {
                    let elem = self.cg.fresh();
                    self.un(dt, &Ty::Vec(Box::new(elem)));
                }
                ("__arvec_new_in", [a]) => {
                    self.unify_op(a, &int);
                    let elem = self.cg.fresh();
                    self.un(dt, &Ty::Vec(Box::new(elem)));
                }
                ("__arvec_charge", [a, n]) => {
                    self.unify_op(a, &int);
                    self.unify_op(n, &int);
                    self.un(dt, &Ty::Unit);
                }
                ("__arvec_fill_in", [a, n, x]) => {
                    self.unify_op(a, &int);
                    self.unify_op(n, &int);
                    let elem = self.cg.fresh();
                    self.unify_op(x, &elem);
                    self.un(dt, &Ty::Vec(Box::new(elem)));
                }
                ("vec_fill", [n, x]) => {
                    self.unify_op(n, &int);
                    let (elem, lit) = self.lit_ty(x);
                    self.un(dt, &Ty::Vec(Box::new(elem.clone())));
                    self.lit_default(&elem, lit);
                }
                ("vec_len", [v]) => {
                    let elem = self.cg.fresh();
                    self.unify_op(v, &Ty::Vec(Box::new(elem)));
                    self.un(dt, &int);
                }
                ("vec_lit", elems) => {
                    let elem = self.cg.fresh();
                    self.un(dt, &Ty::Vec(Box::new(elem.clone())));
                    for a in elems {
                        let (et, lit) = self.lit_ty(a);
                        self.un(&elem, &et);
                        self.lit_default(&et, lit);
                    }
                }
                ("vec_index", [b, i, _]) => {
                    self.unify_op(b, &Ty::Vec(Box::new(dt.clone())));
                    self.unify_op(i, &int);
                }
                ("widen", _) => self.un(dt, &Ty::Int(IntTy::Int)),
                ("cancel", [h]) => {
                    let e = self.cg.fresh();
                    self.unify_op(h, &Ty::Handle(Box::new(e)));
                    self.un(dt, &Ty::Unit);
                }
                ("try_recv", [c]) => {
                    let e = self.cg.fresh();
                    self.unify_op(c, &Ty::Chan(Box::new(e.clone())));
                    self.un(dt, &Ty::Opt(Box::new(e)));
                }
                ("len", [s]) => {
                    self.un(dt, &int);
                    self.unify_op(s, &Ty::Str);
                }
                ("slice", [b, off, n]) => {
                    let bt = self.ot(b).map(|t| self.cg.shallow(&t));
                    let dts = self.cg.shallow(dt);
                    if matches!(bt, Some(Ty::Vec(_))) || matches!(dts, Ty::Vec(_)) {
                        self.unify_op(b, dt);
                    } else if matches!(bt, Some(Ty::Bytes)) || matches!(dts, Ty::Bytes) || self.defaulting {
                        self.un(dt, &Ty::Bytes);
                        self.unify_op(b, &Ty::Bytes);
                    }
                    self.unify_op(off, &int);
                    self.unify_op(n, &int);
                }
                ("own", [a]) => match self.ot(a) {
                    Some(t) => self.un(dt, &t),
                    None => {
                        if self.defaulting && matches!(self.cg.shallow(dt), Ty::Var(_)) {
                            self.un(dt, &int);
                        }
                    }
                },
                ("raw_input", [a]) => {
                    self.un(dt, &Ty::Str);
                    self.unify_op(a, &Ty::Str);
                }
                ("net_deadline", [ms]) => {
                    self.unify_op(ms, &int);
                    self.un(dt, &Ty::Unit);
                }
                ("path_from_bytes", [b]) => {
                    self.unify_op(b, &Ty::Bytes);
                    self.un(dt, &Ty::Res(Box::new(Ty::Named("ConvertError".to_string())), Box::new(Ty::Str)));
                }
                (n, _) => {
                    if let Some(idx) = n.strip_prefix("__select_poll_").and_then(|s| s.parse::<usize>().ok()) {
                        self.un(dt, &int);
                        if let Some(spec) = self.mf.selects.get(idx) {
                            for arm in spec.arms.clone() {
                                match arm.kind {
                                    m::MirSelectArmKind::Recv { chan, .. } => {
                                        let elem = arm.bind.map_or_else(|| self.cg.fresh(), |l| self.vt[l].clone());
                                        self.unify_op(&chan, &Ty::Chan(Box::new(elem)));
                                    }
                                    m::MirSelectArmKind::Send { chan, val } => {
                                        let (vt, lit) = self.lit_ty(&val);
                                        self.unify_op(&chan, &Ty::Chan(Box::new(vt.clone())));
                                        self.lit_default(&vt, lit);
                                    }
                                    m::MirSelectArmKind::CtxDone { ctx } => {
                                        if self.cg.types.contains_key("Context") {
                                            self.unify_op(&ctx, &Ty::Named("Context".to_string()));
                                        }
                                    }
                                    m::MirSelectArmKind::After { ms } => self.unify_op(&ms, &int),
                                    m::MirSelectArmKind::Default => {}
                                }
                            }
                        }
                    } else if let Some(rest) = n.strip_prefix("__select_take_") {
                        if let Some((si_s, ai_s)) = rest.split_once('_') {
                            if let (Ok(si), Ok(ai)) = (si_s.parse::<usize>(), ai_s.parse::<usize>()) {
                                if let Some(arm) = self.mf.selects.get(si).and_then(|sp| sp.arms.get(ai)).cloned() {
                                    match arm.kind {
                                        m::MirSelectArmKind::Recv { chan, .. } => {
                                            self.unify_op(&chan, &Ty::Chan(Box::new(dt.clone())));
                                        }
                                        m::MirSelectArmKind::CtxDone { .. } => {
                                            if self.cg.types.contains_key("CtxErr") {
                                                self.un(dt, &Ty::Named("CtxErr".to_string()));
                                            } else {
                                                self.un(dt, &Ty::Unit);
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                    } else if n.starts_with("__rt_ctx_") || n.starts_with("__rt_drain_") || n.starts_with("__syncx_") {
                        self.constrain_syncx_ctx(dt, n, args);
                    } else if let Some((ps, ret)) = bytes_sig(n) {
                        self.un(dt, &ret);
                        for (a, p) in args.iter().zip(ps.iter()) {
                            self.unify_op(a, p);
                        }
                    } else if let Some((ps, ok, _)) = host_sig(n) {
                        self.un(dt, &Ty::Res(Box::new(Ty::Named("IoError".to_string())), Box::new(ok.unwrap_or(Ty::Unit))));
                        for (a, p) in args.iter().zip(ps.iter()) {
                            self.unify_op(a, p);
                        }
                    }
                }
            },
            m::Rvalue::TakeVar(l) => {
                let lt = self.vt[*l].clone();
                self.un(dt, &lt);
            }
            m::Rvalue::Close(o) => {
                if let Some(t) = self.ot(o) {
                    if let Some(rn) = self.cg.resource_of(&t) {
                        if let Ok(et) = self.cg.res_close_err_ty(&rn, 0) {
                            self.un(dt, &Ty::Res(Box::new(et), Box::new(Ty::Unit)));
                        }
                    }
                }
            }
            m::Rvalue::WithClose { local, .. } => {
                let lt = self.vt[*local].clone();
                if let Some(rn) = self.cg.resource_of(&lt) {
                    if let Ok(et) = self.cg.res_close_err_ty(&rn, 0) {
                        self.un(dt, &Ty::Res(Box::new(et), Box::new(Ty::Unit)));
                    }
                }
            }
            m::Rvalue::Decode { target, arg, .. } => {
                self.unify_op(arg, &Ty::Str);
                if let Ok(tt) = self.cg.conv_ty(&crate::parser::Type { name: target.clone(), args: Vec::new(), source: None, region: None }, 0) {
                    self.un(dt, &Ty::Res(Box::new(Ty::Named("DecodeError".to_string())), Box::new(tt)));
                }
            }
            m::Rvalue::Static(name) => {
                if let Some((_, ty, _)) = self.cg.statics.iter().find(|(n, _, _)| n == name) {
                    let ty = ty.clone();
                    self.un(dt, &ty);
                }
            }
            m::Rvalue::Spawn { name, args } => {
                if let Some(&ci) = self.cg.fn_idx.get(name.as_str()) {
                    let (cr, ps) = (self.cg.fns[ci].ret.clone(), self.cg.fns[ci].params.clone());
                    self.un(dt, &Ty::Handle(Box::new(cr)));
                    for (a, p) in args.iter().zip(ps.iter()) {
                        self.unify_op(a, p);
                    }
                }
            }
            _ => {}
        }
    }

    fn constrain_syncx_ctx(&mut self, dt: &Ty, name: &str, args: &[m::Operand]) {
        let int = Ty::Int(IntTy::Int);
        let syncx_res = |cg: &Cg<'_>, ok: Ty| {
            let err = if cg.types.contains_key("SyncxErr") {
                Ty::Named("SyncxErr".to_string())
            } else {
                Ty::Unit
            };
            Ty::Res(Box::new(err), Box::new(ok))
        };
        let expect_named = |this: &mut Self, o: &m::Operand, n: &str, arity: usize| -> Vec<Ty> {
            let a = (0..arity).map(|_| this.cg.fresh()).collect::<Vec<_>>();
            let want = if arity == 0 { Ty::Named(n.to_string()) } else { Ty::Syncx(n.to_string(), a.clone()) };
            this.unify_op(o, &want);
            a
        };
        match (name, args) {
            ("__rt_ctx_clock_ns" | "__rt_ctx_cur_rf_num" | "__rt_drain_state" | "__rt_drain_sig"
            | "__rt_drain_dl_ns" | "__rt_drain_accept_tok" | "__rt_drain_inflight_tok", []) => self.un(dt, &int),
            ("__rt_ctx_was_canceled", []) => self.un(dt, &Ty::Bool),
            ("__rt_drain_wait_chan", []) => self.un(dt, &Ty::Chan(Box::new(int))),
            ("__rt_ctx_cancel_new" | "__rt_drain_install", [a]) => {
                self.unify_op(a, &int);
                self.un(dt, &int);
            }
            ("__rt_ctx_cancel_is_fired", [a]) => {
                self.unify_op(a, &int);
                self.un(dt, &Ty::Bool);
            }
            ("__rt_ctx_cancel_fire" | "__rt_drain_trigger", [a]) => {
                self.unify_op(a, &int);
                self.un(dt, &Ty::Unit);
            }
            ("__rt_ctx_scope_enter", [a, b]) => {
                self.unify_op(a, &int);
                self.unify_op(b, &int);
                self.un(dt, &int);
            }
            ("__rt_ctx_scope_exit" | "__rt_drain_sim_schedule", [a, b]) => {
                self.unify_op(a, &int);
                self.unify_op(b, &int);
                self.un(dt, &Ty::Unit);
            }
            ("__rt_ctx_siphash", [a, b, c, d]) => {
                for o in [a, b, c, d] {
                    self.unify_op(o, &int);
                }
                self.un(dt, &int);
            }
            ("__syncx_vault_new", [v]) => {
                let (vt, lit) = self.lit_ty(v);
                self.un(dt, &Ty::Syncx("Mutex".to_string(), vec![vt.clone()]));
                self.lit_default(&vt, lit);
            }
            ("__syncx_vault_take", [m]) => {
                let a = expect_named(self, m, "Mutex", 1);
                self.un(dt, &Ty::Opt(Box::new(a[0].clone())));
            }
            ("__syncx_vault_put", [m, v]) => {
                let a = expect_named(self, m, "Mutex", 1);
                self.unify_op(v, &a[0]);
                self.un(dt, &Ty::Unit);
            }
            ("__syncx_vault_wait_chan", [m]) => {
                let _ = expect_named(self, m, "Mutex", 1);
                self.un(dt, &Ty::Chan(Box::new(int)));
            }
            ("__syncx_guard_make", [m, v]) => {
                let a = expect_named(self, m, "Mutex", 1);
                self.unify_op(v, &a[0]);
                self.un(dt, &Ty::Syncx("MutexGuard".to_string(), a));
            }
            ("__syncx_guard_get", [g]) => {
                let a = expect_named(self, g, "MutexGuard", 1);
                self.un(dt, &a[0]);
            }
            ("__syncx_guard_set", [g, v]) => {
                let a = expect_named(self, g, "MutexGuard", 1);
                self.unify_op(v, &a[0]);
                self.un(dt, &Ty::Unit);
            }
            ("__syncx_guard_release", [g]) => {
                let _ = expect_named(self, g, "MutexGuard", 1);
                self.un(dt, &syncx_res(self.cg, Ty::Unit));
            }
            ("__syncx_rcu_new", [v]) => {
                let (vt, lit) = self.lit_ty(v);
                self.un(dt, &Ty::Syncx("WatchPair".to_string(), vec![vt.clone()]));
                self.lit_default(&vt, lit);
            }
            ("__syncx_rcu_load", [rx]) => {
                let op_ty = match rx {
                    m::Operand::Copy(l) | m::Operand::Move(l) => Some(self.cg.shallow(&self.vt[*l])),
                    _ => None,
                };
                match op_ty {
                    Some(Ty::Syncx(n, a)) if (n == "RwSnapshot" || n == "WatchRx") && !a.is_empty() => {
                        self.un(dt, &a[0]);
                    }
                    Some(Ty::Var(_)) => {}
                    _ => {
                        let a = expect_named(self, rx, "WatchRx", 1);
                        self.un(dt, &a[0]);
                    }
                }
            }
            ("__syncx_rcu_snap", [w]) => {
                let op_ty = match w {
                    m::Operand::Copy(l) | m::Operand::Move(l) => Some(self.cg.shallow(&self.vt[*l])),
                    _ => None,
                };
                match op_ty {
                    Some(Ty::Syncx(n, a)) if (n == "WatchRx" || n == "Watch") && !a.is_empty() => {
                        self.un(dt, &Ty::Syncx("RwSnapshot".to_string(), a));
                    }
                    Some(Ty::Var(_)) => {}
                    _ => {
                        let a = expect_named(self, w, "Watch", 1);
                        self.un(dt, &Ty::Syncx("RwSnapshot".to_string(), a));
                    }
                }
            }
            ("__syncx_rcu_sub", [tx]) => {
                let a = expect_named(self, tx, "WatchTx", 1);
                self.un(dt, &Ty::Syncx("WatchRx".to_string(), a));
            }
            ("__syncx_rcu_publish", [tx, v]) => {
                let a = expect_named(self, tx, "WatchTx", 1);
                self.unify_op(v, &a[0]);
                self.un(dt, &int);
            }
            ("__syncx_rcu_seq" | "__syncx_rcu_seen_seq", [rx]) => {
                let _ = expect_named(self, rx, "WatchRx", 1);
                self.un(dt, &int);
            }
            ("__syncx_rcu_mark_seen", [rx, s]) => {
                let _ = expect_named(self, rx, "WatchRx", 1);
                self.unify_op(s, &int);
                self.un(dt, &Ty::Unit);
            }
            ("__syncx_rcu_wait_chan", [rx]) => {
                let _ = expect_named(self, rx, "WatchRx", 1);
                self.un(dt, &Ty::Chan(Box::new(int)));
            }
            ("__syncx_oneshot_new", []) => {
                let t = self.cg.fresh();
                self.un(dt, &Ty::Syncx("OneshotPair".to_string(), vec![t]));
            }
            ("__syncx_oneshot_tx", [p]) => {
                let a = expect_named(self, p, "OneshotPair", 1);
                self.un(dt, &Ty::Syncx("OneshotTx".to_string(), a));
            }
            ("__syncx_oneshot_rx", [p]) => {
                let a = expect_named(self, p, "OneshotPair", 1);
                self.un(dt, &Ty::Syncx("OneshotRx".to_string(), a));
            }
            ("__syncx_oneshot_send", [tx, v]) => {
                let a = expect_named(self, tx, "OneshotTx", 1);
                self.unify_op(v, &a[0]);
                self.un(dt, &Ty::Bool);
            }
            ("__syncx_oneshot_abort", [tx]) => {
                let _ = expect_named(self, tx, "OneshotTx", 1);
                self.un(dt, &Ty::Bool);
            }
            ("__syncx_oneshot_try_recv", [rx]) => {
                let a = expect_named(self, rx, "OneshotRx", 1);
                self.un(dt, &syncx_res(self.cg, a[0].clone()));
            }
            ("__syncx_oneshot_wait_chan", [rx]) => {
                let _ = expect_named(self, rx, "OneshotRx", 1);
                self.un(dt, &Ty::Chan(Box::new(int)));
            }
            ("__syncx_oneshot_close_rx", [rx]) => {
                let _ = expect_named(self, rx, "OneshotRx", 1);
                self.un(dt, &Ty::Unit);
            }
            ("__syncx_once_new", []) => {
                let t = self.cg.fresh();
                self.un(dt, &Ty::Syncx("OnceCell".to_string(), vec![t]));
            }
            ("__syncx_once_get", [c]) => {
                let a = expect_named(self, c, "OnceCell", 1);
                self.un(dt, &Ty::Opt(Box::new(a[0].clone())));
            }
            ("__syncx_once_start", [c]) => {
                let a = expect_named(self, c, "OnceCell", 1);
                self.un(dt, &Ty::Opt(Box::new(Ty::Syncx("OnceAcquire".to_string(), a))));
            }
            ("__syncx_once_wait_chan", [c]) => {
                let _ = expect_named(self, c, "OnceCell", 1);
                self.un(dt, &Ty::Chan(Box::new(int)));
            }
            ("__syncx_once_commit", [tk, v]) => {
                let a = expect_named(self, tk, "OnceTicket", 1);
                self.unify_op(v, &a[0]);
                self.un(dt, &syncx_res(self.cg, Ty::Unit));
            }
            ("__syncx_once_abort", [tk]) => {
                let _ = expect_named(self, tk, "OnceTicket", 1);
                self.un(dt, &syncx_res(self.cg, Ty::Unit));
            }
            ("__syncx_bcast_new", [cap]) => {
                self.unify_op(cap, &int);
                let t = self.cg.fresh();
                self.un(dt, &Ty::Syncx("BroadcastPair".to_string(), vec![t]));
            }
            ("__syncx_bcast_sub", [tx]) => {
                let a = expect_named(self, tx, "BroadcastTx", 1);
                self.un(dt, &Ty::Syncx("BroadcastRx".to_string(), a));
            }
            ("__syncx_bcast_send", [tx, v]) => {
                let a = expect_named(self, tx, "BroadcastTx", 1);
                self.unify_op(v, &a[0]);
                self.un(dt, &int);
            }
            ("__syncx_bcast_close", [tx]) => {
                let _ = expect_named(self, tx, "BroadcastTx", 1);
                self.un(dt, &Ty::Unit);
            }
            ("__syncx_bcast_try_recv", [rx]) => {
                let a = expect_named(self, rx, "BroadcastRx", 1);
                self.un(dt, &syncx_res(self.cg, a[0].clone()));
            }
            ("__syncx_bcast_wait_chan", [rx]) => {
                let _ = expect_named(self, rx, "BroadcastRx", 1);
                self.un(dt, &Ty::Chan(Box::new(int)));
            }
            ("__syncx_pool_new", [cap, ttl, clean]) => {
                self.unify_op(cap, &int);
                self.unify_op(ttl, &int);
                self.unify_op(clean, &Ty::Bool);
                let t = self.cg.fresh();
                self.un(dt, &Ty::Syncx("Pool".to_string(), vec![t]));
            }
            ("__syncx_pool_acquire", [p]) => {
                let a = expect_named(self, p, "Pool", 1);
                self.un(dt, &syncx_res(self.cg, Ty::Syncx("PoolAcquire".to_string(), a)));
            }
            ("__syncx_pool_wait_chan", [p]) => {
                let _ = expect_named(self, p, "Pool", 1);
                self.un(dt, &Ty::Chan(Box::new(int)));
            }
            ("__syncx_pool_commit", [tk, v]) => {
                let a = expect_named(self, tk, "PoolInitTicket", 1);
                self.unify_op(v, &a[0]);
                self.un(dt, &syncx_res(self.cg, Ty::Syncx("Lease".to_string(), a)));
            }
            ("__syncx_pool_abort", [tk]) => {
                let _ = expect_named(self, tk, "PoolInitTicket", 1);
                self.un(dt, &Ty::Unit);
            }
            ("__syncx_lease_get", [l]) => {
                let a = expect_named(self, l, "Lease", 1);
                self.un(dt, &a[0]);
            }
            ("__syncx_lease_return" | "__syncx_lease_evict", [l]) => {
                let _ = expect_named(self, l, "Lease", 1);
                self.un(dt, &syncx_res(self.cg, Ty::Unit));
            }
            ("__syncx_sf_new", args) if args.len() <= 1 => {
                if let [mf] = args {
                    self.unify_op(mf, &int);
                }
                let (v, e) = (self.cg.fresh(), self.cg.fresh());
                self.un(dt, &Ty::Syncx("Singleflight".to_string(), vec![v, e]));
            }
            ("__syncx_sf_enter_int" | "__syncx_sf_enter_bytes", [sf, k, wtx]) => {
                let a = expect_named(self, sf, "Singleflight", 2);
                if name == "__syncx_sf_enter_int" {
                    self.unify_op(k, &int);
                } else {
                    self.unify_op(k, &Ty::Bytes);
                }
                let out = Ty::Syncx("SfOutcome".to_string(), a.clone());
                self.unify_op(wtx, &Ty::Syncx("OneshotTx".to_string(), vec![out]));
                self.un(dt, &syncx_res(self.cg, Ty::Syncx("SfLeader".to_string(), a)));
            }
            ("__syncx_sf_finish", [l, res]) => {
                let a = expect_named(self, l, "SfLeader", 2);
                self.unify_op(res, &Ty::Res(Box::new(a[1].clone()), Box::new(a[0].clone())));
                self.un(dt, &syncx_res(self.cg, int));
            }
            ("__syncx_sf_forget_int" | "__syncx_sf_forget_bytes", [sf, k]) => {
                let _ = expect_named(self, sf, "Singleflight", 2);
                if name == "__syncx_sf_forget_int" {
                    self.unify_op(k, &int);
                } else {
                    self.unify_op(k, &Ty::Bytes);
                }
                self.un(dt, &Ty::Bool);
            }
            ("__syncx_eg_new", [c, lim]) => {
                if self.cg.types.contains_key("Context") {
                    self.unify_op(c, &Ty::Named("Context".to_string()));
                }
                self.unify_op(lim, &int);
                let e = self.cg.fresh();
                self.un(dt, &Ty::Syncx("ErrGroup".to_string(), vec![e]));
            }
            ("__syncx_eg_ctx", [eg]) => {
                let _ = expect_named(self, eg, "ErrGroup", 1);
                if self.cg.types.contains_key("Context") {
                    self.un(dt, &Ty::Named("Context".to_string()));
                }
            }
            ("__syncx_eg_checkout", [eg]) => {
                let a = expect_named(self, eg, "ErrGroup", 1);
                self.un(dt, &syncx_res(self.cg, Ty::Syncx("EgWorker".to_string(), a)));
            }
            ("__syncx_eg_sem_chan" | "__syncx_eg_wait_chan", [eg]) => {
                let _ = expect_named(self, eg, "ErrGroup", 1);
                self.un(dt, &Ty::Chan(Box::new(int)));
            }
            ("__syncx_eg_ok", [w]) => {
                let _ = expect_named(self, w, "EgWorker", 1);
                self.un(dt, &Ty::Unit);
            }
            ("__syncx_eg_fail", [w, err]) => {
                let a = expect_named(self, w, "EgWorker", 1);
                self.unify_op(err, &a[0]);
                self.un(dt, &Ty::Unit);
            }
            ("__syncx_eg_wait", [eg]) => {
                let a = expect_named(self, eg, "ErrGroup", 1);
                self.un(dt, &Ty::Res(Box::new(a[0].clone()), Box::new(Ty::Unit)));
            }
            _ => {}
        }
    }

    // ----- operands -----

    fn operand(&mut self, o: &m::Operand, want: Option<&Ty>, line: u32) -> Option<String> {
        match o {
            m::Operand::Copy(l) | m::Operand::Move(l) => {
                if self.addr[*l].is_some() {
                    self.refuse("rvalue:TakeVar", line);
                    return None;
                }
                let t = self.lty(*l, line)?;
                // A handle moved out of its binding leaves 0 behind (lane 134): the old place's scope-end detach then does nothing. A `join`
                // reads its handle (the binding detaches at its own scope end, as in the AST emitter).
                if matches!(o, m::Operand::Move(_)) && matches!(t, Ty::Handle(_)) && self.mf.locals[*l].class.owned() && !self.var_param[*l] && !self.in_join {
                    self.moved.push(*l);
                }
                if matches!(o, m::Operand::Move(_)) && !self.var_param[*l] && !self.in_join {
                    if self.owns_outside(&t) {
                        match self.prov[*l] {
                            Prov::Owned | Prov::Mixed => self.moved.push(*l),
                            Prov::Borrowed | Prov::None => {}
                        }
                    } else if self.rc_own[*l] && self.is_rc(&t) {
                        if !self.is_read_after(self.cur_pos.0, self.cur_pos.1, *l) && !self.op_repeated_in_instr(self.cur_pos.0, self.cur_pos.1, *l) {
                            self.moved.push(*l);
                        }
                    } else if self.holds_res(&t) {
                        match self.prov[*l] {
                            Prov::Owned | Prov::Mixed => self.moved.push(*l),
                            Prov::Borrowed | Prov::None => {}
                        }
                    }
                }
                Some(self.local(*l, false))
            }
            m::Operand::Const(c) => match c {
                m::Const::Int(n) => Some(if matches!(want, Some(Ty::Float)) { format!("(double){}", int_lit(*n)) } else { int_lit(*n) }),
                m::Const::Float(x) if x.is_finite() => Some(format!("{:?}", x)),
                m::Const::Float(x) if x.is_nan() => Some("__builtin_nan(\"\")".to_string()),
                m::Const::Float(x) if x.is_sign_negative() => Some("(-__builtin_inf())".to_string()),
                m::Const::Float(_) => Some("__builtin_inf()".to_string()),
                m::Const::Bool(b) => Some(if *b { "1" } else { "0" }.to_string()),
                m::Const::Unit => Some("0".to_string()),
                m::Const::Str(s) => Some(if self.cg.lib_mode {
                    format!("((rt_str){{ (const char*)\"{}\", {}, NULL }})", c_escape(s), s.len())
                } else {
                    format!("((rt_str){{ (const char*)\"{}\", {} }})", c_escape(s), s.len())
                }),
            },
        }
    }

    /// Ensures `o` produces an owned value for an owning sink (a record/variant/Result/Option constructor, a `SetPath`, a non-borrow
    /// call parameter, a non-borrow return, or an `owned()` local copy).
    /// - A `Move` of an `Owned` local transfers ownership directly (`self.moved` empties the source).
    /// - A `Copy` of an `Owned` local (excluding `Counted`) transfers ownership directly when the source is never read again before
    ///   redefinition/drop (`mp125_3`), and clones when the source is still read later.
    /// - A `Borrowed` value (or a `Mixed` value whose runtime ownership flag is 0) is cloned into a fresh buffer so the lender keeps its own.
    /// - An `is_rc` value is moved (if `Move` of an owned count) or retained (`rt_retain` / `rcr`).
    fn ensure_owned_operand(&mut self, b: usize, stmt_idx: Option<usize>, o: &m::Operand, want: Option<&Ty>, line: u32) -> Option<String> {
        let v = self.operand(o, want, line)?;
        let (m::Operand::Copy(l) | m::Operand::Move(l)) = o else {
            return Some(v);
        };
        let l = *l;
        let t = self.lty(l, line)?;
        let owns_buf = self.owns_outside(&t);
        let rc = self.is_rc(&t);
        if !owns_buf && !rc {
            return Some(v);
        }
        let is_copy = matches!(o, m::Operand::Copy(_));
        if !owns_buf {
            // Purely `is_rc` (nodes, niches, records/enums/Results/Options of nodes with no external Bytes/Vec).
            if !is_copy && self.rc_own[l] && self.moved.contains(&l) {
                return Some(v);
            }
            let tmp = self.scratch(t.clone());
            self.push(&format!("{tmp} = {v};"));
            let r = self.retain_code(&t, &tmp);
            if !r.is_empty() {
                self.push(&r);
            }
            return Some(tmp);
        }
        if matches!(self.mf.locals[l].class, m::Class::Plain) {
            return Some(v);
        }
        match self.prov[l] {
            Prov::Owned => {
                if !is_copy && (!rc || (self.rc_own[l] && self.moved.contains(&l))) {
                    return Some(v);
                }
                if is_copy && !self.is_read_after(b, stmt_idx, l) && !self.op_repeated_in_instr(b, stmt_idx, l) && (!rc || self.rc_own[l]) {
                    self.moved.push(l);
                    return Some(v);
                }
                let tmp = self.scratch(t.clone());
                self.clone_into(&t, &v, &tmp);
                Some(tmp)
            }
            Prov::Borrowed | Prov::None => {
                let tmp = self.scratch(t.clone());
                self.clone_into(&t, &v, &tmp);
                Some(tmp)
            }
            Prov::Mixed => {
                let fo = self.own_flags[l].clone().expect("mixed flag");
                let tmp = self.scratch(t.clone());
                let mut clone_s = String::new();
                self.clone_code(&t, &v, &tmp, &mut clone_s);
                if (!is_copy || (!self.is_read_after(b, stmt_idx, l) && !self.op_repeated_in_instr(b, stmt_idx, l))) && (!rc || self.rc_own[l]) {
                    if is_copy {
                        self.moved.push(l);
                    }
                    self.push(&format!("if ({fo}) {{ {tmp} = {v}; }} else {{ {clone_s} }}"));
                } else {
                    self.push(&clone_s);
                }
                Some(tmp)
            }
        }
    }

    fn clone_into(&mut self, t: &Ty, src: &str, dst: &str) {
        let mut out = String::new();
        self.clone_code(t, src, dst, &mut out);
        self.push(&out);
    }

    /// Appends C statements that deep-clone owning value `src` of type `t` into `dst` (cloning `Bytes`/`Vec` outside nodes and retaining `is_rc` nodes).
    fn clone_code(&mut self, t: &Ty, src: &str, dst: &str, out: &mut String) {
        if !self.manages(t) {
            out.push_str(&format!("{dst} = {src}; "));
            return;
        }
        if self.is_ptr(t) {
            out.push_str(&format!("{dst} = {src}; "));
            let r = self.retain_code(t, dst);
            if !r.is_empty() {
                out.push_str(&r);
                out.push(' ');
            }
            return;
        }
        match t {
            Ty::Str => {
                out.push_str(&format!("{dst} = {src}; "));
                let r = self.retain_code(t, dst);
                if !r.is_empty() {
                    out.push_str(&r);
                    out.push(' ');
                }
            }
            Ty::Bytes => {
                out.push_str(&format!(
                    "{{ rt_bytes s_ = {src}; rt_bytes r_ = {{0}}; if (s_.p != NULL) {{ r_ = rt_bytes_new(s_.n); if (s_.n > 0) memcpy(r_.p, s_.p, (size_t)s_.n); }} {dst} = r_; }} "
                ));
            }
            Ty::Vec(elem) => {
                let ct = self.cg.cty(t).unwrap_or_default();
                let retain = self.cg.cs_kind(elem).map(|k| cs_code('r', &k, "r_.data[i_]")).unwrap_or_default();
                if retain.is_empty() {
                    out.push_str(&format!(
                        "{{ {ct} s_ = {src}; {ct} r_ = s_; if (s_.data != NULL) {{ r_.data = rt_alloc((size_t)s_.len * sizeof *r_.data); r_.cap = s_.len; if (s_.len > 0) memcpy(r_.data, s_.data, (size_t)s_.len * sizeof *r_.data); }} {dst} = r_; }} "
                    ));
                } else {
                    out.push_str(&format!(
                        "{{ {ct} s_ = {src}; {ct} r_ = s_; if (s_.data != NULL) {{ r_.data = rt_alloc((size_t)s_.len * sizeof *r_.data); r_.cap = s_.len; if (s_.len > 0) {{ memcpy(r_.data, s_.data, (size_t)s_.len * sizeof *r_.data); for (size_t i_ = 0; i_ < (size_t)s_.len; i_++) {{ {retain} }} }} }} {dst} = r_; }} "
                    ));
                }
            }
            Ty::Opt(x) => {
                out.push_str(&format!("{dst} = {src}; if ({dst}.tag == 1) {{ "));
                self.clone_code(x, &format!("{src}.some"), &format!("{dst}.some"), out);
                out.push_str("} ");
            }
            Ty::Res(e, x) => {
                out.push_str(&format!("{dst} = {src}; if ({dst}.tag == 0) {{ "));
                self.clone_code(x, &format!("{src}.u.ok"), &format!("{dst}.u.ok"), out);
                out.push_str("} else { ");
                self.clone_code(e, &format!("{src}.u.err"), &format!("{dst}.u.err"), out);
                out.push_str("} ");
            }
            Ty::Named(n) => {
                out.push_str(&format!("{dst} = {src}; "));
                if let Some((is_enum, variants, fields)) = self.cg.types.get(n).map(|info| (info.is_enum, info.variants.clone(), info.fields.clone())) {
                    if is_enum {
                        for (vi, (_, ptys)) in variants.iter().enumerate() {
                            let mut inner = String::new();
                            for (j, pt) in ptys.iter().enumerate() {
                                if self.manages(pt) {
                                    self.clone_code(pt, &format!("{src}.u.v{vi}.a{j}"), &format!("{dst}.u.v{vi}.a{j}"), &mut inner);
                                }
                            }
                            if !inner.is_empty() {
                                out.push_str(&format!("if ({dst}.tag == {vi}) {{ {inner}}} "));
                            }
                        }
                    } else {
                        for (f, ft) in &fields {
                            if self.manages(ft) {
                                self.clone_code(ft, &format!("{src}.f_{f}"), &format!("{dst}.f_{f}"), out);
                            }
                        }
                    }
                }
            }
            _ => out.push_str(&format!("{dst} = {src}; ")),
        }
    }

    fn op_repeated_in_instr(&self, b: usize, stmt_idx: Option<usize>, l: usize) -> bool {
        let mut count = 0usize;
        let ops: Vec<&m::Operand> = match stmt_idx {
            Some(i) => match &self.mf.blocks[b].stmts[i].kind {
                m::StmtKind::Assign(_, r) => r.operands(),
                m::StmtKind::SetPath { value, .. } => vec![value],
                m::StmtKind::Mutate { args, .. } => args.iter().collect(),
                m::StmtKind::Check(c) => c.operands(),
                _ => Vec::new(),
            },
            None => self.mf.blocks[b].term.operands(),
        };
        for o in ops {
            if matches!(o, m::Operand::Copy(x) | m::Operand::Move(x) if *x == l) {
                count += 1;
            }
        }
        count > 1
    }

    fn is_read_after(&self, b: usize, stmt_idx: Option<usize>, l: usize) -> bool {
        if self.live_in.is_empty() {
            return true;
        }
        let bl = &self.mf.blocks[b];
        let Some(i) = stmt_idx else {
            return bl.term.successors().iter().any(|&sc| self.live_in.get(sc).is_some_and(|v| v[l]));
        };
        let n = self.mf.locals.len();
        let mut live = live_after_term_of(self.mf, b, &self.live_in, n);
        for st in bl.stmts[i + 1..].iter().rev() {
            if let Some(d) = stmt_def(&st.kind) {
                live[d] = false;
            }
            let mut u = Vec::new();
            stmt_uses(&st.kind, &mut u);
            for x in u {
                live[x] = true;
            }
        }
        live[l]
    }

    fn operand_ty(&mut self, o: &m::Operand, line: u32) -> Option<Ty> {
        match o {
            m::Operand::Copy(l) | m::Operand::Move(l) => self.lty(*l, line),
            m::Operand::Const(c) => Some(match c {
                m::Const::Int(_) => Ty::Int(IntTy::Int),
                m::Const::Float(_) => Ty::Float,
                m::Const::Bool(_) => Ty::Bool,
                m::Const::Unit => Ty::Unit,
                m::Const::Str(_) => Ty::Str,
            }),
        }
    }

    // ----- text -----

    fn push(&mut self, s: &str) {
        self.body.push_str(s);
        self.body.push('\n');
    }

    /// A `#line` directive when the line differs from the last one written (the AST emitter writes one per statement).
    fn dir(&mut self, line: u32) {
        if line != 0 && line != self.last_line {
            let d = line_directive(line as usize);
            if !d.is_empty() {
                self.body.push_str(&d);
                self.body.push('\n');
            }
            self.last_line = line;
        }
    }

    /// The C place of local `l` without marking it read or written.
    fn place_name(&self, l: usize) -> String {
        if self.var_param[l] {
            format!("(*{}v{})", self.pre(), l + 1)
        } else if l < self.mf.nparams {
            format!("{}v{}", self.pre(), l + 1)
        } else {
            format!("{}t{}", self.pre(), l)
        }
    }

    /// After a statement: each owned `Bytes` it moved out of is emptied (`p = NULL`, so a later `Drop` of it frees nothing: the drop flag of
    /// the MIR), or freed when `consume` says the statement was a builtin that reads the buffer and keeps nothing (a buffer made by a call,
    /// passed to `bytes_len`: nobody else owns it, the AST emitter's `free_after`).
    fn flush_moves(&mut self, consume: bool) {
        for l in std::mem::take(&mut self.moved) {
            self.moved_here.push(l);
            let p = self.place_name(l);
            let Some(t) = self.lty(l, 0) else { continue };
            if matches!(t, Ty::Handle(_)) {
                self.push(&format!("{} = 0;", p));
            } else if self.prov[l] == Prov::Mixed && self.owns_outside(&t) {
                let clear = if t == Ty::Bytes {
                    format!("{p}.p = NULL;")
                } else if matches!(t, Ty::Vec(_)) {
                    format!("{p}.data = NULL;")
                } else {
                    format!("memset(&{p}, 0, sizeof {p});")
                };
                let shadow_clear = self.own_shadows[l].as_ref().map(|(_, s)| format!(" memset(&{s}, 0, sizeof {s});")).unwrap_or_default();
                if let Some(fo) = self.own_flags[l].clone() {
                    if consume {
                        let c = self.free_code(&t, &p);
                        self.push(&format!("if ({fo}) {{ {c} {clear}{shadow_clear} {fo} = 0; }}"));
                    } else {
                        self.push(&format!("if ({fo}) {{ {clear}{shadow_clear} {fo} = 0; }}"));
                    }
                    if self.rc_own[l] && self.is_rc(&t) {
                        if consume {
                            let rc = self.release_rc_code(&t, &p);
                            self.push(&format!("if (!({fo})) {{ {rc} }}"));
                        } else {
                            let rc = self.release_rc_code(&t, &p);
                            self.push(&format!("if (!({fo})) {{ {rc} }}"));
                        }
                    }
                }
            } else if consume {
                let c = self.free_code(&t, &p);
                self.push(&c);
                if self.holds_res(&t) && !self.owns(&t, &mut Vec::new()) && !(self.rc_own[l] && self.is_rc(&t)) {
                    let clr = self.clear_res_serial_code(&t, &p);
                    if !clr.is_empty() {
                        self.push(&clr);
                    }
                }
            } else if t == Ty::Bytes {
                self.push(&format!("{}.p = NULL;", p));
            } else if matches!(t, Ty::Vec(_)) {
                self.push(&format!("{}.data = NULL;", p));
            } else if self.is_ptr(&t) {
                self.push(&format!("{p} = NULL;"));
            } else {
                self.push(&format!("memset(&{p}, 0, sizeof {p});"));
            }
            if self.track_res_slots() && !self.cg.fns[self.fi].unwinder && self.holds_res(&t) && !self.var_param[l] && self.mf.locals[l].class != m::Class::Borrow && self.prov[l] != Prov::Borrowed {
                let unreg = self.unreg_res_slots_code(&p);
                self.push(&unreg);
            }
        }
    }

    /// Frees the owners `locals` (moved into a borrowing parameter, or out of a record temporary) once the call that borrowed them is over.
    fn free_moved(&mut self, locals: &[usize]) {
        for &l in locals {
            self.moved_here.push(l);
            let p = self.place_name(l);
            let Some(t) = self.lty(l, 0) else { continue };
            if self.prov[l] == Prov::Mixed && self.owns_outside(&t) {
                if let Some(fo) = self.own_flags[l].clone() {
                    let c = self.free_code(&t, &p);
                    let shadow_clear = self.own_shadows[l].as_ref().map(|(_, s)| format!(" memset(&{s}, 0, sizeof {s});")).unwrap_or_default();
                    self.push(&format!("if ({fo}) {{ {c}{shadow_clear} {fo} = 0; }}"));
                    if self.rc_own[l] && self.is_rc(&t) {
                        let rc = self.release_rc_code(&t, &p);
                        self.push(&format!("if (!({fo})) {{ {rc} }}"));
                    }
                }
            } else {
                let c = self.free_code(&t, &p);
                self.push(&c);
                if self.holds_res(&t) && !self.owns(&t, &mut Vec::new()) && !(self.rc_own[l] && self.is_rc(&t)) {
                    let clr = self.clear_res_serial_code(&t, &p);
                    if !clr.is_empty() {
                        self.push(&clr);
                    }
                }
            }
            if self.track_res_slots() && !self.cg.fns[self.fi].unwinder && self.holds_res(&t) && !self.var_param[l] && self.mf.locals[l].class != m::Class::Borrow && self.prov[l] != Prov::Borrowed {
                let unreg = self.unreg_res_slots_code(&p);
                self.push(&unreg);
            }
        }
    }

    fn holds_res(&self, t: &Ty) -> bool {
        self.cg.resource_of(t).is_some()
            || self.cg.opt_res_of(t).is_some()
            || matches!(self.cg.shallow(t), Ty::Res(e, x) if self.cg.resource_of(&e).is_some() || self.cg.resource_of(&x).is_some())
    }

    fn track_res_slots(&self) -> bool {
        self.sm || self.cg.plain_needs_clean(self.fi)
    }

    fn unreg_res_slots_code(&self, place: &str) -> String {
        format!(
            "{{ rt_task* st_ = rt_tasks[rt_cur]; int wi_ = 0; for (int ri_ = 0; ri_ < st_->nslots; ri_++) {{ char* vp_ = (char*)st_->slots[ri_].val; if (!(vp_ >= (char*)&{p} && vp_ < (char*)(&{p} + 1))) st_->slots[wi_++] = st_->slots[ri_]; }} st_->nslots = wi_; }}",
            p = place
        )
    }

    fn clear_res_serial_code(&self, t: &Ty, place: &str) -> String {
        let mut s = String::new();
        if self.cg.resource_of(t).is_some() {
            if self.is_node(t) {
                s.push_str(&format!("if ({p} != NULL && ({p})->f_rt_serial != 0) ({p})->f_rt_serial = 0; ", p = place));
            } else {
                s.push_str(&format!("if ({p}.f_rt_serial != 0) {p}.f_rt_serial = 0; ", p = place));
            }
        }
        s.push_str(&self.cg.unregister_res(place, t));
        s.trim_end().to_string()
    }

    fn uw_queued_test(&mut self, place: &str, t: &Ty) -> Option<String> {
        let mut parts: Vec<(String, String, String, bool)> = Vec::new();
        if let Some(n) = self.cg.resource_of(t) {
            let nd = self.is_node(&Ty::Named(n.clone()));
            parts.push((n, String::new(), place.to_string(), nd));
        }
        if let Some(n) = self.cg.opt_res_of(t) {
            let nd = self.is_node(&Ty::Named(n.clone()));
            if nd {
                parts.push((n, String::new(), place.to_string(), true));
            } else {
                parts.push((n, format!("{}.tag == 1", place), format!("{}.some", place), false));
            }
        }
        if let Ty::Res(e, x) = self.cg.shallow(t) {
            for (tag, part, field) in [(0, *x, "ok"), (1, *e, "err")] {
                if let Some(n) = self.cg.resource_of(&part) {
                    let nd = self.is_node(&Ty::Named(n.clone()));
                    parts.push((n, format!("{}.tag == {}", place, tag), format!("{}.u.{}", place, field), nd));
                }
            }
        }
        let mut terms = Vec::new();
        for (n, tag, payload, nd) in parts {
            let rt = Ty::Named(n.clone());
            if !self.owns(&rt, &mut Vec::new()) && !self.is_rc(&rt) {
                continue;
            }
            if self.cg.unw.get(&n).copied().is_none_or(|k| k == HOST_UNWIND || k == SYNCX_UNWIND) {
                continue;
            }
            let q = self.cg.helper('U', &rt).ok()?;
            let test = if nd {
                format!("{payload} != NULL && {q}((*({payload})).f_rt_serial)")
            } else {
                format!("{q}({payload}.f_rt_serial)")
            };
            terms.push(if tag.is_empty() {
                test
            } else {
                format!("{} && {}", tag, test)
            });
        }
        match terms.len() {
            0 => None,
            1 => terms.pop(),
            _ => Some(terms.iter().map(|t| format!("({})", t)).collect::<Vec<_>>().join(" || ")),
        }
    }

    fn is_res_binding(&self, l: usize) -> bool {
        l < self.mf.nparams || (self.mf.locals[l].user && self.mf.locals[l].name != "#match")
    }

    fn bind_resource(&mut self, l: usize, place: &str, t: &Ty) {
        if !self.track_res_slots() || self.cg.fns[self.fi].unwinder || !self.is_res_binding(l) {
            return;
        }
        if self.var_param[l] || self.mf.locals[l].class == m::Class::Borrow || self.prov[l] == Prov::Borrowed {
            return;
        }
        if !self.holds_res(t) {
            return;
        }
        let nparts = self.cg.node_res_parts(place, t);
        let regs = if nparts.is_empty() {
            self.cg.resource_regs(place, t)
        } else {
            let mut out = Vec::new();
            for (node_expr, tag_opt, _, k) in nparts {
                let ser = self.scratch(Ty::Int(IntTy::Int));
                let init = match tag_opt {
                    Some(tag) => format!("{ser} = ({place}.tag == {tag} && {node_expr} != NULL) ? (*{node_expr}).f_rt_serial : 0;"),
                    None => format!("{ser} = ({node_expr} != NULL) ? (*{node_expr}).f_rt_serial : 0;"),
                };
                out.push(init);
                out.push(format!("rt_slot_push(&{node_expr}, &{ser}, sizeof({node_expr}), {k});"));
            }
            out
        };
        if regs.is_empty() {
            return;
        }
        if self.prov[l] == Prov::Mixed {
            if let Some(fo) = self.own_flags[l].clone() {
                let body = regs.join(" ");
                self.push(&format!("if ({fo}) {{ {body} }}"));
            }
        } else {
            for stmt in regs {
                self.push(&stmt);
            }
        }
        if let Some(q) = self.uw_queued_test(place, t) {
            self.uw_regs.insert(place.to_string(), q);
            if let Some((_, shadow)) = self.own_shadows[l].clone() {
                if let Some(sq) = self.uw_queued_test(&shadow, t) {
                    self.uw_regs.insert(shadow, sq);
                }
            }
        }
        if let Some(n) = self.cg.opt_res_of(t) {
            let rt = Ty::Named(n.clone());
            if (self.owns(&rt, &mut Vec::new()) || self.is_rc(&rt)) && self.cg.unw.get(&n).copied().is_some_and(|k| k != HOST_UNWIND && k != SYNCX_UNWIND) {
                if let Ok(q) = self.cg.helper('U', &rt) {
                    self.uw_opts.insert(place.to_string(), q.clone());
                    if let Some((_, shadow)) = &self.own_shadows[l] {
                        self.uw_opts.insert(shadow.clone(), q);
                    }
                }
            }
        }
    }

    /// Allocates runtime ownership flags (`o<l>`) and, in state machines, shadow slots (`own_t<l>`) for `Prov::Mixed` owning locals.
    fn init_mixed_flags(&mut self) {
        let n = self.mf.locals.len();
        for l in 0..n {
            if self.prov[l] == Prov::Mixed && self.vt_owns(l) {
                if let Some(t) = self.resolve(&self.vt[l].clone()) {
                    let fp = self.scratch(Ty::Bool);
                    self.own_flags[l] = Some(fp);
                    if self.sm {
                        let sp = self.scratch(t.clone());
                        self.own_shadows[l] = Some((t, sp));
                    }
                }
            }
        }
    }

    /// C boolean expression for whether operand `o` owns its buffer at runtime.
    fn op_own_expr(&self, o: &m::Operand) -> String {
        match o {
            m::Operand::Const(_) => "1".to_string(),
            m::Operand::Copy(x) | m::Operand::Move(x) => match self.prov[*x] {
                Prov::Owned => "1".to_string(),
                Prov::Borrowed | Prov::None => "0".to_string(),
                Prov::Mixed => self.own_flags[*x].clone().unwrap_or_else(|| "0".to_string()),
            },
        }
    }

    /// C boolean expression for the ownership of the rvalue assigned to `d` at `(b, stmt_idx)`.
    fn rvalue_own_expr(&self, b: usize, stmt_idx: usize, d: usize, rv: &m::Rvalue) -> String {
        match rv {
            m::Rvalue::Use(o) => match o {
                m::Operand::Copy(x) if self.vt_owns(*x) && self.copy_is_borrow(d, *x) => "0".to_string(),
                _ => self.op_own_expr(o),
            },
            m::Rvalue::Field(m::Operand::Copy(x), _) => {
                if self.take_outs.contains(&(b, stmt_idx)) {
                    match self.prov[*x] {
                        Prov::Owned => "1".to_string(),
                        Prov::Borrowed | Prov::None => "0".to_string(),
                        Prov::Mixed => self.own_flags[*x].clone().unwrap_or_else(|| "0".to_string()),
                    }
                } else {
                    "0".to_string()
                }
            }
            m::Rvalue::Field(m::Operand::Move(x), _) => {
                if self.vt_is_node_or_niche(*x) && (self.vt_owns(d) || !self.vt_rc(d)) && self.prov[d] == Prov::Borrowed {
                    "0".to_string()
                } else {
                    match self.prov[*x] {
                        Prov::Owned => "1".to_string(),
                        Prov::Borrowed | Prov::None => "0".to_string(),
                        Prov::Mixed => self.own_flags[*x].clone().unwrap_or_else(|| "0".to_string()),
                    }
                }
            }
            m::Rvalue::Payload { of, .. } => match self.prov[*of] {
                Prov::Owned => "1".to_string(),
                Prov::Borrowed | Prov::None => "0".to_string(),
                Prov::Mixed => self.own_flags[*of].clone().unwrap_or_else(|| "0".to_string()),
            },
            m::Rvalue::CellGet(_) => "0".to_string(),
            m::Rvalue::Builtin { name, .. } if name == "slice" => {
                if self.resolve(&self.vt[d]).is_some_and(|t| matches!(t, Ty::Vec(_))) {
                    "1".to_string()
                } else {
                    "0".to_string()
                }
            }
            m::Rvalue::Builtin { name, args, .. } if name == "own" && args.len() == 1 => match &args[0] {
                m::Operand::Copy(x) if self.vt_owns(*x) && self.copy_is_borrow(d, *x) => "0".to_string(),
                o => self.op_own_expr(o),
            },
            _ => "1".to_string(),
        }
    }

    /// Updates `d`'s runtime ownership flag (and shadow slot in state machines) when `d` is `Prov::Mixed`.
    fn emit_own_set(&mut self, d: usize, rhs_own: &str) {
        if self.bad {
            return;
        }
        let Some(fo) = self.own_flags[d].clone() else { return };
        self.push(&format!("{fo} = {rhs_own};"));
        if let Some((_, shadow)) = self.own_shadows[d].clone() {
            let p = self.place_name(d);
            if rhs_own == "1" {
                self.push(&format!("{shadow} = {p};"));
            } else if rhs_own == "0" {
                self.push(&format!("memset(&{shadow}, 0, sizeof {shadow});"));
            } else {
                self.push(&format!("if ({fo}) {shadow} = {p}; else memset(&{shadow}, 0, sizeof {shadow});"));
            }
        }
    }

    fn tick(&mut self, n: u16) {
        if self.ticks && n > 0 {
            self.push(&format!("rt_tick({});", n));
        }
    }

    fn goto(&mut self, b: usize) -> String {
        self.targets[b] = true;
        let cur = self.cur_pos.0;
        if self.multi_back_header.get(b).copied().unwrap_or(false)
            && self.order_pos.get(cur).copied().unwrap_or(usize::MAX) >= self.order_pos.get(b).copied().unwrap_or(usize::MAX)
        {
            self.latch_targets[b] = true;
            return format!("goto BL{};", b);
        }
        format!("goto B{};", b)
    }

    // ----- the function -----

    fn run(&mut self) {
        let mf = self.mf;
        if mf.blocks.is_empty() {
            self.refuse("fn:empty", 0);
            return;
        }
        self.infer();
        if let Some(line) = self.conflict {
            // A unification failed (a literal against a narrower channel element, `Ok(250)` against `Result[Str, UInt8]`, two sends of different
            // types): the function is refused, as a type conflict is not emitted.
            self.refuse("fn:type-conflict", line);
        }
        self.ensure_cell_node_tys();
        for l in 0..self.mf.nparams {
            let _ = self.lty(l, 0);
        }
        let reach = reachable(mf);
        let demands_owner = self.compute_take_outs(&reach);
        self.compute_prov(&demands_owner);
        self.compute_rc_info(&reach);
        self.init_mixed_flags();
        let has_tail = !self.sm && mf.blocks.iter().enumerate().any(|(b, bl)| reach[b] && matches!(&bl.term, m::Terminator::Call { tail: true, .. }));
        self.self_musttail = !self.sm && mf.blocks.iter().enumerate().any(|(b, bl)| reach[b] && matches!(&bl.term, m::Terminator::Call { tail: true, callee, .. } if callee != &mf.name));
        let emit_reach = if has_tail { reachable_emit(mf) } else { reach.clone() };
        // Reverse postorder: every jump that is not a loop's back edge goes forward in the text (frame_live relies on it).
        let mut order = reverse_postorder(mf, &emit_reach);
        for (k, &b) in order.iter().enumerate() {
            self.order_pos[b] = k;
        }
        let mut back_edges = vec![0usize; mf.blocks.len()];
        for &b in &order {
            let bp = self.order_pos[b];
            let mut note = |t: usize| {
                if self.order_pos[t] <= bp {
                    back_edges[t] += 1;
                }
            };
            match &mf.blocks[b].term {
                m::Terminator::Goto(t) => note(*t),
                m::Terminator::Branch { then, els, .. } => {
                    note(*then);
                    if *els != *then {
                        note(*els);
                    }
                }
                m::Terminator::Switch { arms, .. } => {
                    for (_, t) in arms {
                        note(*t);
                    }
                }
                m::Terminator::Call { target, tail: false, .. } | m::Terminator::Suspend { target, .. } => note(*target),
                _ => {}
            }
        }
        for (t, &cnt) in back_edges.iter().enumerate() {
            if cnt >= 2 {
                self.multi_back_header[t] = true;
            }
        }
        self.compute_known(&reach);
        if self.cg.fns[self.fi].rec {
            let n = c_escape(&self.cg.fns[self.fi].def.name);
            self.push(&format!("RT_STACK_CHECK(\"{}\");", n));
        }
        if !self.sm && has_tail && !self.self_musttail {
            for l in 0..self.mf.nparams {
                if !self.var_param[l] && self.mf.locals[l].class == m::Class::Borrow && self.lty(l, 0) == Some(Ty::Str) {
                    let slot = self.scratch(Ty::Str);
                    if self.cg.lib_mode {
                        self.push(&format!("{slot} = (rt_str){{ (const char*)\"\", 0, NULL }};"));
                    } else {
                        self.push(&format!("{slot} = (rt_str){{ (const char*)\"\", 0 }};"));
                    }
                    self.tco.push(Some(slot));
                } else {
                    self.tco.push(None);
                }
            }
        }
        if self.sm {
            self.push("f->smark = rt_slot_mark();");
            for fo in self.own_flags.clone().into_iter().flatten() {
                self.push(&format!("{fo} = 0;"));
            }
        }
        if self.track_res_slots() && !self.cg.fns[self.fi].unwinder {
            for l in 0..self.mf.nparams {
                if let Some(t) = self.lty(l, 0) {
                    let place = self.place_name(l);
                    self.bind_resource(l, &place, &t);
                }
            }
        }
        let head = std::mem::take(&mut self.body);
        let mut texts: Vec<(usize, String)> = Vec::new();
        let switches = integer_switches(mf, &mut order);
        for (k, &b) in order.iter().enumerate() {
            self.next = order.get(k + 1).copied();
            self.block(b, switches.get(&b));
            texts.push((b, std::mem::take(&mut self.body)));
        }
        // A label goes in front of a block some branch names, once all branches are known.
        let mut out = head;
        if self.tail_used {
            out.push_str("tc_top: ;\n");
        }
        for (b, t) in texts {
            if self.targets[b] {
                out.push_str(&format!("B{}: ;\n", b));
            }
            out.push_str(&t);
        }
        for b in 0..mf.blocks.len() {
            if self.latch_targets[b] {
                out.push_str(&format!("BL{b}: ; goto B{b};\n"));
            }
        }
        self.body = out;
    }

    fn has_drop(&self, l: usize) -> bool {
        self.mf.blocks.iter().any(|b| b.stmts.iter().any(|st| st.kind == m::StmtKind::Drop(l)))
    }

    fn copy_is_borrow(&self, d: usize, x: usize) -> bool {
        let dc = self.mf.locals[d].class;
        let xc = self.mf.locals[x].class;
        if dc == m::Class::Borrow {
            return true;
        }
        if dc == m::Class::Counted && xc == m::Class::Counted {
            return false;
        }
        if dc.owned() {
            return false;
        }
        if dc == m::Class::Unknown && xc == m::Class::Unknown {
            return !self.has_drop(d);
        }
        true
    }

    /// The provenance of every local (see `Prov`): a fixpoint over the reachable definitions.
    fn compute_prov(&mut self, demands_owner: &[bool]) {
        let mf = self.mf;
        let n = mf.locals.len();
        // Track single-definition locals whose variant tag is statically known (`Ok`, `Err`, `Some`, `None`, or a `Variant`),
        // so unreachable arms of `Err(..)?` (`try_expr` lowers it to `switch` on an `Err` literal) do not pollute `Prov`.
        let mut defs = vec![0usize; n];
        for d in defs.iter_mut().take(mf.nparams) {
            *d += 1;
        }
        for bl in &mf.blocks {
            for st in &bl.stmts {
                match &st.kind {
                    m::StmtKind::Assign(d, _) | m::StmtKind::Mutate { dest: d, .. } => defs[*d] += 1,
                    _ => {}
                }
            }
            if let m::Terminator::Call { dest, .. } | m::Terminator::Suspend { dest, .. } = &bl.term {
                defs[*dest] += 1;
            }
        }
        let mut const_var: Vec<Option<String>> = vec![None; n];
        loop {
            let mut changed = false;
            for bl in &mf.blocks {
                for st in &bl.stmts {
                    if let m::StmtKind::Assign(d, rv) = &st.kind {
                        if defs[*d] != 1 {
                            continue;
                        }
                        let v = match rv {
                            m::Rvalue::Builtin { name, .. } if matches!(name.as_str(), "Ok" | "Err" | "Some" | "None") => Some(name.clone()),
                            m::Rvalue::Variant { name, .. } => Some(name.clone()),
                            m::Rvalue::Use(m::Operand::Move(x) | m::Operand::Copy(x)) => const_var[*x].clone(),
                            _ => None,
                        };
                        if v.is_some() && const_var[*d] != v {
                            const_var[*d] = v;
                            changed = true;
                        }
                    }
                }
            }
            if !changed {
                break;
            }
        }
        let mut reach_prov = vec![false; mf.blocks.len()];
        let mut work = vec![0usize];
        while let Some(b) = work.pop() {
            if b >= reach_prov.len() || reach_prov[b] {
                continue;
            }
            reach_prov[b] = true;
            match &mf.blocks[b].term {
                m::Terminator::Switch { scrut, arms } => {
                    if let Some(v) = &const_var[*scrut] {
                        let tgt = arms
                            .iter()
                            .find(|(a, _)| a.as_deref() == Some(v.as_str()))
                            .or_else(|| arms.iter().find(|(a, _)| a.is_none()))
                            .map(|(_, t)| *t);
                        if let Some(t) = tgt {
                            work.push(t);
                        }
                    } else {
                        work.extend(arms.iter().map(|(_, t)| *t));
                    }
                }
                other => work.extend(other.successors()),
            }
        }

        let mut prov = vec![Prov::None; n];
        let uw_borrow_self = self.cg.fns[self.fi].unwinder
            && self
                .cg
                .fns[self.fi]
                .params
                .first()
                .and_then(|t| self.cg.resource_of(t))
                .is_some_and(|rn| !self.cg.uw_takes_owned_fields(&rn));
        for (i, p) in mf.locals.iter().enumerate().take(mf.nparams) {
            prov[i] = if p.class == m::Class::Borrow || self.var_param[i] || (uw_borrow_self && i == 0) {
                Prov::Borrowed
            } else {
                Prov::Owned
            };
        }
        let op = |prov: &Vec<Prov>, o: &m::Operand| match o {
            m::Operand::Copy(x) | m::Operand::Move(x) => prov[*x],
            m::Operand::Const(_) => Prov::Owned,
        };
        loop {
            let mut changed = false;
            let mut set = |prov: &mut Vec<Prov>, d: usize, v: Prov| {
                if self.var_param[d] {
                    return;
                }
                let n = join(prov[d], v);
                if n != prov[d] {
                    prov[d] = n;
                    changed = true;
                }
            };
            for (b, bl) in mf.blocks.iter().enumerate() {
                if !reach_prov[b] {
                    continue;
                }
                for (si, st) in bl.stmts.iter().enumerate() {
                    if self.is_view_clear(st) {
                        continue;
                    }
                    match &st.kind {
                        m::StmtKind::Assign(d, rv) => {
                            let v = match rv {
                                // A `Copy` of an owning local into a non-owning (`Borrow` or lent `Unknown`) local is a lent view, unless it flows to an owning sink.
                                m::Rvalue::Use(m::Operand::Copy(x)) if self.vt_owns(*x) && self.copy_is_borrow(*d, *x) && !demands_owner[*d] => match prov[*x] {
                                    Prov::None => Prov::None,
                                    _ => Prov::Borrowed,
                                },
                                m::Rvalue::Use(o) => op(&prov, o),
                                // A field read out of an owner: a take-out when `(b, si)` is in `take_outs`, otherwise a borrow.
                                m::Rvalue::Field(m::Operand::Copy(x), _) => {
                                    if self.take_outs.contains(&(b, si)) {
                                        prov[*x]
                                    } else {
                                        match prov[*x] {
                                            Prov::None => Prov::None,
                                            _ => Prov::Borrowed,
                                        }
                                    }
                                }
                                // `field move` reads through a place the lowering made by an earlier read (`o.inner.buf`).
                                m::Rvalue::Field(m::Operand::Move(x), _) => {
                                    if self.vt_is_node_or_niche(*x) && (self.vt_owns(*d) || !self.vt_rc(*d)) && !(self.vt_owns(*d) && demands_owner[*d]) {
                                        match prov[*x] {
                                            Prov::None => Prov::None,
                                            _ => Prov::Borrowed,
                                        }
                                    } else {
                                        match prov[*x] {
                                            Prov::Borrowed => Prov::Borrowed,
                                            Prov::None => Prov::None,
                                            Prov::Mixed => Prov::Mixed,
                                            Prov::Owned => Prov::Owned,
                                        }
                                    }
                                }
                                m::Rvalue::Payload { of, .. } => prov[*of],
                                m::Rvalue::CellGet(_) => Prov::Borrowed,
                                m::Rvalue::Builtin { name, .. } if name == "slice" => {
                                    if self.resolve(&self.vt[*d]).is_some_and(|t| matches!(t, Ty::Vec(_))) {
                                        Prov::Owned
                                    } else {
                                        Prov::Borrowed
                                    }
                                }
                                // `own(x)` transfers `x`'s value; a `Copy` of an owning local into a non-owning local stays a lent view.
                                m::Rvalue::Builtin { name, args, .. } if name == "own" && args.len() == 1 => match &args[0] {
                                    m::Operand::Copy(x) if self.vt_owns(*x) && self.copy_is_borrow(*d, *x) && !demands_owner[*d] => match prov[*x] {
                                        Prov::None => Prov::None,
                                        _ => Prov::Borrowed,
                                    },
                                    o => op(&prov, o),
                                },
                                // `exit` never returns (`Never`), so it contributes no ownership to any join.
                                m::Rvalue::Builtin { name, .. } if name == "exit" => Prov::None,
                                m::Rvalue::TakeVar(_) => Prov::Borrowed,
                                _ => Prov::Owned,
                            };
                            set(&mut prov, *d, v);
                        }
                        m::StmtKind::Mutate { dest, .. } => set(&mut prov, *dest, Prov::Owned),
                        _ => {}
                    }
                }
                match &bl.term {
                    m::Terminator::Call { dest, callee, .. } => {
                        let borrows = self.cg.fn_idx.get(callee.as_str()).is_some_and(|&ci| {
                            self.cg.fns[ci].def.ret.as_ref().is_some_and(|t| t.name == "borrow") && !matches!(self.cg.fns[ci].ret, Ty::Vec(_))
                        });
                        set(&mut prov, *dest, if borrows { Prov::Borrowed } else { Prov::Owned });
                    }
                    m::Terminator::Suspend { dest, .. } => set(&mut prov, *dest, Prov::Owned),
                    _ => {}
                }
            }
            if !changed {
                break;
            }
        }
        self.prov = prov;
    }

    /// B-1858 / B-2308: whether local `d` is an owning `Class::Borrow` local (`Prov::Owned` or `Prov::Mixed` without a MIR `Drop`).
    fn borrow_call_owner(&self, d: usize) -> bool {
        self.mf.locals[d].class == m::Class::Borrow && matches!(self.prov[d], Prov::Owned | Prov::Mixed)
    }

    /// B-1858 / B-2308: owning `Class::Borrow` locals (`Prov::Owned` or `Prov::Mixed`) that own a buffer without a MIR `Drop`.
    fn borrow_call_owners(&self) -> Vec<usize> {
        (self.mf.nparams..self.mf.locals.len())
            .filter(|&d| self.borrow_call_owner(d) && !self.has_drop(d) && self.vt_owns(d))
            .collect()
    }

    fn needs_borrow_owner_overwrite_release(&self, b: usize, d: usize, dt: &Ty) -> bool {
        d >= self.mf.nparams && self.borrow_call_owner(d) && !self.has_drop(d) && self.owns(dt, &mut Vec::new()) && (self.def_count[d] > 1 || self.in_loop[b])
    }

    /// Frees the buffer held in `d` before overwriting `d` on a loop/multi-def assignment (`Prov::Mixed` checks its runtime flag).
    fn release_overwrite_var(&mut self, d: usize, dt: &Ty, dn_real: &str) {
        let free = self.free_code(dt, dn_real);
        if free.is_empty() {
            return;
        }
        if self.prov[d] == Prov::Mixed {
            if let Some(fo) = self.own_flags[d].clone() {
                let shadow_clear = self.own_shadows[d].as_ref().map(|(_, s)| format!(" memset(&{s}, 0, sizeof {s});")).unwrap_or_default();
                self.push(&format!("if ({fo}) {{ {free}{shadow_clear} {fo} = 0; }}"));
            }
        } else {
            self.push(&free);
        }
    }

    /// B-1858 / B-2308: frees the buffer a local holds when its type owns one (`Prov::Mixed` checks its runtime ownership flag).
    fn free_held(&mut self, d: usize, line: u32) {
        if let Some(t) = self.lty(d, line) {
            if self.owns(&t, &mut Vec::new()) {
                let p = self.local(d, false);
                let c = self.free_code(&t, &p);
                if self.prov[d] == Prov::Mixed {
                    if let Some(fo) = self.own_flags[d].clone() {
                        let shadow_clear = self.own_shadows[d].as_ref().map(|(_, s)| format!(" memset(&{s}, 0, sizeof {s});")).unwrap_or_default();
                        self.push(&format!("if ({fo}) {{ {c}{shadow_clear} {fo} = 0; }}"));
                    }
                } else {
                    self.push(&c);
                }
            }
        }
    }

    /// Identifies `field copy` statements of owning fields that are take-outs (either live at the owner's `Drop`, or flowing into an owning
    /// sink) and saves liveness `live_in`. Returns `demands_owner` per local.
    fn compute_take_outs(&mut self, reach: &[bool]) -> Vec<bool> {
        let mf = self.mf;
        let n = mf.locals.len();
        let mut demands = self.var_param.clone();
        let ret_borrows = self.cg.fns[self.fi].def.ret.as_ref().is_some_and(|t| t.name == "borrow");
        let mark_op = |demands: &mut Vec<bool>, o: &m::Operand| {
            if let m::Operand::Copy(l) | m::Operand::Move(l) = o {
                demands[*l] = true;
            }
        };
        for (b, bl) in mf.blocks.iter().enumerate() {
            if !reach[b] {
                continue;
            }
            for st in &bl.stmts {
                match &st.kind {
                    m::StmtKind::Assign(_, rv) => match rv {
                        m::Rvalue::Record { fields, .. } => {
                            for (_, o) in fields {
                                mark_op(&mut demands, o);
                            }
                        }
                        m::Rvalue::Variant { args, .. } => {
                            for o in args {
                                mark_op(&mut demands, o);
                            }
                        }
                        m::Rvalue::Builtin { name, args, .. } if matches!(name.as_str(), "Ok" | "Err" | "Some") => {
                            for o in args {
                                mark_op(&mut demands, o);
                            }
                        }
                        _ => {}
                    },
                    m::StmtKind::SetPath { value, .. } => mark_op(&mut demands, value),
                    _ => {}
                }
            }
            match &bl.term {
                m::Terminator::Call { callee, args, .. } => {
                    if let Some(&ci) = self.cg.fn_idx.get(callee.as_str()) {
                        for (i, a) in args.iter().enumerate() {
                            if self.cg.fns[ci].def.params.get(i).is_some_and(|p| p.ty.name != "borrow" && p.ty.name != "var") {
                                mark_op(&mut demands, a);
                            }
                        }
                    }
                }
                m::Terminator::Return(o) if !ret_borrows => mark_op(&mut demands, o),
                m::Terminator::Suspend { kind: m::SuspendKind::Send, args, .. } => {
                    if let Some(v) = args.get(1) {
                        mark_op(&mut demands, v);
                    }
                }
                _ => {}
            }
        }
        loop {
            let mut changed = false;
            for (b, bl) in mf.blocks.iter().enumerate() {
                if !reach[b] {
                    continue;
                }
                for st in &bl.stmts {
                    if let m::StmtKind::Assign(d, rv) = &st.kind {
                        if !demands[*d] {
                            continue;
                        }
                        let src = match rv {
                            m::Rvalue::Use(m::Operand::Copy(x) | m::Operand::Move(x)) => Some(*x),
                            m::Rvalue::Builtin { name, args, .. } if name == "own" && args.len() == 1 => match &args[0] {
                                m::Operand::Copy(x) | m::Operand::Move(x) => Some(*x),
                                _ => None,
                            },
                            m::Rvalue::Payload { of, .. } => Some(*of),
                            m::Rvalue::Field(m::Operand::Copy(x) | m::Operand::Move(x), _) => Some(*x),
                            _ => None,
                        };
                        if let Some(x) = src {
                            if !demands[x] {
                                demands[x] = true;
                                changed = true;
                            }
                        }
                    }
                }
            }
            if !changed {
                break;
            }
        }

        // Compute liveness (`Drop` is not a use).
        let mut live_in: Vec<Vec<bool>> = vec![vec![false; n]; mf.blocks.len()];
        loop {
            let mut changed = false;
            for b in (0..mf.blocks.len()).rev() {
                if !reach[b] {
                    continue;
                }
                let mut live = live_after_term_of(mf, b, &live_in, n);
                for st in mf.blocks[b].stmts.iter().rev() {
                    if let Some(d) = stmt_def(&st.kind) {
                        live[d] = false;
                    }
                    let mut u = Vec::new();
                    stmt_uses(&st.kind, &mut u);
                    for l in u {
                        live[l] = true;
                    }
                }
                if live != live_in[b] {
                    live_in[b] = live;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        self.live_in = live_in;

        // Collect all `field copy` statements of owning fields: ((block, stmt), root, dest).
        let mut field_sites: Vec<(usize, usize, usize, usize)> = Vec::new();
        let mut uf: Vec<usize> = (0..n).collect();
        fn find(uf: &mut Vec<usize>, x: usize) -> usize {
            let mut r = x;
            while uf[r] != r {
                r = uf[r];
            }
            let mut c = x;
            while uf[c] != r {
                let nx = uf[c];
                uf[c] = r;
                c = nx;
            }
            r
        }
        for (b, bl) in mf.blocks.iter().enumerate() {
            if !reach[b] {
                continue;
            }
            for (si, st) in bl.stmts.iter().enumerate() {
                if let m::StmtKind::Assign(d, rv) = &st.kind {
                    match rv {
                        m::Rvalue::Field(m::Operand::Copy(x), _) if self.vt_owns(*d) || self.vt_rc(*d) => field_sites.push((b, si, *x, *d)),
                        m::Rvalue::Use(m::Operand::Move(x) | m::Operand::Copy(x)) if self.vt_owns(*d) || self.vt_rc(*d) => {
                            let (a, c) = (find(&mut uf, *d), find(&mut uf, *x));
                            uf[a] = c;
                        }
                        m::Rvalue::Builtin { name, args, .. } if name == "own" && args.len() == 1 && (self.vt_owns(*d) || self.vt_rc(*d)) => {
                            if let m::Operand::Move(x) | m::Operand::Copy(x) = &args[0] {
                                let (a, c) = (find(&mut uf, *d), find(&mut uf, *x));
                                uf[a] = c;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        if field_sites.is_empty() {
            return demands;
        }
        // Track locals derived from each field site for T1 (live at owner's `Drop`).
        // (site_idx, derived_local)
        let mut derived: Vec<(usize, usize)> = field_sites.iter().enumerate().map(|(k, (_, _, _, d))| (k, *d)).collect();
        loop {
            let before = derived.len();
            for (b, bl) in mf.blocks.iter().enumerate() {
                if !reach[b] {
                    continue;
                }
                for st in &bl.stmts {
                    if let m::StmtKind::Assign(e, rv) = &st.kind {
                        let src = match rv {
                            m::Rvalue::Use(m::Operand::Move(c) | m::Operand::Copy(c)) => Some(*c),
                            m::Rvalue::Builtin { name, args, .. } if name == "own" && args.len() == 1 => match &args[0] {
                                m::Operand::Move(c) | m::Operand::Copy(c) => Some(*c),
                                _ => None,
                            },
                            m::Rvalue::Payload { of, .. } => Some(*of),
                            _ => None,
                        };
                        if let Some(c) = src {
                            if self.vt_owns(*e) {
                                let sites: Vec<usize> = derived.iter().filter(|o| o.1 == c).map(|o| o.0).collect();
                                for k in sites {
                                    if !derived.iter().any(|o| o.0 == k && o.1 == *e) {
                                        derived.push((k, *e));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if derived.len() == before {
                break;
            }
        }
        for (k, &(b, si, _, d)) in field_sites.iter().enumerate() {
            if demands[d] {
                self.take_outs.insert((b, si));
                let _ = k;
            }
        }
        for (b, bl) in mf.blocks.iter().enumerate() {
            if !reach[b] {
                continue;
            }
            let mut live = live_after_term_of(mf, b, &self.live_in, n);
            for st in bl.stmts.iter().rev() {
                if let m::StmtKind::Drop(y) = &st.kind {
                    let cy = find(&mut uf, *y);
                    for &(k, d) in &derived {
                        let (sb, ssi, x, fd) = field_sites[k];
                        if self.vt_owns(fd) && live[d] && (find(&mut uf, x) == cy || x == *y) && d != *y {
                            self.take_outs.insert((sb, ssi));
                        }
                    }
                }
                if let Some(d) = stmt_def(&st.kind) {
                    live[d] = false;
                }
                let mut u = Vec::new();
                stmt_uses(&st.kind, &mut u);
                for l in u {
                    live[l] = true;
                }
            }
        }
        demands
    }

    fn vt_owns(&self, l: usize) -> bool {
        self.resolve(&self.vt[l]).is_some_and(|t| self.owns(&t, &mut Vec::new()))
    }

    fn vt_rc(&self, l: usize) -> bool {
        self.resolve(&self.vt[l]).is_some_and(|t| self.is_rc(&t))
    }

    fn vt_is_node_or_niche(&self, l: usize) -> bool {
        self.resolve(&self.vt[l]).is_some_and(|t| self.is_node(&t) || self.is_niche(&t))
    }

    fn retain_chan_code(&mut self, t: &Ty, p: &str, out: &mut String) {
        match self.cg.shallow(t) {
            Ty::Chan(_) => {
                out.push_str(&cs_code('r', "H", p));
            }
            Ty::Opt(x) => {
                if self.has_value_chan(&x, &mut Vec::new()) {
                    if self.is_niche(t) {
                        out.push_str(&format!("if ({p} != NULL) {{ "));
                        self.retain_chan_code(&x, p, out);
                        out.push_str("} ");
                    } else {
                        out.push_str(&format!("if ({p}.tag == 1) {{ "));
                        self.retain_chan_code(&x, &format!("{p}.some"), out);
                        out.push_str("} ");
                    }
                }
            }
            Ty::Res(e, x) => {
                if self.has_value_chan(&x, &mut Vec::new()) {
                    out.push_str(&format!("if ({p}.tag == 0) {{ "));
                    self.retain_chan_code(&x, &format!("{p}.u.ok"), out);
                    out.push_str("} ");
                }
                if self.has_value_chan(&e, &mut Vec::new()) {
                    out.push_str(&format!("if ({p}.tag == 1) {{ "));
                    self.retain_chan_code(&e, &format!("{p}.u.err"), out);
                    out.push_str("} ");
                }
            }
            Ty::Named(n) => {
                if let Some((is_enum, variants, fields)) = self.cg.types.get(&n).map(|info| (info.is_enum, info.variants.clone(), info.fields.clone())) {
                    if is_enum {
                        for (vi, (_, ptys)) in variants.iter().enumerate() {
                            let mut inner = String::new();
                            for (j, pt) in ptys.iter().enumerate() {
                                if self.has_value_chan(pt, &mut Vec::new()) {
                                    self.retain_chan_code(pt, &format!("{p}.u.v{vi}.a{j}"), &mut inner);
                                }
                            }
                            if !inner.is_empty() {
                                out.push_str(&format!("if ({p}.tag == {vi}) {{ {inner}}} "));
                            }
                        }
                    } else {
                        for (f, ft) in &fields {
                            if self.has_value_chan(ft, &mut Vec::new()) {
                                self.retain_chan_code(ft, &format!("{p}.f_{f}"), out);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn retain_code(&mut self, t: &Ty, p: &str) -> String {
        if self.cg.is_rc(t) {
            let r = self.cg.ph('R', t.clone());
            format!("{r}({p});")
        } else if let Some(k) = self.cg.cs_kind(t) {
            cs_code('r', &k, p)
        } else if self.has_value_chan(t, &mut Vec::new()) {
            let mut out = String::new();
            self.retain_chan_code(t, p, &mut out);
            out
        } else {
            String::new()
        }
    }

    fn release_rc_code(&mut self, t: &Ty, p: &str) -> String {
        if self.cg.is_rc(t) {
            let l = self.cg.ph('L', t.clone());
            format!("{l}(&{p});")
        } else if let Some(k) = self.cg.cs_kind(t) {
            cs_code('d', &k, p)
        } else if self.has_value_chan(t, &mut Vec::new()) {
            let x = self.cg.ph('X', t.clone());
            format!("{x}(&{p});")
        } else {
            String::new()
        }
    }

    fn pin_cs_code(&self, t: &Ty, p: &str) -> String {
        if let Some(k) = self.cg.cs_kind(t) {
            cs_code('p', &k, p)
        } else {
            String::new()
        }
    }

    fn clear_outside_nodes_code(&mut self, t: &Ty, p: &str) -> String {
        if !self.owns_outside(t) {
            return String::new();
        }
        if *t == Ty::Bytes {
            format!("{p}.p = NULL; {p}.n = 0;")
        } else if matches!(t, Ty::Vec(_)) {
            format!("{p}.data = NULL;")
        } else {
            let y = self.cg.helper('Y', t).unwrap_or_default();
            format!("{y}(&{p}, 0);")
        }
    }

    fn assume_nodes_for(&mut self, place: &str) {
        let b = place.as_bytes();
        let mut groups: Vec<(usize, usize)> = Vec::new();
        for i in 0..b.len().saturating_sub(1) {
            if b[i] == b'(' && b[i + 1] == b'*' {
                let mut depth = 0usize;
                let close = b[i..].iter().position(|&c| {
                    depth += usize::from(c == b'(');
                    depth -= usize::from(c == b')');
                    depth == 0
                });
                if let Some(k) = close {
                    groups.push((i + 2, i + k));
                }
            }
        }
        for &(from, to) in groups.iter().rev() {
            self.push(&format!("if (!({})) __builtin_unreachable();", &place[from..to]));
        }
    }

    fn field_lvalue(&self, base_place: &str, base_ty: &Ty, path: &[String]) -> String {
        let mut place = base_place.to_string();
        let mut cur = self.cg.shallow(base_ty);
        for f in path {
            if self.is_node(&cur) {
                place = format!("(*{})", place);
            }
            place.push_str(&format!(".f_{}", f));
            if let Ty::Named(n) = cur {
                if let Some(ft) = self.cg.types.get(&n).and_then(|i| i.fields.iter().find(|(x, _)| x == f)).map(|(_, t)| t.clone()) {
                    cur = self.cg.shallow(&ft);
                    continue;
                }
            }
            cur = Ty::Unit;
        }
        place
    }

    /// Computes `has_drop_flag`, `rc_own`, `def_count`, `in_loop`, `borrows_from` closure, and `rc_live_in` for implicit RC drops.
    fn compute_rc_info(&mut self, reach: &[bool]) {
        let mf = self.mf;
        let n = mf.locals.len();
        let nb = mf.blocks.len();
        for l in 0..n {
            self.has_drop_flag[l] = self.has_drop(l);
        }
        let mut is_lend_view = vec![false; n];
        let mut is_take_var = vec![false; n];
        for (b, bl) in mf.blocks.iter().enumerate() {
            if !reach[b] {
                continue;
            }
            for st in &bl.stmts {
                if let m::StmtKind::Assign(l, m::Rvalue::Use(m::Operand::Const(m::Const::Unit))) = &st.kind {
                    if !mf.locals[*l].user && mf.locals[*l].class == m::Class::Borrow {
                        is_lend_view[*l] = true;
                    }
                } else if let m::StmtKind::Assign(l, m::Rvalue::TakeVar(_)) = &st.kind {
                    is_take_var[*l] = true;
                }
            }
        }
        for l in 0..n {
            let is_borrow_param = l < mf.nparams && mf.locals[l].class == m::Class::Borrow;
            self.rc_own[l] = !is_borrow_param && !is_lend_view[l] && !is_take_var[l] && self.vt_rc(l);
        }
        for d in 0..mf.nparams {
            self.def_count[d] = 1;
        }
        for (b, bl) in mf.blocks.iter().enumerate() {
            if !reach[b] {
                continue;
            }
            for st in &bl.stmts {
                if self.is_view_clear(st) {
                    continue;
                }
                match &st.kind {
                    m::StmtKind::Assign(d, _) | m::StmtKind::Mutate { dest: d, .. } => self.def_count[*d] += 1,
                    _ => {}
                }
            }
            if let m::Terminator::Call { dest, .. } | m::Terminator::Suspend { dest, .. } = &bl.term {
                self.def_count[*dest] += 1;
            }
        }
        for b in 0..nb {
            if !reach[b] {
                continue;
            }
            let mut seen = vec![false; nb];
            let mut stack: Vec<usize> = mf.blocks[b].term.successors();
            while let Some(s) = stack.pop() {
                if s == b {
                    self.in_loop[b] = true;
                    break;
                }
                if s < nb && reach[s] && !seen[s] {
                    seen[s] = true;
                    stack.extend(mf.blocks[s].term.successors());
                }
            }
        }
        self.is_lend_view = is_lend_view;
        let mut syn_live_in: Vec<Vec<bool>> = vec![vec![false; n]; nb];
        loop {
            let mut changed = false;
            for b in (0..nb).rev() {
                if !reach[b] {
                    continue;
                }
                let mut live = live_after_term_of(mf, b, &syn_live_in, n);
                for st in mf.blocks[b].stmts.iter().rev() {
                    if !self.is_view_clear(st) {
                        if let Some(d) = stmt_def(&st.kind) {
                            live[d] = false;
                        }
                        let mut u = Vec::new();
                        stmt_uses(&st.kind, &mut u);
                        for l in u {
                            live[l] = true;
                        }
                    }
                }
                if live != syn_live_in[b] {
                    syn_live_in[b] = live;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        self.syn_live_in = syn_live_in;

        let mut rc_locals = Vec::new();
        let mut rc_slot = vec![None; n];
        for (l, &own) in self.rc_own.iter().enumerate() {
            if own {
                rc_slot[l] = Some(rc_locals.len());
                rc_locals.push(l);
            }
        }
        let rc_words = rc_locals.len().div_ceil(64);
        let mut hold_locals = Vec::new();
        let mut hold_slot = vec![None; n];
        if rc_words > 0 {
            for l in 0..n {
                if self.vt_can_borrow(l) {
                    hold_slot[l] = Some(hold_locals.len());
                    hold_locals.push(l);
                }
            }
        }
        self.rc_locals = rc_locals;
        self.rc_slot = rc_slot;
        self.rc_words = rc_words;
        self.hold_locals = hold_locals;
        self.hold_slot = hold_slot;

        let empty_hold = HoldMap::new(self.hold_locals.len(), rc_words);
        let mut may_hold_in: Vec<HoldMap> = vec![empty_hold.clone(); nb];
        if !empty_hold.bits.is_empty() {
            let mut may_hold_out: Vec<HoldMap> = vec![empty_hold; nb];
            loop {
                let mut changed = false;
                for b in 0..nb {
                    if !reach[b] {
                        continue;
                    }
                    let mut hold = may_hold_in[b].clone();
                    for st in &mf.blocks[b].stmts {
                        if !self.is_view_clear(st) {
                            self.step_may_hold_stmt(st, &mut hold);
                        }
                    }
                    self.step_may_hold_term(&mf.blocks[b].term, &mut hold);
                    if hold != may_hold_out[b] {
                        for sc in mf.blocks[b].term.successors() {
                            if sc < nb && reach[sc] && may_hold_in[sc].union_with(&hold) {
                                changed = true;
                            }
                        }
                        may_hold_out[b] = hold;
                    }
                }
                if !changed {
                    break;
                }
            }
        }
        self.may_hold_in = may_hold_in;

        let mut rc_live_in: Vec<Vec<u64>> = vec![vec![0u64; rc_words]; nb];
        if rc_words > 0 {
            for b in 0..nb {
                if !reach[b] {
                    continue;
                }
                rc_live_in[b] = self.rc_bits_from_syn(&self.syn_live_in[b], &self.may_hold_in[b]);
            }
        }
        self.rc_live_in = rc_live_in;
    }

    fn vt_can_borrow(&self, l: usize) -> bool {
        !matches!(self.resolve(&self.vt[l]), Some(Ty::Int(_) | Ty::Float | Ty::Bool | Ty::Unit | Ty::Never))
    }

    #[inline]
    fn rc_bit(&self, bits: &[u64], l: usize) -> bool {
        self.rc_slot[l].is_some_and(|ri| (bits[ri >> 6] >> (ri & 63)) & 1 != 0)
    }

    fn step_may_hold_stmt(&self, st: &m::Stmt, hold: &mut HoldMap) {
        if hold.bits.is_empty() {
            return;
        }
        match &st.kind {
            m::StmtKind::Assign(d, rv) => {
                let d = *d;
                let Some(di) = self.hold_slot[d] else { return };
                let may_borrow = self.prov[d] != Prov::Owned || self.is_lend_view[d];
                let dt_owns = self.vt_owns(d);
                if !self.var_param[d] && may_borrow && (!self.rc_own[d] || dt_owns) {
                    let src = match rv {
                        m::Rvalue::Use(m::Operand::Copy(x) | m::Operand::Move(x)) => Some(*x),
                        m::Rvalue::Field(m::Operand::Copy(x) | m::Operand::Move(x), _) => Some(*x),
                        m::Rvalue::Payload { of, .. } => Some(*of),
                        m::Rvalue::TakeVar(x) => Some(*x),
                        m::Rvalue::Builtin { name, args, .. } if name == "own" && args.len() == 1 => match &args[0] {
                            m::Operand::Copy(x) | m::Operand::Move(x) => Some(*x),
                            _ => None,
                        },
                        m::Rvalue::Builtin { name, args, .. } if name == "slice" && !args.is_empty() => match &args[0] {
                            m::Operand::Copy(x) | m::Operand::Move(x) => Some(*x),
                            _ => None,
                        },
                        _ => None,
                    };
                    if let Some(x) = src {
                        let mut next = vec![0u64; hold.words];
                        if let Some(ri) = self.rc_slot[x] {
                            next[ri >> 6] |= 1u64 << (ri & 63);
                        }
                        if let Some(xi) = self.hold_slot[x] {
                            let src_row = &hold.bits[xi * hold.words..(xi + 1) * hold.words];
                            for (dst, &w) in next.iter_mut().zip(src_row) {
                                *dst |= w;
                            }
                        }
                        hold.bits[di * hold.words..(di + 1) * hold.words].copy_from_slice(&next);
                        return;
                    }
                }
                hold.clear_row(di);
            }
            m::StmtKind::Mutate { dest, .. } => {
                if let Some(di) = self.hold_slot[*dest] {
                    hold.clear_row(di);
                }
            }
            _ => {}
        }
    }

    fn step_may_hold_term(&self, term: &m::Terminator, hold: &mut HoldMap) {
        if hold.bits.is_empty() {
            return;
        }
        match term {
            m::Terminator::Call { dest, callee, args, .. } => {
                let Some(di) = self.hold_slot[*dest] else { return };
                let mut next = vec![0u64; hold.words];
                if let Some(&ci) = self.cg.fn_idx.get(callee.as_str()) {
                    let borrows = self.cg.fns[ci].def.ret.as_ref().is_some_and(|t| t.name == "borrow");
                    if borrows && (!self.rc_own[*dest] || self.vt_owns(*dest)) {
                        for (i, a) in args.iter().enumerate() {
                            if result_borrows_param(self.cg.fns[ci].def, i) {
                                if let m::Operand::Copy(x) | m::Operand::Move(x) = a {
                                    if let Some(ri) = self.rc_slot[*x] {
                                        next[ri >> 6] |= 1u64 << (ri & 63);
                                    }
                                    if let Some(xi) = self.hold_slot[*x] {
                                        let src_row = &hold.bits[xi * hold.words..(xi + 1) * hold.words];
                                        for (dst, &w) in next.iter_mut().zip(src_row) {
                                            *dst |= w;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                hold.bits[di * hold.words..(di + 1) * hold.words].copy_from_slice(&next);
            }
            m::Terminator::Suspend { dest, .. } => {
                if let Some(di) = self.hold_slot[*dest] {
                    hold.clear_row(di);
                }
            }
            _ => {}
        }
    }

    fn rc_bits_from_syn(&self, syn: &[bool], hold: &HoldMap) -> Vec<u64> {
        if self.rc_words == 0 {
            return Vec::new();
        }
        let mut out = vec![0u64; self.rc_words];
        for (ri, &r) in self.rc_locals.iter().enumerate() {
            if syn[r] {
                out[ri >> 6] |= 1u64 << (ri & 63);
            }
        }
        if !hold.bits.is_empty() {
            for (di, &d) in self.hold_locals.iter().enumerate() {
                if syn[d] {
                    let row = &hold.bits[di * hold.words..(di + 1) * hold.words];
                    for (o, &w) in out.iter_mut().zip(row) {
                        *o |= w;
                    }
                }
            }
        }
        out
    }

    fn block_rc_liveness(&self, b: usize) -> Vec<Vec<u64>> {
        let mf = self.mf;
        let bl = &mf.blocks[b];
        let k = bl.stmts.len();
        if self.rc_words == 0 {
            return vec![Vec::new(); k + 1];
        }
        let n = mf.locals.len();
        let mut holds: Vec<HoldMap> = Vec::with_capacity(k + 1);
        let mut cur = self.may_hold_in[b].clone();
        holds.push(cur.clone());
        for st in &bl.stmts {
            if !self.is_view_clear(st) {
                self.step_may_hold_stmt(st, &mut cur);
            }
            holds.push(cur.clone());
        }
        let mut syn = live_after_term_of(mf, b, &self.syn_live_in, n);
        let mut after: Vec<Vec<u64>> = vec![Vec::new(); k + 1];
        after[k] = self.rc_bits_from_syn(&syn, &holds[k]);
        for (i, st) in bl.stmts.iter().enumerate().rev() {
            if !self.is_view_clear(st) {
                if let Some(d) = stmt_def(&st.kind) {
                    syn[d] = false;
                }
                let mut u = Vec::new();
                stmt_uses(&st.kind, &mut u);
                for l in u {
                    syn[l] = true;
                }
            }
            after[i] = self.rc_bits_from_syn(&syn, &holds[i]);
        }
        after
    }

    fn release_implicit_rc(&mut self, l: usize) {
        if !self.rc_own[l] || self.has_drop_flag[l] {
            return;
        }
        let Some(t) = self.lty(l, 0) else { return };
        if !self.is_rc(&t) {
            return;
        }
        let p = self.local(l, false);
        let c = self.release_rc_code(&t, &p);
        if !c.is_empty() {
            self.push(&c);
        }
    }

    fn needs_rc_overwrite_release(&self, b: usize, d: usize) -> bool {
        self.rc_own[d] && (self.def_count[d] > 1 || self.in_loop[b])
    }

    fn needs_var_overwrite_release(&self, d: usize, dt: &Ty) -> bool {
        self.var_param[d] && self.manages(dt)
    }

    /// The place's value is freed (consumed) or emptied (moved) for a local of an owning or counted type.
    fn vec_drop_entry(&self, t: &Ty, place: &str) -> String {
        if let Ty::Vec(elem) = t {
            if let Some(k) = self.cg.cs_kind(elem) {
                return format!("vcs:{}:{}", k, place);
            }
        }
        format!("vec:{}", place)
    }

    fn free_code(&mut self, t: &Ty, p: &str) -> String {
        let owns_buf = self.owns(t, &mut Vec::new());
        let owns_cs = !owns_buf && !self.is_rc(t) && self.owns_cs_field(t, &mut Vec::new());
        let rc = self.is_rc(t);
        if *t == Ty::Bytes {
            format!("rt_bytes_free({p}); {p}.p = NULL;")
        } else if let Ty::Vec(elem) = t {
            if let Some(k) = self.cg.cs_kind(elem) {
                let d = cs_code('d', &k, &format!("{p}.data[i_]"));
                format!("if ({p}.data != NULL) {{ for (size_t i_ = 0; i_ < {p}.len; i_++) {{ {d} }} if ({p}.cap >= 0) rt_free_block({p}.data); {p}.data = NULL; }}")
            } else {
                format!("if ({p}.data != NULL) {{ if ({p}.cap >= 0) rt_free_block({p}.data); {p}.data = NULL; }}")
            }
        } else if rc && !owns_buf {
            self.release_rc_code(t, p)
        } else if rc && owns_buf {
            let y = self.cg.helper('Y', t).unwrap_or_default();
            if self.cg.is_rc(t) {
                let l = self.cg.ph('L', t.clone());
                format!("{y}(&{p}, 1); {l}(&{p});")
            } else {
                format!("{y}(&{p}, 1);")
            }
        } else if owns_buf {
            let h = self.cg.helper('X', t).unwrap_or_else(|_| self.cg.ph('X', t.clone()));
            format!("{h}(&{p}); memset(&{p}, 0, sizeof {p});")
        } else if owns_cs {
            let h = self.cg.helper('Y', t).unwrap_or_default();
            format!("{h}(&{p}, 1);")
        } else {
            String::new()
        }
    }

    fn finish(mut self) -> Done {
        let hs = if self.hs_used { Some(self.handle_shared()) } else { None };
        let mut decls: Vec<(Ty, String)> = Vec::new();
        for l in self.mf.nparams..self.mf.locals.len() {
            if self.used[l] {
                if let Some(ty) = self.lty(l, 0) {
                    decls.push((ty, format!("t{}", l)));
                }
            }
        }
        decls.extend(self.extra.clone());
        let has_loop = has_back_edge(self.mf) || self.tail_used;
        let mut drops = Vec::new();
        if self.track_res_slots() {
        for l in 0..self.mf.locals.len() {
            let local_live = l < self.mf.nparams || self.used[l];
            if !local_live {
                continue;
            }
            let Some(t) = self.lty(l, 0) else { continue };
            if local_live && matches!(t, Ty::Handle(_)) && self.prov[l] == Prov::Owned && self.mf.locals[l].class.owned() && self.hs_used {
                drops.push(format!("rf:{}:{}", self.cg.cnames[self.fi], self.place_name(l)));
            }
            let owns_buf = local_live
                && self.owns_outside(&t)
                && self.mf.locals[l].class != m::Class::Plain
                && (l >= self.mf.nparams || self.mf.locals[l].class != m::Class::Borrow);
            let res_combined = owns_buf && self.is_rc(&t) && self.holds_res(&t) && self.cg.opt_res_of(&t).is_none();
            let mut mixed_handled_rc = false;
            if owns_buf && self.prov[l] == Prov::Owned {
                let place = self.place_name(l);
                drops.push(if t == Ty::Bytes {
                    place
                } else if matches!(t, Ty::Vec(_)) {
                    self.vec_drop_entry(&t, &place)
                } else if (self.is_rc(&t) && !res_combined) || !self.owns(&t, &mut Vec::new()) {
                    let h = self.cg.helper('Y', &t).unwrap_or_default();
                    if !self.cg.is_rc(&t) {
                        mixed_handled_rc = true;
                    }
                    format!("dyn:{}:{}", h, place)
                } else {
                    let h = self.cg.ph('X', t.clone());
                    format!("rc:{}:{}", h, place)
                });
            } else if !self.sm && owns_buf && self.prov[l] == Prov::Mixed {
                if let Some(fo) = self.own_flags[l].clone() {
                    let place = self.place_name(l);
                    let own_e = if t == Ty::Bytes {
                        place.clone()
                    } else if matches!(t, Ty::Vec(_)) {
                        self.vec_drop_entry(&t, &place)
                    } else if (self.is_rc(&t) && !res_combined) || !self.owns(&t, &mut Vec::new()) {
                        let h = self.cg.helper('Y', &t).unwrap_or_default();
                        format!("dyn:{}:{}", h, place)
                    } else {
                        let h = self.cg.helper('X', &t).unwrap_or_else(|_| self.cg.ph('X', t.clone()));
                        format!("rc:{}:{}", h, place)
                    };
                    if self.rc_own[l] && self.is_rc(&t) && !res_combined && (self.cg.is_rc(&t) || self.cg.cs_kind(&t).is_some()) {
                        let rc_e = if let Some(k) = self.cg.cs_kind(&t) {
                            format!("cs:{}:{}", k, place)
                        } else {
                            let h = self.cg.ph('L', t.clone());
                            format!("rc:{}:{}", h, place)
                        };
                        drops.push(format!("mixe:{}:{}|{}", fo, own_e, rc_e));
                        mixed_handled_rc = true;
                    } else {
                        drops.push(format!("mix:{}:{}", fo, own_e));
                    }
                }
            }
            if local_live && self.rc_own[l] && self.is_rc(&t) && !res_combined && !mixed_handled_rc {
                let place = self.place_name(l);
                if let Some(k) = self.cg.cs_kind(&t) {
                    drops.push(format!("cs:{}:{}", k, place));
                } else {
                    let h = if self.cg.is_rc(&t) { self.cg.ph('L', t.clone()) } else { self.cg.ph('X', t.clone()) };
                    drops.push(format!("rc:{}:{}", h, place));
                }
            }
        }
        for (l, shadow) in self.own_shadows.iter().enumerate() {
            if let Some((t, place)) = shadow {
                if self.used[l] {
                    drops.push(if *t == Ty::Bytes {
                        place.clone()
                    } else if matches!(t, Ty::Vec(_)) {
                        self.vec_drop_entry(t, place)
                    } else if self.is_rc(t) && (!self.holds_res(t) || self.cg.opt_res_of(t).is_some()) {
                        let h = self.cg.helper('Y', t).unwrap_or_default();
                        format!("dyn:{}:{}", h, place)
                    } else {
                        let h = self.cg.ph('X', t.clone());
                        format!("rc:{}:{}", h, place)
                    });
                }
            }
        }
        for (t, place) in &self.extra_drops {
            let owns_buf = self.owns_outside(t);
            let res_combined = owns_buf && self.is_rc(t) && self.holds_res(t) && self.cg.opt_res_of(t).is_none();
            if owns_buf {
                drops.push(if *t == Ty::Bytes {
                    place.clone()
                } else if matches!(t, Ty::Vec(_)) {
                    self.vec_drop_entry(t, place)
                } else if (self.is_rc(t) && !res_combined) || !self.owns(t, &mut Vec::new()) {
                    let h = self.cg.helper('Y', t).unwrap_or_default();
                    format!("dyn:{}:{}", h, place)
                } else {
                    let h = self.cg.ph('X', t.clone());
                    format!("rc:{}:{}", h, place)
                });
            } else if self.is_rc(t) {
                if let Some(k) = self.cg.cs_kind(t) {
                    drops.push(format!("cs:{}:{}", k, place));
                } else {
                    let h = if self.cg.is_rc(t) { self.cg.ph('L', t.clone()) } else { self.cg.ph('X', t.clone()) };
                    drops.push(format!("rc:{}:{}", h, place));
                }
            }
        }
        // B-2157 / B-373: a frame frees its arenas *after* inner buffers and RC/CS drops so inner values are released first.
        for l in 0..self.mf.locals.len() {
            if self.used[l] && self.is_arena[l] {
                drops.push(format!("arena:{}", self.place_name(l)));
            }
        }
        }
        if self.track_res_slots() && !self.uw_opts.is_empty() {
            let uw_opts = std::mem::take(&mut self.uw_opts);
            self.cg.uw_opts.insert(self.fi, uw_opts);
        }
        if self.track_res_slots() && !self.uw_regs.is_empty() {
            let uw_regs = std::mem::take(&mut self.uw_regs);
            self.cg.uw_regs.insert(self.fi, uw_regs);
        }
        if self.sm {
            return Done { body: self.body, has_goto: false, has_musttail: false, has_loop, sm: true, decls, resumes: self.resumes, direct_resumes: self.direct, drops, hs };
        }
        let plain_drops = if self.has_musttail || !self.track_res_slots() { Vec::new() } else { drops };
        let mut dropped: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
        for d in &plain_drops {
            crate::cgen::add_drop_vars(d, &mut dropped);
        }
        // A plain function declares its non-dropped locals here, grouped by C type; dropped locals move to `<cn>_pframe` in `assemble`.
        let mut pframe_decls: Vec<(Ty, String)> = Vec::new();
        let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut unread = Vec::new();
        for (ty, name) in &decls {
            let base = name.split(' ').next().unwrap_or(name);
            if dropped.contains(base) {
                pframe_decls.push((ty.clone(), name.clone()));
                continue;
            }
            let c = self.cg.cty(ty).unwrap_or_default();
            let read = base.strip_prefix('t').and_then(|n| n.parse::<usize>().ok()).map_or(true, |l| l >= self.mf.locals.len() || self.read[l]);
            // An owned buffer or counted value reads as empty until it is set: a `Drop` of a local that was never set frees nothing.
            // Unread `bool` temporaries also get `= false` so `(void)tN` below never loads an indeterminate `_Bool` byte under Clang `-O0 -fsanitize=undefined`.
            let zero = self.cg.zero_init(ty);
            let init = if self.manages(ty) {
                format!(" = {}", zero)
            } else if !read && c == "bool" {
                " = false".to_string()
            } else {
                String::new()
            };
            groups.entry(c).or_default().push(format!("{}{}", name, init));
            if !read {
                unread.push(base.to_string());
            }
        }
        let mut out = String::new();
        for (c, names) in &groups {
            let ptrs = c.bytes().rev().take_while(|&b| b == b'*').count();
            if ptrs > 0 {
                let base = &c[..c.len() - ptrs];
                let stars = &c[c.len() - ptrs..];
                let decl_list: Vec<String> = names.iter().map(|n| format!("{stars}{n}")).collect();
                out.push_str(&format!("{base} {};\n", decl_list.join(", ")));
            } else {
                out.push_str(&format!("{} {};\n", c, names.join(", ")));
            }
        }
        for fo in self.own_flags.iter().flatten() {
            if !dropped.contains(fo.as_str()) {
                out.push_str(&format!("{} = 0;\n(void){};\n", fo, fo));
            }
        }
        if !unread.is_empty() {
            out.push_str(&format!("{};\n", unread.iter().map(|n| format!("(void){}", n)).collect::<Vec<_>>().join(", ")));
        }
        out.push_str(&self.body);
        Done { body: out, has_goto: self.tail_used, has_musttail: self.has_musttail, has_loop, sm: false, decls: pframe_decls, resumes: Vec::new(), direct_resumes: Vec::new(), drops: plain_drops, hs }
    }

    /// The variant a `Switch` arm proves, for the block it leads to; carried along paths where all reachable predecessors agree
    /// (meet/intersection). A `Payload` read needs it (the union member is named by the variant). The default arm is the one variant
    /// no other arm names, when there is exactly one.
    fn compute_known(&mut self, reach: &[bool]) {
        let mf = self.mf;
        let nb = mf.blocks.len();
        let mut known_in: Vec<Option<HashMap<usize, String>>> = vec![None; nb];
        if nb > 0 && reach[0] {
            known_in[0] = Some(HashMap::new());
        }
        let merge = |slot: &mut Option<HashMap<usize, String>>, incoming: HashMap<usize, String>| -> bool {
            match slot {
                None => {
                    *slot = Some(incoming);
                    true
                }
                Some(cur) => {
                    let before = cur.len();
                    cur.retain(|k, v| incoming.get(k) == Some(v));
                    cur.len() != before
                }
            }
        };
        for _ in 0..nb.min(64) + 1 {
            let mut changed = false;
            for (b, bl) in mf.blocks.iter().enumerate() {
                if !reach[b] {
                    continue;
                }
                let Some(mut at_end) = known_in[b].clone() else { continue };
                for st in &bl.stmts {
                    if self.is_view_clear(st) {
                        continue;
                    }
                    match &st.kind {
                        m::StmtKind::Assign(d, _) | m::StmtKind::Mutate { dest: d, .. } => {
                            at_end.remove(d);
                        }
                        _ => {}
                    }
                }
                if let m::Terminator::Call { dest, .. } | m::Terminator::Suspend { dest, .. } = &bl.term {
                    at_end.remove(dest);
                }
                match &bl.term {
                    m::Terminator::Switch { scrut, arms } => {
                        let st = self.cg.shallow(&self.vt[*scrut].clone());
                        let names = variant_names(self.cg, &st);
                        let named: Vec<&String> = arms.iter().filter_map(|(a, _)| a.as_ref()).collect();
                        let rest: Vec<&String> = names.as_ref().map_or_else(Vec::new, |ns| ns.iter().filter(|n| !named.contains(n)).collect());
                        for (arm, tgt) in arms {
                            let v = match arm {
                                Some(v) => Some(v.clone()),
                                None if rest.len() == 1 => Some(rest[0].clone()),
                                None => None,
                            };
                            let mut k = at_end.clone();
                            if let Some(v) = v {
                                k.insert(*scrut, v);
                            }
                            if merge(&mut known_in[*tgt], k) {
                                changed = true;
                            }
                        }
                    }
                    t => {
                        for tgt in t.successors() {
                            if merge(&mut known_in[tgt], at_end.clone()) {
                                changed = true;
                            }
                        }
                    }
                }
            }
            if !changed {
                break;
            }
        }
        self.known = known_in.into_iter().map(|o| o.unwrap_or_default()).collect();
    }

    // ----- blocks -----

    fn block(&mut self, b: usize, switch: Option<&IntegerSwitch>) {
        let mf = self.mf;
        let bl = &mf.blocks[b];
        let rc_after = self.block_rc_liveness(b);
        let mut skip_drop: Option<usize> = None;
        for (i, st) in bl.stmts.iter().enumerate() {
            if skip_drop == Some(i) {
                continue;
            }
            if self.is_view_clear(st) {
                if st.ticks > 0 {
                    self.dir(st.line);
                    self.tick(st.ticks);
                }
                continue;
            }
            self.dir(st.line);
            self.tick(st.ticks);
            if switch.is_some() && i + 1 == bl.stmts.len() {
                // The switch reads the key directly, with the comparison's ticks.
                continue;
            }
            // A check and the plain operation it guards, side by side, are the AST emitter's one statement (`{ r_; if (overflow) fail; t = r_; }`):
            // one overflow test and one operation for gcc to compile instead of two (fewer bytes, and the same text the AST emitter writes).
            if let (m::StmtKind::Check(c @ m::Check::Overflow { .. }), Some(next)) = (&st.kind, bl.stmts.get(i + 1)) {
                if self.fuse(c, next) {
                    skip_drop = Some(i + 1);
                    if !self.bad {
                        let def = stmt_def(&next.kind);
                        for &l in &self.rc_locals.clone() {
                            if !self.has_drop_flag[l] && (self.rc_bit(&rc_after[i], l) || def == Some(l)) && !self.rc_bit(&rc_after[i + 2], l) {
                                self.release_implicit_rc(l);
                            }
                        }
                    }
                    continue;
                }
            }
            // `spawn f(..)` and the drop of its handle right after (the spawn statement): the handle is detached at once.
            if let (m::StmtKind::Assign(d, m::Rvalue::Spawn { .. }), Some(next)) = (&st.kind, bl.stmts.get(i + 1)) {
                if next.kind == m::StmtKind::Drop(*d) {
                    skip_drop = Some(i + 1);
                    self.stmt(b, i, st, true, &rc_after[i], &rc_after[i + 2]);
                    continue;
                }
            }
            self.stmt(b, i, st, false, &rc_after[i], &rc_after[i + 1]);
        }
        self.dir(bl.line);
        let term_ticks = match &bl.term {
            m::Terminator::Suspend { kind: m::SuspendKind::Send | m::SuspendKind::Recv | m::SuspendKind::Join | m::SuspendKind::Race | m::SuspendKind::Io | m::SuspendKind::Select, .. } if bl.ticks > 0 => {
                bl.ticks - 1
            }
            _ => bl.ticks,
        };
        self.tick(term_ticks);
        let live = &rc_after[bl.stmts.len()];
        if let Some(plan) = switch {
            self.cur_pos = (b, None);
            self.moved_here.clear();
            let key = self.local(plan.key, false);
            self.push(&format!("switch ({key}) {{"));
            let mut ticks = 0usize;
            for &(n, target, comparison) in &plan.arms {
                if comparison != b {
                    let next = &mf.blocks[comparison];
                    ticks += usize::from(next.stmts[0].ticks) + usize::from(next.ticks);
                }
                self.push(&format!("case {n}:"));
                if self.ticks && ticks != 0 { self.push(&format!("rt_tick({ticks});")); }
                let drops = self.rc_edge_drops(live, target);
                let jump = self.goto(target);
                self.push(&format!("{drops}{jump}"));
            }
            self.push("default:");
            if self.ticks && ticks != 0 { self.push(&format!("rt_tick({ticks});")); }
            let drops = self.rc_edge_drops(live, plan.default);
            let jump = self.goto(plan.default);
            self.push(&format!("{drops}{jump} }}"));
        } else {
            self.term(b, bl, live);
        }
    }

    fn stmt(&mut self, b: usize, si: usize, st: &m::Stmt, detach: bool, live_before: &[u64], live_after: &[u64]) {
        self.moved.clear();
        self.moved_here.clear();
        self.cur_pos = (b, Some(si));
        self.stmt_inner(b, si, st, detach);
        self.flush_moves(false);
        if !self.bad {
            let def = stmt_def(&st.kind);
            for i in 0..self.rc_locals.len() {
                let l = self.rc_locals[i];
                if !self.has_drop_flag[l] && !self.moved_here.contains(&l) && (self.rc_bit(live_before, l) || def == Some(l)) && !self.rc_bit(live_after, l) {
                    self.release_implicit_rc(l);
                }
            }
        }
    }

    fn stmt_inner(&mut self, b: usize, si: usize, st: &m::Stmt, detach: bool) {
        let line = st.line;
        match &st.kind {
            m::StmtKind::Assign(d, r) => self.assign(b, si, *d, r, line, detach),
            m::StmtKind::SetPath { local, path, value } => {
                let Some(lt) = self.lty(*local, line) else {
                    return;
                };
                let Some(pt) = self.path_ty(*local, path) else { return };
                let ft = self.resolve(&pt).unwrap_or_else(|| self.zonk_ty(&pt));
                if let Ty::Cell(x) = ft {
                    // Lane 892: `Cell.set` (the AST emitter's `set` arm): a fresh box, linked into the arena that owns the box it replaces, then `set = 1`.
                    let inner = self.resolve(&x).unwrap_or_else(|| self.zonk_ty(&x));
                    let Ok(ct) = self.cg.cty(&inner) else {
                        self.refuse("fn:cell-type", line);
                        return;
                    };
                    self.cg.uses_cell = true;
                    let Some(v) = (if self.is_pin_cs(&inner) {
                        let v = self.operand(value, Some(&inner), line);
                        if let Some(ref v) = v {
                            let pin = self.pin_cs_code(&inner, v);
                            if !pin.is_empty() {
                                self.push(&pin);
                            }
                        }
                        v
                    } else {
                        self.ensure_owned_operand(b, Some(si), value, Some(&inner), line)
                    }) else { return };
                    let base = self.local(*local, true);
                    let place = self.field_lvalue(&base, &lt, path);
                    self.assume_nodes_for(&place);
                    self.read[*local] = true;
                    let df = if self.cg.is_rc(&inner) {
                        self.cg.ph('X', inner.clone())
                    } else if self.owns_outside_nodes(&inner, &mut Vec::new()) || (!self.cg.is_rc(&inner) && self.cg.has_chan(&inner)) {
                        let Ok(h) = self.cg.helper('C', &inner) else {
                            self.refuse("fn:cell-type", line);
                            return;
                        };
                        h
                    } else {
                        "NULL".to_string()
                    };
                    self.push(&format!("{{ {ct}* p_ = ({ct}*)rt_cell_box({place}.v, sizeof({ct}), {df}); *p_ = {v}; {place}.v = p_; {place}.set = 1; }}"));
                    return;
                }
                if !self.manages(&lt) && self.is_pin_cs(&ft) {
                    let Some(v) = self.operand(value, Some(&ft), line) else { return };
                    let pin = self.pin_cs_code(&ft, &v);
                    if !pin.is_empty() {
                        self.push(&pin);
                    }
                    let base = self.local(*local, true);
                    let place = self.field_lvalue(&base, &lt, path);
                    self.assume_nodes_for(&place);
                    self.read[*local] = true;
                    self.push(&format!("{} = {};", place, v));
                    return;
                }
                let manages_ft = self.manages(&ft);
                let v = if manages_ft {
                    let Some(v) = self.ensure_owned_operand(b, Some(si), value, Some(&ft), line) else { return };
                    v
                } else {
                    let Some(v) = self.operand(value, Some(&ft), line) else { return };
                    v
                };
                let base = self.local(*local, true);
                let place = self.field_lvalue(&base, &lt, path);
                self.assume_nodes_for(&place);
                // A write into a field reads the record too (a write-only record would be an unused set variable otherwise).
                self.read[*local] = true;
                if manages_ft {
                    let tv = self.scratch(ft.clone());
                    self.push(&format!("{tv} = {v};"));
                    let free = self.free_code(&ft, &place);
                    self.push(&free);
                    self.push(&format!("{place} = {tv};"));
                } else {
                    self.push(&format!("{} = {};", place, v));
                }
            }
            m::StmtKind::Mutate { dest, local, path, name, args, checked } => {
                self.mutate(b, *dest, *local, path, name, args, *checked, line);
                self.emit_own_set(*dest, "1");
            }
            m::StmtKind::Check(c) => self.check(c, line),
            m::StmtKind::Drop(l) => self.drop_local(*l, line),
            // Lane 892 / B-2157: the end of an `arena` block frees the arena and every box and record charged to it (`rt_arena_free`).
            // In a state machine, clear the frame field so `frame_release` (`fN_drop`) never double-frees.
            m::StmtKind::ArenaEnd(l) => {
                let p = self.local(*l, false);
                if self.track_res_slots() {
                    self.push(&format!("if ({p} != 0) {{ rt_arena_free({p}); {p} = 0; }}"));
                } else {
                    self.push(&format!("rt_arena_free({});", p));
                }
            }
        }
    }

    /// Emits `check` and `next` as one statement when `next` is the unchecked operation the check guards; false (nothing emitted) otherwise.
    fn fuse(&mut self, check: &m::Check, next: &m::Stmt) -> bool {
        let m::Check::Overflow { op, ty, l, r } = check else { return false };
        let m::StmtKind::Assign(d, rv) = &next.kind else { return false };
        let same = |a: &m::Operand, b: &m::Operand| match (a, b) {
            (m::Operand::Copy(x) | m::Operand::Move(x), m::Operand::Copy(y) | m::Operand::Move(y)) => x == y,
            (m::Operand::Const(x), m::Operand::Const(y)) => x == y,
            _ => false,
        };
        let ok = match (rv, r) {
            (m::Rvalue::Bin { op: op2, ty: ty2, l: l2, r: r2, checked: false }, Some(r)) => op2 == op && ty2 == ty && same(l, l2) && same(r, r2),
            (m::Rvalue::Neg(ty2, o2, false), None) => ty2 == ty && same(l, o2),
            _ => false,
        };
        if !ok || *ty == IntTy::Float || matches!(op, BinOp::Shl | BinOp::Shr | BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor) {
            return false;
        }
        // The divisor literal zero draws gcc's constant-division warning in the dead division: left to the two-statement form.
        if matches!(r, Some(m::Operand::Const(m::Const::Int(0)))) {
            return false;
        }
        let line = next.line;
        let Some(dt) = self.lty(*d, line) else { return true };
        if !matches!(dt, Ty::Int(_)) {
            return false;
        }
        let want = Ty::Int(*ty);
        let Some(a) = self.operand(l, Some(&want), line) else { return true };
        let b = match r {
            Some(r) => match self.operand(r, Some(&want), line) {
                Some(b) => Some(b),
                None => return true,
            },
            None => None,
        };
        let _ = dt;
        let dn = self.local(*d, true);
        let ct = c_int_type(*ty);
        self.tick(next.ticks);
        let text = match (op, b) {
            (_, None) => format!("{{ {ct} r_; {} {dn} = r_; }}", ovf_stmt(&format!("__builtin_sub_overflow(({ct})0, ({a}), &r_)"))),
            (BinOp::Add, Some(b)) => format!("{{ {ct} r_; {} {dn} = r_; }}", ovf_stmt(&format!("__builtin_add_overflow({a}, {b}, &r_)"))),
            (BinOp::Sub, Some(b)) => format!("{{ {ct} r_; {} {dn} = r_; }}", ovf_stmt(&format!("__builtin_sub_overflow({a}, {b}, &r_)"))),
            (BinOp::Mul, Some(b)) => format!("{{ {ct} r_; {} {dn} = r_; }}", ovf_stmt(&format!("__builtin_mul_overflow({a}, {b}, &r_)"))),
            (BinOp::Div, Some(b)) => format!("{{ {} {dn} = ({ct})({a} / {b}); }}", div_guard(*ty, &a, &b)),
            (BinOp::Rem, Some(b)) => format!("{{ {} {dn} = ({ct})({a} % {b}); }}", div_guard(*ty, &a, &b)),
            _ => return false,
        };
        self.push(&text);
        true
    }

    fn check(&mut self, c: &m::Check, line: u32) {
        match c {
            // The Bytes builtins that follow call the checked runtime functions (`rt_bytes_get` tests its own range), so the check is made
            // there, at MIR-O0 where the check stands and at MIR-O1 where the range pass proved it away (the runtime's test is then redundant, not wrong).
            m::Check::Bounds { op: m::BoundsOp::Get, buf, idx, n: None } => {
                if let Some(bt) = self.operand_ty(buf, line) {
                    if matches!(self.cg.shallow(&bt), Ty::Vec(_)) {
                        if let (Some(bp), Some(ix)) = (self.operand(buf, None, line), self.operand(idx, Some(&Ty::Int(IntTy::Int)), line)) {
                            let iv = self.scratch(Ty::Int(IntTy::Int));
                            self.push(&format!("{iv} = {ix};"));
                            self.push(&format!("if ((uint64_t){iv} >= (uint64_t){bp}.len) rt_vec_oob(\"Vec\", {bp}.len, {iv});"));
                        }
                    }
                }
            }
            m::Check::Bounds { .. } => {}
            m::Check::Overflow { op, ty, l, r } => {
                if *ty == IntTy::Float {
                    return;
                }
                if *op == BinOp::Add
                    && (self.operand_ty(l, line) == Some(Ty::Str) || r.as_ref().is_some_and(|o| self.operand_ty(o, line) == Some(Ty::Str)))
                {
                    return;
                }
                let want = Ty::Int(*ty);
                let Some(a) = self.operand(l, Some(&want), line) else { return };
                let b = match r {
                    Some(r) => match self.operand(r, Some(&want), line) {
                        Some(b) => Some(b),
                        None => return,
                    },
                    None => None,
                };
                let ct = c_int_type(*ty);
                let text = match (op, b) {
                    (_, None) => format!("{{ {ct} r_; {} }}", ovf_stmt(&format!("__builtin_sub_overflow(({ct})0, ({a}), &r_)"))),
                    (BinOp::Add, Some(b)) => format!("{{ {ct} r_; {} }}", ovf_stmt(&format!("__builtin_add_overflow({a}, {b}, &r_)"))),
                    (BinOp::Sub, Some(b)) => format!("{{ {ct} r_; {} }}", ovf_stmt(&format!("__builtin_sub_overflow({a}, {b}, &r_)"))),
                    (BinOp::Mul, Some(b)) => format!("{{ {ct} r_; {} }}", ovf_stmt(&format!("__builtin_mul_overflow({a}, {b}, &r_)"))),
                    (BinOp::Div | BinOp::Rem, Some(b)) => div_guard(*ty, &a, &b),
                    (BinOp::Shl | BinOp::Shr, Some(b)) => {
                        let bits = ty.bits();
                        format!("{{ int64_t c_ = (int64_t)({b}); if (c_ < 0 || c_ >= {bits}) rt_fail_s(\"shift out of range\"); }}")
                    }
                    (_, Some(_)) => String::new(),
                };
                if !text.is_empty() {
                    self.push(&text);
                }
            }
        }
    }

    fn assign(&mut self, b: usize, si: usize, d: usize, r: &m::Rvalue, line: u32, detach: bool) {
        // `_d = take_var _l`: `_d` stands for the address of `_l` and only the call that takes `_d` as its `var` argument reads it.
        if let m::Rvalue::TakeVar(l) = r {
            if self.lty(*l, line).is_some() {
                self.addr[d] = Some(*l);
            }
            return;
        }
        match r {
            m::Rvalue::Invalid(_) => {
                self.refuse(rvalue_form(r).0, line);
                return;
            }
            m::Rvalue::Builtin { name, .. }
                if !SUPPORTED_BUILTINS.contains(&name.as_str())
                    && !name.starts_with("__select_poll_")
                    && !name.starts_with("__select_take_")
                    && !name.starts_with("__rt_ctx_")
                    && !name.starts_with("__rt_drain_")
                    && !name.starts_with("__syncx_") =>
            {
                self.refuse(format!("builtin:{}", name), line);
                return;
            }
            _ => {}
        }
        let Some(dt) = self.lty(d, line) else { return };
        let rhs_own = self.rvalue_own_expr(b, si, d, r);
        let overwrite_var = !self.bad && (self.needs_var_overwrite_release(d, &dt) || self.needs_borrow_owner_overwrite_release(b, d, &dt));
        let overwrite_rc = !self.bad && !overwrite_var && self.needs_rc_overwrite_release(b, d);
        let dn_real = self.local(d, true);
        let dn = if overwrite_var || overwrite_rc { self.scratch(dt.clone()) } else { dn_real.clone() };
        match r {
            m::Rvalue::Use(o) => {
                let owns_buf = self.owns(&dt, &mut Vec::new());
                let take_rc = (self.rc_own[d] || self.var_param[d]) && self.is_rc(&dt);
                let take_owned = if self.var_param[d] {
                    owns_buf || take_rc
                } else if owns_buf {
                    match o {
                        m::Operand::Copy(x) => !self.copy_is_borrow(d, *x) && self.prov[d] != Prov::Borrowed,
                        m::Operand::Move(_) => self.prov[d] == Prov::Owned,
                        m::Operand::Const(_) => false,
                    }
                } else {
                    take_rc
                };
                let v = if take_owned {
                    self.ensure_owned_operand(b, Some(si), o, Some(&dt), line)
                } else {
                    self.operand(o, Some(&dt), line)
                };
                if let Some(v) = v {
                    let src_pair = match o {
                        m::Operand::Copy(x) | m::Operand::Move(x) => self.lty(*x, line),
                        _ => None,
                    };
                    if let (Ty::Syncx(dn_ty, _), Some(Ty::Syncx(sn_ty, _))) = (self.cg.shallow(&dt), src_pair.as_ref().map(|t| self.cg.shallow(t))) {
                        if matches!(sn_ty.as_str(), "WatchPair" | "OneshotPair" | "BroadcastPair")
                            && (dn_ty.ends_with("Tx") || dn_ty.ends_with("Rx"))
                        {
                            let idx = if dn_ty.ends_with("Tx") { 0 } else { 1 };
                            self.push(&format!("{} = {}.f_{};", dn, v, idx));
                        } else {
                            self.push(&format!("{} = {};", dn, v));
                        }
                    } else {
                        self.push(&format!("{} = {};", dn, v));
                    }
                    if owns_buf && !take_owned && take_rc {
                        let need_retain = match o {
                            m::Operand::Copy(_) => true,
                            m::Operand::Move(x) => !self.moved.contains(x),
                            m::Operand::Const(_) => false,
                        };
                        if need_retain {
                            let r = self.retain_code(&dt, &dn);
                            if !r.is_empty() {
                                self.push(&r);
                            }
                        }
                    }
                }
            }
            m::Rvalue::Bin { op, ty, l, r, checked } => self.bin(&dn, *op, *ty, l, r, *checked, line),
            m::Rvalue::Neg(ty, o, checked) => {
                let want = num_ty(*ty);
                let Some(a) = self.operand(o, Some(&want), line) else { return };
                if *ty == IntTy::Float {
                    self.push(&format!("{} = -({});", dn, a));
                } else if *checked {
                    let ct = c_int_type(*ty);
                    self.push(&format!("{{ {ct} r_; {} {dn} = r_; }}", ovf_stmt(&format!("__builtin_sub_overflow(({ct})0, ({a}), &r_)"))));
                } else {
                    self.push(&format!("{} = ({})(0ULL - (uint64_t)({}));", dn, c_int_type(*ty), a));
                }
            }
            m::Rvalue::Not(o) => {
                if let Some(a) = self.operand(o, Some(&Ty::Bool), line) {
                    self.push(&format!("{} = !{};", dn, a));
                }
            }
            m::Rvalue::BitNot(ty, o) => {
                if let Some(a) = self.operand(o, Some(&Ty::Int(*ty)), line) {
                    self.push(&format!("{} = ({})(~({}));", dn, c_int_type(*ty), a));
                }
            }
            m::Rvalue::Field(o, f) => {
                let (m::Operand::Copy(l) | m::Operand::Move(l)) = o else {
                    let Some(base) = self.operand(o, None, line) else { return };
                    let zero = self.cg.zero_init(&dt);
                    self.push(&format!("(void){base}; rt_fail_s(\"field read of a constant\"); {dn} = {zero};"));
                    return;
                };
                let Some(rt) = self.lty(*l, line) else { return };
                // `operand` records a `Move` of an owner (and refuses one whose class or provenance it cannot follow).
                let Some(base) = self.operand(o, None, line) else { return };
                let is_node_or_niche = self.is_node(&rt) || self.is_niche(&rt);
                let facc = if self.is_node(&rt) {
                    self.assume_nodes_for(&base);
                    format!("(*{base}).f_{f}")
                } else {
                    format!("{base}.f_{f}")
                };
                let mut cloned_for_var = false;
                if self.var_param[d] && self.owns(&dt, &mut Vec::new()) {
                    let took = matches!(o, m::Operand::Copy(_)) && self.take_outs.contains(&(b, si));
                    if !took {
                        self.clone_into(&dt, &facc, &dn);
                        cloned_for_var = true;
                    } else {
                        match self.prov[*l] {
                            Prov::Owned => self.push(&format!("{dn} = {facc};")),
                            Prov::Mixed => {
                                if let Some(fo) = self.own_flags[*l].clone() {
                                    let mut r = self.retain_code(&dt, &dn);
                                    if !r.is_empty() {
                                        r = format!(" {r}");
                                    }
                                    self.push(&format!("if ({fo}) {{ {dn} = {facc};{r} }} else {{ "));
                                    let mut cl = String::new();
                                    self.clone_code(&dt, &facc, &dn, &mut cl);
                                    self.push(&format!("{cl}}}"));
                                    cloned_for_var = true;
                                } else {
                                    self.clone_into(&dt, &facc, &dn);
                                    cloned_for_var = true;
                                }
                            }
                            Prov::Borrowed | Prov::None => {
                                self.clone_into(&dt, &facc, &dn);
                                cloned_for_var = true;
                            }
                        }
                    }
                } else {
                    self.push(&format!("{dn} = {facc};"));
                }
                if !cloned_for_var && (self.rc_own[d] || self.var_param[d]) && self.is_rc(&dt) {
                    let r = self.retain_code(&dt, &dn);
                    if !r.is_empty() {
                        self.push(&r);
                    }
                }
                if matches!(o, m::Operand::Copy(_)) && self.take_outs.contains(&(b, si)) && self.owns(&dt, &mut Vec::new()) {
                    let clear = self.clear_outside_nodes_code(&dt, &facc);
                    match self.prov[*l] {
                        Prov::Owned => {
                            if !clear.is_empty() {
                                self.push(&clear);
                            }
                        }
                        Prov::Mixed => {
                            if let Some(fo) = self.own_flags[*l].clone() {
                                if !clear.is_empty() {
                                    self.push(&format!("if ({fo}) {{ {clear} }}"));
                                }
                                if let Some((_, shadow)) = self.own_shadows[*l].clone() {
                                    let sfacc = facc.replacen(&self.place_name(*l), &shadow, 1);
                                    let sclear = self.clear_outside_nodes_code(&dt, &sfacc);
                                    if !sclear.is_empty() {
                                        self.push(&format!("if ({fo}) {{ {sclear} }}"));
                                    }
                                }
                            }
                        }
                        Prov::Borrowed | Prov::None => {}
                    }
                }
                if is_node_or_niche && matches!(o, m::Operand::Move(_)) && self.owns(&dt, &mut Vec::new()) {
                    let clear = self.clear_outside_nodes_code(&dt, &facc);
                    match self.prov[d] {
                        Prov::Owned => {
                            if !clear.is_empty() {
                                self.push(&clear);
                            }
                        }
                        Prov::Mixed => {
                            if let Some(fo) = self.own_flags[*l].clone() {
                                if !clear.is_empty() {
                                    self.push(&format!("if ({fo}) {{ {clear} }}"));
                                }
                                if let Some((_, shadow)) = self.own_shadows[*l].clone() {
                                    let sfacc = facc.replacen(&self.place_name(*l), &shadow, 1);
                                    let sclear = self.clear_outside_nodes_code(&dt, &sfacc);
                                    if !sclear.is_empty() {
                                        self.push(&format!("if ({fo}) {{ {sclear} }}"));
                                    }
                                }
                            }
                        }
                        Prov::Borrowed | Prov::None => {}
                    }
                }
                // `field move` out of an owned record temporary (`mk().k`): for a regular record, the field goes to the destination and the
                // rest of the record is freed here; for a counted node, `has_drop_flag` moves release immediately when non-borrowing, while
                // implicit temporaries let `rc_live_after` keep the node alive across any buffer borrow.
                if matches!(o, m::Operand::Move(_)) && self.moved.contains(l) {
                    self.moved.retain(|x| x != l);
                    if is_node_or_niche {
                        if self.has_drop_flag[*l] && (!self.owns(&dt, &mut Vec::new()) || self.prov[d] == Prov::Owned) {
                            let rel = self.release_rc_code(&rt, &base);
                            if !rel.is_empty() {
                                self.push(&rel);
                            }
                            self.moved_here.push(*l);
                        }
                    } else if self.prov[*l] == Prov::Mixed {
                        if let Some(fo) = self.own_flags[*l].clone() {
                            let clear_f = if self.owns(&dt, &mut Vec::new()) {
                                let mut cl = self.clear_outside_nodes_code(&dt, &facc);
                                if !cl.is_empty() {
                                    cl.push(' ');
                                }
                                cl
                            } else {
                                String::new()
                            };
                            let c = self.free_code(&rt, &base);
                            let shadow_clear = self.own_shadows[*l].as_ref().map(|(_, s)| format!(" memset(&{s}, 0, sizeof {s});")).unwrap_or_default();
                            self.push(&format!("if ({fo}) {{ {clear_f}{c}{shadow_clear} {fo} = 0; }}"));
                            if self.rc_own[*l] && self.is_rc(&rt) {
                                let rc = self.release_rc_code(&rt, &base);
                                self.push(&format!("if (!({fo})) {{ {rc} }}"));
                            }
                        }
                    } else {
                        if self.owns_outside(&dt) {
                            let cl = self.clear_outside_nodes_code(&dt, &facc);
                            if !cl.is_empty() {
                                self.push(&cl);
                            }
                        }
                        let c = self.free_code(&rt, &base);
                        self.push(&c);
                    }
                }
            }
            m::Rvalue::Record { name, fields } => {
                let rty = Ty::Named(name.clone());
                let Ok(ct) = self.cg.cty(&rty) else {
                    self.refuse("fn:type", line);
                    return;
                };
                let node = self.is_node(&rty);
                let is_res = self.cg.types.get(name).is_some_and(|i| i.resource);
                let decl: Vec<(String, Ty)> = self.cg.types.get(name).map(|i| i.fields.clone()).unwrap_or_default();
                // Lane 892: a `Cell` field is a box made here (`rt_alloc`, holding the given value or empty), which the ArenaCharge that takes this
                // record links into its arena (`new_in`, as the AST emitter's `rt_cell_box_in`). A record with a cell that no charge takes is refused.
                let cells: Vec<(String, Ty)> = decl.iter().filter_map(|(f, t)| match self.cg.shallow(t) {
                    Ty::Cell(x) => Some((f.clone(), *x)),
                    _ => None,
                }).collect();
                if !cells.is_empty() && !self.is_arena_value(d) {
                    self.refuse("fn:cell-record", line);
                    return;
                }
                if node {
                    let cn = self.cg.type_cn(name).to_string();
                    self.push(&format!("{dn} = ({ct})rt_node_new(sizeof(S_{cn}), &rtd_S_{cn});"));
                    for (f, o) in fields {
                        let want = decl.iter().find(|(n, _)| n == f).map(|(_, t)| t.clone());
                        let Some(v) = self.ensure_owned_operand(b, Some(si), o, want.as_ref(), line) else { return };
                        self.push(&format!("(*{dn}).f_{f} = {v};"));
                    }
                    if is_res {
                        self.push(&format!("(*{dn}).f_rt_serial = ++rt_serial_ctr;"));
                    }
                } else {
                    let mut inits = Vec::new();
                    let mut given: Vec<(String, String)> = Vec::new();
                    let rty_manages = self.manages(&rty);
                    for (f, o) in fields {
                        if let Some((_, inner)) = cells.iter().find(|(g, _)| g == f) {
                            let inner = self.resolve(inner).unwrap_or_else(|| self.zonk_ty(inner));
                            let Some(v) = (if self.is_pin_cs(&inner) {
                                let v = self.operand(o, Some(&inner), line);
                                if let Some(ref v) = v {
                                    let pin = self.pin_cs_code(&inner, v);
                                    if !pin.is_empty() {
                                        self.push(&pin);
                                    }
                                }
                                v
                            } else {
                                self.ensure_owned_operand(b, Some(si), o, Some(&inner), line)
                            }) else { return };
                            given.push((f.clone(), v));
                            continue;
                        }
                        let want = decl.iter().find(|(n, _)| n == f).map(|(_, t)| t.clone());
                        let pin_cs = !rty_manages && want.as_ref().is_some_and(|w| self.is_pin_cs(w));
                        let Some(v) = (if pin_cs {
                            let v = self.operand(o, want.as_ref(), line);
                            if let Some(ref v) = v {
                                let pin = self.pin_cs_code(want.as_ref().unwrap(), v);
                                if !pin.is_empty() {
                                    self.push(&pin);
                                }
                            }
                            v
                        } else {
                            self.ensure_owned_operand(b, Some(si), o, want.as_ref(), line)
                        }) else { return };
                        inits.push(format!(".f_{} = {}", f, v));
                    }
                    if inits.is_empty() {
                        self.push(&format!("memset(&{dn}, 0, sizeof {dn});"));
                    } else {
                        self.push(&format!("{dn} = ({ct}){{ {} }};", inits.join(", ")));
                    }
                    if is_res {
                        self.push(&format!("{dn}.f_rt_serial = ++rt_serial_ctr;"));
                    }
                    for (f, inner) in &cells {
                        let inner = self.resolve(inner).unwrap_or_else(|| self.zonk_ty(inner));
                        if self.cg.cty(&inner).is_err() {
                            self.refuse("fn:type", line);
                            return;
                        }
                        self.cg.uses_cell = true;
                        let val_slot = match given.iter().find(|(g, _)| g == f) {
                            Some((_, v)) => {
                                let sv = self.scratch(inner.clone());
                                self.push(&format!("{sv} = {v};"));
                                if self.owns(&inner, &mut Vec::new()) || self.is_rc(&inner) {
                                    self.extra_drops.push((inner.clone(), sv.clone()));
                                }
                                Some(sv)
                            }
                            None => None,
                        };
                        self.pending_cells.entry(d).or_default().push((f.clone(), inner, val_slot));
                    }
                }
            }
            m::Rvalue::CellGet(o) => {
                // Lane 892: `Cell.get` (the AST emitter's `get`): reading a cell that was never set is a run-time error (DECISIONS 24.1).
                if let Some(c) = self.operand(o, None, line) {
                    self.push(&format!("if (!{c}.set) rt_fail_s(\"Cell read before it is set\");"));
                    if self.var_param[d] && self.owns(&dt, &mut Vec::new()) {
                        self.clone_into(&dt, &format!("*{c}.v"), &dn);
                    } else {
                        self.push(&format!("{dn} = *{c}.v;"));
                        if (self.rc_own[d] || self.var_param[d]) && self.is_rc(&dt) {
                            let r = self.retain_code(&dt, &dn);
                            if !r.is_empty() {
                                self.push(&r);
                            }
                        }
                    }
                }
            }
            m::Rvalue::NewArena { budget } => self.new_arena(d, &dn, budget.as_ref(), line),
            m::Rvalue::ArenaCharge { plan, arena, value } => self.arena_charge(b, si, &dn, plan, arena, value, line),
            m::Rvalue::Variant { ty, name, args } => {
                let is_syncx = matches!(ty.as_str(), "OnceAcquire" | "PoolAcquire" | "SfOutcome") && !self.cg.types.contains_key(ty);
                let rty = if is_syncx { dt.clone() } else { Ty::Named(ty.clone()) };
                let Ok(ct) = self.cg.cty(&rty) else {
                    self.refuse("fn:type", line);
                    return;
                };
                let (vi, ptys) = if let Ty::Syncx(ref sn, ref sargs) = rty {
                    let vars = syncx_enum_variants_c(sn, sargs);
                    let Some(vi) = vars.iter().position(|(n, _)| n == name) else {
                        self.refuse(format!("rvalue:Variant:{}", ty), line);
                        return;
                    };
                    (vi, vars[vi].1.clone())
                } else {
                    let Some((vi, ptys)) = self.cg.types.get(ty).and_then(|i| i.variants.iter().position(|(n, _)| n == name).map(|vi| (vi, i.variants[vi].1.clone()))) else {
                        self.refuse(format!("rvalue:Variant:{}", ty), line);
                        return;
                    };
                    (vi, ptys)
                };
                if self.cg.borrowed_ports.contains_key(ty) {
                    let Some(v) = self.operand(&args[0], ptys.first(), line) else { return };
                    let cn = self.cg.type_cn(ty);
                    self.push(&format!("{dn}.data = (void*)&{v}; {dn}.vt = &cm_vt_{cn}_{vi};"));
                    return;
                }
                let rty_manages = self.manages(&rty);
                if self.is_node(&rty) {
                    let cn = self.cg.type_cn(ty).to_string();
                    if ptys.is_empty() {
                        self.push(&format!("{dn} = &rtn_S_{cn}_{vi};"));
                    } else {
                        self.push(&format!("{dn} = ({ct})rt_node_new(sizeof(S_{cn}), &rtd_S_{cn});"));
                        self.push(&format!("(*{dn}).tag = {vi};"));
                        for (j, a) in args.iter().enumerate() {
                            let want = ptys.get(j).and_then(|t| self.resolve(t)).or_else(|| ptys.get(j).cloned());
                            let Some(v) = self.ensure_owned_operand(b, Some(si), a, want.as_ref(), line) else { return };
                            self.push(&format!("(*{dn}).u.v{vi}.a{j} = {v};"));
                        }
                    }
                } else {
                    self.push(&format!("memset(&{dn}, 0, sizeof {dn});"));
                    self.push(&format!("{dn}.tag = {vi};"));
                    for (j, a) in args.iter().enumerate() {
                        let want = ptys.get(j).and_then(|t| self.resolve(t)).or_else(|| ptys.get(j).cloned());
                        let pin_cs = !rty_manages && want.as_ref().is_some_and(|w| self.is_pin_cs(w));
                        let Some(v) = (if pin_cs {
                            let v = self.operand(a, want.as_ref(), line);
                            if let Some(ref v) = v {
                                let pin = self.pin_cs_code(want.as_ref().unwrap(), v);
                                if !pin.is_empty() {
                                    self.push(&pin);
                                }
                            }
                            v
                        } else {
                            self.ensure_owned_operand(b, Some(si), a, want.as_ref(), line)
                        }) else { return };
                        self.push(&format!("{dn}.u.v{vi}.a{j} = {v};"));
                    }
                }
            }
            m::Rvalue::Payload { of, idx } => self.payload(b, d, &dn, *of, *idx, line),
            m::Rvalue::Builtin { name, .. } if name == "slice" && self.mf.locals[d].class.owned() && !matches!(dt, Ty::Vec(_)) => self.refuse("builtin:slice:owned-dest", line),
            m::Rvalue::Builtin { name, args, checked } => self.builtin(b, si, d, &dn, &dt, name, args, *checked, line),
            m::Rvalue::Static(name) => {
                if self.cg.statics.iter().any(|(n, _, _)| n == name) {
                    let sn = self.cg.static_cn(name).to_string();
                    self.push(&format!("{dn} = g_{sn};"));
                } else {
                    self.refuse("rvalue:Static:unknown", line);
                }
            }
            m::Rvalue::Spawn { name, args } => self.spawn(b, &dn, name, args, line, detach),
            m::Rvalue::TakeVar(_) => {}
            m::Rvalue::Close(o) => {
                let Some(rt) = self.operand_ty(o, line) else { return };
                let Some(rn) = self.cg.resource_of(&rt) else {
                    self.refuse("rvalue:Close:non-resource", line);
                    return;
                };
                let Some(rp) = self.operand(o, Some(&rt), line) else { return };
                if HOST_RESOURCES.contains(&rn.as_str()) {
                    self.push(&format!("rt_host_close(({rp}).f_fd);"));
                }
                let hc = self.cg.handle_close_code(&rn, &rp);
                if !hc.is_empty() {
                    self.push(hc.trim_start());
                }
                if let m::Operand::Copy(l) | m::Operand::Move(l) = o {
                    if self.is_node(&rt) {
                        self.push(&format!("if ({rp} != NULL && ({rp})->f_rt_serial != 0) ({rp})->f_rt_serial = 0;"));
                    } else {
                        self.push(&format!("if ({rp}.f_rt_serial != 0) {rp}.f_rt_serial = 0;"));
                    }
                    if self.track_res_slots() && !self.cg.fns[self.fi].unwinder && !self.var_param[*l] && self.mf.locals[*l].class != m::Class::Borrow && self.prov[*l] != Prov::Borrowed {
                        let unreg = self.unreg_res_slots_code(&rp);
                        self.push(&unreg);
                    }
                    if !self.moved.contains(l) && self.manages(&rt) && !self.var_param[*l] && self.prov[*l] != Prov::Borrowed {
                        self.moved.push(*l);
                    }
                }
                self.flush_moves(true);
                self.push(&format!("memset(&{dn}, 0, sizeof {dn}); {dn}.tag = 0;"));
                let hooks = close_hook_code(&rn, &dn, &self.cg.close_fail);
                if !hooks.is_empty() {
                    self.push(hooks.trim_start());
                }
            }
            m::Rvalue::WithClose { local, keep } => {
                let Some(lt) = self.lty(*local, line) else { return };
                let Some(rn) = self.cg.resource_of(&lt) else {
                    self.refuse("rvalue:WithClose:non-resource", line);
                    return;
                };
                let p = self.local(*local, true);
                self.read[*local] = true;
                let keep_cond = match keep {
                    Some(k) => {
                        let kt = self.operand_ty(k, line);
                        let ro = match k {
                            m::Operand::Move(kl) => m::Operand::Copy(*kl),
                            other => other.clone(),
                        };
                        let Some(kp) = self.operand(&ro, None, line) else { return };
                        if matches!(kt, Some(Ty::Res(..))) {
                            Some(format!("{kp}.tag == 1"))
                        } else {
                            None
                        }
                    }
                    None => None,
                };
                self.push(&format!("memset(&{dn}, 0, sizeof {dn}); {dn}.tag = 0;"));
                let host = if HOST_RESOURCES.contains(&rn.as_str()) {
                    format!(" rt_host_close(({p}).f_fd);")
                } else {
                    self.cg.handle_close_code(&rn, &p)
                };
                let hooks = close_hook_code(&rn, &dn, &self.cg.close_fail);
                let mut cleanup = String::new();
                if self.manages(&lt) && self.prov[*local] != Prov::Borrowed && !self.var_param[*local] {
                    if self.prov[*local] == Prov::Mixed {
                        if let Some(fo) = self.own_flags[*local].clone() {
                            let fc = self.free_code(&lt, &p);
                            let shadow_clear = self.own_shadows[*local].as_ref().map(|(_, s)| format!(" memset(&{s}, 0, sizeof {s});")).unwrap_or_default();
                            cleanup.push_str(&format!(" if ({fo}) {{ {fc}{shadow_clear} {fo} = 0; }}"));
                            if self.rc_own[*local] && self.is_rc(&lt) {
                                let rc = self.release_rc_code(&lt, &p);
                                cleanup.push_str(&format!(" if (!({fo})) {{ {rc} }}"));
                            }
                        }
                    } else {
                        let fc = self.free_code(&lt, &p);
                        if !fc.is_empty() {
                            cleanup.push(' ');
                            cleanup.push_str(&fc);
                        }
                    }
                }
                let unreg = if self.track_res_slots() && !self.cg.fns[self.fi].unwinder && !self.var_param[*local] && self.mf.locals[*local].class != m::Class::Borrow && self.prov[*local] != Prov::Borrowed {
                    format!(" {}", self.unreg_res_slots_code(&p))
                } else {
                    String::new()
                };
                let ser_cond = if self.is_node(&lt) {
                    format!("{p} != NULL && ({p})->f_rt_serial != 0")
                } else {
                    format!("{p}.f_rt_serial != 0")
                };
                let ser_clr = if self.is_node(&lt) {
                    format!("({p})->f_rt_serial = 0;")
                } else {
                    format!("{p}.f_rt_serial = 0;")
                };
                self.push(&format!("if ({ser_cond}) {{ {ser_clr}{host}{hooks}{cleanup}{unreg} }}"));
                if let Some(kc) = keep_cond {
                    self.push(&format!("if ({kc}) {{ {dn}.tag = 0; }}"));
                }
                self.moved_here.push(*local);
            }
            m::Rvalue::Decode { target, arg, .. } => {
                let info_fields = match self.cg.types.get(target.as_str()) {
                    Some(i) if !i.is_enum => i.fields.clone(),
                    _ => {
                        self.refuse("rvalue:Decode:target", line);
                        return;
                    }
                };
                for (_, ft) in &info_fields {
                    match ft {
                        Ty::Int(_) | Ty::Bool | Ty::Str => {}
                        Ty::Float => self.cg.uses_float = true,
                        _ => {
                            self.refuse("rvalue:Decode:field", line);
                            return;
                        }
                    }
                }
                let Ok(helper) = self.cg.helper('D', &Ty::Named(target.clone())) else {
                    self.refuse("rvalue:Decode:helper", line);
                    return;
                };
                let Some(ap) = self.operand(arg, Some(&Ty::Str), line) else { return };
                self.push(&format!("{dn} = {helper}({ap});"));
                let has_str = info_fields.iter().any(|(_, ft)| matches!(ft, Ty::Str));
                if (self.rc_own[d] || self.var_param[d]) && self.is_rc(&dt) {
                    let r = self.retain_code(&dt, &dn);
                    if !r.is_empty() {
                        self.push(&r);
                    }
                } else if has_str {
                    self.push(&format!("if ({dn}.tag == 0) rt_str_pin({ap});"));
                }
                self.flush_moves(true);
            }
            m::Rvalue::Invalid(_) => self.refuse(rvalue_form(r).0, line),
        }
        if overwrite_var && !self.bad {
            self.release_overwrite_var(d, &dt, &dn_real);
            self.push(&format!("{dn_real} = {dn};"));
        } else if overwrite_rc && !self.bad {
            let rel = self.release_rc_code(&dt, &dn_real);
            self.push(&rel);
            self.push(&format!("{dn_real} = {dn};"));
        }
        self.emit_own_set(d, &rhs_own);
        if !self.bad && self.track_res_slots() && !self.cg.fns[self.fi].unwinder && self.is_res_binding(d) && self.holds_res(&dt) && !self.var_param[d] && self.mf.locals[d].class != m::Class::Borrow && self.prov[d] != Prov::Borrowed {
            if self.def_count[d] > 1 || self.in_loop[b] {
                let unreg = self.unreg_res_slots_code(&dn_real);
                self.push(&unreg);
            }
            self.bind_resource(d, &dn_real, &dt);
        }
    }

    /// Lane 892 / B-2157: `arena { ... }` (the AST emitter's `arena_block`): the arena is an `Int` handle from `rt_arena_new`.
    /// In a state machine (`self.sm`), `finish()` registers `arena:<place>` in `drops` for cancel-drop cleanup.
    fn new_arena(&mut self, d: usize, dn: &str, budget: Option<&m::Operand>, line: u32) {
        self.is_arena[d] = true;
        let (budgeted, cap) = match budget {
            Some(o) => match self.operand(o, Some(&Ty::Int(IntTy::Int)), line) {
                Some(c) => (1, c),
                None => return,
            },
            None => (0, "0".to_string()),
        };
        self.push(&format!("{dn} = rt_arena_new({budgeted}, {cap});"));
    }

    /// Lane 892 / B-2157: `rt_arena_charge` of a record made in an arena (R-REG-6: fixed size plus `TEXT_HEADER + len` for each direct
    /// `Str` or `Bytes` field in `plan.texts`), then the link of each of its `Cell` boxes into the arena (the AST emitter's `rt_cell_box_in`).
    fn arena_charge(&mut self, b: usize, si: usize, dn: &str, plan: &crate::layout::Plan, arena: &m::Operand, value: &m::Operand, line: u32) {
        let Some(Ty::Named(n)) = self.operand_ty(value, line) else {
            self.refuse("rvalue:ArenaCharge:type", line);
            return;
        };
        let src_rec = match value {
            m::Operand::Copy(x) | m::Operand::Move(x) => Some(*x),
            _ => None,
        };
        let (Some(a), Some(v)) = (
            self.operand(arena, Some(&Ty::Int(IntTy::Int)), line),
            self.ensure_owned_operand(b, Some(si), value, None, line),
        ) else {
            return;
        };
        self.push(&format!("{dn} = {v};"));
        let mut raw = format!("{}ULL", plan.fixed);
        let deref = if self.is_node(&Ty::Named(n.clone())) { "*" } else { "" };
        for f in &plan.texts {
            raw.push_str(&format!(" + {}ULL + (uint64_t)(({deref}{dn}).f_{f}).n", crate::layout::TEXT_HEADER));
        }
        self.push(&format!("rt_arena_charge({a}, {raw});"));
        // Allocate Cell boxes ONLY AFTER rt_arena_charge succeeds so a budget failure leaks zero unlinked blocks (B-2308).
        if let Some(pending) = src_rec.and_then(|r| self.pending_cells.remove(&r)) {
            for (f, inner, sv_opt) in pending {
                let Ok(ci) = self.cg.cty(&inner) else {
                    self.refuse("fn:type", line);
                    return;
                };
                self.cg.uses_cell = true;
                match sv_opt {
                    Some(sv) => {
                        let clear_sv = if self.owns(&inner, &mut Vec::new()) || self.is_rc(&inner) {
                            format!(" memset(&{sv}, 0, sizeof {sv});")
                        } else {
                            String::new()
                        };
                        self.push(&format!("{{ {ci}* p_ = ({ci}*)rt_alloc(sizeof({ci})); *p_ = {sv};{clear_sv} {dn}.f_{f}.set = 1; {dn}.f_{f}.v = p_; }}"));
                    }
                    None => {
                        self.push(&format!("{{ {ci}* p_ = ({ci}*)rt_alloc(sizeof({ci})); {dn}.f_{f}.set = 0; {dn}.f_{f}.v = p_; }}"));
                    }
                }
            }
        }
        let decl: Vec<(String, Ty)> = self.cg.types.get(&n).map(|i| i.fields.clone()).unwrap_or_default();
        for (f, t) in &decl {
            if let Ty::Cell(x) = self.cg.shallow(t) {
                self.cg.uses_cell = true;
                let inner = self.resolve(&x).unwrap_or_else(|| self.zonk_ty(&x));
                let link = link_code(&format!("(rt_arena*)(intptr_t)({a})"), &format!("{dn}.f_{f}.v"));
                self.push(&link);
                let df = if self.cg.is_rc(&inner) {
                    Some(self.cg.ph('X', inner))
                } else if self.owns_outside_nodes(&inner, &mut Vec::new()) || (!self.cg.is_rc(&inner) && self.cg.has_chan(&inner)) {
                    let Ok(h) = self.cg.helper('C', &inner) else {
                        self.refuse("fn:cell-type", line);
                        return;
                    };
                    Some(h)
                } else {
                    None
                };
                if let Some(df) = df {
                    self.push(&format!("if ({dn}.f_{f}.set && (rt_arena*)(intptr_t)({a}) != NULL) rt_arena_on_free((rt_arena*)(intptr_t)({a}), {dn}.f_{f}.v, {df});"));
                }
            }
        }
    }

    /// Lane 892: whether local `d` is the record an ArenaCharge takes (its boxes are linked there, so a record with a cell is made only for one).
    fn is_arena_value(&self, d: usize) -> bool {
        self.mf.blocks.iter().any(|b| b.stmts.iter().any(|s| {
            matches!(&s.kind, m::StmtKind::Assign(_, m::Rvalue::ArenaCharge { value: m::Operand::Copy(x) | m::Operand::Move(x), .. }) if *x == d)
        }))
    }

    fn payload(&mut self, b: usize, d: usize, dn: &str, of: usize, idx: usize, line: u32) {
        if let Some(Ty::Named(n)) = self.lty(of, line) {
            if let Some(f) = self.cg.types.get(&n).filter(|i| !i.is_enum).and_then(|i| i.fields.get(idx)).map(|(f, _)| f.clone()) {
                self.take_field(d, dn, of, &f, line);
                return;
            }
        }
        let Some(v) = self.known[b].get(&of).cloned() else {
            self.refuse("payload:unknown-variant", line);
            return;
        };
        let Some(st) = self.lty(of, line) else { return };
        let src = self.local(of, false);
        let member = match (&st, v.as_str()) {
            (Ty::Res(..), "Ok") => format!("{src}.u.ok"),
            (Ty::Res(..), "Err") => format!("{src}.u.err"),
            (Ty::Opt(..), "Some") if self.is_niche(&st) => src.clone(),
            (Ty::Opt(..), "Some") => format!("{src}.some"),
            (Ty::Named(n), _) => match self.cg.types.get(n).and_then(|i| i.variants.iter().position(|(x, _)| *x == v)) {
                Some(vi) if self.cg.borrowed_ports.contains_key(n) => {
                    let pt = self.cg.types[n].variants[vi].1[idx].clone();
                    let Ok(ct) = self.cg.cty(&pt) else { self.refuse("open:payload",line); return; };
                    format!("(*({ct}*){src}.data)")
                }
                Some(vi) if self.is_node(&st) => {
                    self.assume_nodes_for(&src);
                    format!("(*{src}).u.v{vi}.a{idx}")
                }
                Some(vi) => format!("{src}.u.v{vi}.a{idx}"),
                None => {
                    self.refuse("payload:unknown-variant", line);
                    return;
                }
            },
            (Ty::Syncx(n, args), _) => {
                let vars = syncx_enum_variants_c(n, args);
                match vars.iter().position(|(x, _)| *x == v) {
                    Some(vi) => format!("{src}.u.v{vi}.a{idx}"),
                    None => {
                        self.refuse("payload:unknown-variant", line);
                        return;
                    }
                }
            }
            _ => {
                self.refuse("payload:unknown-variant", line);
                return;
            }
        };
        let Some(dt) = self.lty(d, line) else { return };
        let mut cloned_for_var = false;
        if self.var_param[d] && self.owns(&dt, &mut Vec::new()) {
            match self.prov[of] {
                Prov::Owned => self.push(&format!("{dn} = {member};")),
                Prov::Mixed => {
                    if let Some(fo) = self.own_flags[of].clone() {
                        let mut r = self.retain_code(&dt, dn);
                        if !r.is_empty() {
                            r = format!(" {r}");
                        }
                        self.push(&format!("if ({fo}) {{ {dn} = {member};{r} }} else {{ "));
                        let mut cl = String::new();
                        self.clone_code(&dt, &member, dn, &mut cl);
                        self.push(&format!("{cl}}}"));
                        cloned_for_var = true;
                    } else {
                        self.clone_into(&dt, &member, dn);
                        cloned_for_var = true;
                    }
                }
                Prov::Borrowed | Prov::None => {
                    self.clone_into(&dt, &member, dn);
                    cloned_for_var = true;
                }
            }
        } else {
            self.push(&format!("{dn} = {member};"));
        }
        // B-952 shape 3, the contract of D5: a binder that owns what it took out of an owner leaves the owner with the rest, so the owner's
        // `Drop` frees only that: the payload is emptied in the owner. A binder of a borrowed owner is a borrow and takes nothing.
        if !cloned_for_var && (self.rc_own[d] || self.var_param[d]) && self.is_rc(&dt) {
            let r = self.retain_code(&dt, dn);
            if !r.is_empty() {
                self.push(&r);
            }
        }
        if self.cg.resource_of(&dt).is_some() && self.prov[of] != Prov::Borrowed {
            let clr = if self.is_node(&dt) {
                format!("if ({member} != NULL && ({member})->f_rt_serial != 0) ({member})->f_rt_serial = 0;")
            } else {
                format!("if ({member}.f_rt_serial != 0) {member}.f_rt_serial = 0;")
            };
            match self.prov[of] {
                Prov::Owned => self.push(&clr),
                Prov::Mixed => {
                    if let Some(fo) = self.own_flags[of].clone() {
                        self.push(&format!("if ({fo}) {{ {clr} }}"));
                        if let Some((_, shadow)) = self.own_shadows[of].clone() {
                            let smember = member.replacen(&self.place_name(of), &shadow, 1);
                            if self.is_node(&dt) {
                                self.push(&format!("if ({fo} && {smember} != NULL && ({smember})->f_rt_serial != 0) {{ ({smember})->f_rt_serial = 0; }}"));
                            } else {
                                self.push(&format!("if ({fo} && {smember}.f_rt_serial != 0) {{ {smember}.f_rt_serial = 0; }}"));
                            }
                        }
                    }
                }
                Prov::Borrowed | Prov::None => {}
            }
            if self.track_res_slots() && !self.cg.fns[self.fi].unwinder && !self.var_param[of] && self.mf.locals[of].class != m::Class::Borrow {
                let unreg = self.unreg_res_slots_code(&src);
                self.push(&unreg);
            }
        }
        if self.owns_outside(&dt) {
            let clear = self.clear_outside_nodes_code(&dt, &member);
            match self.prov[of] {
                Prov::Owned => {
                    if !clear.is_empty() {
                        self.push(&clear);
                    }
                }
                Prov::Mixed => {
                    if let Some(fo) = self.own_flags[of].clone() {
                        if !clear.is_empty() {
                            self.push(&format!("if ({fo}) {{ {clear} }}"));
                        }
                        if let Some((_, shadow)) = self.own_shadows[of].clone() {
                            let smember = member.replacen(&self.place_name(of), &shadow, 1);
                            let sclear = self.clear_outside_nodes_code(&dt, &smember);
                            if !sclear.is_empty() {
                                self.push(&format!("if ({fo}) {{ {sclear} }}"));
                            }
                        }
                    }
                }
                Prov::Borrowed | Prov::None => {}
            }
        }
    }

    /// A destructure's take of field `f` out of the record in `of` (B-1699, DECISIONS 117.497 D1), the payload binder's contract for a
    /// named field: the binder owns the field, the field is emptied in the record, and the record's `Drop` frees only the rest. A take out
    /// of a borrowed record takes nothing (the binder is a borrow), and one whose provenance disagrees updates the runtime ownership flag.
    fn take_field(&mut self, d: usize, dn: &str, of: usize, f: &str, line: u32) {
        let Some(st) = self.lty(of, line) else { return };
        let src = self.local(of, false);
        let member = if self.is_node(&st) {
            self.assume_nodes_for(&src);
            format!("(*{src}).f_{f}")
        } else {
            format!("{src}.f_{f}")
        };
        let Some(dt) = self.lty(d, line) else { return };
        let mut cloned_for_var = false;
        if self.var_param[d] && self.owns(&dt, &mut Vec::new()) {
            match self.prov[of] {
                Prov::Owned => self.push(&format!("{dn} = {member};")),
                Prov::Mixed => {
                    if let Some(fo) = self.own_flags[of].clone() {
                        let mut r = self.retain_code(&dt, dn);
                        if !r.is_empty() {
                            r = format!(" {r}");
                        }
                        self.push(&format!("if ({fo}) {{ {dn} = {member};{r} }} else {{ "));
                        let mut cl = String::new();
                        self.clone_code(&dt, &member, dn, &mut cl);
                        self.push(&format!("{cl}}}"));
                        cloned_for_var = true;
                    } else {
                        self.clone_into(&dt, &member, dn);
                        cloned_for_var = true;
                    }
                }
                Prov::Borrowed | Prov::None => {
                    self.clone_into(&dt, &member, dn);
                    cloned_for_var = true;
                }
            }
        } else {
            self.push(&format!("{dn} = {member};"));
        }
        if !cloned_for_var && (self.rc_own[d] || self.var_param[d]) && self.is_rc(&dt) {
            let r = self.retain_code(&dt, dn);
            if !r.is_empty() {
                self.push(&r);
            }
        }
        if self.cg.resource_of(&st).is_some() && self.prov[of] != Prov::Borrowed {
            let clr = if self.is_node(&st) {
                format!("if ({src} != NULL && ({src})->f_rt_serial != 0) ({src})->f_rt_serial = 0;")
            } else {
                format!("if ({src}.f_rt_serial != 0) {src}.f_rt_serial = 0;")
            };
            match self.prov[of] {
                Prov::Owned => self.push(&clr),
                Prov::Mixed => {
                    if let Some(fo) = self.own_flags[of].clone() {
                        self.push(&format!("if ({fo}) {{ {clr} }}"));
                        if let Some((_, shadow)) = self.own_shadows[of].clone() {
                            if self.is_node(&st) {
                                self.push(&format!("if ({fo} && {shadow} != NULL && ({shadow})->f_rt_serial != 0) {{ ({shadow})->f_rt_serial = 0; }}"));
                            } else {
                                self.push(&format!("if ({fo} && {shadow}.f_rt_serial != 0) {{ {shadow}.f_rt_serial = 0; }}"));
                            }
                        }
                    }
                }
                Prov::Borrowed | Prov::None => {}
            }
            if self.track_res_slots() && !self.cg.fns[self.fi].unwinder && !self.var_param[of] && self.mf.locals[of].class != m::Class::Borrow {
                let unreg = self.unreg_res_slots_code(&src);
                self.push(&unreg);
            }
        }
        if self.owns_outside(&dt) {
            let clear = self.clear_outside_nodes_code(&dt, &member);
            match self.prov[of] {
                Prov::Owned => {
                    if !clear.is_empty() {
                        self.push(&clear);
                    }
                }
                Prov::Mixed => {
                    if let Some(fo) = self.own_flags[of].clone() {
                        if !clear.is_empty() {
                            self.push(&format!("if ({fo}) {{ {clear} }}"));
                        }
                        if let Some((_, shadow)) = self.own_shadows[of].clone() {
                            let smember = member.replacen(&self.place_name(of), &shadow, 1);
                            let sclear = self.clear_outside_nodes_code(&dt, &smember);
                            if !sclear.is_empty() {
                                self.push(&format!("if ({fo}) {{ {sclear} }}"));
                            }
                        }
                    }
                }
                Prov::Borrowed | Prov::None => {}
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn bin(&mut self, dn: &str, op: BinOp, ty: IntTy, l: &m::Operand, r: &m::Operand, checked: bool, line: u32) {
        let Some(lt) = self.operand_ty(l, line) else { return };
        let Some(rt) = self.operand_ty(r, line) else { return };
        if op == BinOp::Add && (lt == Ty::Str || rt == Ty::Str) {
            let (Some(a), Some(b)) = (self.operand(l, Some(&Ty::Str), line), self.operand(r, Some(&Ty::Str), line)) else { return };
            self.push(&format!("{dn} = rt_str_cat({a}, {b});"));
            self.flush_moves(true);
            return;
        }
        if matches!(op, BinOp::Eq | BinOp::NotEq)
            && (!matches!(lt, Ty::Int(_) | Ty::Float | Ty::Bool | Ty::Unit) || !matches!(rt, Ty::Int(_) | Ty::Float | Ty::Bool | Ty::Unit))
        {
            let at = if !matches!(lt, Ty::Int(_) | Ty::Float | Ty::Bool | Ty::Unit) { lt } else { rt };
            let f = self.cg.ph('E', at.clone());
            let (Some(a), Some(b)) = (self.operand(l, Some(&at), line), self.operand(r, Some(&at), line)) else { return };
            let neg = if op == BinOp::NotEq { "!" } else { "" };
            self.push(&format!("{dn} = {neg}{f}({a}, {b});"));
            self.flush_moves(true);
            return;
        }
        let cmp = matches!(op, BinOp::Eq | BinOp::NotEq | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge);
        let float_ctx = lt == Ty::Float || rt == Ty::Float;
        let want = if cmp {
            if float_ctx { Some(Ty::Float) } else { None }
        } else {
            Some(num_ty(ty))
        };
        let (Some(a), Some(b)) = (self.operand(l, want.as_ref(), line), self.operand(r, want.as_ref(), line)) else { return };
        let ct = c_int_type(ty);
        let sym = |o: BinOp| match o {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Rem => "%",
            BinOp::Eq => "==",
            BinOp::NotEq => "!=",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::And => "&&",
            BinOp::Or => "||",
            BinOp::BitAnd => "&",
            BinOp::BitOr => "|",
            BinOp::BitXor => "^",
            BinOp::Shl => "<<",
            BinOp::Shr => ">>",
        };
        let text = match op {
            _ if cmp => format!("{dn} = {a} {} {b};", sym(op)),
            BinOp::And | BinOp::Or => format!("{dn} = {a} {} {b};", sym(op)),
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div if ty == IntTy::Float => format!("{dn} = {a} {} {b};", sym(op)),
            BinOp::Add | BinOp::Sub | BinOp::Mul if checked => {
                let f = match op {
                    BinOp::Add => "add",
                    BinOp::Sub => "sub",
                    _ => "mul",
                };
                format!("{{ {ct} r_; {} {dn} = r_; }}", ovf_stmt(&format!("__builtin_{f}_overflow({a}, {b}, &r_)")))
            }
            BinOp::Add | BinOp::Sub | BinOp::Mul if proof_check_on() => {
                let f = match op {
                    BinOp::Add => "add",
                    BinOp::Sub => "sub",
                    _ => "mul",
                };
                format!("{{ {ct} r_; if (__builtin_{f}_overflow({a}, {b}, &r_)) rt_fail_s(\"rt_unsound: overflow\"); {dn} = r_; }}")
            }
            // A literal zero divisor: gcc would warn on the dead division, so the guard stands alone (it always fails).
            BinOp::Div | BinOp::Rem if matches!(r, m::Operand::Const(m::Const::Int(0))) => format!("{} (void)({a}); {dn} = 0;", div_guard(ty, &a, &b)),
            BinOp::Div | BinOp::Rem if checked => format!("{{ {} {dn} = ({ct})({a} {} {b}); }}", div_guard(ty, &a, &b), sym(op)),
            // An unsigned operation wraps by definition (checked by a `Check` before it where the language traps): the operands are cast so a
            // pair of signed literals does not draw gcc's constant-overflow error.
            BinOp::Add | BinOp::Sub | BinOp::Mul if ty.range().0 == 0 => format!("{dn} = ({ct})(({ct})({a}) {} ({ct})({b}));", sym(op)),
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem | BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor => format!("{dn} = ({ct})({a} {} {b});", sym(op)),
            BinOp::Shl | BinOp::Shr => {
                let bits = ty.bits();
                let shift = if op == BinOp::Shl { format!("({ct})((uint64_t)({a}) << c_)") } else { format!("({ct})({a} >> c_)") };
                format!("{{ int64_t c_ = (int64_t)({b}); if (c_ < 0 || c_ >= {bits}) rt_fail_s(\"shift out of range\"); {dn} = {shift}; }}")
            }
            BinOp::Eq | BinOp::NotEq | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => unreachable!("comparisons are handled above"),
        };
        self.push(&text);
    }

    fn is_all_zero_const_operand(&self, op: &m::Operand, elem: &Ty) -> bool {
        if !matches!(elem, Ty::Int(_) | Ty::Bool | Ty::Float | Ty::Unit) {
            return false;
        }
        let is_zero_const = |c: &m::Const| -> bool {
            match (c, elem) {
                (m::Const::Int(0), Ty::Int(_)) => true,
                (m::Const::Bool(false), Ty::Bool) => true,
                (m::Const::Float(f), Ty::Float) => f.to_bits() == 0,
                (m::Const::Unit, Ty::Unit) => true,
                _ => false,
            }
        };
        match op {
            m::Operand::Const(c) => is_zero_const(c),
            m::Operand::Copy(l) | m::Operand::Move(l) => {
                let l = *l;
                if l < self.mf.nparams || self.mf.locals[l].user || self.def_count.get(l).copied() != Some(1) {
                    return false;
                }
                let mut single_const: Option<&m::Const> = None;
                for bl in &self.mf.blocks {
                    for st in &bl.stmts {
                        match &st.kind {
                            m::StmtKind::Assign(d, m::Rvalue::Use(m::Operand::Const(c))) if *d == l => {
                                single_const = Some(c);
                            }
                            m::StmtKind::Assign(d, m::Rvalue::Neg(ity, m::Operand::Const(m::Const::Int(0)), _))
                                if *d == l && *ity != IntTy::Float && matches!(elem, Ty::Int(_)) =>
                            {
                                return true;
                            }
                            m::StmtKind::Assign(d, m::Rvalue::Builtin { name, args, .. })
                                if *d == l && name == "widen" && args.len() == 1 && matches!(elem, Ty::Int(_)) =>
                            {
                                if matches!(args[0], m::Operand::Const(m::Const::Int(0))) {
                                    return true;
                                }
                            }
                            m::StmtKind::SetPath { local, .. } | m::StmtKind::Mutate { local, .. } if *local == l => {
                                return false;
                            }
                            m::StmtKind::Assign(_, m::Rvalue::TakeVar(tv)) if *tv == l => {
                                return false;
                            }
                            _ => {}
                        }
                    }
                }
                single_const.is_some_and(is_zero_const)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn builtin(&mut self, b: usize, si: usize, d: usize, dn: &str, dt: &Ty, name: &str, args: &[m::Operand], checked: bool, line: u32) {
        if !SUPPORTED_BUILTINS.contains(&name)
            && !name.starts_with("__select_poll_")
            && !name.starts_with("__select_take_")
            && !name.starts_with("__rt_ctx_")
            && !name.starts_with("__rt_drain_")
            && !name.starts_with("__syncx_")
        {
            self.refuse(format!("builtin:{}", name), line);
            return;
        }
        match (name, args) {
            ("own", [a]) => {
                let owns_buf = self.owns(dt, &mut Vec::new());
                let take_rc = (self.rc_own[d] || self.var_param[d]) && self.is_rc(dt);
                let take_owned = if self.var_param[d] {
                    owns_buf || take_rc
                } else if owns_buf {
                    match a {
                        m::Operand::Copy(x) => !self.copy_is_borrow(d, *x) && self.prov[d] != Prov::Borrowed,
                        m::Operand::Move(_) => self.prov[d] == Prov::Owned,
                        m::Operand::Const(_) => false,
                    }
                } else {
                    take_rc
                };
                let v = if take_owned {
                    self.ensure_owned_operand(b, Some(si), a, Some(dt), line)
                } else {
                    self.operand(a, Some(dt), line)
                };
                if let Some(v) = v {
                    self.push(&format!("{} = {};", dn, v));
                    if owns_buf && !take_owned && take_rc {
                        let need_retain = match a {
                            m::Operand::Copy(_) => true,
                            m::Operand::Move(x) => !self.moved.contains(x),
                            m::Operand::Const(_) => false,
                        };
                        if need_retain {
                            let r = self.retain_code(dt, dn);
                            if !r.is_empty() {
                                self.push(&r);
                            }
                        }
                    }
                }
            }
            ("raw_input", [a]) => {
                let Some(v) = self.operand(a, Some(&Ty::Str), line) else { return };
                self.push(&format!("{} = {};", dn, v));
                if (self.rc_own[d] || self.var_param[d]) && self.is_rc(dt) {
                    let need_retain = match a {
                        m::Operand::Copy(_) => true,
                        m::Operand::Move(x) => !self.moved.contains(x),
                        m::Operand::Const(_) => false,
                    };
                    if need_retain {
                        let r = self.retain_code(dt, dn);
                        if !r.is_empty() {
                            self.push(&r);
                        }
                    }
                }
            }
            ("print" | "eprint" | "log", _) => {
                // The same runtime calls as the AST emitter (`call`, "print" / "eprint" / "log"): the text is built only when enabled.
                let mut parts = Vec::new();
                for a in args {
                    let Some(t) = self.operand_ty(a, line) else { return };
                    let Some(v) = self.operand(a, None, line) else { return };
                    let f = self.cg.ph('F', t);
                    parts.push(format!("{}(&rt_sb, {});", f, v));
                }
                let cond = match name {
                    "print" => "rt_printing()",
                    "eprint" => "1",
                    _ => "rt_tracing()",
                };
                let mut text = format!("if ({cond}) {{ rt_sb_reset(); ");
                for (i, p) in parts.iter().enumerate() {
                    if i > 0 {
                        text.push_str("rt_b_str(&rt_sb, \" \"); ");
                    }
                    text.push_str(p);
                    text.push(' ');
                }
                if name == "eprint" {
                    text.push_str("rt_eprint_text(); }");
                } else {
                    let verb = if name == "print" { "prints" } else { "logs" };
                    text.push_str(&format!("rt_trace_text(\"{verb}\"); }} else rt_untraced();"));
                }
                self.push(&text);
                self.push(&format!("{} = 0;", dn));
                // `print` / `eprint` / `log` read their values and keep nothing: an owned value moved into them is freed after.
                self.flush_moves(true);
            }
            ("raw_line", [b]) => {
                let Some(bp) = self.operand(b, Some(&Ty::Bytes), line) else { return };
                self.push(&format!("rt_raw_line({bp});"));
                self.push(&format!("{dn} = 0;"));
                self.flush_moves(true);
            }
            ("arg", [a]) => {
                let Some(v) = self.operand(a, Some(&Ty::Int(IntTy::Int)), line) else { return };
                self.push(&format!("{dn} = rt_arg({v});"));
            }
            ("exit", [a]) => {
                let Some(v) = self.operand(a, Some(&Ty::Int(IntTy::Int)), line) else { return };
                self.push(&format!("rt_host_exit({v}); memset(&{dn}, 0, sizeof {dn});"));
            }
            ("now", []) => {
                self.push(&format!("{dn} = rt_now();"));
            }
            ("wall_clock_ms", []) => {
                self.push(&format!("{dn} = rt_wall_clock_ms();"));
            }
            ("monotonic_ms", []) => {
                self.push(&format!("{dn} = rt_monotonic_ms();"));
            }
            ("_par_threads", []) => {
                self.cg.uses_par_threads = true;
                self.push(&format!("{dn} = rt_par_threads();"));
            }
            ("int_str", [a]) => {
                let Some(v) = self.operand(a, Some(&Ty::Int(IntTy::Int)), line) else { return };
                let ps = self.cg.site("int_str", line as usize, "");
                if let Some(s) = ps {
                    self.push(&format!("RT_AT({s});"));
                }
                self.push(&format!("{dn} = rt_int_str({v});"));
                if ps.is_some() {
                    self.push("RT_AT(0);");
                }
            }
            ("parse_int", [a]) => {
                let Some(p) = self.operand(a, Some(&Ty::Str), line) else { return };
                let out = self.scratch(Ty::Int(IntTy::Int));
                let st = self.scratch(Ty::Int(IntTy::Int));
                self.push(&format!("{st} = rt_parse_int({p}, &{out});"));
                self.push(&format!("memset(&{dn}, 0, sizeof {dn});"));
                self.push(&format!("if ({st} == 0) {{ {dn}.u.ok = {out}; }} else {{ {dn}.tag = 1; {dn}.u.err.tag = {st} - 1; }}"));
                self.flush_moves(true);
            }
            ("parse_float", [a]) => {
                self.cg.uses_float = true;
                let Some(p) = self.operand(a, Some(&Ty::Str), line) else { return };
                let out = self.scratch(Ty::Float);
                let st = self.scratch(Ty::Int(IntTy::Int));
                self.push(&format!("{st} = rt_parse_float({p}, &{out});"));
                self.push(&format!("memset(&{dn}, 0, sizeof {dn});"));
                self.push(&format!("if ({st}) {{ {dn}.u.ok = {out}; }} else {{ {dn}.tag = 1; {dn}.u.err.tag = 1; }}"));
                self.flush_moves(true);
            }
            ("float_bits" | "float_from_bits", [a]) => {
                let (arg_ty, f) = if name == "float_bits" { (Ty::Float, "rt_f_bits") } else { (Ty::Int(IntTy::Int), "rt_f_from_bits") };
                let Some(v) = self.operand(a, Some(&arg_ty), line) else { return };
                self.push(&format!("{dn} = {f}({v});"));
            }
            ("float" | "to_int" | "floor" | "ceil" | "round" | "sqrt" | "abs", [a]) => {
                self.cg.uses_float = true;
                let (arg_ty, f) = match name {
                    "float" => (Ty::Int(IntTy::Int), "(double)"),
                    "to_int" => (Ty::Float, "rt_f_to_int"),
                    "floor" => (Ty::Float, "rt_f_floor"),
                    "ceil" => (Ty::Float, "rt_f_ceil"),
                    "sqrt" => (Ty::Float, "__builtin_sqrt"),
                    "abs" => (Ty::Float, "__builtin_fabs"),
                    _ => (Ty::Float, "rt_f_round"),
                };
                let Some(v) = self.operand(a, Some(&arg_ty), line) else { return };
                self.push(&format!("{dn} = {f}({v});"));
            }
            ("str_from_bytes", [b]) => {
                let Some(bp) = self.operand(b, Some(&Ty::Bytes), line) else { return };
                let out = self.scratch(Ty::Str);
                let st = self.scratch(Ty::Int(IntTy::Int));
                self.push(&format!("{st} = rt_str_from_bytes({bp}, &{out});"));
                self.push(&format!("memset(&{dn}, 0, sizeof {dn});"));
                self.push(&format!("if ({st} == 0) {{ {dn}.u.ok = {out}; }} else {{ {dn}.tag = 1; }}"));
                self.flush_moves(true);
            }
            ("bytes_parse_float", [b, off, n]) => {
                self.cg.uses_float = true;
                let (Some(bp), Some(o), Some(len)) = (
                    self.operand(b, Some(&Ty::Bytes), line),
                    self.operand(off, Some(&Ty::Int(IntTy::Int)), line),
                    self.operand(n, Some(&Ty::Int(IntTy::Int)), line),
                ) else { return };
                let out = self.scratch(Ty::Float);
                let st = self.scratch(Ty::Int(IntTy::Int));
                self.push(&format!("{st} = rt_bytes_parse_float({bp}, {o}, {len}, &{out});"));
                self.push(&format!("memset(&{dn}, 0, sizeof {dn}); if ({st}) {{ {dn}.tag = 1; {dn}.some = {out}; }}"));
                self.flush_moves(true);
            }
            ("__arvec_new_in", [a]) => {
                let Some(av) = self.operand(a, Some(&Ty::Int(IntTy::Int)), line) else { return };
                self.push(&format!("rt_arena_charge({av}, 0); {dn}.data = NULL; {dn}.len = 0; {dn}.cap = -1;"));
            }
            ("__arvec_charge", [a, n]) => {
                let (Some(av), Some(nv)) = (
                    self.operand(a, Some(&Ty::Int(IntTy::Int)), line),
                    self.operand(n, Some(&Ty::Int(IntTy::Int)), line),
                ) else { return };
                self.push(&format!("rt_arena_charge({av}, (uint64_t)(({nv}) > 0 ? ({nv}) : 0)); {dn} = 0;"));
            }
            ("__arvec_fill_in", [a, n, x]) => {
                let Ty::Vec(elem_box) = dt else {
                    self.refuse("builtin:__arvec_fill_in:type", line);
                    return;
                };
                let elem = (**elem_box).clone();
                let elem_cs = self.cg.has_chan(&elem) || self.cg.cs_kind(&elem).is_some();
                let Some(av_op) = self.operand(a, Some(&Ty::Int(IntTy::Int)), line) else { return };
                let Some(nv_op) = self.operand(n, Some(&Ty::Int(IntTy::Int)), line) else { return };
                let Some(xv) = (if elem_cs {
                    self.ensure_owned_operand(b, Some(si), x, Some(&elem), line)
                } else {
                    self.operand(x, Some(&elem), line)
                }) else { return };
                let av = self.scratch(Ty::Int(IntTy::Int));
                let nv = self.scratch(Ty::Int(IntTy::Int));
                let k = self.scratch(Ty::Int(IntTy::Int));
                self.push(&format!("{av} = {av_op}; {nv} = {nv_op};"));
                self.push(&format!("if ({nv} < 0 || {nv} > (1 << 26)) rt_fail_s(\"vec size out of range\");"));
                if elem_cs {
                    let xp = self.scratch(elem.clone());
                    self.push(&format!("{xp} = {xv};"));
                    self.push(&format!(
                        "if ({nv} > 0) {{ {dn}.data = rt_arena_alloc_raw({av}, (size_t){nv} * sizeof *{dn}.data, 16); {dn}.len = {nv}; {dn}.cap = ~{nv}; }} else {{ rt_arena_charge({av}, 0); {dn}.data = NULL; {dn}.len = 0; {dn}.cap = -1; }}"
                    ));
                    let r = self.retain_code(&elem, &xp);
                    self.push(&format!("for ({k} = 0; {k} < {nv}; {k}++) {{ {r} {dn}.data[{k}] = {xp}; }}"));
                    let d = self.release_rc_code(&elem, &xp);
                    if !d.is_empty() {
                        self.push(&d);
                    }
                } else {
                    let pin = self.pin_cs_code(&elem, &xv);
                    if !pin.is_empty() {
                        self.push(&pin);
                    }
                    self.push(&format!(
                        "if ({nv} > 0) {{ {dn}.data = rt_arena_alloc_raw({av}, (size_t){nv} * sizeof *{dn}.data, 16); {dn}.len = {nv}; {dn}.cap = ~{nv}; }} else {{ rt_arena_charge({av}, 0); {dn}.data = NULL; {dn}.len = 0; {dn}.cap = -1; }}"
                    ));
                    self.push(&format!("for ({k} = 0; {k} < {nv}; {k}++) {dn}.data[{k}] = {xv};"));
                }
            }
            ("vec_new", []) => {
                self.push(&format!("{dn}.data = NULL; {dn}.len = 0; {dn}.cap = 0;"));
            }
            ("vec_fill", [n, x]) => {
                let Ty::Vec(elem_box) = dt else {
                    self.refuse("builtin:vec_fill:type", line);
                    return;
                };
                let elem = (**elem_box).clone();
                let elem_cs = self.cg.has_chan(&elem) || self.cg.cs_kind(&elem).is_some();
                let is_zero = !elem_cs && self.is_all_zero_const_operand(x, &elem);
                let Some(nv_op) = self.operand(n, Some(&Ty::Int(IntTy::Int)), line) else { return };
                let Some(xv) = (if elem_cs {
                    self.ensure_owned_operand(b, Some(si), x, Some(&elem), line)
                } else {
                    self.operand(x, Some(&elem), line)
                }) else { return };
                let nv = self.scratch(Ty::Int(IntTy::Int));
                self.push(&format!("{nv} = {nv_op};"));
                self.push(&format!("if ({nv} < 0 || {nv} > (1 << 26)) rt_fail_s(\"vec size out of range\");"));
                if elem_cs {
                    let k = self.scratch(Ty::Int(IntTy::Int));
                    let xp = self.scratch(elem.clone());
                    self.push(&format!("{xp} = {xv};"));
                    self.push(&format!("{dn}.data = {nv} > 0 ? rt_alloc((size_t){nv} * sizeof *{dn}.data) : NULL; {dn}.len = {nv}; {dn}.cap = {nv};"));
                    let r = self.retain_code(&elem, &xp);
                    self.push(&format!("for ({k} = 0; {k} < {nv}; {k}++) {{ {r} {dn}.data[{k}] = {xp}; }}"));
                    let d = self.release_rc_code(&elem, &xp);
                    if !d.is_empty() {
                        self.push(&d);
                    }
                } else if is_zero {
                    self.push(&format!(
                        "{dn}.data = {nv} > 0 ? rt_calloc_zeroed((size_t){nv}, sizeof *{dn}.data) : NULL; {dn}.len = {nv}; {dn}.cap = {nv};"
                    ));
                } else {
                    let k = self.scratch(Ty::Int(IntTy::Int));
                    let pin = self.pin_cs_code(&elem, &xv);
                    if !pin.is_empty() {
                        self.push(&pin);
                    }
                    self.push(&format!("{dn}.data = {nv} > 0 ? rt_alloc((size_t){nv} * sizeof *{dn}.data) : NULL; {dn}.len = {nv}; {dn}.cap = {nv};"));
                    self.push(&format!("for ({k} = 0; {k} < {nv}; {k}++) {dn}.data[{k}] = {xv};"));
                }
            }
            ("vec_len", [v]) => {
                let Some(vp) = self.operand(v, None, line) else { return };
                self.push(&format!("{dn} = (int64_t)({vp}.len);"));
                self.flush_moves(true);
            }
            ("vec_lit", elems) => {
                let Ty::Vec(elem_box) = dt else {
                    self.refuse("builtin:vec_lit:type", line);
                    return;
                };
                let elem = (**elem_box).clone();
                let elem_cs = self.cg.has_chan(&elem) || self.cg.cs_kind(&elem).is_some();
                let mut vals = Vec::with_capacity(elems.len());
                for e in elems {
                    let Some(v) = (if elem_cs {
                        self.ensure_owned_operand(b, Some(si), e, Some(&elem), line)
                    } else {
                        self.operand(e, Some(&elem), line)
                    }) else { return };
                    if !elem_cs {
                        let pin = self.pin_cs_code(&elem, &v);
                        if !pin.is_empty() {
                            self.push(&pin);
                        }
                    }
                    vals.push(v);
                }
                let n = vals.len();
                self.push(&format!("{dn}.len = {n}; {dn}.cap = {n};"));
                if n == 0 {
                    self.push(&format!("{dn}.data = NULL;"));
                } else {
                    self.push(&format!("{dn}.data = rt_alloc((size_t){n} * sizeof *{dn}.data);"));
                    for (k, v) in vals.iter().enumerate() {
                        self.push(&format!("{dn}.data[{k}] = {v};"));
                    }
                }
            }
            ("vec_index", [b, i, vname]) => {
                let Some(bp) = self.operand(b, None, line) else { return };
                let Some(ix) = self.operand(i, Some(&Ty::Int(IntTy::Int)), line) else { return };
                let name = match vname {
                    m::Operand::Const(m::Const::Str(s)) => s.as_str(),
                    _ => "Vec",
                };
                let iv = self.scratch(Ty::Int(IntTy::Int));
                self.push(&format!("{iv} = {ix};"));
                if checked {
                    self.push(&format!("if ((uint64_t){iv} >= (uint64_t){bp}.len) rt_vec_oob(\"{}\", {bp}.len, {iv});", c_escape(name)));
                } else if proof_check_on() {
                    self.push(&format!("if ((uint64_t){iv} >= (uint64_t){bp}.len) rt_fail_s(\"rt_unsound: vec_index\");"));
                }
                self.push(&format!("{dn} = {bp}.data[{iv}];"));
                if (self.rc_own[d] || self.var_param[d]) && self.is_rc(dt) {
                    let r = self.retain_code(dt, dn);
                    if !r.is_empty() {
                        self.push(&r);
                    }
                }
                self.flush_moves(true);
            }
            ("Ok" | "Err", [a]) => {
                let want = match dt {
                    Ty::Res(e, x) => Some(if name == "Ok" { (**x).clone() } else { (**e).clone() }),
                    _ => None,
                };
                let pin_cs = !self.manages(dt) && want.as_ref().is_some_and(|w| self.is_pin_cs(w));
                let Some(v) = (if pin_cs {
                    let v = self.operand(a, want.as_ref(), line);
                    if let Some(ref v) = v {
                        let pin = self.pin_cs_code(want.as_ref().unwrap(), v);
                        if !pin.is_empty() {
                            self.push(&pin);
                        }
                    }
                    v
                } else {
                    self.ensure_owned_operand(b, Some(si), a, want.as_ref(), line)
                }) else { return };
                let side = if name == "Ok" { "tag = 0; " } else { "tag = 1; " };
                let field = if name == "Ok" { "u.ok" } else { "u.err" };
                self.push(&format!("memset(&{dn}, 0, sizeof {dn});"));
                self.push(&format!("{dn}.{side}{dn}.{field} = {v};"));
            }
            ("Some", [a]) => {
                let want = match dt {
                    Ty::Opt(x) => Some((**x).clone()),
                    _ => None,
                };
                let pin_cs = !self.manages(dt) && want.as_ref().is_some_and(|w| self.is_pin_cs(w));
                let Some(v) = (if pin_cs {
                    let v = self.operand(a, want.as_ref(), line);
                    if let Some(ref v) = v {
                        let pin = self.pin_cs_code(want.as_ref().unwrap(), v);
                        if !pin.is_empty() {
                            self.push(&pin);
                        }
                    }
                    v
                } else {
                    self.ensure_owned_operand(b, Some(si), a, want.as_ref(), line)
                }) else { return };
                if self.is_niche(dt) {
                    self.push(&format!("{dn} = {v};"));
                } else {
                    self.push(&format!("memset(&{dn}, 0, sizeof {dn});"));
                    self.push(&format!("{dn}.tag = 1; {dn}.some = {v};"));
                }
            }
            ("None", []) => {
                if self.is_niche(dt) {
                    self.push(&format!("{dn} = NULL;"));
                } else {
                    self.push(&format!("memset(&{dn}, 0, sizeof {dn});"));
                }
            }
            ("channel", [cap, pol]) => {
                let pol = match pol {
                    m::Operand::Const(m::Const::Str(p)) => match p.as_str() {
                        "Block" => 0,
                        "DropNewest" => 1,
                        "DropOldest" => 2,
                        "Fail" => 3,
                        _ => {
                            self.refuse("builtin:channel:policy", line);
                            return;
                        }
                    },
                    _ => {
                        self.refuse("builtin:channel:policy", line);
                        return;
                    }
                };
                let Some(cp) = self.operand(cap, Some(&Ty::Int(IntTy::Int)), line) else { return };
                let elem = match dt {
                    Ty::Chan(e) => (**e).clone(),
                    _ => {
                        self.refuse("builtin:channel:type", line);
                        return;
                    }
                };
                let site = self.cg.facts.creates.len();
                self.cg.facts.creates.push((self.fi, elem.clone()));
                let sz = self.cg.ph('C', elem.clone());
                let dr = self.cg.ph('X', elem);
                self.push(&format!("{dn} = rt_chan_new({cp}, {pol}, sizeof({sz}), RT_CHLOC_{site}_, {dr}) + 1;"));
                self.push(&format!("if ({dn} > 0) rt_chan_hold((int)({dn} - 1));"));
            }
            ("cancel", [h]) => {
                // `cancel(h)` reads the handle (R-CAN-1): it can be joined or cancelled again.
                let Some(hp) = self.operand(h, None, line) else { return };
                self.push(&format!("rt_cancel({});", hp));
                self.push(&format!("{} = 0;", dn));
            }
            ("try_recv", [c]) => {
                // Lane 135 N3 (B-203, B-1740): non-blocking receive from a channel; returns `Option[T]`.
                let elem = match dt {
                    Ty::Opt(e) => (**e).clone(),
                    _ => {
                        self.refuse("builtin:try_recv:type", line);
                        return;
                    }
                };
                let mark_c = self.moved.len();
                let cp = self.operand(c, None, line);
                self.moved.truncate(mark_c);
                let Some(cp) = cp else { return };
                self.cg.facts.recvs.push((self.fi, elem.clone()));
                let got = self.scratch(elem);
                if self.is_niche(dt) {
                    self.push(&format!("{dn} = NULL; if (rt_chan_try_recv(({cp} - 1), &{got})) {{ {dn} = {got}; }}"));
                } else {
                    self.push(&format!("memset(&{dn}, 0, sizeof {dn}); if (rt_chan_try_recv(({cp} - 1), &{got})) {{ {dn}.tag = 1; {dn}.some = {got}; }}"));
                }
            }
            ("len", [s]) => {
                let Some(sp) = self.operand(s, Some(&Ty::Str), line) else { return };
                self.push(&format!("{} = (int64_t)({}).n;", dn, sp));
                self.flush_moves(true);
            }
            ("widen", [a]) => {
                // Any fixed-width integer to Int (R-BYT-8): a value-preserving conversion; a UInt64 above Int's maximum stops.
                let Some(t) = self.operand_ty(a, line) else { return };
                let Some(v) = self.operand(a, None, line) else { return };
                if t == Ty::Int(IntTy::UInt64) {
                    self.push(&format!("if ((uint64_t)({}) > (uint64_t)INT64_MAX) rt_fail_s(\"integer overflow\");", v));
                }
                self.push(&format!("{} = (int64_t)({});", dn, v));
            }
            ("slice", [bv, off, n]) => {
                let vec_elem: Option<Ty> = match self.operand_ty(bv, line) {
                    Some(Ty::Vec(elem)) => Some((*elem).clone()),
                    _ => None,
                };
                let (Some(bp), Some(o), Some(nn)) = (self.operand(bv, None, line), self.operand(off, Some(&Ty::Int(IntTy::Int)), line), self.operand(n, Some(&Ty::Int(IntTy::Int)), line)) else { return };
                if let Some(elem) = vec_elem {
                    let ov = self.scratch(Ty::Int(IntTy::Int));
                    let nv = self.scratch(Ty::Int(IntTy::Int));
                    self.push(&format!("{ov} = {o}; {nv} = {nn};"));
                    self.push(&format!("if ({ov} < 0 || {nv} < 0 || {ov} > {bp}.len || {nv} > {bp}.len - {ov}) rt_fail_s(\"bytes index out of range\");"));
                    self.push(&format!("{dn}.data = {nv} > 0 ? rt_alloc((size_t){nv} * sizeof *{dn}.data) : NULL; {dn}.len = {nv}; {dn}.cap = {nv};"));
                    self.push(&format!("if ({nv} > 0) memcpy({dn}.data, {bp}.data + {ov}, (size_t){nv} * sizeof *{dn}.data);"));
                    if self.cg.has_chan(&elem) || self.cg.cs_kind(&elem).is_some() {
                        let r = self.retain_code(&elem, &format!("{dn}.data[i_]"));
                        if !r.is_empty() {
                            self.push(&format!("for (size_t i_ = 0; i_ < {dn}.len; i_++) {{ {r} }}"));
                        }
                    }
                } else {
                    self.push(&format!("{} = rt_slice_chk({}, {}, {});", dn, bp, o, nn));
                }
                self.flush_moves(true);
            }
            ("wrapping_add" | "wrapping_sub" | "wrapping_mul", [l, r]) => {
                let (Some(lv), Some(rv)) = (
                    self.operand(l, Some(&Ty::Int(IntTy::Int)), line),
                    self.operand(r, Some(&Ty::Int(IntTy::Int)), line),
                ) else { return };
                let op = match name {
                    "wrapping_add" => "+",
                    "wrapping_sub" => "-",
                    _ => "*",
                };
                self.push(&format!("{dn} = (int64_t)((uint64_t)({lv}) {op} (uint64_t)({rv}));"));
            }
            _ if bytes_fn(name).is_some() => {
                let cfn = bytes_fn(name).unwrap_or("");
                let wide_get: Option<(i32, &str)> = match name {
                    "bytes_get_i8" => Some((1, "(int8_t)(uint8_t)")),
                    "bytes_get_u16" => Some((2, "(uint16_t)")),
                    "bytes_get_u32" => Some((4, "(uint32_t)")),
                    "bytes_get_u64" => Some((8, "(uint64_t)")),
                    _ => None,
                };
                let mut vals = Vec::new();
                for (k, a) in args.iter().enumerate() {
                    let Some(v) = self.operand(a, None, line) else { return };
                    // J2 (lane 115): the big-endian get helper takes the handle by pointer.
                    vals.push(if (name == "bytes_get_be" || wide_get.is_some()) && k == 0 { format!("&{}", v) } else { v });
                }
                if let Some((w, _)) = wide_get {
                    vals.push(w.to_string());
                }
                if matches!(dt, Ty::Unit) {
                    self.push(&format!("{}({});", cfn, vals.join(", ")));
                    self.push(&format!("{} = 0;", dn));
                } else {
                    let cast = wide_get.map_or("", |(_, c)| c);
                    self.push(&format!("{} = {}{}({});", dn, cast, cfn, vals.join(", ")));
                }
                // No Bytes builtin keeps or returns a Bytes argument: an owned buffer moved into one is freed after it.
                self.flush_moves(true);
            }
            ("net_deadline", [ms]) => {
                let Some(mp) = self.operand(ms, Some(&Ty::Int(IntTy::Int)), line) else { return };
                self.host_emit(name, dn, dt, &[mp], false, None, line);
            }
            ("path_from_bytes", [b]) => {
                let Some(bp) = self.operand(b, Some(&Ty::Bytes), line) else { return };
                let out = self.scratch(Ty::Str);
                let st = self.scratch(Ty::Int(IntTy::Int));
                self.push(&format!("{st} = rt_path_from_bytes({bp}, &{out});"));
                self.push(&format!("memset(&{dn}, 0, sizeof {dn});"));
                self.push(&format!("if ({st} == 0) {{ {dn}.u.ok = {out}; }} else {{ {dn}.tag = 1; {dn}.u.err.tag = {st} - 1; }}"));
                self.flush_moves(true);
            }
            (n, _) if host_sig(n).is_some() => {
                let (params, ok, waits) = host_sig(n).unwrap();
                if waits || args.len() != params.len() {
                    self.refuse(format!("builtin:{}:shape", n), line);
                    return;
                }
                let mut vals = Vec::with_capacity(args.len());
                for (a, want) in args.iter().zip(params.iter()) {
                    let Some(v) = self.operand(a, Some(want), line) else { return };
                    vals.push(v);
                }
                self.host_emit(n, dn, dt, &vals, false, ok, line);
            }
            (n, _) if n.starts_with("__select_poll_") => {
                if let Some(sel_idx) = n.strip_prefix("__select_poll_").and_then(|s| s.parse::<usize>().ok()) {
                    self.emit_select_runtime(b, sel_idx, dn, args, true, line);
                } else {
                    self.refuse(format!("builtin:{}:shape", name), line);
                }
            }
            (n, _) if n.starts_with("__select_take_") => {
                if let Some((si_s, ai_s)) = n.strip_prefix("__select_take_").and_then(|s| s.split_once('_')) {
                    if let (Ok(si), Ok(ai)) = (si_s.parse::<usize>(), ai_s.parse::<usize>()) {
                        if let Some(slot) = self.sel_recv_slots.get(&(si, ai)).cloned() {
                            self.push(&format!("{dn} = {slot};"));
                        } else if let Some(slot) = self.sel_ctx_slots.get(&(si, ai)).cloned() {
                            self.push(&format!("{dn} = {slot};"));
                        } else {
                            self.push(&format!("memset(&{dn}, 0, sizeof {dn});"));
                        }
                    }
                }
            }
            (n, _) if n.starts_with("__rt_ctx_") || n.starts_with("__rt_drain_") || n.starts_with("__syncx_") => {
                self.emit_syncx_ctx_builtin(dn, dt, n, args, line);
            }
            _ => self.refuse(format!("builtin:{}:shape", name), line),
        }
    }

    fn emit_select_runtime(&mut self, _b: usize, sel_idx: usize, dn: &str, args: &[m::Operand], has_default: bool, line: u32) {
        let Some(spec) = self.mf.selects.get(sel_idx).cloned() else {
            self.refuse("select:missing-spec", line);
            return;
        };
        if spec.arms.len() > 64 {
            self.refuse("select:too-many-arms", line);
            return;
        }
        enum ArmRun {
            Recv { cslot: String, recv_slot: String, elem: Ty, bind_is_wild: bool },
            Send { cslot: String, vop: m::Operand, vt: Ty },
            CtxDone { ctx: String, err_slot: String },
            After { mp: String, dl_ns: Option<String> },
            Default,
        }
        let mut hdrs = Vec::with_capacity(spec.arms.len());
        let mut cursor = 0usize;
        let mut default_idx = 0usize;
        for (i, arm) in spec.arms.iter().enumerate() {
            match &arm.kind {
                m::MirSelectArmKind::Recv { .. } => {
                    let cop = &args[cursor];
                    cursor += 1;
                    let Some(cp) = self.operand(cop, None, line) else { return };
                    let elem = if let Some(bl) = arm.bind {
                        self.lty(bl, line).unwrap_or(Ty::Unit)
                    } else if let Some(Ty::Chan(e)) = self.operand_ty(cop, line) {
                        *e
                    } else {
                        Ty::Unit
                    };
                    let cslot = self.scratch(Ty::Int(IntTy::Int));
                    self.push(&format!("{cslot} = ({cp} - 1);"));
                    let rslot = if let Some(s) = self.sel_recv_slots.get(&(sel_idx, i)).cloned() {
                        s
                    } else {
                        let s = self.scratch(elem.clone());
                        self.sel_recv_slots.insert((sel_idx, i), s.clone());
                        s
                    };
                    hdrs.push(ArmRun::Recv { cslot, recv_slot: rslot, elem, bind_is_wild: arm.bind.is_none() });
                }
                m::MirSelectArmKind::Send { .. } => {
                    let cop = &args[cursor];
                    let vop = &args[cursor + 1];
                    cursor += 2;
                    let Some(cp) = self.operand(cop, None, line) else { return };
                    let vt = match vop {
                        m::Operand::Const(m::Const::Int(_)) => match self.operand_ty(cop, line) {
                            Some(Ty::Chan(e)) if matches!(*e, Ty::Int(_) | Ty::Float) => *e,
                            _ => {
                                let Some(t) = self.operand_ty(vop, line) else { return };
                                t
                            }
                        },
                        _ => {
                            let Some(t) = self.operand_ty(vop, line) else { return };
                            t
                        }
                    };
                    let cslot = self.scratch(Ty::Int(IntTy::Int));
                    self.push(&format!("{cslot} = ({cp} - 1);"));
                    hdrs.push(ArmRun::Send { cslot, vop: vop.clone(), vt });
                }
                m::MirSelectArmKind::CtxDone { .. } => {
                    let cop = &args[cursor];
                    cursor += 1;
                    let Some(cp) = self.operand(cop, None, line) else { return };
                    let ety = if self.cg.types.contains_key("CtxErr") {
                        Ty::Named("CtxErr".to_string())
                    } else {
                        Ty::Unit
                    };
                    let eslot = if let Some(s) = self.sel_ctx_slots.get(&(sel_idx, i)).cloned() {
                        s
                    } else {
                        let s = self.scratch(ety);
                        self.sel_ctx_slots.insert((sel_idx, i), s.clone());
                        s
                    };
                    hdrs.push(ArmRun::CtxDone { ctx: cp, err_slot: eslot });
                }
                m::MirSelectArmKind::After { .. } => {
                    let mop = &args[cursor];
                    cursor += 1;
                    let Some(mp) = self.operand(mop, Some(&Ty::Int(IntTy::Int)), line) else { return };
                    let dl_ns = if !has_default {
                        let d = self.scratch(Ty::Int(IntTy::Int));
                        self.push(&format!("{d} = ({mp} <= 0) ? 0 : (rt_dl_clock_ns() + ({mp}) * INT64_C(1000000));"));
                        Some(d)
                    } else {
                        None
                    };
                    hdrs.push(ArmRun::After { mp, dl_ns });
                }
                m::MirSelectArmKind::Default => {
                    default_idx = i;
                    hdrs.push(ArmRun::Default);
                }
            }
        }
        self.flush_moves(false);
        if has_default {
            let mask_v = self.scratch(Ty::Int(IntTy::UInt64));
            self.push(&format!("{mask_v} = 0;"));
            for (i, h) in hdrs.iter().enumerate() {
                match h {
                    ArmRun::Recv { cslot, .. } => {
                        self.push(&format!("if (rt_front_visible(rt_chans[{cslot}])) {mask_v} |= (UINT64_C(1) << {i});"));
                    }
                    ArmRun::Send { cslot, .. } => {
                        self.push(&format!(
                            "if (rt_chans[{cslot}] == &rt_dead_chan || rt_chans[{cslot}]->policy != POL_BLOCK || rt_has_room({cslot})) {mask_v} |= (UINT64_C(1) << {i});"
                        ));
                    }
                    ArmRun::CtxDone { ctx, .. } => {
                        let ch = self.cg.ctx_cancel_handle_expr(ctx);
                        self.push(&format!(
                            "if (({ch} > 0 && rt_cancel_is_fired({ch})) || (({ctx}).f_deadline_ns > 0 && rt_dl_clock_ns() >= ({ctx}).f_deadline_ns)) {mask_v} |= (UINT64_C(1) << {i});"
                        ));
                    }
                    ArmRun::After { mp, .. } => {
                        self.push(&format!("if (({mp}) <= 0) {mask_v} |= (UINT64_C(1) << {i});"));
                    }
                    ArmRun::Default => {}
                }
            }
            self.push(&format!("if ({mask_v} != 0) {{ {dn} = rt_sel_pick_ready({mask_v}); }} else {{ {dn} = {default_idx}; }}"));
        } else {
            let nodes_v = self.scratch(Ty::SelNodes(spec.arms.len()));
            self.push(&format!("memset(&{nodes_v}, 0, sizeof {nodes_v});"));
            let k = self.new_state();
            self.push(&format!("R{k}: ;"));
            self.tick(1);
            self.push("rt_tasks[rt_cur]->sel_nodes = NULL; rt_tasks[rt_cur]->sel_n = 0; rt_tasks[rt_cur]->wait_deadline_ns = 0; rt_tasks[rt_cur]->sel_after_arm = -1; rt_tasks[rt_cur]->sel_ctx_arm = -1; rt_tasks[rt_cur]->sel_ctx_dl_ns = 0;");
            self.push(&format!(
                "for (int si_ = 0; si_ < {}; si_++) {{ rt_sel_node* sn_ = &{nodes_v}.a[si_]; if (sn_->list != NULL) {{ rt_sel_list* l_ = sn_->list; if (sn_->prev != NULL) sn_->prev->next = sn_->next; else l_->head = sn_->next; if (sn_->next != NULL) sn_->next->prev = sn_->prev; else l_->tail = sn_->prev; sn_->list = NULL; sn_->prev = NULL; sn_->next = NULL; }} }}",
                spec.arms.len()
            ));
            self.push(&format!("{dn} = rt_tasks[rt_cur]->sel_winner; rt_tasks[rt_cur]->sel_winner = -1;"));
            self.push(&format!("if ({dn} >= 0) {{"));
            for (i, h) in hdrs.iter().enumerate() {
                match h {
                    ArmRun::Recv { cslot, .. } => self.push(&format!("if ({dn} == {i} && !rt_front_visible(rt_chans[{cslot}])) {dn} = -1;")),
                    ArmRun::Send { cslot, .. } => self.push(&format!(
                        "if ({dn} == {i} && rt_chans[{cslot}] != &rt_dead_chan && rt_chans[{cslot}]->policy == POL_BLOCK && !rt_has_room({cslot})) {dn} = -1;"
                    )),
                    _ => {}
                }
            }
            self.push("}");
            self.push(&format!("if ({dn} < 0) {{"));
            self.push("uint64_t smask_ = 0;");
            for (i, h) in hdrs.iter().enumerate() {
                match h {
                    ArmRun::Recv { cslot, .. } => self.push(&format!("if (rt_front_visible(rt_chans[{cslot}])) smask_ |= (UINT64_C(1) << {i});")),
                    ArmRun::Send { cslot, .. } => self.push(&format!(
                        "if (rt_chans[{cslot}] == &rt_dead_chan || rt_chans[{cslot}]->policy != POL_BLOCK || rt_has_room({cslot})) smask_ |= (UINT64_C(1) << {i});"
                    )),
                    ArmRun::CtxDone { ctx, .. } => {
                        let ch = self.cg.ctx_cancel_handle_expr(ctx);
                        self.push(&format!(
                            "if (({ch} > 0 && rt_cancel_is_fired({ch})) || (({ctx}).f_deadline_ns > 0 && rt_dl_clock_ns() >= ({ctx}).f_deadline_ns)) smask_ |= (UINT64_C(1) << {i});"
                        ));
                    }
                    ArmRun::After { mp, dl_ns } => {
                        let dl = dl_ns.as_ref().unwrap();
                        self.push(&format!("if (({mp}) <= 0 || rt_dl_clock_ns() >= {dl}) smask_ |= (UINT64_C(1) << {i});"));
                    }
                    ArmRun::Default => {}
                }
            }
            self.push(&format!("if (smask_ != 0) {{ {dn} = rt_sel_pick_ready(smask_); }} else {{"));
            self.push("int64_t min_dl_ = 0;");
            for (i, h) in hdrs.iter().enumerate() {
                match h {
                    ArmRun::Recv { cslot, .. } => self.push(&format!("rt_sel_link_chan(rt_chans[{cslot}], 0, &{nodes_v}.a[{i}], rt_cur, {i});")),
                    ArmRun::Send { cslot, .. } => self.push(&format!(
                        "if (rt_chans[{cslot}] != &rt_dead_chan && rt_chans[{cslot}]->policy == POL_BLOCK) rt_sel_link_chan(rt_chans[{cslot}], 1, &{nodes_v}.a[{i}], rt_cur, {i});"
                    )),
                    ArmRun::CtxDone { ctx, .. } => {
                        let ch = self.cg.ctx_cancel_handle_expr(ctx);
                        self.push(&format!("rt_tasks[rt_cur]->sel_ctx_arm = {i};"));
                        self.push(&format!("rt_tasks[rt_cur]->sel_ctx_dl_ns = ({ctx}).f_deadline_ns;"));
                        self.push(&format!("if ({ch} > 0) rt_cwait_attach(rt_cur, {ch});"));
                        self.push(&format!("if (({ctx}).f_deadline_ns > 0 && (min_dl_ == 0 || ({ctx}).f_deadline_ns < min_dl_)) min_dl_ = ({ctx}).f_deadline_ns;"));
                    }
                    ArmRun::After { mp, dl_ns } => {
                        let dl = dl_ns.as_ref().unwrap();
                        self.push(&format!("if (({mp}) > 0) {{ if (min_dl_ == 0 || {dl} < min_dl_) min_dl_ = {dl}; rt_tasks[rt_cur]->sel_after_arm = {i}; }}"));
                    }
                    ArmRun::Default => {}
                }
            }
            self.push(&format!("rt_tasks[rt_cur]->sel_nodes = {nodes_v}.a; rt_tasks[rt_cur]->sel_n = {}; rt_tasks[rt_cur]->sel_winner = -1; rt_tasks[rt_cur]->cancel_woke = 0;", spec.arms.len()));
            self.push("if (min_dl_ > 0) { rt_tasks[rt_cur]->wait_deadline_ns = min_dl_; rt_dl_heap_push(rt_cur); }");
            self.push(&format!("rt_tasks[rt_cur]->status = ST_WSELECT; f->h.state = {k}; rt_dispatch(rt_cur); return RT_SUSP; }} }}"));
        }
        let canceled_tag = self.cg.ctx_err_tag("Canceled");
        let expired_tag = self.cg.ctx_err_tag("DeadlineExceeded");
        self.push(&format!("switch ({dn}) {{"));
        for (i, h) in hdrs.iter().enumerate() {
            self.push(&format!("case {i}: {{"));
            match h {
                ArmRun::Recv { cslot, recv_slot, elem, bind_is_wild } => {
                    self.push(&format!("if (!rt_chan_try_recv({cslot}, &{recv_slot})) rt_fail_s(\"select recv lost readiness\");"));
                    if *bind_is_wild {
                        let fc = self.free_code(elem, recv_slot);
                        if !fc.is_empty() {
                            self.push(&fc);
                        }
                        if matches!(self.cg.shallow(elem), Ty::Handle(_)) && !self.handle_shared() {
                            self.push(&format!("if ({recv_slot} != 0) {{ rt_detach({recv_slot}); {recv_slot} = 0; }}"));
                        }
                    }
                }
                ArmRun::Send { cslot, vop, vt } => {
                    let Some(vp) = self.ensure_owned_operand(_b, None, vop, Some(vt), line) else { return };
                    let stmp = self.scratch(vt.clone());
                    self.push(&format!("{stmp} = {vp}; (void)rt_chan_send({cslot}, &{stmp});"));
                    self.flush_moves(false);
                }
                ArmRun::CtxDone { ctx, err_slot } => {
                    if self.cg.types.contains_key("CtxErr") {
                        let ch = self.cg.ctx_cancel_handle_expr(ctx);
                        self.push(&format!(
                            "memset(&{err_slot}, 0, sizeof {err_slot}); {err_slot}.tag = ({ch} > 0 && (rt_cancel_is_fired({ch}) || rt_ctx_was_canceled() != 0)) ? {canceled_tag} : {expired_tag};"
                        ));
                    } else {
                        self.push(&format!("memset(&{err_slot}, 0, sizeof {err_slot});"));
                    }
                }
                ArmRun::After { .. } | ArmRun::Default => {}
            }
            for (j, oh) in hdrs.iter().enumerate() {
                if j == i {
                    continue;
                }
                if let ArmRun::Send { vop: m::Operand::Move(l), .. } = oh {
                    if !self.mf.locals[*l].user && !matches!(self.prov[*l], Prov::Borrowed) && self.mf.locals[*l].class != m::Class::Plain {
                        self.free_moved(&[*l]);
                    }
                }
            }
            self.push("break; }");
        }
        self.push("default: break; }");
    }

    fn emit_syncx_ctx_builtin(&mut self, dn: &str, dt: &Ty, name: &str, args: &[m::Operand], line: u32) {
        if name.starts_with("__syncx_") {
            self.cg.ensure_syncx_rt();
        }
        let mut vals = Vec::with_capacity(args.len());
        let mut tys = Vec::with_capacity(args.len());
        for a in args {
            let Some(t) = self.operand_ty(a, line) else { return };
            let Some(v) = self.operand(a, Some(&t), line) else { return };
            vals.push(v);
            tys.push(t);
        }
        let lval = |this: &mut Self, v: &str, ty: &Ty| -> String {
            if !v.is_empty() && !v.contains('(') && !v.contains(' ') && !v.contains('{') {
                v.to_string()
            } else {
                let t = this.scratch(ty.clone());
                this.push(&format!("{t} = {v};"));
                t
            }
        };
        let has_syncx_err = self.cg.types.contains_key("SyncxErr");
        match name {
            "__rt_ctx_clock_ns" => self.push(&format!("{dn} = rt_dl_clock_ns();")),
            "__rt_ctx_cur_rf_num" => self.push(&format!("{dn} = rt_tasks[rt_cur]->num;")),
            "__rt_ctx_was_canceled" => self.push(&format!("{dn} = (rt_ctx_was_canceled() != 0 || rt_tasks[rt_cur]->cancelled != 0);")),
            "__rt_ctx_cancel_new" => self.push(&format!("{dn} = rt_cancel_new({});", vals[0])),
            "__rt_ctx_cancel_fire" => self.push(&format!("rt_cancel_fire({}); {dn} = 0;", vals[0])),
            "__rt_ctx_cancel_is_fired" => self.push(&format!("{dn} = (rt_cancel_is_fired({}) != 0);", vals[0])),
            "__rt_ctx_scope_enter" => self.push(&format!("{dn} = rt_ctx_scope_enter({}, {});", vals[0], vals[1])),
            "__rt_ctx_scope_exit" => self.push(&format!("rt_ctx_scope_exit({}, {}); {dn} = 0;", vals[0], vals[1])),
            "__rt_ctx_siphash" => self.push(&format!("{dn} = rt_ctx_siphash({}, {}, {}, {});", vals[0], vals[1], vals[2], vals[3])),
            "__rt_drain_install" => self.push(&format!("{dn} = rt_drain_install({});", vals[0])),
            "__rt_drain_state" => self.push(&format!("{dn} = (int64_t)rt_drain_phase;")),
            "__rt_drain_sig" => self.push(&format!("{dn} = (int64_t)rt_drain_sig;")),
            "__rt_drain_dl_ns" => self.push(&format!("{dn} = rt_drain_dl_ns;")),
            "__rt_drain_accept_tok" => self.push(&format!("{dn} = rt_drain_accept_cancel;")),
            "__rt_drain_inflight_tok" => self.push(&format!("{dn} = rt_drain_inflight_cancel;")),
            "__rt_drain_wait_chan" => {
                self.push(&format!(
                    "if (rt_drain_ev_chan < 0) {{ rt_drain_ev_chan = rt_chan_new(64, 1, sizeof(int64_t), 0, NULL); rt_chan_hold(rt_drain_ev_chan); }} {dn} = rt_drain_ev_chan + 1; if ({dn} > 0) rt_chan_hold((int)({dn} - 1));"
                ));
            }
            "__rt_drain_trigger" => self.push(&format!("rt_drain_trigger((int){}); {dn} = 0;", vals[0])),
            "__rt_drain_sim_schedule" => self.push(&format!("rt_sim_schedule_signal((int){}, (uint64_t){}); {dn} = 0;", vals[0], vals[1])),
            "__syncx_vault_new" => {
                let Ok(vc) = self.cg.cty(&tys[0]) else { self.refuse("fn:type", line); return };
                let lv = lval(self, &vals[0], &tys[0]);
                self.push(&format!("{dn} = rt_syncx_vault_new(&{lv}, sizeof({vc}));"));
            }
            "__syncx_vault_take" => {
                let vt = match self.cg.shallow(dt) { Ty::Opt(x) => *x, _ => Ty::Unit };
                let got = self.scratch(vt);
                self.push(&format!("memset(&{dn}, 0, sizeof {dn}); if (rt_syncx_vault_take({}, &{got})) {{ {dn}.tag = 1; {dn}.some = {got}; }}", vals[0]));
            }
            "__syncx_vault_put" => {
                let lv = lval(self, &vals[1], &tys[1]);
                self.push(&format!("rt_syncx_vault_put({}, &{lv}); {dn} = 0;", vals[0]));
            }
            "__syncx_vault_wait_chan" => {
                self.push(&format!("{dn} = rt_syncx_vault_wait_chan({});", vals[0]));
                self.push(&format!("if ({dn} > 0) rt_chan_hold((int)({dn} - 1));"));
            }
            "__syncx_guard_make" => {
                let Ok(vc) = self.cg.cty(&tys[1]) else { self.refuse("fn:type", line); return };
                let lv = lval(self, &vals[1], &tys[1]);
                self.push(&format!("{dn} = rt_syncx_guard_make({}, &{lv}, sizeof({vc}));", vals[0]));
            }
            "__syncx_guard_get" => self.push(&format!("rt_syncx_guard_get({}, &{dn});", vals[0])),
            "__syncx_guard_set" => {
                let lv = lval(self, &vals[1], &tys[1]);
                self.push(&format!("rt_syncx_guard_set({}, &{lv}); {dn} = 0;", vals[0]));
            }
            "__syncx_guard_release" => {
                let etag = self.cg.syncx_err_tag("AlreadyResolved");
                let se = if has_syncx_err { format!("{dn}.u.err.tag = {etag};") } else { String::new() };
                self.push(&format!("memset(&{dn}, 0, sizeof {dn}); if (!rt_syncx_guard_release(&{})) {{ {dn}.tag = 1; {se} }}", vals[0]));
            }
            "__syncx_rcu_new" => {
                let Ok(vc) = self.cg.cty(&tys[0]) else { self.refuse("fn:type", line); return };
                let lv = lval(self, &vals[0], &tys[0]);
                self.push(&format!("{dn} = rt_syncx_rcu_new(&{lv}, sizeof({vc}));"));
            }
            "__syncx_rcu_load" => self.push(&format!("rt_syncx_rcu_load({}, &{dn});", vals[0])),
            "__syncx_rcu_snap" => {
                let f = if matches!(self.cg.shallow(&tys[0]), Ty::Syncx(n, _) if n == "WatchRx") {
                    "rt_syncx_rcu_snap_rx"
                } else {
                    "rt_syncx_rcu_snap"
                };
                self.push(&format!("{dn} = {f}({});", vals[0]));
            }
            "__syncx_rcu_sub" => self.push(&format!("{dn} = rt_syncx_rcu_sub({});", vals[0])),
            "__syncx_rcu_publish" => {
                let lv = lval(self, &vals[1], &tys[1]);
                self.push(&format!("{dn} = rt_syncx_rcu_publish({}, &{lv});", vals[0]));
            }
            "__syncx_rcu_seq" => self.push(&format!("{dn} = rt_syncx_rcu_seq({});", vals[0])),
            "__syncx_rcu_seen_seq" => self.push(&format!("{dn} = rt_syncx_rcu_seen_seq({});", vals[0])),
            "__syncx_rcu_mark_seen" => self.push(&format!("rt_syncx_rcu_mark_seen({}, {}); {dn} = 0;", vals[0], vals[1])),
            "__syncx_rcu_wait_chan" => {
                self.push(&format!("{dn} = rt_syncx_rcu_wait_chan({});", vals[0]));
                self.push(&format!("if ({dn} > 0) rt_chan_hold((int)({dn} - 1));"));
            }
            "__syncx_oneshot_new" => self.push(&format!("{dn} = rt_syncx_oneshot_new();")),
            "__syncx_oneshot_tx" => self.push(&format!("{dn} = {}.f_0;", vals[0])),
            "__syncx_oneshot_rx" => self.push(&format!("{dn} = {}.f_1;", vals[0])),
            "__syncx_oneshot_send" => {
                let Ok(vc) = self.cg.cty(&tys[1]) else { self.refuse("fn:type", line); return };
                let lv = lval(self, &vals[1], &tys[1]);
                self.push(&format!("{dn} = (rt_syncx_oneshot_send(&{}, &{lv}, sizeof({vc})) != 0);", vals[0]));
            }
            "__syncx_oneshot_abort" => self.push(&format!("{dn} = (rt_syncx_oneshot_abort(&{}) != 0);", vals[0])),
            "__syncx_oneshot_try_recv" => {
                let vt = match self.cg.shallow(dt) { Ty::Res(_, x) => *x, _ => Ty::Unit };
                let got = self.scratch(vt);
                let et = self.cg.syncx_err_tag("Full");
                let ct = self.cg.syncx_err_tag("RecvClosed");
                let se = if has_syncx_err { format!("{dn}.u.err.tag = (rc_ == 2) ? {ct} : {et};") } else { String::new() };
                self.push(&format!("{{ memset(&{dn}, 0, sizeof {dn}); int rc_ = rt_syncx_oneshot_try_recv({}, &{got}); if (rc_ == 0) {{ {dn}.tag = 0; {dn}.u.ok = {got}; }} else {{ {dn}.tag = 1; {se} }} }}", vals[0]));
            }
            "__syncx_oneshot_wait_chan" => {
                self.push(&format!("{dn} = rt_syncx_oneshot_wait_chan({});", vals[0]));
                self.push(&format!("if ({dn} > 0) rt_chan_hold((int)({dn} - 1));"));
            }
            "__syncx_oneshot_close_rx" => self.push(&format!("rt_syncx_oneshot_close_rx(&{}); {dn} = 0;", vals[0])),
            "__syncx_once_new" => self.push(&format!("{dn} = rt_syncx_once_new();")),
            "__syncx_once_get" => {
                let vt = match self.cg.shallow(dt) { Ty::Opt(x) => *x, _ => Ty::Unit };
                let got = self.scratch(vt);
                self.push(&format!("memset(&{dn}, 0, sizeof {dn}); if (rt_syncx_once_get({}, &{got})) {{ {dn}.tag = 1; {dn}.some = {got}; }}", vals[0]));
            }
            "__syncx_once_start" => {
                let vt = match self.cg.shallow(dt) {
                    Ty::Opt(inner) => match self.cg.shallow(&inner) {
                        Ty::Syncx(_, a) if !a.is_empty() => a[0].clone(),
                        _ => Ty::Unit,
                    },
                    Ty::Syncx(_, a) if !a.is_empty() => a[0].clone(),
                    _ => Ty::Unit,
                };
                let got = self.scratch(vt);
                let tk = self.scratch(Ty::Syncx("OnceTicket".to_string(), Vec::new()));
                self.push(&format!("{{ memset(&{dn}, 0, sizeof {dn}); int rc_ = rt_syncx_once_start({}, &{got}, &{tk}); if (rc_ == 0) {{ {dn}.tag = 1; {dn}.some.tag = 0; {dn}.some.u.v0.a0 = {got}; }} else if (rc_ == 1) {{ {dn}.tag = 1; {dn}.some.tag = 1; {dn}.some.u.v1.a0 = {tk}; }} }}", vals[0]));
            }
            "__syncx_once_wait_chan" => {
                self.push(&format!("{dn} = rt_syncx_once_wait_chan({});", vals[0]));
                self.push(&format!("if ({dn} > 0) rt_chan_hold((int)({dn} - 1));"));
            }
            "__syncx_once_commit" => {
                let Ok(vc) = self.cg.cty(&tys[1]) else { self.refuse("fn:type", line); return };
                let lv = lval(self, &vals[1], &tys[1]);
                let etag = self.cg.syncx_err_tag("AlreadyResolved");
                let se = if has_syncx_err { format!("{dn}.u.err.tag = {etag};") } else { String::new() };
                self.push(&format!("memset(&{dn}, 0, sizeof {dn}); if (!rt_syncx_once_commit(&{}, &{lv}, sizeof({vc}))) {{ {dn}.tag = 1; {se} }}", vals[0]));
            }
            "__syncx_once_abort" => {
                let etag = self.cg.syncx_err_tag("AlreadyResolved");
                let se = if has_syncx_err { format!("{dn}.u.err.tag = {etag};") } else { String::new() };
                self.push(&format!("memset(&{dn}, 0, sizeof {dn}); if (!rt_syncx_once_abort(&{})) {{ {dn}.tag = 1; {se} }}", vals[0]));
            }
            "__syncx_bcast_new" => self.push(&format!("{dn} = rt_syncx_bcast_new({});", vals[0])),
            "__syncx_bcast_sub" => self.push(&format!("{dn} = rt_syncx_bcast_sub({});", vals[0])),
            "__syncx_bcast_send" => {
                let Ok(vc) = self.cg.cty(&tys[1]) else { self.refuse("fn:type", line); return };
                let lv = lval(self, &vals[1], &tys[1]);
                self.push(&format!("{dn} = rt_syncx_bcast_send({}, &{lv}, sizeof({vc}));", vals[0]));
            }
            "__syncx_bcast_close" => self.push(&format!("rt_syncx_bcast_close({}); {dn} = 0;", vals[0])),
            "__syncx_bcast_try_recv" => {
                let vt = match self.cg.shallow(dt) { Ty::Res(_, x) => *x, _ => Ty::Unit };
                let got = self.scratch(vt);
                let et = self.cg.syncx_err_tag("Full");
                let ct = self.cg.syncx_err_tag("Closed");
                let lt = self.cg.syncx_err_tag("Lagged");
                let (le, oe) = if has_syncx_err {
                    (format!("{dn}.u.err.tag = {lt}; {dn}.u.err.u.v{lt}.a0 = ms_;"), format!("{dn}.u.err.tag = (rc_ == 2) ? {ct} : {et};"))
                } else { (String::new(), String::new()) };
                self.push(&format!("{{ memset(&{dn}, 0, sizeof {dn}); int64_t ms_ = 0; int rc_ = rt_syncx_bcast_try_recv({}, &{got}, &ms_); if (rc_ == 0) {{ {dn}.tag = 0; {dn}.u.ok = {got}; }} else if (rc_ == 3) {{ {dn}.tag = 1; {le} }} else {{ {dn}.tag = 1; {oe} }} }}", vals[0]));
            }
            "__syncx_bcast_wait_chan" => {
                self.push(&format!("{dn} = rt_syncx_bcast_wait_chan({});", vals[0]));
                self.push(&format!("if ({dn} > 0) rt_chan_hold((int)({dn} - 1));"));
            }
            "__syncx_pool_new" => self.push(&format!("{dn} = rt_syncx_pool_new({}, {}, {});", vals[0], vals[1], vals[2])),
            "__syncx_pool_acquire" => {
                let ls = self.scratch(Ty::Syncx("Lease".to_string(), Vec::new()));
                let tk = self.scratch(Ty::Syncx("PoolInitTicket".to_string(), Vec::new()));
                let etag = self.cg.syncx_err_tag("PoolExhausted");
                let se = if has_syncx_err { format!("{dn}.u.err.tag = {etag};") } else { String::new() };
                self.push(&format!("{{ memset(&{dn}, 0, sizeof {dn}); int rc_ = rt_syncx_pool_acquire({}, &{ls}, &{tk}); if (rc_ == 0) {{ {dn}.tag = 0; {dn}.u.ok.tag = 0; {dn}.u.ok.u.v0.a0 = {ls}; }} else if (rc_ == 1) {{ {dn}.tag = 0; {dn}.u.ok.tag = 1; {dn}.u.ok.u.v1.a0 = {tk}; }} else {{ {dn}.tag = 1; {se} }} }}", vals[0]));
            }
            "__syncx_pool_wait_chan" => {
                self.push(&format!("{dn} = rt_syncx_pool_wait_chan({});", vals[0]));
                self.push(&format!("if ({dn} > 0) rt_chan_hold((int)({dn} - 1));"));
            }
            "__syncx_pool_commit" => {
                let Ok(vc) = self.cg.cty(&tys[1]) else { self.refuse("fn:type", line); return };
                let lv = lval(self, &vals[1], &tys[1]);
                let ls = self.scratch(Ty::Syncx("Lease".to_string(), Vec::new()));
                let etag = self.cg.syncx_err_tag("AlreadyResolved");
                let se = if has_syncx_err { format!("{dn}.u.err.tag = {etag};") } else { String::new() };
                self.push(&format!("memset(&{dn}, 0, sizeof {dn}); if (rt_syncx_pool_commit(&{}, &{lv}, sizeof({vc}), &{ls})) {{ {dn}.tag = 0; {dn}.u.ok = {ls}; }} else {{ {dn}.tag = 1; {se} }}", vals[0]));
            }
            "__syncx_pool_abort" => self.push(&format!("rt_syncx_pool_abort(&{}); {dn} = 0;", vals[0])),
            "__syncx_lease_get" => self.push(&format!("rt_syncx_lease_get({}, &{dn});", vals[0])),
            "__syncx_lease_return" | "__syncx_lease_evict" => {
                let etag = self.cg.syncx_err_tag("AlreadyResolved");
                let se = if has_syncx_err { format!("{dn}.u.err.tag = {etag};") } else { String::new() };
                let func = if name == "__syncx_lease_return" { "rt_syncx_lease_return" } else { "rt_syncx_lease_evict" };
                self.push(&format!("memset(&{dn}, 0, sizeof {dn}); if (!{func}(&{})) {{ {dn}.tag = 1; {se} }}", vals[0]));
            }
            "__syncx_sf_new" => {
                let mf = vals.first().map_or("65536", |s| s.as_str());
                self.push(&format!("{dn} = rt_syncx_sf_new({mf});"));
            }
            "__syncx_sf_enter_int" | "__syncx_sf_enter_bytes" => {
                let ld = self.scratch(Ty::Syncx("SfLeader".to_string(), Vec::new()));
                let atag = self.cg.syncx_err_tag("AlreadyResolved");
                let ftag = self.cg.syncx_err_tag("Full");
                let se = if has_syncx_err { format!("{dn}.u.err.tag = (rc_ == 2) ? {ftag} : {atag};") } else { String::new() };
                if name == "__syncx_sf_enter_int" {
                    self.push(&format!("{{ rt_bytes kb_ = {{0}}; memset(&{dn}, 0, sizeof {dn}); int rc_ = rt_syncx_sf_enter({}, 0, {}, kb_, &{}, &{ld}); if (rc_ == 0) {{ {dn}.tag = 0; {dn}.u.ok = {ld}; }} else {{ {dn}.tag = 1; {se} }} }}", vals[0], vals[1], vals[2]));
                } else {
                    self.push(&format!("{{ memset(&{dn}, 0, sizeof {dn}); int rc_ = rt_syncx_sf_enter({}, 1, 0, {}, &{}, &{ld}); if (rc_ == 0) {{ {dn}.tag = 0; {dn}.u.ok = {ld}; }} else {{ {dn}.tag = 1; {se} }} }}", vals[0], vals[1], vals[2]));
                }
            }
            "__syncx_sf_finish" => {
                let sf_args = match self.cg.shallow(&tys[0]) {
                    Ty::Syncx(_, a) if a.len() == 2 => a,
                    _ => match self.cg.shallow(&tys[1]) {
                        Ty::Res(e, v) => vec![*v, *e],
                        _ => vec![Ty::Unit, Ty::Unit],
                    },
                };
                let oty = Ty::Syncx("SfOutcome".to_string(), sf_args);
                let Ok(oc) = self.cg.cty(&oty) else { self.refuse("fn:type", line); return };
                let out_tmp = self.scratch(oty);
                let etag = self.cg.syncx_err_tag("AlreadyResolved");
                let se = if has_syncx_err { format!("{dn}.u.err.tag = {etag};") } else { String::new() };
                self.push(&format!("{{ memset(&{out_tmp}, 0, sizeof {out_tmp}); {out_tmp}.tag = 1; {out_tmp}.u.v1.a0 = {}; int64_t cnt_ = rt_syncx_sf_finish(&{}, &{out_tmp}, sizeof({oc}), offsetof({oc}, u.v1.a1)); memset(&{dn}, 0, sizeof {dn}); if (cnt_ >= 0) {{ {dn}.tag = 0; {dn}.u.ok = cnt_; }} else {{ {dn}.tag = 1; {se} }} }}", vals[1], vals[0]));
            }
            "__syncx_sf_forget_int" | "__syncx_sf_forget_bytes" => {
                if name == "__syncx_sf_forget_int" {
                    self.push(&format!("{{ rt_bytes kb_ = {{0}}; {dn} = (rt_syncx_sf_forget({}, 0, {}, kb_) != 0); }}", vals[0], vals[1]));
                } else {
                    self.push(&format!("{dn} = (rt_syncx_sf_forget({}, 1, 0, {}) != 0);", vals[0], vals[1]));
                }
            }
            "__syncx_eg_new" => {
                let Ok(cc) = self.cg.cty(&tys[0]) else { self.refuse("fn:type", line); return };
                let lv = lval(self, &vals[0], &tys[0]);
                let ch = self.cg.ctx_cancel_handle_expr(&lv);
                let Ok(ch_off) = self.cg.ctx_cancel_handle_offset(&cc) else { self.refuse("fn:type", line); return };
                self.push(&format!("{dn} = rt_syncx_eg_new(&{lv}, sizeof({cc}), {ch}, {ch_off}, {});", vals[1]));
            }
            "__syncx_eg_ctx" => self.push(&format!("rt_syncx_eg_ctx({}, &{dn});", vals[0])),
            "__syncx_eg_checkout" => {
                let wk = self.scratch(Ty::Syncx("EgWorker".to_string(), Vec::new()));
                let etag = self.cg.syncx_err_tag("Full");
                let se = if has_syncx_err { format!("{dn}.u.err.tag = {etag};") } else { String::new() };
                self.push(&format!("memset(&{dn}, 0, sizeof {dn}); if (rt_syncx_eg_checkout({}, &{wk})) {{ {dn}.tag = 0; {dn}.u.ok = {wk}; }} else {{ {dn}.tag = 1; {se} }}", vals[0]));
            }
            "__syncx_eg_sem_chan" => {
                self.push(&format!("{dn} = rt_syncx_eg_sem_chan({});", vals[0]));
                self.push(&format!("if ({dn} > 0) rt_chan_hold((int)({dn} - 1));"));
            }
            "__syncx_eg_wait_chan" => {
                self.push(&format!("{dn} = rt_syncx_eg_wait_chan({});", vals[0]));
                self.push(&format!("if ({dn} > 0) rt_chan_hold((int)({dn} - 1));"));
            }
            "__syncx_eg_ok" => self.push(&format!("rt_syncx_eg_ok(&{}); {dn} = 0;", vals[0])),
            "__syncx_eg_fail" => {
                let Ok(ec) = self.cg.cty(&tys[1]) else { self.refuse("fn:type", line); return };
                let lv = lval(self, &vals[1], &tys[1]);
                self.push(&format!("rt_syncx_eg_fail(&{}, &{lv}, sizeof({ec})); {dn} = 0;", vals[0]));
            }
            "__syncx_eg_wait" => {
                let et = match self.cg.shallow(dt) { Ty::Res(e, _) => *e, _ => Ty::Unit };
                let err_tmp = self.scratch(et);
                self.push(&format!("memset(&{dn}, 0, sizeof {dn}); if (rt_syncx_eg_wait({}, &{err_tmp})) {{ {dn}.tag = 1; {dn}.u.err = {err_tmp}; }}", vals[0]));
            }
            _ => self.refuse(format!("builtin:{}:shape", name), line),
        }
        self.flush_moves(true);
    }

    /// Emits a host I/O runtime call matching `cgen::host_call` (`R<k>` parking + `RT_SUSP` when `waits`, profiling wrappers,
    /// `Result[IoError, T]` construction with `HOST_RESOURCES` fd/serial setup, and `flush_moves(true)` after completion).
    #[allow(clippy::too_many_arguments)]
    fn host_emit(&mut self, name: &str, dn: &str, _dt: &Ty, vals: &[String], waits: bool, ok: Option<Ty>, line: u32) {
        if name == "net_deadline" {
            self.push(&format!("rt_net_deadline({});", vals[0]));
            self.push(&format!("{} = 0;", dn));
            self.flush_moves(true);
            return;
        }
        let fd = |v: &str| format!("({}).f_fd", v);
        let out_ty = match &ok {
            Some(Ty::Bytes) => Some(Ty::Bytes),
            Some(_) => Some(Ty::Int(IntTy::Int)),
            None => None,
        };
        let out = out_ty.map(|t| self.scratch(t));
        let call = match (name, out.as_deref()) {
            ("file_open" | "file_open_append", Some(o)) => format!("rt_file_open({}, &{})", vals[0], o),
            ("file_create", Some(o)) => format!("rt_file_create({}, &{})", vals[0], o),
            ("file_open_read", Some(o)) => format!("rt_file_open_read({}, &{})", vals[0], o),
            ("file_append", Some(o)) => format!("rt_file_append({}, {}, {}, {}, &{})", fd(&vals[0]), vals[1], vals[2], vals[3], o),
            ("file_sync", None) => format!("rt_file_sync({})", fd(&vals[0])),
            ("file_read_at", Some(o)) => format!("rt_file_read_at({}, {}, {}, {}, {}, &{})", fd(&vals[0]), vals[1], vals[2], vals[3], vals[4], o),
            ("file_size", Some(o)) => format!("rt_file_size({}, &{})", fd(&vals[0]), o),
            ("file_truncate", None) => format!("rt_file_truncate({}, {})", fd(&vals[0]), vals[1]),
            ("dir_create", None) => format!("rt_dir_create({})", vals[0]),
            ("dir_sync", None) => format!("rt_dir_sync({})", vals[0]),
            ("dir_list", Some(o)) => format!("rt_dir_list({}, &{})", vals[0], o),
            ("file_unlink", None) => format!("rt_file_unlink({})", vals[0]),
            ("file_mtime", Some(o)) => format!("rt_file_mtime({}, &{})", vals[0], o),
            ("dir_lock", Some(o)) => format!("rt_dir_lock({}, &{})", vals[0], o),
            ("file_rename", None) => format!("rt_file_rename({}, {})", vals[0], vals[1]),
            ("file_replace", None) => format!("rt_file_replace({}, {}, {}, {})", vals[0], vals[1], vals[2], vals[3]),
            ("tcp_listen", Some(o)) => format!("rt_tcp_listen({}, &{})", vals[0], o),
            ("tcp_listen_at", Some(o)) => format!("rt_tcp_listen_at({}, {}, &{})", vals[0], vals[1], o),
            ("tcp_accept", Some(o)) => format!("rt_tcp_accept({}, &{})", fd(&vals[0]), o),
            ("tcp_connect", Some(o)) => format!("rt_tcp_connect({}, &{})", vals[0], o),
            ("tcp_connect_to", Some(o)) => format!("rt_tcp_connect_to({}, {}, &{})", vals[0], vals[1], o),
            ("tcp_peer_ip4", Some(o)) => format!("rt_tcp_peer_ip4({}, &{})", fd(&vals[0]), o),
            ("tcp_listener_port", Some(o)) => format!("rt_tcp_listener_port({}, &{})", fd(&vals[0]), o),
            ("tcp_read", Some(o)) => format!("rt_tcp_read({}, {}, {}, {}, &{})", fd(&vals[0]), vals[1], vals[2], vals[3], o),
            ("stdin_read", Some(o)) => format!("rt_stdin_read({}, {}, {}, &{})", vals[0], vals[1], vals[2], o),
            ("tcp_write", Some(o)) => format!("rt_tcp_write({}, {}, {}, {}, &{})", fd(&vals[0]), vals[1], vals[2], vals[3], o),
            ("tcp_sendfile", Some(o)) => format!("rt_tcp_sendfile({}, {}, {}, {}, &{})", fd(&vals[0]), fd(&vals[1]), vals[2], vals[3], o),
            _ => {
                self.refuse(format!("builtin:{}:shape", name), line);
                return;
            }
        };
        let st = self.scratch(Ty::Int(IntTy::Int));
        let ec = self.scratch(Ty::Int(IntTy::Int));
        let none = match name {
            "file_append" => "2".to_string(),
            "file_truncate" => format!("({} < 0 ? 0 : 2)", vals[1]),
            _ => "0".to_string(),
        };
        let ps = match name {
            "tcp_read" | "stdin_read" | "file_read_at" => self.cg.site("host_read", line as usize, ""),
            "tcp_write" | "file_append" => self.cg.site("host_write", line as usize, ""),
            _ => None,
        };
        if waits {
            if !self.sm {
                self.refuse("suspend:in-plain", line);
                return;
            }
            let k = self.new_state();
            self.push(&format!("R{k}: ;"));
            self.tick(1);
            if let Some(s) = ps {
                self.push(&format!("RT_AT({s});"));
            }
            self.push(&format!("errno = 0; {st} = {call}; {ec} = errno;"));
            if ps.is_some() {
                self.push("RT_AT(0);");
            }
            self.push(&format!("if ({st} == 2) {{ f->h.state = {k}; return RT_SUSP; }}"));
        } else {
            if let Some(s) = ps {
                self.push(&format!("RT_AT({s});"));
            }
            self.push(&format!("errno = 0; {st} = {call}; {ec} = errno;"));
            if ps.is_some() {
                self.push("RT_AT(0);");
            }
        }
        self.flush_moves(true);
        let cause = format!("({ec} == 0 ? {none} : rt_os_cause_of((int){ec}))");
        self.push(&format!("memset(&{dn}, 0, sizeof {dn});"));
        match (ok, out) {
            (None, None) => {
                self.push(&format!("if ({st} != 0) {{ {dn}.tag = 1; {dn}.u.err.tag = {cause}; }}"));
            }
            (Some(Ty::Named(ref kind)), Some(out)) if HOST_RESOURCES.contains(&kind.as_str()) => {
                let h = self.scratch(Ty::Named(kind.clone()));
                self.push(&format!("memset(&{h}, 0, sizeof {h});"));
                self.push(&format!(
                    "if ({st} == 0) {{ {h}.f_fd = {out}; {h}.f_rt_serial = ++rt_serial_ctr; {dn}.u.ok = {h}; }} else {{ {dn}.tag = 1; {dn}.u.err.tag = {cause}; }}"
                ));
            }
            (Some(_), Some(out)) => {
                self.push(&format!(
                    "if ({st} == 0) {{ {dn}.u.ok = {out}; }} else {{ {dn}.tag = 1; {dn}.u.err.tag = {cause}; }}"
                ));
            }
            _ => unreachable!(),
        }
    }

    /// An in-place builtin (`Mutate`): Bytes mutators (`BYTES_MUTATING`) pass `&local`; Vec mutators (`vec_push`, `vec_pop`,
    /// `vec_swap`, `vec_clear`, `vec_set`) mutate the `Vec` slot (directly or at `path`) directly; `tcp_read`, `stdin_read`, and
    /// `file_read_at` lower as I/O host calls (`tcp_read` and `stdin_read` suspend; `file_read_at` does not).
    #[allow(clippy::too_many_arguments)]
    fn mutate(&mut self, b: usize, dest: usize, local: usize, path: &[String], name: &str, args: &[m::Operand], checked: bool, line: u32) {
        let is_bytes = bytes_fn(name).filter(|_| BYTES_MUTATING.contains(&name));
        let is_vec = matches!(name, "vec_push" | "vec_pop" | "vec_swap" | "vec_clear" | "vec_set" | "__arvec_push_in");
        let is_io = matches!(name, "tcp_read" | "stdin_read" | "file_read_at");
        if is_bytes.is_none() && !is_vec && !is_io {
            self.refuse(format!("builtin:{}", name), line);
            return;
        }
        if matches!(name, "tcp_read" | "stdin_read") && !self.sm {
            self.refuse("suspend:in-plain", line);
            return;
        }
        let Some(dt) = self.lty(dest, line) else { return };
        let Some(root_lt) = self.lty(local, line) else { return };
        let lt = if path.is_empty() {
            root_lt.clone()
        } else {
            let Some(pt) = self.path_ty(local, path) else {
                self.refuse(format!("builtin:{}:path", name), line);
                return;
            };
            self.resolve(&pt).unwrap_or_else(|| self.zonk_ty(&pt))
        };
        let overwrite_var = !self.bad && (self.needs_var_overwrite_release(dest, &dt) || self.needs_borrow_owner_overwrite_release(b, dest, &dt));
        let overwrite_rc = !self.bad && !overwrite_var && self.needs_rc_overwrite_release(b, dest);
        let dn_real = self.local(dest, true);
        let dn = if overwrite_var || overwrite_rc { self.scratch(dt.clone()) } else { dn_real.clone() };
        if is_io {
            if lt != Ty::Bytes || !path.is_empty() {
                self.refuse(format!("builtin:{}:shape", name), line);
                return;
            }
            let slot = self.local(local, false);
            match (name, args) {
                ("tcp_read", [conn, off, n]) => {
                    let (Some(c), Some(o), Some(len)) = (
                        self.operand(conn, Some(&Ty::Named("Conn".to_string())), line),
                        self.operand(off, Some(&Ty::Int(IntTy::Int)), line),
                        self.operand(n, Some(&Ty::Int(IntTy::Int)), line),
                    ) else {
                        return;
                    };
                    self.host_emit(name, &dn, &dt, &[c, format!("&{slot}"), o, len], true, Some(Ty::Int(IntTy::Int)), line);
                }
                ("stdin_read", [off, n]) => {
                    let (Some(o), Some(len)) = (
                        self.operand(off, Some(&Ty::Int(IntTy::Int)), line),
                        self.operand(n, Some(&Ty::Int(IntTy::Int)), line),
                    ) else {
                        return;
                    };
                    self.host_emit(name, &dn, &dt, &[format!("&{slot}"), o, len], true, Some(Ty::Int(IntTy::Int)), line);
                }
                ("file_read_at", [file, pos, off, n]) => {
                    let (Some(f), Some(p), Some(o), Some(len)) = (
                        self.operand(file, Some(&Ty::Named("File".to_string())), line),
                        self.operand(pos, Some(&Ty::Int(IntTy::Int)), line),
                        self.operand(off, Some(&Ty::Int(IntTy::Int)), line),
                        self.operand(n, Some(&Ty::Int(IntTy::Int)), line),
                    ) else {
                        return;
                    };
                    self.host_emit(name, &dn, &dt, &[f, p, format!("&{slot}"), o, len], false, Some(Ty::Int(IntTy::Int)), line);
                }
                _ => {
                    self.refuse(format!("builtin:{}:shape", name), line);
                    return;
                }
            }
        } else if let Some(cfn) = is_bytes {
            if lt != Ty::Bytes || !path.is_empty() {
                self.refuse(format!("builtin:{}", name), line);
                return;
            }
            let slot = self.local(local, false);
            let mut vals = vec![format!("&{}", slot)];
            for a in args {
                let Some(v) = self.operand(a, None, line) else { return };
                vals.push(v);
            }
            if matches!(dt, Ty::Unit) {
                self.push(&format!("{}({});", cfn, vals.join(", ")));
                self.push(&format!("{} = 0;", dn));
            } else {
                self.push(&format!("{} = {}({});", dn, cfn, vals.join(", ")));
            }
        } else {
            let Ty::Vec(elem_box) = lt else {
                self.refuse(format!("builtin:{}", name), line);
                return;
            };
            let elem = (*elem_box).clone();
            let base = self.local(local, true);
            let p = if path.is_empty() {
                base
            } else {
                let place = self.field_lvalue(&base, &root_lt, path);
                self.assume_nodes_for(&place);
                place
            };
            self.read[local] = true;
            match name {
                "__arvec_push_in" => {
                    let (Some(a_arg), Some(arg)) = (args.first(), args.get(1)) else {
                        self.refuse(format!("builtin:{}:shape", name), line);
                        return;
                    };
                    let Some(av) = self.operand(a_arg, Some(&Ty::Int(IntTy::Int)), line) else { return };
                    let elem_cs = self.cg.has_chan(&elem) || self.cg.cs_kind(&elem).is_some();
                    let Some(x) = (if elem_cs {
                        self.ensure_owned_operand(b, self.cur_pos.1, arg, Some(&elem), line)
                    } else {
                        self.operand(arg, Some(&elem), line)
                    }) else { return };
                    if !elem_cs {
                        let pin = self.pin_cs_code(&elem, &x);
                        if !pin.is_empty() {
                            self.push(&pin);
                        }
                    }
                    self.push(&format!(
                        "{{ int64_t rc_ = ~{p}.cap; if ({p}.len == rc_) {{ {p}.data = rt_arena_vec_grow({av}, {p}.data, {p}.len, &rc_, sizeof *{p}.data); {p}.cap = ~rc_; }} {p}.data[{p}.len++] = {x}; }}"
                    ));
                    self.push(&format!("{dn} = 0;"));
                }
                "vec_push" => {
                    let Some(arg) = args.first() else {
                        self.refuse(format!("builtin:{}:shape", name), line);
                        return;
                    };
                    let elem_cs = self.cg.has_chan(&elem) || self.cg.cs_kind(&elem).is_some();
                    let Some(x) = (if elem_cs {
                        self.ensure_owned_operand(b, self.cur_pos.1, arg, Some(&elem), line)
                    } else {
                        self.operand(arg, Some(&elem), line)
                    }) else { return };
                    if !elem_cs {
                        let pin = self.pin_cs_code(&elem, &x);
                        if !pin.is_empty() {
                            self.push(&pin);
                        }
                    }
                    self.push(&format!(
                        "if ({p}.len == {p}.cap) {p}.data = rt_vec_grow({p}.data, {p}.len, &{p}.cap, sizeof *{p}.data); {p}.data[{p}.len++] = {x};"
                    ));
                    self.push(&format!("{dn} = 0;"));
                }
                "vec_pop" => {
                    self.push(&format!("memset(&{dn}, 0, sizeof {dn}); if ({p}.len > 0) {{ {dn}.tag = 1; {dn}.some = {p}.data[--{p}.len]; }}"));
                }
                "vec_swap" => {
                    let (Some(a0), Some(a1)) = (args.first(), args.get(1)) else {
                        self.refuse(format!("builtin:{}:shape", name), line);
                        return;
                    };
                    let (Some(iv), Some(jv)) = (self.operand(a0, Some(&Ty::Int(IntTy::Int)), line), self.operand(a1, Some(&Ty::Int(IntTy::Int)), line)) else { return };
                    let a = self.scratch(Ty::Int(IntTy::Int));
                    let c = self.scratch(Ty::Int(IntTy::Int));
                    let te = self.scratch(elem);
                    self.push(&format!("{a} = {iv}; {c} = {jv};"));
                    self.push(&format!("if ((uint64_t){a} >= (uint64_t){p}.len || (uint64_t){c} >= (uint64_t){p}.len) rt_vec_swap_oob({p}.len, {a}, {c});"));
                    self.push(&format!("{te} = {p}.data[{a}]; {p}.data[{a}] = {p}.data[{c}]; {p}.data[{c}] = {te};"));
                    self.push(&format!("{dn} = 0;"));
                }
                "vec_clear" => {
                    if let Some(k) = self.cg.cs_kind(&elem) {
                        let d = cs_code('d', &k, &format!("{p}.data[i_]"));
                        self.push(&format!("for (size_t i_ = 0; i_ < {p}.len; i_++) {{ {d} }}"));
                    }
                    self.push(&format!("{p}.len = 0; {dn} = 0;"));
                }
                "vec_set" => {
                    let (Some(a_idx), Some(a_val)) = (args.first(), args.get(1)) else {
                        self.refuse(format!("builtin:{}:shape", name), line);
                        return;
                    };
                    let Some(ix) = self.operand(a_idx, Some(&Ty::Int(IntTy::Int)), line) else { return };
                    let iv = self.scratch(Ty::Int(IntTy::Int));
                    self.push(&format!("{iv} = {ix};"));
                    let mut lhs = format!("{p}.data[{iv}]");
                    let mut at = elem.clone();
                    let path_empty = args.len() <= 3;
                    for seg_op in args.get(3..).unwrap_or(&[]) {
                        let m::Operand::Const(m::Const::Str(f)) = seg_op else {
                            self.refuse(format!("builtin:{}:shape", name), line);
                            return;
                        };
                        let Ty::Named(sn) = self.cg.shallow(&at) else {
                            self.refuse(format!("builtin:{}:shape", name), line);
                            return;
                        };
                        let Some(ft) = self.cg.types.get(&sn).and_then(|i| i.fields.iter().find(|(x, _)| x == f)).map(|(_, t)| t.clone()) else {
                            self.refuse(format!("builtin:{}:shape", name), line);
                            return;
                        };
                        lhs.push_str(&format!(".f_{f}"));
                        at = ft;
                    }
                    let count_cs = (path_empty || !self.cg.is_rc(&elem)) && (self.cg.has_chan(&at) || self.cg.cs_kind(&at).is_some());
                    let Some(v) = (if count_cs {
                        self.ensure_owned_operand(b, self.cur_pos.1, a_val, Some(&at), line)
                    } else {
                        self.operand(a_val, Some(&at), line)
                    }) else { return };
                    let (vec_proved, base_name) = match args.get(2) {
                        Some(m::Operand::Const(m::Const::Str(s))) => match s.strip_prefix('\0') {
                            Some(orig) => (true, orig),
                            None => (false, s.as_str()),
                        },
                        _ => (false, "Vec"),
                    };
                    if checked && !vec_proved {
                        self.push(&format!("if ((uint64_t){iv} >= (uint64_t){p}.len) rt_vec_oob(\"{}\", {p}.len, {iv});", c_escape(base_name)));
                    } else if proof_check_on() {
                        self.push(&format!("if ((uint64_t){iv} >= (uint64_t){p}.len) rt_fail_s(\"rt_unsound: vec_set\");"));
                    }
                    if count_cs {
                        let rel = self.release_rc_code(&at, &lhs);
                        if !rel.is_empty() {
                            let tv = self.scratch(at.clone());
                            self.push(&format!("{tv} = {v};"));
                            self.push(&rel);
                            self.push(&format!("{lhs} = {tv}; {dn} = 0;"));
                        } else {
                            self.push(&format!("{lhs} = {v}; {dn} = 0;"));
                        }
                    } else {
                        let pin = self.pin_cs_code(&at, &v);
                        if !pin.is_empty() {
                            self.push(&pin);
                        }
                        self.push(&format!("{lhs} = {v}; {dn} = 0;"));
                    }
                }
                _ => unreachable!(),
            }
        }
        if overwrite_var && !self.bad {
            self.release_overwrite_var(dest, &dt, &dn_real);
            self.push(&format!("{dn_real} = {dn};"));
        } else if overwrite_rc && !self.bad {
            let rel = self.release_rc_code(&dt, &dn_real);
            self.push(&rel);
            self.push(&format!("{dn_real} = {dn};"));
        }
        self.flush_moves(!is_vec);
    }

    fn spawn(&mut self, b: usize, dn: &str, name: &str, args: &[m::Operand], line: u32, detach: bool) {
        let Some(&ci) = self.cg.fn_idx.get(name) else {
            self.refuse(format!("call:unknown:{}", name), line);
            return;
        };
        if !self.cg.fns[ci].sm {
            self.refuse("rvalue:Spawn:plain-target", line);
            return;
        }
        let params = self.cg.fns[ci].params.clone();
        let mut vals = Vec::new();
        let mut tys = Vec::new();
        for (i, a) in args.iter().enumerate() {
            let is_borrow_or_var = self.cg.fns[ci].def.params.get(i).is_some_and(|p| p.ty.name == "borrow" || p.ty.name == "var");
            let pt = params.get(i).cloned();
            let v = if !is_borrow_or_var {
                self.ensure_owned_operand(b, None, a, pt.as_ref(), line)
            } else {
                self.operand(a, pt.as_ref(), line)
            };
            let Some(v) = v else { return };
            let Some(t) = self.operand_ty(a, line) else { return };
            if !is_borrow_or_var && self.cg.is_rc(&t) {
                let h = self.cg.ph('H', t.clone());
                self.push(&format!("{h}({v});"));
            }
            vals.push(v);
            tys.push(t);
        }
        let ret = self.cg.fns[ci].ret.clone();
        self.cg.facts.spawns.push((self.fi, ci, tys.clone(), ret.clone()));
        let cn = self.cg.cnames[ci].clone();
        self.push(&format!("{dn} = rt_spawn(\"{}\", (rt_fhdr*){cn}_new({}));", c_escape(name), vals.join(", ")));
        if let Ok(Some(d)) = self.cg.handle_drop(&Ty::Handle(Box::new(ret.clone()))) {
            self.push(&format!("rt_result_drop({dn}, {d});"));
        }
        // The handle of a spawn statement is detached on the spot (the AST emitter's `rt_detach` after the statement); a kept handle is
        // detached by its `Drop` (below).
        if detach {
            self.push(&format!("rt_detach({dn});"));
        }
    }

    fn release_discarded_dest(&mut self, dest: usize, dt: &Ty, dn: &str, target: usize) -> bool {
        if self.var_param[dest] || self.has_drop_flag[dest] || self.syn_live_in[target][dest] {
            return false;
        }
        if !self.owns(dt, &mut Vec::new()) {
            return false;
        }
        let rc = self.rc_own[dest] && self.is_rc(dt);
        match self.prov[dest] {
            Prov::Owned => {
                let c = self.free_code(dt, dn);
                if !c.is_empty() {
                    self.push(&c);
                }
                true
            }
            Prov::Mixed => {
                if let Some(fo) = self.own_flags[dest].clone() {
                    let c = self.free_code(dt, dn);
                    let shadow_clear = self.own_shadows[dest].as_ref().map(|(_, s)| format!(" memset(&{s}, 0, sizeof {s});")).unwrap_or_default();
                    self.push(&format!("if ({fo}) {{ {c}{shadow_clear} {fo} = 0; }}"));
                    if rc {
                        let rel = self.release_rc_code(dt, dn);
                        self.push(&format!("if (!({fo})) {{ {rel} }}"));
                    }
                    true
                } else {
                    false
                }
            }
            Prov::Borrowed | Prov::None => false,
        }
    }

    fn rc_edge_drops(&mut self, live_at_term: &[u64], tgt: usize) -> String {
        let mut drops = String::new();
        for i in 0..self.rc_locals.len() {
            let l = self.rc_locals[i];
            if !self.has_drop_flag[l] && !self.moved_here.contains(&l) && self.rc_bit(live_at_term, l) && !self.rc_bit(&self.rc_live_in[tgt], l) {
                if let Some(t) = self.lty(l, 0) {
                    if self.is_rc(&t) {
                        let p = self.local(l, false);
                        let c = self.release_rc_code(&t, &p);
                        if !c.is_empty() {
                            drops.push_str(&c);
                            drops.push(' ');
                        }
                    }
                }
            }
        }
        drops
    }

    fn term(&mut self, b: usize, bl: &m::Block, live_at_term: &[u64]) {
        self.moved.clear();
        self.moved_here.clear();
        self.cur_pos = (b, None);
        let line = bl.line;
        match &bl.term {
            m::Terminator::Goto(t) => {
                let drops = self.rc_edge_drops(live_at_term, *t);
                if !drops.is_empty() {
                    self.push(&drops);
                }
                if self.next != Some(*t) {
                    let g = self.goto(*t);
                    self.push(&g);
                }
            }
            m::Terminator::Branch { cond, then, els } => {
                let Some(c) = self.operand(cond, Some(&Ty::Bool), line) else { return };
                let drops_then = self.rc_edge_drops(live_at_term, *then);
                let drops_els = self.rc_edge_drops(live_at_term, *els);
                if self.next == Some(*els) && drops_els.is_empty() {
                    let gt = self.goto(*then);
                    self.push(&format!("if ({c}) {{ {drops_then}{gt} }}"));
                } else if self.next == Some(*then) && drops_then.is_empty() {
                    let ge = self.goto(*els);
                    self.push(&format!("if (!({c})) {{ {drops_els}{ge} }}"));
                } else {
                    let gt = self.goto(*then);
                    self.push(&format!("if ({c}) {{ {drops_then}{gt} }}"));
                    if !drops_els.is_empty() {
                        self.push(&drops_els);
                    }
                    if self.next != Some(*els) {
                        let ge = self.goto(*els);
                        self.push(&ge);
                    }
                }
            }
            m::Terminator::Switch { scrut, arms } => {
                let Some(st) = self.lty(*scrut, line) else { return };
                let Some(names) = variant_names(self.cg, &st) else {
                    if let Some((_, tgt)) = arms.iter().find(|(a, _)| a.is_none()) {
                        let drops = self.rc_edge_drops(live_at_term, *tgt);
                        if !drops.is_empty() {
                            self.push(&drops);
                        }
                        if self.next != Some(*tgt) {
                            let g = self.goto(*tgt);
                            self.push(&g);
                        }
                        return;
                    }
                    self.refuse("switch:non-enum", line);
                    return;
                };
                let sv = self.local(*scrut, false);
                if self.is_niche(&st) {
                    let none_tgt = arms
                        .iter()
                        .find(|(a, _)| a.as_deref() == Some("None"))
                        .or_else(|| arms.iter().find(|(a, _)| a.is_none()))
                        .map(|(_, t)| *t);
                    let some_tgt = arms
                        .iter()
                        .find(|(a, _)| a.as_deref() == Some("Some"))
                        .or_else(|| arms.iter().find(|(a, _)| a.is_none()))
                        .map(|(_, t)| *t);
                    match (none_tgt, some_tgt) {
                        (Some(nt), Some(stgt)) if nt == stgt => {
                            let drops = self.rc_edge_drops(live_at_term, nt);
                            if !drops.is_empty() {
                                self.push(&drops);
                            }
                            if self.next != Some(nt) {
                                let g = self.goto(nt);
                                self.push(&g);
                            }
                        }
                        (Some(nt), Some(stgt)) => {
                            let dn_d = self.rc_edge_drops(live_at_term, nt);
                            let ds_d = self.rc_edge_drops(live_at_term, stgt);
                            if self.next == Some(stgt) && ds_d.is_empty() {
                                let gn = self.goto(nt);
                                self.push(&format!("if ({sv} == NULL) {{ {dn_d}{gn} }}"));
                            } else if self.next == Some(nt) && dn_d.is_empty() {
                                let gs = self.goto(stgt);
                                self.push(&format!("if ({sv} != NULL) {{ {ds_d}{gs} }}"));
                            } else {
                                let gn = self.goto(nt);
                                self.push(&format!("if ({sv} == NULL) {{ {dn_d}{gn} }}"));
                                if !ds_d.is_empty() {
                                    self.push(&ds_d);
                                }
                                if self.next != Some(stgt) {
                                    let gs = self.goto(stgt);
                                    self.push(&gs);
                                }
                            }
                        }
                        _ => self.refuse("switch:variant", line),
                    }
                    return;
                }
                let head = if matches!(&st, Ty::Named(n) if self.cg.borrowed_ports.contains_key(n)) {
                    format!("switch ({sv}.vt->tag) {{")
                } else if self.is_node(&st) {
                    self.assume_nodes_for(&sv);
                    format!("switch ((*{sv}).tag) {{")
                } else {
                    format!("switch ({sv}.tag) {{")
                };
                let mut text = head;
                let mut default = None;
                for (arm, tgt) in arms {
                    match arm {
                        Some(v) => match names.iter().position(|n| n == v) {
                            Some(vi) => {
                                let drops = self.rc_edge_drops(live_at_term, *tgt);
                                let g = self.goto(*tgt);
                                text.push_str(&format!(" case {vi}: {drops}{g}"));
                            }
                            None => {
                                self.refuse("switch:variant", line);
                                return;
                            }
                        },
                        None => default = default.or(Some(*tgt)),
                    }
                }
                if let Some(t) = default {
                    let drops = self.rc_edge_drops(live_at_term, t);
                    let g = self.goto(t);
                    text.push_str(&format!(" default: {drops}{g}"));
                }
                text.push_str(" }");
                self.push(&text);
            }
            m::Terminator::Return(o) => {
                let ret = self.cg.fns[self.fi].ret.clone();
                let ret_borrows = self.cg.fns[self.fi].def.ret.as_ref().is_some_and(|t| t.name == "borrow");
                let borrow_vec_ret = ret_borrows && matches!(ret, Ty::Vec(_));
                let v = if !ret_borrows || borrow_vec_ret {
                    self.ensure_owned_operand(b, None, o, Some(&ret), line)
                } else {
                    self.operand(o, Some(&ret), line)
                };
                if let Some(v) = v {
                    let rv = if self.sm {
                        self.push(&format!("f->ret = {v};"));
                        String::new()
                    } else if ret != Ty::Unit {
                        let tmp = self.scratch(ret.clone());
                        self.push(&format!("{tmp} = {v};"));
                        if ret_borrows && self.is_rc(&ret) {
                            let need_retain = match o {
                                m::Operand::Copy(_) => true,
                                m::Operand::Move(l) => !self.moved.contains(l),
                                m::Operand::Const(_) => false,
                            };
                            if need_retain {
                                let r = self.retain_code(&ret, &tmp);
                                if !r.is_empty() {
                                    self.push(&r);
                                }
                            }
                        }
                        tmp
                    } else {
                        v
                    };
                    if self.sm && ret_borrows && self.is_rc(&ret) {
                        let need_retain = match o {
                            m::Operand::Copy(_) => true,
                            m::Operand::Move(l) => !self.moved.contains(l),
                            m::Operand::Const(_) => false,
                        };
                        if need_retain {
                            let r = self.retain_code(&ret, "f->ret");
                            if !r.is_empty() {
                                self.push(&r);
                            }
                        }
                    }
                    self.flush_moves(false);
                    // B-1858: the call results a `borrow` declaration bound are freed (the AST emitter's scope end).
                    for d in self.borrow_call_owners() {
                        self.free_held(d, line);
                    }
                    for i in 0..self.rc_locals.len() {
                        let l = self.rc_locals[i];
                        if !self.has_drop_flag[l] && !self.moved_here.contains(&l) && (self.rc_bit(live_at_term, l) || (l < self.mf.nparams && !self.rc_bit(&self.rc_live_in[0], l) && self.def_count[l] == 1)) {
                            self.release_implicit_rc(l);
                        }
                    }
                    for slot in self.tco.clone().into_iter().flatten() {
                        self.push(&format!("rt_str_release_slot(&{slot});"));
                    }
                    if self.sm {
                        self.push("rt_slot_pop(f->smark);");
                        self.push("return RT_RET;");
                    } else {
                        self.push(&format!("/*RT_PLAIN_EXIT*/ return {rv};"));
                    }
                }
            }
            m::Terminator::Call { dest, callee, args, target, tail } => self.call(b, *dest, callee, args, *target, *tail, line, live_at_term),
            m::Terminator::Suspend { kind, dest, args, target, callee } => self.suspend(b, *kind, *dest, args, *target, line, callee, live_at_term),
            m::Terminator::Unreachable => self.push("__builtin_unreachable();"),
        }
    }

    fn drop_local(&mut self, l: usize, line: u32) {
        match self.lty(l, line) {
            // A handle detaches its riverflow when its scope ends (lane 134), unless the function may hold copies of a handle: the guard is
            // `RT_HS_<function>_`, defined for the whole function. The zero is the drop flag: a move of the handle leaves it.
            Some(Ty::Handle(_)) => {
                let p = self.local(l, false);
                self.hs_used = true;
                let cn = self.cg.cnames[self.fi].clone();
                self.push(&format!("if (!RT_HS_{cn}_) {{ rt_detach({p}); {p} = 0; }}"));
            }
            // The owner of a buffer or counted value frees/releases it (D5). A borrow (a parameter, a read of a place, a view, a call result that borrows)
            // frees no buffer; a local whose definitions disagree (`Prov::Mixed`) uses its runtime ownership flag (`o<l>`). Counted node references
            // owned by `rc_own[l]` are released regardless of buffer-borrow status.
            Some(t) if self.manages(&t) => {
                let owns_buf = self.owns_outside(&t);
                let release_rc = self.rc_own[l] && self.is_rc(&t);
                if owns_buf {
                    match (self.mf.locals[l].class, self.prov[l]) {
                        (_, Prov::Borrowed | Prov::None) | (m::Class::Plain, _) => {
                            if release_rc {
                                let p = self.local(l, false);
                                let rc = self.release_rc_code(&t, &p);
                                self.push(&rc);
                            }
                        }
                        (_, Prov::Mixed) => {
                            let p = self.local(l, false);
                            let c = self.free_code(&t, &p);
                            if let Some(fo) = self.own_flags[l].clone() {
                                if let Some((_, shadow)) = self.own_shadows[l].clone() {
                                    self.push(&format!("if ({fo}) {{ {c} {fo} = 0; memset(&{shadow}, 0, sizeof {shadow}); }}"));
                                } else {
                                    self.push(&format!("if ({fo}) {{ {c} {fo} = 0; }}"));
                                }
                                if release_rc {
                                    let rc = self.release_rc_code(&t, &p);
                                    self.push(&format!("if (!({fo})) {{ {rc} }}"));
                                }
                            } else if release_rc {
                                let rc = self.release_rc_code(&t, &p);
                                self.push(&rc);
                            }
                        }
                        (m::Class::Unique | m::Class::Resource | m::Class::Counted | m::Class::Unknown | m::Class::Borrow, Prov::Owned) => {
                            if l < self.mf.nparams && self.mf.locals[l].class == m::Class::Borrow {
                                if release_rc {
                                    let p = self.local(l, false);
                                    let rc = self.release_rc_code(&t, &p);
                                    self.push(&rc);
                                }
                            } else {
                                let p = self.local(l, false);
                                let c = self.free_code(&t, &p);
                                self.push(&c);
                            }
                        }
                    }
                } else if release_rc {
                    let p = self.local(l, false);
                    let rc = self.release_rc_code(&t, &p);
                    self.push(&rc);
                }
                if self.holds_res(&t) && !self.var_param[l] && self.mf.locals[l].class != m::Class::Borrow && self.prov[l] != Prov::Borrowed {
                    let p = self.local(l, false);
                    let clr = self.clear_res_serial_code(&t, &p);
                    if !clr.is_empty() {
                        self.push(&clr);
                    }
                    if self.track_res_slots() && !self.cg.fns[self.fi].unwinder {
                        let unreg = self.unreg_res_slots_code(&p);
                        self.push(&unreg);
                    }
                }
            }
            Some(t) if self.holds_res(&t) && !self.var_param[l] && self.mf.locals[l].class != m::Class::Borrow && self.prov[l] != Prov::Borrowed => {
                let p = self.local(l, false);
                let clr = self.clear_res_serial_code(&t, &p);
                if !clr.is_empty() {
                    self.push(&clr);
                }
                if self.track_res_slots() && !self.cg.fns[self.fi].unwinder {
                    let unreg = self.unreg_res_slots_code(&p);
                    self.push(&unreg);
                }
            }
            _ => {}
        }
    }

    fn release_before_tail_jump(&mut self, target: usize, line: u32, live_at_term: &[u64]) {
        let post_drops = post_call_drops(self.mf, target);
        for l in 0..self.mf.nparams {
            if self.moved_here.contains(&l) {
                continue;
            }
            if self.rc_own[l] {
                if let Some(t) = self.lty(l, line) {
                    let p = self.local(l, false);
                    let rc = self.release_rc_code(&t, &p);
                    if !rc.is_empty() {
                        self.push(&rc);
                    }
                }
            } else if self.has_drop_flag[l] {
                self.drop_local(l, line);
            }
        }
        for d in self.borrow_call_owners() {
            if !self.moved_here.contains(&d) {
                self.free_held(d, line);
            }
        }
        for l in self.mf.nparams..self.mf.locals.len() {
            if self.moved_here.contains(&l) {
                continue;
            }
            if self.rc_own[l] && !self.has_drop_flag[l] && self.rc_bit(live_at_term, l) {
                self.release_implicit_rc(l);
            } else if post_drops.contains(&l) {
                self.drop_local(l, line);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn tail_call(&mut self, b: usize, dest: usize, ci: usize, callee: &str, args: &[m::Operand], target: usize, line: u32, live_at_term: &[u64]) {
        let is_self = !self.self_musttail && callee == self.mf.name;
        let mut temps = Vec::with_capacity(args.len());
        let mut taken: Vec<(String, String)> = Vec::new();
        for (i, a) in args.iter().enumerate() {
            let want = self.cg.fns[ci].params[i].clone();
            let is_borrow = self.cg.fns[ci].def.params.get(i).is_some_and(|p| p.ty.name == "borrow");
            if is_self {
                if let Some(slot) = self.tco.get(i).cloned().flatten() {
                    let same = matches!(a, m::Operand::Copy(l) | m::Operand::Move(l) if *l == i);
                    let v = if same {
                        self.operand(a, Some(&want), line)
                    } else {
                        self.ensure_owned_operand(b, None, a, Some(&want), line)
                    };
                    let Some(v) = v else { return };
                    let tmp = self.scratch(want);
                    self.push(&format!("{tmp} = {v};"));
                    if !same {
                        taken.push((slot, tmp.clone()));
                    }
                    temps.push(tmp);
                    continue;
                }
            }
            let v = if !is_borrow {
                self.ensure_owned_operand(b, None, a, Some(&want), line)
            } else {
                self.operand(a, Some(&want), line)
            };
            let Some(v) = v else { return };
            let tmp = self.scratch(want);
            self.push(&format!("{tmp} = {v};"));
            temps.push(tmp);
        }
        self.cg.facts.calls.push((self.fi, ci));
        self.flush_moves(false);
        self.release_before_tail_jump(target, line, live_at_term);
        for d in self.borrow_call_owners() {
            self.free_held(d, line);
        }
        let extra = mir_tail_owed(self.mf, dest, target).unwrap_or(0);
        if self.ticks && extra > 0 {
            self.cg.owed_used = true;
            self.push(&format!("tc_owed += {extra};"));
        }
        if is_self {
            for (slot, tmp) in &taken {
                self.push(&format!("rt_str_release_slot(&{slot});"));
                self.push(&format!("{slot} = {tmp};"));
            }
            for (i, tmp) in temps.iter().enumerate() {
                let p = self.place_name(i);
                self.push(&format!("{p} = {tmp};"));
            }
            self.push("goto tc_top;");
            self.tail_used = true;
        } else {
            for slot in self.tco.clone().into_iter().flatten() {
                self.push(&format!("rt_str_release_slot(&{slot});"));
            }
            let cname = self.cg.cnames[ci].clone();
            self.push(&format!("__attribute__((musttail)) return {cname}({});", temps.join(", ")));
            self.has_musttail = true;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn call(&mut self, b: usize, dest: usize, callee: &str, args: &[m::Operand], target: usize, tail: bool, line: u32, live_at_term: &[u64]) {
        let Some(&ci) = self.cg.fn_idx.get(callee) else {
            self.refuse(format!("call:unknown:{}", callee), line);
            return;
        };
        if self.cg.fns[ci].params.len() != args.len() {
            self.refuse("call:arity", line);
            return;
        }
        let Some(dt) = self.lty(dest, line) else { return };
        let callee_sm = self.cg.fns[ci].sm;
        if callee_sm && !self.sm {
            self.refuse("call:state-machine:from-plain", line);
            return;
        }
        if tail && !self.sm && !callee_sm {
            self.tail_call(b, dest, ci, callee, args, target, line, live_at_term);
            return;
        }
        // Function entry is a cancellation point (R-CAN-2). Only a state machine can have cancelled itself.
        // Check BEFORE ensure_owned_operand retains/clones arguments or moves caller locals (B-2297 / RT2-04),
        // and insertion-sort any unnamed temporary resource argument (owned or fresh `borrow`) by serial.
        if self.sm {
            let mut extra_regs = Vec::new();
            let mut seen_res_locals = Vec::new();
            for (i, a) in args.iter().enumerate() {
                let var_param = self.cg.fns[ci].def.params.get(i).is_some_and(|p| p.ty.name == "var");
                if var_param {
                    continue;
                }
                if let m::Operand::Move(l) | m::Operand::Copy(l) = a {
                    if !seen_res_locals.contains(l) && !self.is_res_binding(*l) && !self.var_param[*l] && self.mf.locals[*l].class != m::Class::Borrow && self.prov[*l] != Prov::Borrowed {
                        seen_res_locals.push(*l);
                        if let Some(t) = self.lty(*l, line) {
                            if self.holds_res(&t) {
                                let p = self.place_name(*l);
                                let specs = self.cg.resource_slot_specs(&p, &t);
                                if !specs.is_empty() {
                                    let stmts: Vec<String> = specs.into_iter().map(|(c, v, s, k)| super::repush_slot_stmt(c.as_deref(), &v, &s, k)).collect();
                                    if self.prov[*l] == Prov::Mixed {
                                        if let Some(fo) = self.own_flags[*l].clone() {
                                            extra_regs.push(format!("if ({fo}) {{ {} }}", stmts.join(" ")));
                                        }
                                    } else {
                                        extra_regs.extend(stmts);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if extra_regs.is_empty() {
                self.push("if (rt_forced(rt_cur)) { rt_begin_unwind(); return RT_UNWOUND; }");
            } else {
                self.push(&format!("if (rt_forced(rt_cur)) {{ {} rt_begin_unwind(); return RT_UNWOUND; }}", extra_regs.join(" ")));
            }
        }
        let mut vals = Vec::new();
        let mut var_roots: Vec<usize> = Vec::new();
        for (i, a) in args.iter().enumerate() {
            // A `var` argument is the address a `take_var` made (lane 498, D1). One local given twice would put two `restrict` pointers on one slot
            // (D4): the checker refuses that source (E0118), so a MIR of that shape is refused by name, never emitted.
            let var_param = self.cg.fns[ci].def.params.get(i).is_some_and(|p| p.ty.name == "var");
            let root = match a {
                m::Operand::Copy(d) | m::Operand::Move(d) => self.addr[*d],
                m::Operand::Const(_) => None,
            };
            match (var_param, root) {
                (true, Some(l)) => {
                    if var_roots.contains(&l) {
                        self.refuse("param:var:alias", line);
                        return;
                    }
                    var_roots.push(l);
                    let v = self.addr_of(l);
                    vals.push(v);
                    continue;
                }
                (true, None) => {
                    self.refuse("param:var", line);
                    return;
                }
                (false, _) => {}
            }
            let want = self.cg.fns[ci].params[i].clone();
            let owning_param = self.cg.fns[ci].def.params.get(i).is_some_and(|p| p.ty.name != "borrow" && p.ty.name != "var");
            let v = if owning_param {
                self.ensure_owned_operand(b, None, a, Some(&want), line)
            } else {
                self.operand(a, Some(&want), line)
            };
            let Some(v) = v else { return };
            vals.push(v);
        }
        let argstr = vals.join(", ");
        // An owner moved into a `borrow` parameter stays the caller's: the callee only reads it, and nothing drops it after the move (the MIR
        // has no `Drop` for a moved local), so the caller frees it after the call (the AST emitter's `free_after`).
        // Lane 548 (D1, D2): not when the callee's result may point into that argument (`fn keepR(r: borrow R): borrow[r] R`, called with
        // `keepR({ let r = R { .. }; r })`): the value the block made is then kept, as the AST emitter keeps it (cgen.rs `call`, lane 510), because
        // freeing it here leaves the result pointing into freed memory. It is never freed (the AST C's leak of one block per call, lane 510
        // FINDING 3); an argument the result does not borrow from is still freed after the call.
        let consume: Vec<usize> = args
            .iter()
            .enumerate()
            .filter_map(|(i, a)| match a {
                m::Operand::Move(l)
                    if self.cg.fns[ci].def.params.get(i).is_some_and(|p| p.ty.name == "borrow") && self.moved.contains(l) && !result_borrows_param(self.cg.fns[ci].def, i) =>
                {
                    Some(*l)
                }
                _ => None,
            })
            .collect();
        self.moved.retain(|l| !consume.contains(l));
        let overwrite_var = self.needs_var_overwrite_release(dest, &dt) || self.needs_borrow_owner_overwrite_release(b, dest, &dt);
        let overwrite_rc = !overwrite_var && self.needs_rc_overwrite_release(b, dest);
        let dn_real = self.local(dest, true);
        let dn = if overwrite_var || overwrite_rc { self.scratch(dt.clone()) } else { dn_real.clone() };
        let cname = self.cg.cnames[ci].clone();
        self.cg.facts.calls.push((self.fi, ci));
        if !callee_sm {
            self.cg.plain_called.insert(ci);
            self.cg.plain_edges.insert((self.fi, ci));
            if self.ticks && self.cg.towes.contains(callee) {
                self.cg.owed_used = true;
                self.push(&format!("{{ int64_t owed_ = tc_owed; tc_owed = 0; {dn} = {cname}({argstr}); rt_tick(tc_owed); tc_owed = owed_; }}"));
            } else {
                self.push(&format!("{} = {}({});", dn, cname, argstr));
            }
            self.flush_moves(false);
            self.free_moved(&consume);
        } else {
            let k = self.new_state();
            self.push(&format!("f->h.child = (rt_fhdr*){}_new({});", cname, argstr));
            // The callee's frame owns what was moved into it from here on: the caller's places are emptied before it can be cancelled.
            self.flush_moves(false);
            self.push("rt_push_child(f->h.child);");
            if direct_calls_on() && self.cg.sm_height.get(ci).map_or(false, |&h| h <= DIRECT_CALL_DEPTH) {
                // Lane 285 D1: the callee's step runs here, on its frame; the resume state is stored negated.
                self.direct.push(k);
                self.push(&format!("f->h.state = -{};", k));
                self.push(&format!("R{}: ;", k));
                self.push(&format!("{{ int rt_r = {}_step(f->h.child); if (rt_r != RT_RET) return rt_r; rt_tasks[rt_cur]->nframes--; }}", cname));
            } else {
                self.push(&format!("f->h.state = {}; return RT_CALL;", k));
                self.push(&format!("R{}: ;", k));
            }
            let ret = self.cg.fns[ci].ret.clone();
            let ct = self.cg.ph('C', ret);
            self.push(&format!("{} = *({}*)f->h.child->ret;", dn, ct));
            if self.cg.split {
                self.push("rt_frame_free(f->h.child);");
            } else {
                self.push(&format!("rt_frame_free_n(f->h.child, sizeof({}_frame));", cname));
            }
            self.free_moved(&consume);
        }
        let callee_borrows = self.cg.fns[ci].def.ret.as_ref().is_some_and(|t| t.name == "borrow") && !matches!(self.cg.fns[ci].ret, Ty::Vec(_));
        if self.var_param[dest] && callee_borrows {
            if self.owns_outside(&dt) {
                let cloned = self.scratch(dt.clone());
                self.clone_into(&dt, &dn, &cloned);
                self.push(&format!("{dn} = {cloned};"));
            } else if self.is_rc(&dt) {
                let r = self.retain_code(&dt, &dn);
                if !r.is_empty() {
                    self.push(&r);
                }
            }
        }
        if overwrite_var {
            self.release_overwrite_var(dest, &dt, &dn_real);
            self.push(&format!("{dn_real} = {dn};"));
        } else if overwrite_rc {
            let rel = self.release_rc_code(&dt, &dn_real);
            self.push(&rel);
            self.push(&format!("{dn_real} = {dn};"));
        }
        self.emit_own_set(dest, if callee_borrows { "0" } else { "1" });
        if self.track_res_slots() && !self.cg.fns[self.fi].unwinder && self.is_res_binding(dest) && self.holds_res(&dt) && !self.var_param[dest] && self.mf.locals[dest].class != m::Class::Borrow && self.prov[dest] != Prov::Borrowed {
            if self.def_count[dest] > 1 || self.in_loop[b] {
                let unreg = self.unreg_res_slots_code(&dn_real);
                self.push(&unreg);
            }
            self.bind_resource(dest, &dn_real, &dt);
        }
        if !self.release_discarded_dest(dest, &dt, &dn_real, target) && self.rc_own[dest] && !self.has_drop_flag[dest] && !self.rc_bit(&self.rc_live_in[target], dest) {
            self.release_implicit_rc(dest);
        }
        let drops = self.rc_edge_drops(live_at_term, target);
        if !drops.is_empty() {
            self.push(&drops);
        }
        if self.next != Some(target) {
            let g = self.goto(target);
            self.push(&g);
        }
    }

    /// `callee`: the suspended operation name (`__cls_audit_send` for audited send, or the `tcp_*` name for `SuspendKind::Io`).
    #[allow(clippy::too_many_arguments)]
    fn suspend(&mut self, b: usize, kind: m::SuspendKind, dest: usize, args: &[m::Operand], target: usize, line: u32, callee: &str, live_at_term: &[u64]) {
        let audit = callee == "__cls_audit_send";
        if !self.sm {
            self.refuse("suspend:in-plain", line);
            return;
        }
        match (kind, args) {
            (m::SuspendKind::Send, [c, v]) => {
                let Some(dt) = self.lty(dest, line) else { return };
                // The runtime copies `sizeof` the channel's element from this address: the value is held in that type, so an integer literal
                // takes the element type of the (settled) channel, not `Int`.
                let vt = match v {
                    m::Operand::Const(m::Const::Int(_)) => match self.operand_ty(c, line) {
                        Some(Ty::Chan(e)) if matches!(*e, Ty::Int(_) | Ty::Float) => *e,
                        _ => match self.operand_ty(v, line) {
                            Some(t) => t,
                            None => return,
                        },
                    },
                    _ => {
                        let Some(vt) = self.operand_ty(v, line) else { return };
                        vt
                    }
                };
                let pin_cs = audit && self.is_pin_cs(&vt);
                let mark_c = self.moved.len();
                let cp = self.operand(c, None, line);
                self.moved.truncate(mark_c);
                let (Some(cp), Some(vp)) = (
                    cp,
                    if pin_cs {
                        self.operand(v, Some(&vt), line)
                    } else {
                        self.ensure_owned_operand(b, None, v, Some(&vt), line)
                    },
                ) else { return };
                if pin_cs {
                    let pin = self.pin_cs_code(&vt, &vp);
                    if !pin.is_empty() {
                        self.push(&pin);
                    }
                }
                // The runtime takes the address of the value: a constant gets a temporary.
                let vplace = match v {
                    m::Operand::Const(_) => {
                        let t = self.scratch(vt.clone());
                        self.push(&format!("{} = {};", t, vp));
                        t
                    }
                    _ => vp,
                };
                let v_is_moved_local = matches!(v, m::Operand::Copy(l) | m::Operand::Move(l) if self.moved.contains(l) && vplace == self.place_name(*l));
                let counted = !pin_cs && self.cg.is_rc(&vt);
                let send_owned = !pin_cs && !counted && (self.owns(&vt, &mut Vec::new()) || self.has_value_chan(&vt, &mut Vec::new()) || self.is_pin_cs(&vt));
                if (counted || send_owned) && !v_is_moved_local {
                    self.extra_drops.push((vt.clone(), vplace.clone()));
                }
                let rc = self.scratch(Ty::Int(IntTy::Int));
                let dn = self.local(dest, true);
                if audit {
                    self.cg.facts.audit_sends.push(vt.clone());
                }
                self.cg.facts.sends.push((self.fi, vt.clone()));
                let cslot = format!("({cp} - 1)");
                let k = self.new_state();
                self.push(&format!("R{}: ;", k));
                self.tick(1);
                if counted {
                    let h = self.cg.ph('H', vt.clone());
                    self.push(&format!("{h}({vplace});"));
                    let r = self.retain_code(&vt, &vplace);
                    if !r.is_empty() {
                        self.push(&r);
                    }
                }
                if audit {
                    self.push(&super::audit_send_c(&rc, &cslot, &vplace));
                } else {
                    self.push(&format!("{} = rt_chan_send({}, &{});", rc, cslot, vplace));
                }
                if counted || send_owned || !self.moved.is_empty() {
                    self.push(&format!("if ({rc} != 1) {{"));
                    if counted {
                        let rel = self.release_rc_code(&vt, &vplace);
                        if !rel.is_empty() {
                            self.push(&rel);
                        }
                    } else if send_owned && !v_is_moved_local {
                        self.push(&format!("memset(&{vplace}, 0, sizeof {vplace});"));
                    }
                    self.flush_moves(false);
                    self.push("}");
                }
                if counted {
                    let ct = self.cg.ph('C', vt.clone());
                    let l = self.cg.ph('L', vt);
                    self.push(&format!("if ({rc} == 1) {{ {ct} c_ = {vplace}; {l}(&c_); }}"));
                }
                self.push(&format!("if ({} == 1) {{ f->h.state = {}; return RT_SUSP; }}", rc, k));
                self.push(&format!("memset(&{dn}, 0, sizeof {dn}); {dn}.tag = ({rc} == 2);"));
                self.emit_own_set(dest, "1");
                let _ = dt;
            }
            (m::SuspendKind::Recv, [c]) => {
                let Some(dt) = self.lty(dest, line) else { return };
                let mark_c = self.moved.len();
                let cp = self.operand(c, None, line);
                self.moved.truncate(mark_c);
                let Some(cp) = cp else { return };
                let overwrite_var = self.needs_var_overwrite_release(dest, &dt) || self.needs_borrow_owner_overwrite_release(b, dest, &dt);
                let overwrite_rc = !overwrite_var && self.needs_rc_overwrite_release(b, dest);
                let dn_real = self.local(dest, true);
                let dn = if overwrite_var || overwrite_rc { self.scratch(dt.clone()) } else { dn_real.clone() };
                self.cg.facts.recvs.push((self.fi, dt.clone()));
                let k = self.new_state();
                self.push(&format!("R{}: ;", k));
                self.tick(1);
                self.push(&format!("if (rt_chan_recv(({cp} - 1), &{dn})) {{ f->h.state = {k}; return RT_SUSP; }}"));
                if overwrite_var {
                    self.release_overwrite_var(dest, &dt, &dn_real);
                    self.push(&format!("{dn_real} = {dn};"));
                } else if overwrite_rc {
                    let rel = self.release_rc_code(&dt, &dn_real);
                    self.push(&rel);
                    self.push(&format!("{dn_real} = {dn};"));
                }
                self.emit_own_set(dest, "1");
                if self.track_res_slots() && !self.cg.fns[self.fi].unwinder && self.is_res_binding(dest) && self.holds_res(&dt) && !self.var_param[dest] && self.mf.locals[dest].class != m::Class::Borrow && self.prov[dest] != Prov::Borrowed {
                    if self.def_count[dest] > 1 || self.in_loop[b] {
                        let unreg = self.unreg_res_slots_code(&dn_real);
                        self.push(&unreg);
                    }
                    self.bind_resource(dest, &dn_real, &dt);
                }
            }
            (m::SuspendKind::Join, [h]) => {
                let Some(dt) = self.lty(dest, line) else { return };
                self.in_join = true;
                let hp = self.operand(h, None, line);
                self.in_join = false;
                let Some(hp) = hp else { return };
                let overwrite_var = self.needs_var_overwrite_release(dest, &dt) || self.needs_borrow_owner_overwrite_release(b, dest, &dt);
                let overwrite_rc = !overwrite_var && self.needs_rc_overwrite_release(b, dest);
                let dn_real = self.local(dest, true);
                let dn = if overwrite_var || overwrite_rc { self.scratch(dt.clone()) } else { dn_real.clone() };
                let k = self.new_state();
                self.push(&format!("R{}: ;", k));
                self.tick(1);
                self.push(&format!(
                    "if (rt_task_done({hp})) {{ rt_join_check({hp}); rt_result_copy({hp}, &{dn}, sizeof {dn}); }} else {{ rt_block_join({hp}); f->h.state = {k}; return RT_SUSP; }}"
                ));
                if overwrite_var {
                    self.release_overwrite_var(dest, &dt, &dn_real);
                    self.push(&format!("{dn_real} = {dn};"));
                } else if overwrite_rc {
                    let rel = self.release_rc_code(&dt, &dn_real);
                    self.push(&rel);
                    self.push(&format!("{dn_real} = {dn};"));
                }
                self.emit_own_set(dest, "1");
                if self.track_res_slots() && !self.cg.fns[self.fi].unwinder && self.is_res_binding(dest) && self.holds_res(&dt) && !self.var_param[dest] && self.mf.locals[dest].class != m::Class::Borrow && self.prov[dest] != Prov::Borrowed {
                    if self.def_count[dest] > 1 || self.in_loop[b] {
                        let unreg = self.unreg_res_slots_code(&dn_real);
                        self.push(&unreg);
                    }
                    self.bind_resource(dest, &dn_real, &dt);
                }
            }
            (m::SuspendKind::Yield, []) => {
                if self.lty(dest, line).is_none() {
                    return;
                }
                let dn = self.local(dest, true);
                self.push("rt_yield();");
                let k = self.new_state();
                self.push(&format!("f->h.state = {}; return RT_SUSP;", k));
                self.push(&format!("R{}: ;", k));
                self.push(&format!("{} = 0;", dn));
                self.emit_own_set(dest, "1");
            }
            (m::SuspendKind::Race, args) => {
                if args.is_empty() {
                    self.refuse("suspend:Race:empty", line);
                    return;
                }
                let Some(dt) = self.lty(dest, line) else { return };
                let mut branches: Vec<(usize, String)> = Vec::with_capacity(args.len());
                for a in args {
                    let m::Operand::Const(m::Const::Str(n)) = a else {
                        self.refuse("suspend:Race:non-fn", line);
                        return;
                    };
                    let Some(&ci) = self.cg.fn_idx.get(n.as_str()) else {
                        self.refuse(format!("call:unknown:{}", n), line);
                        return;
                    };
                    if !self.cg.fns[ci].sm {
                        self.refuse("rvalue:Spawn:plain-target", line);
                        return;
                    }
                    if !self.cg.fns[ci].params.is_empty() {
                        self.refuse("suspend:Race:branch-args", line);
                        return;
                    }
                    let ret = self.cg.fns[ci].ret.clone();
                    branches.push((ci, n.clone()));
                    self.cg.facts.spawns.push((self.fi, ci, Vec::new(), ret));
                }
                let overwrite_var = self.needs_var_overwrite_release(dest, &dt) || self.needs_borrow_owner_overwrite_release(b, dest, &dt);
                let overwrite_rc = !overwrite_var && self.needs_rc_overwrite_release(b, dest);
                let dn_real = self.local(dest, true);
                let dn = if overwrite_var || overwrite_rc { self.scratch(dt.clone()) } else { dn_real.clone() };
                let k = self.new_state();
                self.push(&format!("R{k}: ;"));
                self.tick(1);
                self.push("if (!rt_race_active()) {");
                self.push(&format!("rt_race_start({});", branches.len()));
                for (i, (ci, n)) in branches.iter().enumerate() {
                    let cn = self.cg.cnames[*ci].clone();
                    self.push(&format!("rt_race_set({i}, rt_spawn(\"{}\", (rt_fhdr*){cn}_new()));", c_escape(n)));
                }
                if let Ok(Some(d)) = self.cg.handle_drop(&Ty::Handle(Box::new(dt.clone()))) {
                    self.push(&format!("rt_race_drop({d});"));
                }
                self.push("rt_race_block();");
                self.push(&format!("f->h.state = {k}; return RT_SUSP;"));
                self.push("}");
                self.push(&format!(
                    "{{ int64_t w = rt_race_step(); if (w < 0) {{ f->h.state = {k}; return RT_SUSP; }} rt_result_copy(w, &{dn}, sizeof {dn}); }}"
                ));
                if overwrite_var {
                    self.release_overwrite_var(dest, &dt, &dn_real);
                    self.push(&format!("{dn_real} = {dn};"));
                } else if overwrite_rc {
                    let rel = self.release_rc_code(&dt, &dn_real);
                    self.push(&rel);
                    self.push(&format!("{dn_real} = {dn};"));
                }
                self.emit_own_set(dest, "1");
                if self.track_res_slots() && !self.cg.fns[self.fi].unwinder && self.is_res_binding(dest) && self.holds_res(&dt) && !self.var_param[dest] && self.mf.locals[dest].class != m::Class::Borrow && self.prov[dest] != Prov::Borrowed {
                    if self.def_count[dest] > 1 || self.in_loop[b] {
                        let unreg = self.unreg_res_slots_code(&dn_real);
                        self.push(&unreg);
                    }
                    self.bind_resource(dest, &dn_real, &dt);
                }
            }
            (m::SuspendKind::Io, args) => {
                let Some(dt) = self.lty(dest, line) else { return };
                let (vals, ok) = if callee == "tcp_read" && args.len() == 4 {
                    let Some(buf_local) = (match &args[1] {
                        m::Operand::Copy(l) | m::Operand::Move(l) => Some(*l),
                        _ => None,
                    }) else {
                        self.refuse("builtin:tcp_read:shape", line);
                        return;
                    };
                    let slot = self.local(buf_local, false);
                    let (Some(c), Some(o), Some(len)) = (
                        self.operand(&args[0], Some(&Ty::Named("Conn".to_string())), line),
                        self.operand(&args[2], Some(&Ty::Int(IntTy::Int)), line),
                        self.operand(&args[3], Some(&Ty::Int(IntTy::Int)), line),
                    ) else {
                        return;
                    };
                    (vec![c, format!("&{slot}"), o, len], Some(Ty::Int(IntTy::Int)))
                } else if callee == "stdin_read" && args.len() == 3 {
                    let Some(buf_local) = (match &args[0] {
                        m::Operand::Copy(l) | m::Operand::Move(l) => Some(*l),
                        _ => None,
                    }) else {
                        self.refuse("builtin:stdin_read:shape", line);
                        return;
                    };
                    let slot = self.local(buf_local, false);
                    let (Some(o), Some(len)) = (
                        self.operand(&args[1], Some(&Ty::Int(IntTy::Int)), line),
                        self.operand(&args[2], Some(&Ty::Int(IntTy::Int)), line),
                    ) else {
                        return;
                    };
                    (vec![format!("&{slot}"), o, len], Some(Ty::Int(IntTy::Int)))
                } else {
                    let Some((params, ok, waits)) = host_sig(callee) else {
                        self.refuse(format!("builtin:{}", callee), line);
                        return;
                    };
                    if !waits || args.len() != params.len() {
                        self.refuse(format!("builtin:{}:shape", callee), line);
                        return;
                    }
                    let mut vals = Vec::with_capacity(args.len());
                    for (a, want) in args.iter().zip(params.iter()) {
                        let Some(v) = self.operand(a, Some(want), line) else { return };
                        vals.push(v);
                    }
                    (vals, ok)
                };
                let overwrite_var = self.needs_var_overwrite_release(dest, &dt) || self.needs_borrow_owner_overwrite_release(b, dest, &dt);
                let overwrite_rc = !overwrite_var && self.needs_rc_overwrite_release(b, dest);
                let dn_real = self.local(dest, true);
                let dn = if overwrite_var || overwrite_rc { self.scratch(dt.clone()) } else { dn_real.clone() };
                self.host_emit(callee, &dn, &dt, &vals, true, ok, line);
                if overwrite_var {
                    self.release_overwrite_var(dest, &dt, &dn_real);
                    self.push(&format!("{dn_real} = {dn};"));
                } else if overwrite_rc {
                    let rel = self.release_rc_code(&dt, &dn_real);
                    self.push(&rel);
                    self.push(&format!("{dn_real} = {dn};"));
                }
                self.emit_own_set(dest, "1");
                if self.track_res_slots() && !self.cg.fns[self.fi].unwinder && self.is_res_binding(dest) && self.holds_res(&dt) && !self.var_param[dest] && self.mf.locals[dest].class != m::Class::Borrow && self.prov[dest] != Prov::Borrowed {
                    if self.def_count[dest] > 1 || self.in_loop[b] {
                        let unreg = self.unreg_res_slots_code(&dn_real);
                        self.push(&unreg);
                    }
                    self.bind_resource(dest, &dn_real, &dt);
                }
            }
            (m::SuspendKind::Select, args) => {
                let Some(sel_idx) = callee.strip_prefix("__select_").and_then(|s| s.parse::<usize>().ok()) else {
                    self.refuse("suspend:Select:callee", line);
                    return;
                };
                let dn = self.local(dest, true);
                self.emit_select_runtime(b, sel_idx, &dn, args, false, line);
            }
            (k, _) => {
                let k = match k {
                    m::SuspendKind::Send => "Send",
                    m::SuspendKind::Recv => "Recv",
                    m::SuspendKind::Yield => "Yield",
                    m::SuspendKind::Race => "Race",
                    m::SuspendKind::Join => "Join",
                    m::SuspendKind::Io => "Io",
                    m::SuspendKind::Select => "Select",
                };
                self.refuse(format!("suspend:{}", k), line);
                return;
            }
        }
        let discarded_freed = if let Some(dt) = self.lty(dest, line) {
            let dn_real = self.place_name(dest);
            self.release_discarded_dest(dest, &dt, &dn_real, target)
        } else {
            false
        };
        if !discarded_freed && self.rc_own[dest] && !self.has_drop_flag[dest] && !self.rc_bit(&self.rc_live_in[target], dest) {
            self.release_implicit_rc(dest);
        }
        let drops = self.rc_edge_drops(live_at_term, target);
        if !drops.is_empty() {
            self.push(&drops);
        }
        if self.next != Some(target) {
            let g = self.goto(target);
            self.push(&g);
        }
    }
}

/// The builtins this emitter matches with the runtime call the AST emitter makes.
pub const SUPPORTED_BUILTINS: &[&str] = &[
    "print", "eprint", "log", "raw_line", "arg", "exit", "now", "wall_clock_ms", "monotonic_ms", "_par_threads",
    "int_str", "parse_int", "parse_float", "float", "to_int", "floor", "ceil", "round", "sqrt", "abs", "float_bits", "float_from_bits",
    "channel", "cancel", "try_recv", "len", "Ok", "Err", "Some", "None", "own", "raw_input", "widen", "slice",
    "vec_new", "vec_fill", "vec_len", "vec_lit", "vec_index",
    "__arvec_new_in", "__arvec_fill_in", "__arvec_push_in", "__arvec_charge",
    "bytes_new", "bytes_new_in", "bytes_with_cap", "bytes_cap", "bytes_clear", "bytes_truncate", "bytes_push_be",
    "bytes_push_copy", "bytes_from_str", "str_from_bytes", "path_from_bytes", "bytes_eq_str", "bytes_len", "bytes_get", "bytes_set", "bytes_copy", "bytes_get_i8", "bytes_get_u16", "bytes_get_u32", "bytes_get_u64", "bytes_get_i16", "bytes_get_i32", "bytes_get_i64",
    "bytes_put_i16", "bytes_put_i32", "bytes_put_i64", "bytes_eq", "crc32c", "crc32c_update", "bytes_get_be", "bytes_put_be", "bytes_put_text_int", "bytes_parse_float",
    "wrapping_add", "wrapping_sub", "wrapping_mul", "bytes_hash64", "str_hash64",
    "tcp_listen", "tcp_listen_at", "tcp_peer_ip4", "tcp_listener_port", "net_deadline",
    "file_open", "file_open_append", "file_create", "file_open_read", "file_append", "file_sync", "file_size", "file_truncate", "file_unlink", "file_mtime",
    "dir_create", "dir_sync", "dir_list", "dir_lock", "file_rename", "file_replace",
];

/// Lane 548: whether the result of a call of `def` may point into the argument of parameter `i`: its declared result type holds a `borrow`
/// that names this parameter (`borrow[r] R`), or one that names none (the checker refuses it, E0104; kept to be safe). The walk into the type
/// arguments is defensive: the checker refuses a `borrow` type argument (E0105).
fn result_borrows_param(def: &FnDef, i: usize) -> bool {
    fn holds(t: &Type, param: &str) -> bool {
        (t.name == "borrow" && t.source.as_deref().map_or(true, |s| s == param)) || t.args.iter().any(|a| holds(a, param))
    }
    match (def.ret.as_ref(), def.params.get(i)) {
        (Some(ret), Some(p)) => holds(ret, &p.name),
        _ => false,
    }
}

/// The runtime function of a Bytes builtin (the AST emitter's table in `bytes_call`).
fn bytes_fn(name: &str) -> Option<&'static str> {
    Some(match name {
        "bytes_new" => "rt_bytes_new",
        "bytes_new_in" => "rt_bytes_new_in",
        "bytes_with_cap" => "rt_bytes_with_cap",
        "bytes_cap" => "rt_bytes_cap",
        "bytes_clear" => "rt_bytes_clear",
        "bytes_truncate" => "rt_bytes_truncate",
        "bytes_push_be" => "rt_bytes_push_be",
        "bytes_push_copy" => "rt_bytes_push_copy",
        "bytes_from_str" => "rt_bytes_from_str",
        "bytes_eq_str" => "rt_bytes_eq_str",
        "bytes_len" => "rt_bytes_len",
        "bytes_get" => "rt_bytes_get",
        "bytes_set" => "rt_bytes_set",
        "bytes_copy" => "rt_bytes_copy",
        "bytes_get_i8" | "bytes_get_u16" | "bytes_get_u32" | "bytes_get_u64" => "rt_bytes_get_be",
        "bytes_get_i16" => "rt_bytes_get_i16",
        "bytes_get_i32" => "rt_bytes_get_i32",
        "bytes_get_i64" => "rt_bytes_get_i64",
        "bytes_put_i16" => "rt_bytes_put_i16",
        "bytes_put_i32" => "rt_bytes_put_i32",
        "bytes_put_i64" => "rt_bytes_put_i64",
        "bytes_eq" => "rt_bytes_eq",
        "crc32c" => "rt_crc32c",
        "crc32c_update" => "rt_crc32c_update",
        "bytes_get_be" => "rt_bytes_get_be",
        "bytes_put_be" => "rt_bytes_put_be",
        "bytes_put_text_int" => "rt_bytes_put_text_int",
        "bytes_hash64" => "rt_bytes_hash64",
        "str_hash64" => "rt_str_hash64",
        _ => return None,
    })
}

/// Parameter types, optional Ok payload type (`None` for `Unit`), and whether the call can suspend (`waits`) for host I/O builtins.
fn host_sig(name: &str) -> Option<(Vec<Ty>, Option<Ty>, bool)> {
    let file = || Ty::Named("File".to_string());
    let conn = || Ty::Named("Conn".to_string());
    let listener = || Ty::Named("Listener".to_string());
    let int = || Ty::Int(IntTy::Int);
    Some(match name {
        "file_open" | "file_open_append" | "file_create" | "file_open_read" | "dir_lock" => (vec![Ty::Str], Some(file()), false),
        "file_append" => (vec![file(), Ty::Bytes, int(), int()], Some(int()), false),
        "file_sync" => (vec![file()], None, false),
        "file_size" => (vec![file()], Some(int()), false),
        "file_truncate" => (vec![file(), int()], None, false),
        "dir_create" | "dir_sync" | "file_unlink" => (vec![Ty::Str], None, false),
        "dir_list" => (vec![Ty::Str], Some(Ty::Bytes), false),
        "file_mtime" => (vec![Ty::Str], Some(int()), false),
        "file_rename" => (vec![Ty::Str, Ty::Str], None, false),
        "file_replace" => (vec![Ty::Str, Ty::Bytes, int(), int()], None, false),
        "tcp_listen" => (vec![int()], Some(listener()), false),
        "tcp_listen_at" => (vec![Ty::Str, int()], Some(listener()), false),
        "tcp_accept" => (vec![listener()], Some(conn()), true),
        "tcp_connect" => (vec![int()], Some(conn()), true),
        "tcp_connect_to" => (vec![Ty::Str, int()], Some(conn()), true),
        "tcp_peer_ip4" => (vec![conn()], Some(int()), false),
        "tcp_listener_port" => (vec![listener()], Some(int()), false),
        "tcp_write" => (vec![conn(), Ty::Bytes, int(), int()], Some(int()), true),
        "tcp_sendfile" => (vec![conn(), file(), int(), int()], Some(int()), true),
        _ => return None,
    })
}

/// The parameter and result types of a Bytes builtin: the AST emitter's table in `bytes_call` (cgen.rs), which unifies each argument with them.
fn bytes_sig(name: &str) -> Option<(Vec<Ty>, Ty)> {
    let i = || Ty::Int(IntTy::Int);
    let b = || Ty::Bytes;
    Some(match name {
        "bytes_new" | "bytes_with_cap" => (vec![i()], Ty::Bytes),
        "bytes_new_in" => (vec![i(), i()], Ty::Bytes),
        "bytes_cap" | "bytes_len" => (vec![b()], i()),
        "bytes_clear" => (vec![b()], Ty::Unit),
        "bytes_truncate" => (vec![b(), i()], Ty::Unit),
        "bytes_push_be" => (vec![b(), i(), i()], Ty::Unit),
        "bytes_push_copy" => (vec![b(), b(), i(), i()], Ty::Unit),
        "bytes_from_str" => (vec![Ty::Str], Ty::Bytes),
        "bytes_eq_str" => (vec![b(), Ty::Str], Ty::Bool),
        "bytes_get" => (vec![b(), i()], Ty::Int(IntTy::UInt8)),
        "bytes_set" => (vec![b(), i(), Ty::Int(IntTy::UInt8)], Ty::Unit),
        "bytes_copy" => (vec![b(), i(), b(), i(), i()], Ty::Unit),
        "bytes_get_i8" => (vec![b(), i()], Ty::Int(IntTy::Int8)),
        "bytes_get_u16" => (vec![b(), i()], Ty::Int(IntTy::UInt16)),
        "bytes_get_u32" => (vec![b(), i()], Ty::Int(IntTy::UInt32)),
        "bytes_get_u64" => (vec![b(), i()], Ty::Int(IntTy::UInt64)),
        "bytes_get_i16" => (vec![b(), i()], Ty::Int(IntTy::Int16)),
        "bytes_get_i32" => (vec![b(), i()], Ty::Int(IntTy::Int32)),
        "bytes_get_i64" => (vec![b(), i()], Ty::Int(IntTy::Int64)),
        "bytes_put_i16" => (vec![b(), i(), Ty::Int(IntTy::Int16)], Ty::Unit),
        "bytes_put_i32" => (vec![b(), i(), Ty::Int(IntTy::Int32)], Ty::Unit),
        "bytes_put_i64" => (vec![b(), i(), Ty::Int(IntTy::Int64)], Ty::Unit),
        "bytes_eq" => (vec![b(), i(), b(), i(), i()], Ty::Bool),
        "crc32c" => (vec![b(), i(), i()], Ty::Int(IntTy::UInt32)),
        "crc32c_update" => (vec![Ty::Int(IntTy::UInt32), b(), i(), i()], Ty::Int(IntTy::UInt32)),
        "bytes_get_be" | "bytes_put_text_int" => (vec![b(), i(), i()], i()),
        "bytes_put_be" => (vec![b(), i(), i(), i()], Ty::Unit),
        "wrapping_add" | "wrapping_sub" | "wrapping_mul" => (vec![i(), i()], i()),
        "bytes_hash64" => (vec![b(), i(), i()], i()),
        "str_hash64" => (vec![Ty::Str], i()),
        _ => return None,
    })
}

/// The Bytes builtins that change their buffer in place (a `Mutate` statement; the AST emitter's `mutates`).
const BYTES_MUTATING: &[&str] = &[
    "bytes_set", "bytes_copy", "bytes_put_i16", "bytes_put_i32", "bytes_put_i64", "bytes_put_be", "bytes_put_text_int", "bytes_clear", "bytes_truncate", "bytes_push_be",
    "bytes_push_copy",
];

/// The guard of an integer division or remainder (the AST emitter's `div_guard`).
fn div_guard(w: IntTy, a: &str, b: &str) -> String {
    if w.range().0 < 0 {
        format!("if ({b} == 0 || ({b} == -1 && {a} == {min})) rt_fail_s(\"division by zero or overflow\");", min = min_c(w))
    } else {
        format!("if ({b} == 0) rt_fail_s(\"division by zero or overflow\");")
    }
}

fn reachable(f: &m::MirFn) -> Vec<bool> {
    let mut seen = vec![false; f.blocks.len()];
    let mut work = vec![0usize];
    while let Some(b) = work.pop() {
        if b >= seen.len() || seen[b] {
            continue;
        }
        seen[b] = true;
        work.extend(f.blocks[b].term.successors());
    }
    seen
}

/// Reachable blocks for C emission in plain functions: a lowered tail call never returns to `target`.
fn reachable_emit(f: &m::MirFn) -> Vec<bool> {
    let mut seen = vec![false; f.blocks.len()];
    let mut work = vec![0usize];
    while let Some(b) = work.pop() {
        if b >= seen.len() || seen[b] {
            continue;
        }
        seen[b] = true;
        if matches!(f.blocks[b].term, m::Terminator::Call { tail: true, .. }) {
            continue;
        }
        work.extend(f.blocks[b].term.successors());
    }
    seen
}

/// Locals with a `Drop(l)` reachable from `target` (used when a lowered tail call skips the post-call cleanup blocks).
fn post_call_drops(f: &m::MirFn, target: usize) -> HashSet<usize> {
    let mut drops = HashSet::new();
    let mut seen = vec![false; f.blocks.len()];
    let mut work = vec![target];
    while let Some(b) = work.pop() {
        if b >= seen.len() || seen[b] {
            continue;
        }
        seen[b] = true;
        for st in &f.blocks[b].stmts {
            if let m::StmtKind::Drop(l) = st.kind {
                drops.insert(l);
            }
        }
        work.extend(f.blocks[b].term.successors());
    }
    drops
}

/// Ticks run on the pass-through path from a tail call's `target` to `Return`, matching `mir_exec::tail_owed`.
fn mir_tail_owed(mf: &m::MirFn, dest: usize, target: usize) -> Option<u16> {
    let mut holders = vec![dest];
    let mut b = target;
    let mut n: u32 = 0;
    let max_steps = mf.blocks.iter().map(|bl| bl.stmts.len() + 1).sum::<usize>() + 1;
    let mut steps = 0usize;
    loop {
        if steps > max_steps || b >= mf.blocks.len() {
            return None;
        }
        let bl = &mf.blocks[b];
        for st in &bl.stmts {
            steps += 1;
            if steps > max_steps {
                return None;
            }
            n += st.ticks as u32;
            match &st.kind {
                m::StmtKind::Assign(t, m::Rvalue::Use(m::Operand::Copy(l) | m::Operand::Move(l))) if holders.contains(l) => {
                    holders.push(*t);
                }
                m::StmtKind::Assign(l, m::Rvalue::Use(m::Operand::Const(m::Const::Unit)))
                    if !mf.locals[*l].user && mf.locals[*l].class == m::Class::Borrow => {}
                m::StmtKind::Drop(l) if !holders.contains(l) => {}
                _ => return None,
            }
        }
        steps += 1;
        n += bl.ticks as u32;
        match &bl.term {
            m::Terminator::Goto(t) => b = *t,
            m::Terminator::Return(m::Operand::Copy(l) | m::Operand::Move(l)) if holders.contains(l) => {
                return u16::try_from(n).ok();
            }
            m::Terminator::Return(m::Operand::Const(m::Const::Unit)) => {
                return u16::try_from(n).ok();
            }
            _ => return None,
        }
    }
}

fn stmt_uses(st: &m::StmtKind, out: &mut Vec<usize>) {
    let ops: Vec<&m::Operand> = match st {
        m::StmtKind::Assign(_, r) => {
            match r {
                m::Rvalue::Payload { of, .. } | m::Rvalue::TakeVar(of) => out.push(*of),
                _ => {}
            }
            r.operands()
        }
        m::StmtKind::SetPath { local, value, .. } => {
            out.push(*local);
            vec![value]
        }
        m::StmtKind::Mutate { local, args, .. } => {
            out.push(*local);
            args.iter().collect()
        }
        m::StmtKind::Check(c) => c.operands(),
        m::StmtKind::Drop(_) | m::StmtKind::ArenaEnd(_) => Vec::new(),
    };
    for o in ops {
        if let m::Operand::Copy(l) | m::Operand::Move(l) = o {
            out.push(*l);
        }
    }
}

fn stmt_def(st: &m::StmtKind) -> Option<usize> {
    match st {
        m::StmtKind::Assign(d, _) | m::StmtKind::Mutate { dest: d, .. } => Some(*d),
        _ => None,
    }
}

fn live_after_term_of(f: &m::MirFn, b: usize, live_in: &[Vec<bool>], n: usize) -> Vec<bool> {
    let mut live = vec![false; n];
    for sc in f.blocks[b].term.successors() {
        for l in 0..n {
            live[l] |= live_in[sc][l];
        }
    }
    let t = &f.blocks[b].term;
    if let m::Terminator::Call { dest, .. } | m::Terminator::Suspend { dest, .. } = t {
        live[*dest] = false;
    }
    for o in t.operands() {
        if let m::Operand::Copy(l) | m::Operand::Move(l) = o {
            live[*l] = true;
        }
    }
    if let m::Terminator::Switch { scrut, .. } = t {
        live[*scrut] = true;
    }
    live
}

/// The reachable blocks in reverse postorder, the first successor of a terminator first in the text.
fn reverse_postorder(f: &m::MirFn, reach: &[bool]) -> Vec<usize> {
    let mut seen = vec![false; f.blocks.len()];
    let mut post = Vec::new();
    // (block, next successor index)
    let mut stack: Vec<(usize, usize)> = vec![(0, 0)];
    seen[0] = true;
    while let Some(top) = stack.last_mut() {
        let b = top.0;
        let succ = f.blocks[b].term.successors();
        // Visit the last successor first so that the first one ends up first in the reverse order.
        if top.1 < succ.len() {
            let s = succ[succ.len() - 1 - top.1];
            top.1 += 1;
            if s < seen.len() && reach[s] && !seen[s] {
                seen[s] = true;
                stack.push((s, 0));
            }
        } else {
            post.push(b);
            stack.pop();
        }
    }
    post.reverse();
    post
}

fn has_back_edge(f: &m::MirFn) -> bool {
    f.blocks.iter().enumerate().any(|(i, b)| b.term.successors().iter().any(|&s| s <= i))
}

// ----- the forms of the MIR, by name (the exhaustive matches below break the build when a form is added) -----

/// Lane 892: the link of the box `p` into the arena `a` (the AST emitter's `rt_cell_link`, inline: this file does not add the runtime text of
/// `RUNTIME_CELL`): the block of `p` names the arena and goes on its block list; a NULL arena links nothing.
fn link_code(a: &str, p: &str) -> String {
    format!(
        "{{ rt_arena* ca_ = {a}; void* cp_ = (void*)({p}); if (ca_ != NULL) {{\n#ifdef RT_ARENA_GUARD\nif ((void*)ca_ == RT_ARENA_DEAD) rt_fail_s(\"arena used after its block ended\");\n#endif\nrt_blk* cb_ = (rt_blk*)cp_ - 1; cb_->arena = ca_; cb_->anext = ca_->blocks; ca_->blocks = cb_; }} }}"
    )
}

/// The form name of an rvalue and whether this emitter emits it. The names are the lines of `tests/mir_c_scope.txt` for the refused ones.
fn rvalue_form(r: &m::Rvalue) -> (&'static str, bool) {
    match r {
        m::Rvalue::Use(_) => ("rvalue:Use", true),
        m::Rvalue::Bin { .. } => ("rvalue:Bin", true),
        m::Rvalue::Neg(..) => ("rvalue:Neg", true),
        m::Rvalue::Not(_) => ("rvalue:Not", true),
        m::Rvalue::BitNot(..) => ("rvalue:BitNot", true),
        m::Rvalue::Field(..) => ("rvalue:Field", true),
        m::Rvalue::CellGet(_) => ("rvalue:CellGet", true),
        m::Rvalue::Record { .. } => ("rvalue:Record", true),
        m::Rvalue::Variant { .. } => ("rvalue:Variant", true),
        m::Rvalue::Payload { .. } => ("rvalue:Payload", true),
        m::Rvalue::Decode { .. } => ("rvalue:Decode", true),
        m::Rvalue::NewArena { .. } => ("rvalue:NewArena", true),
        m::Rvalue::ArenaCharge { .. } => ("rvalue:ArenaCharge", true),
        m::Rvalue::Close(_) => ("rvalue:Close", true),
        m::Rvalue::WithClose { .. } => ("rvalue:WithClose", true),
        m::Rvalue::Static(_) => ("rvalue:Static", true),
        m::Rvalue::TakeVar(_) => ("rvalue:TakeVar", true),
        m::Rvalue::Invalid(_) => ("rvalue:Invalid", false),
        m::Rvalue::Builtin { .. } => ("rvalue:Builtin", true),
        m::Rvalue::Spawn { .. } => ("rvalue:Spawn", true),
    }
}

fn stmt_form(k: &m::StmtKind) -> (&'static str, bool) {
    match k {
        m::StmtKind::Assign(..) => ("stmt:Assign", true),
        m::StmtKind::SetPath { .. } => ("stmt:SetPath", true),
        m::StmtKind::Mutate { .. } => ("stmt:Mutate", true),
        m::StmtKind::Check(m::Check::Overflow { .. }) => ("check:Overflow", true),
        m::StmtKind::Check(m::Check::Bounds { .. }) => ("check:Bounds", true),
        m::StmtKind::Drop(_) => ("stmt:Drop", true),
        m::StmtKind::ArenaEnd(_) => ("stmt:ArenaEnd", true),
    }
}

fn suspend_form(k: m::SuspendKind) -> (&'static str, bool) {
    match k {
        m::SuspendKind::Send => ("suspend:Send", true),
        m::SuspendKind::Recv => ("suspend:Recv", true),
        m::SuspendKind::Yield => ("suspend:Yield", true),
        m::SuspendKind::Race => ("suspend:Race", true),
        m::SuspendKind::Join => ("suspend:Join", true),
        m::SuspendKind::Io => ("suspend:Io", true),
        m::SuspendKind::Select => ("suspend:Select", true),
    }
}

fn term_form(t: &m::Terminator) -> (&'static str, bool) {
    match t {
        m::Terminator::Goto(_) => ("term:Goto", true),
        m::Terminator::Branch { .. } => ("term:Branch", true),
        m::Terminator::Switch { .. } => ("term:Switch", true),
        m::Terminator::Return(_) => ("term:Return", true),
        m::Terminator::Call { .. } => ("term:Call", true),
        m::Terminator::Suspend { kind, .. } => suspend_form(*kind),
        m::Terminator::Unreachable => ("term:Unreachable", true),
    }
}

/// Every form of the MIR with whether this emitter emits it: `caiman-proto --mir-emit-forms` prints these, `diff_c_mir` checks the
/// refused ones against `tests/mir_c_scope.txt` (a refused form must be named there, an emitted one must not be).
pub fn forms() -> Vec<(&'static str, bool)> {
    use m::{Const, Operand as O};
    let o = || O::Const(Const::Unit);
    let r: Vec<m::Rvalue> = vec![
        m::Rvalue::Use(o()),
        m::Rvalue::Bin { op: BinOp::Add, ty: IntTy::Int, l: o(), r: o(), checked: false },
        m::Rvalue::Neg(IntTy::Int, o(), false),
        m::Rvalue::Not(o()),
        m::Rvalue::BitNot(IntTy::Int, o()),
        m::Rvalue::Field(o(), String::new()),
        m::Rvalue::CellGet(o()),
        m::Rvalue::Record { name: String::new(), fields: Vec::new() },
        m::Rvalue::Variant { ty: String::new(), name: String::new(), args: Vec::new() },
        m::Rvalue::Payload { of: 0, idx: 0 },
        m::Rvalue::Decode { target: String::new(), fields: Vec::new(), arg: o() },
        m::Rvalue::NewArena { budget: None },
        m::Rvalue::ArenaCharge { plan: crate::layout::Plan { fixed: 0, texts: Vec::new() }, arena: o(), value: o() },
        m::Rvalue::Close(o()),
        m::Rvalue::WithClose { local: 0, keep: None },
        m::Rvalue::Static(String::new()),
        m::Rvalue::TakeVar(0),
        m::Rvalue::Invalid(String::new()),
        m::Rvalue::Builtin { name: String::new(), args: Vec::new(), checked: false },
        m::Rvalue::Spawn { name: String::new(), args: Vec::new() },
    ];
    let k: Vec<m::StmtKind> = vec![
        m::StmtKind::Assign(0, m::Rvalue::Use(o())),
        m::StmtKind::SetPath { local: 0, path: Vec::new(), value: o() },
        m::StmtKind::Mutate { dest: 0, local: 0, path: Vec::new(), name: String::new(), args: Vec::new(), checked: false },
        m::StmtKind::Check(m::Check::Overflow { op: BinOp::Add, ty: IntTy::Int, l: o(), r: None }),
        m::StmtKind::Check(m::Check::Bounds { op: m::BoundsOp::Get, buf: o(), idx: o(), n: None }),
        m::StmtKind::Drop(0),
        m::StmtKind::ArenaEnd(0),
    ];
    let kinds = [m::SuspendKind::Send, m::SuspendKind::Recv, m::SuspendKind::Yield, m::SuspendKind::Race, m::SuspendKind::Join, m::SuspendKind::Io, m::SuspendKind::Select];
    let mut t: Vec<m::Terminator> = vec![
        m::Terminator::Goto(0),
        m::Terminator::Branch { cond: o(), then: 0, els: 0 },
        m::Terminator::Switch { scrut: 0, arms: Vec::new() },
        m::Terminator::Return(o()),
        m::Terminator::Call { dest: 0, callee: String::new(), args: Vec::new(), target: 0, tail: false },
        m::Terminator::Unreachable,
    ];
    t.extend(kinds.iter().map(|&kind| m::Terminator::Suspend { kind, dest: 0, callee: String::new(), args: Vec::new(), target: 0 }));
    let mut v: Vec<(&'static str, bool)> = r.iter().map(rvalue_form).chain(k.iter().map(stmt_form)).chain(t.iter().map(term_form)).collect();
    // A builtin is emitted by name; only non-shipping internal/test/bench intrinsics remain refused.
    v.extend([
        ("builtin:__bench", false),
        ("builtin:__unit", false),
        ("builtin:test_clock_advance", false),
        ("builtin:disk_write", false),
        ("builtin:disk_sync", false),
        ("builtin:net_call", false),
        ("builtin:runtime_stat", false),
    ]);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lines of the scope file: `<form>` (a trailing `*` matches a prefix).
    fn scope() -> Vec<String> {
        include_str!("../tests/mir_c_scope.txt")
            .lines()
            .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
            .map(|l| l.split('\t').next().unwrap_or("").to_string())
            .collect()
    }

    fn named(scope: &[String], form: &str) -> bool {
        scope.iter().any(|s| s == form || s.strip_suffix('*').is_some_and(|p| form.starts_with(p)))
    }

    /// Round 352d (validation 352c): the type constraints of every form this emitter emits. A form that moves a value between two places, or
    /// fixes the type of a type-erased place (a channel element, an `Option` or `Result` payload, a handle's result), generates constraints
    /// (`constrain`); a form that moves no value says why it needs none. A form added to the emitter must be added here.
    const CONSTRAINTS: &[(&str, &str)] = &[
        ("rvalue:Use", "constraint"),
        ("rvalue:Bin", "constraint"),
        ("rvalue:Neg", "constraint"),
        ("rvalue:Not", "constraint"),
        ("rvalue:BitNot", "constraint"),
        ("rvalue:Field", "constraint"),
        ("rvalue:Record", "constraint"),
        ("rvalue:Variant", "constraint"),
        ("rvalue:Payload", "constraint"),
        ("rvalue:Decode", "constraint"),
        ("rvalue:Builtin", "constraint"),
        ("rvalue:Spawn", "constraint"),
        ("rvalue:CellGet", "constraint"),
        ("rvalue:NewArena", "constraint"),
        ("rvalue:ArenaCharge", "constraint"),
        ("rvalue:Close", "constraint"),
        ("rvalue:WithClose", "constraint"),
        ("rvalue:Static", "constraint"),
        ("rvalue:TakeVar", "constraint"),
        ("stmt:Assign", "constraint"),
        ("stmt:SetPath", "constraint"),
        ("stmt:Mutate", "constraint"),
        ("check:Overflow", "none: reads operands of the width its own `ty` names, writes nothing"),
        ("check:Bounds", "none: reads operands of the Bytes builtin that follows, which has its constraints"),
        ("stmt:Drop", "none: frees a place of its own type"),
        ("stmt:ArenaEnd", "none: frees the arena in its place, writes no value"),
        ("term:Goto", "none: no value"),
        ("term:Branch", "constraint"),
        ("term:Switch", "none: the scrutinee is typed by its definition; a binder is typed by `Payload`, which needs the variant"),
        ("term:Return", "constraint"),
        ("term:Call", "constraint"),
        ("term:Unreachable", "none: no value"),
        ("suspend:Send", "constraint"),
        ("suspend:Recv", "constraint"),
        ("suspend:Yield", "constraint"),
        ("suspend:Race", "constraint"),
        ("suspend:Join", "constraint"),
        ("suspend:Io", "constraint"),
        ("suspend:Select", "constraint"),
    ];

    #[test]
    fn every_emitted_mir_form_has_a_recorded_constraint_status() {
        for (form, emitted) in forms() {
            if emitted {
                assert!(CONSTRAINTS.iter().any(|(f, _)| *f == form), "{} is emitted and has no row in CONSTRAINTS (constraint, or why none)", form);
            }
        }
        for (f, _) in CONSTRAINTS {
            assert!(forms().iter().any(|(x, e)| x == f && *e), "{} is in CONSTRAINTS and is not an emitted form", f);
        }
    }

    #[test]
    fn every_mir_form_is_emitted_or_named_in_the_scope_file() {
        let scope = scope();
        let forms = forms();
        assert!(forms.len() >= 33, "{} forms", forms.len());
        for (form, emitted) in &forms {
            if *emitted {
                assert!(!named(&scope, form), "{} is emitted and still named in mir_c_scope.txt", form);
            } else {
                assert!(named(&scope, form), "{} is refused and not named in mir_c_scope.txt", form);
            }
        }
    }

    /// Lane 498 (B-1700, DECISIONS 117.498): the verified MIR of a source text (the front end, then the lowering, as `--emit-mir` does).
    fn lowered_src(src: &str) -> (Program, m::MirProgram) {
        let prog = crate::parser::parse(src).expect("parses");
        let (prog, _) = crate::front_end_prog(prog).expect("front end");
        let mir = crate::mir_cli::lower_checked(&prog).expect("lowers");
        (prog, mir)
    }

    const VAR_SRC: &str = "fn both(a: var Int, b: var Int) { a = a + 2; b = b + 1; }\npub fn main() { var x = 0; var y = 0; both(x, y); print(x, y); }\n";

    #[test]
    fn a_var_parameter_of_a_scalar_is_a_pointer_and_its_argument_the_address_of_the_local() {
        let (prog, mir) = lowered_src(VAR_SRC);
        let c = emit(&prog, &mir).expect("emitted");
        assert!(c.contains("restrict v1") && c.contains("restrict v2"), "pointer parameters");
        assert!(c.contains("(*v1)") && c.contains("(*v2)"), "reads and writes through the pointers");
        assert!(c.contains("__both(&t0, &t1)"), "the call passes the addresses of the two locals: {}", c.lines().filter(|l| l.contains("__both(")).collect::<Vec<_>>().join("\n"));
    }

    #[test]
    fn var_parameters_that_own_a_buffer_or_are_unique_are_emitted() {
        let src = "unique type T { n: Int }\nfn grow(b: var Bytes) { bytes_push_be(b, 1, 7); }\nfn retag(t: var T) { t.n = 9; }\npub fn main() { var b = bytes_with_cap(1); grow(b); var t = T { n: 1 }; retag(t); print(bytes_len(b), t.n); }\n";
        let (prog, base_mir) = lowered_src(src);
        for opt in [false, true] {
            let mut mir = base_mir.clone();
            if opt {
                crate::mir_opt::optimize(&mut mir);
            }
            let c = emit(&prog, &mir).unwrap_or_else(|e| panic!("MIR-O{}: {}", opt as u8, e));
            assert!(c.contains("rt_bytes* restrict v1"), "MIR-O{}: pointer param for Bytes:\n{}", opt as u8, c);
            assert!(c.contains("(*v1).f_n = INT64_C(9);"), "MIR-O{}: field write through var T:\n{}", opt as u8, c);
            assert!(c.contains("cm__grow(&f_.t") || c.contains("cm__grow(&t"), "MIR-O{}: passes address of b:\n{}", opt as u8, c);
            assert!(c.contains("cm__retag(&f_.t") || c.contains("cm__retag(&t"), "MIR-O{}: passes address of t:\n{}", opt as u8, c);
        }
    }

    /// D4: the checker refuses one local passed twice as `var` in one call (E0118), so a MIR with that shape is a lowering bug; the emitter
    /// refuses it by name instead of writing C whose `restrict` pointers alias.
    #[test]
    fn a_call_that_passes_one_local_twice_as_var_is_refused_by_name() {
        let (prog, mut mir) = lowered_src(VAR_SRC);
        let main = mir.fns.iter_mut().find(|f| f.name == "main").expect("main");
        let mut roots = Vec::new();
        for b in &main.blocks {
            for st in &b.stmts {
                if let m::StmtKind::Assign(d, m::Rvalue::TakeVar(l)) = &st.kind {
                    roots.push((*d, *l));
                }
            }
        }
        assert_eq!(roots.len(), 2, "two take_var in main");
        let first_root = roots[0].1;
        for b in main.blocks.iter_mut() {
            for st in b.stmts.iter_mut() {
                if let m::StmtKind::Assign(d, m::Rvalue::TakeVar(l)) = &mut st.kind {
                    if *d == roots[1].0 {
                        *l = first_root;
                    }
                }
            }
        }
        let e = emit(&prog, &mir).expect_err("refused");
        assert!(e.lines().any(|l| l.starts_with("mir-emit: unsupported: param:var:alias (main, line ")), "{}", e);
    }

    #[test]
    fn deep_reversed_field_chain_settles_without_defaulting() {
        let mut src = String::from("struct S18 { v: Int }\n");
        for i in (0..18).rev() {
            src.push_str(&format!("struct S{i} {{ n: S{} }}\n", i + 1));
        }
        src.push_str("pub fn main() {\n    let s0 = ");
        for i in 0..18 {
            src.push_str(&format!("S{i} {{ n: "));
        }
        src.push_str("S18 { v: 1 }");
        for _ in 0..18 {
            src.push_str(" }");
        }
        src.push_str(";\n    let l0 = s0;\n");
        for i in 0..18 {
            src.push_str(&format!("    let l{} = l{i}.n;\n", i + 1));
        }
        src.push_str("    let l19 = if false { 1 } else { l18.v };\n    print(l19);\n}\n");
        let (prog, mut mir) = lowered_src(&src);
        let main = mir.fns.iter_mut().find(|f| f.name == "main").expect("main");
        for l in &mut main.locals {
            l.ty = None;
        }
        let field_pos: Vec<usize> = main.blocks[0]
            .stmts
            .iter()
            .enumerate()
            .filter_map(|(i, st)| matches!(st.kind, m::StmtKind::Assign(_, m::Rvalue::Field(..))).then_some(i))
            .collect();
        assert_eq!(field_pos.len(), 18);
        let mut fields: Vec<m::Stmt> = field_pos.iter().map(|&i| main.blocks[0].stmts[i].clone()).collect();
        fields.reverse();
        for (pos, st) in field_pos.into_iter().zip(fields) {
            main.blocks[0].stmts[pos] = st;
        }
        let c = emit(&prog, &mir).expect("deep reversed field chain must settle and emit C");
        assert!(c.contains(".f_v;"), "l18.v field read emitted cleanly");
    }

    /// B-1802: lent copies through `if` and `match` tails (including `Use(Copy)` temporaries) are emitted as borrows at both MIR levels
    /// without failing with `ownership:class`, and only the owning binding is freed.
    #[test]
    fn lent_copies_through_if_and_match_tails_are_emitted_at_both_levels() {
        let src = "fn ln(b: borrow Bytes): Int { bytes_len(b) }\n\
            fn peek(s: borrow Bytes): Int { bytes_len(s) + widen(bytes_get(s, 1)) }\n\
            unique type R { buf: Bytes }\n\
            fn mkr(i: Int): R { R { buf: bytes_new(4 + i) } }\n\
            fn check_tails(i: Int, k: Option[Int]): Int {\n\
                let t = { mkr(i).buf };\n\
                let v = if i > 0 { t } else { t };\n\
                let w = match k { Some(_) => t, None => t };\n\
                ln(v) + ln(w) + peek(t)\n\
            }\n\
            pub fn main() {\n\
                print(check_tails(1, Some(1)), check_tails(0, None));\n\
            }\n";
        let (prog, base_mir) = lowered_src(src);
        for opt in [false, true] {
            let mut mir = base_mir.clone();
            if opt {
                crate::mir_opt::optimize(&mut mir);
            }
            let c = emit(&prog, &mir).unwrap_or_else(|e| panic!("MIR-O{}: {}", opt as u8, e));
            let body = c.split("__check_tails(").nth(2).expect("__check_tails definition");
            let fn_end = body.find("\n}\n").expect("end of __check_tails");
            let fn_body = &body[..fn_end];
            assert_eq!(fn_body.matches("rt_bytes_free(").count(), 1, "MIR-O{}: only `t` is freed:\n{}", opt as u8, fn_body);
        }
    }

    /// B-1802: diverging-arm forms (`Err(..)?` and `return` beside either a lent copy or an owned call-result field) emit without
    /// `ownership:class` or `ownership:maybe-alias` at both MIR levels.
    #[test]
    fn diverging_arm_lent_copies_and_owned_values_emit_at_both_levels() {
        let src = "fn ln(b: borrow Bytes): Int { bytes_len(b) }\n\
            fn peek(s: borrow Bytes): Int { bytes_len(s) + widen(bytes_get(s, 1)) }\n\
            unique type R { buf: Bytes }\n\
            fn mkr(i: Int): R { R { buf: bytes_new(4 + i) } }\n\
            impl Error for Str { code: \"E_STR\", retryable: false, personal: false }\n\
            fn div_owned(i: Int): Result[Str, Int] {\n\
                let w = if i < 3 { mkr(i).buf } else { Err(\"big\")? };\n\
                let v = w;\n\
                Ok(peek(w) + ln(v))\n\
            }\n\
            fn div_lent(i: Int): Result[Str, Int] {\n\
                let t = mkr(i).buf;\n\
                let w = if i < 3 { t } else { Err(\"big\")? };\n\
                let v = w;\n\
                Ok(ln(t) + ln(w) + ln(v))\n\
            }\n\
            fn div_match_try(i: Int): Result[Str, Int] {\n\
                let t = mkr(i).buf;\n\
                let w = match i { 0 => Err(\"big\")?, _ => t };\n\
                let v = w;\n\
                Ok(ln(t) + ln(w) + ln(v))\n\
            }\n\
            fn div_match_ret(i: Int): Result[Str, Int] {\n\
                let t = mkr(i).buf;\n\
                let w = match i { 0 => { return Ok(0); }, _ => t };\n\
                let v = w;\n\
                Ok(ln(t) + ln(w) + ln(v))\n\
            }\n\
            pub fn main() {\n\
                print(div_owned(1), div_owned(5));\n\
                print(div_lent(1), div_lent(5));\n\
                print(div_match_try(1), div_match_try(0));\n\
                print(div_match_ret(1), div_match_ret(0));\n\
            }\n";
        let (prog, base_mir) = lowered_src(src);
        for opt in [false, true] {
            let mut mir = base_mir.clone();
            if opt {
                crate::mir_opt::optimize(&mut mir);
            }
            emit(&prog, &mir).unwrap_or_else(|e| panic!("MIR-O{}: {}", opt as u8, e));
        }
    }

    /// B-1802: `exit(...)` (`Never`) beside a lent copy or owned tail contributes `Prov::None` and never draws `ownership:class` or
    /// `ownership:maybe-alias` (only `builtin:exit`).
    #[test]
    fn exit_diverging_arm_never_triggers_ownership_class_or_maybe_alias() {
        let src = "fn ln(b: borrow Bytes): Int { bytes_len(b) }\n\
            unique type R { buf: Bytes }\n\
            fn mkr(i: Int): R { R { buf: bytes_new(4 + i) } }\n\
            pub fn main() {\n\
                let t = { mkr(1).buf };\n\
                let v = if true { t } else { exit(7) };\n\
                let w = if true { mkr(2).buf } else { exit(7) };\n\
                print(ln(v), ln(w));\n\
            }\n";
        let (prog, base_mir) = lowered_src(src);
        for opt in [false, true] {
            let mut mir = base_mir.clone();
            if opt {
                crate::mir_opt::optimize(&mut mir);
            }
            emit(&prog, &mir).unwrap_or_else(|e| panic!("MIR-O{}: expected emit, got:\n{}", opt as u8, e));
        }
    }

    /// B-1971: `Borrow`-class view temporaries (the `g`-less lane 534 l2, l3, l5 shapes) skip their MIR `Unit` clear and emit as
    /// non-owning C locals at both MIR levels, with only the owning bindings freed.
    #[test]
    fn borrow_view_temporaries_emit_as_non_owning_locals_at_both_levels() {
        let l2 = "fn p(k: Int): Int { k + 1 }\n\
            pub fn main() {\n\
                let n = 200;\n\
                var b = bytes_new(4);\n\
                bytes_set(b, 1, 1);\n\
                bytes_set(b, 2, 2);\n\
                bytes_set(b, 3, 3);\n\
                var s = 0;\n\
                var i = 0;\n\
                while i < n { s = s + widen(bytes_get(b, p(i % 3))); i = i + 1; }\n\
                print(s, bytes_len(b));\n\
            }\n";
        let l3 = "fn f(a: borrow Bytes, n: Int): Int { bytes_len(a) * 1000 + widen(bytes_get(a, 0)) + n }\n\
            pub fn main() {\n\
                let n = 200;\n\
                var b = bytes_new(4);\n\
                var c = bytes_new(4);\n\
                var s = 0;\n\
                var i = 0;\n\
                while i < n { s = s + f(b, bytes_put_text_int(c, 0, i % 10)); i = i + 1; }\n\
                print(s, widen(bytes_get(c, 0)));\n\
            }\n";
        let l5 = "fn p(k: Int): Int { k + 1 }\n\
            pub fn main() {\n\
                let n = 200;\n\
                var b = bytes_new(4);\n\
                var d = bytes_new(4);\n\
                bytes_set(b, 0, 7);\n\
                var s = 0;\n\
                var i = 0;\n\
                while i < n { bytes_copy(d, 0, b, 0, p(i % 2)); s = s + widen(bytes_get(d, 0)); i = i + 1; }\n\
                print(s);\n\
            }\n";
        for (name, src, expected_frees) in [("l2", l2, 1usize), ("l3", l3, 2usize), ("l5", l5, 2usize)] {
            let (prog, base_mir) = lowered_src(src);
            for opt in [false, true] {
                let mut mir = base_mir.clone();
                if opt {
                    crate::mir_opt::optimize(&mut mir);
                }
                let c = emit(&prog, &mir).unwrap_or_else(|e| panic!("{} MIR-O{}: {}", name, opt as u8, e));
                let body = c.split("__main__body(void) {").nth(1).expect("__main__body definition");
                let fn_end = body.find("\n}\n").expect("end of __main__body");
                let fn_body = &body[..fn_end];
                assert_eq!(
                    fn_body.matches("rt_bytes_free(").count(),
                    expected_frees,
                    "{} MIR-O{}: expected {} rt_bytes_free calls:\n{}",
                    name,
                    opt as u8,
                    expected_frees,
                    fn_body
                );
            }
        }
        let sm_unique = "unique type U { buf: Bytes, k: Int }\n\
            fn fu(u: borrow U, n: Int): Int { bytes_len(u.buf) * 100 + u.k * 10 + n }\n\
            fn f(a: borrow Bytes, n: Int): Int { bytes_len(a) * 1000 + widen(bytes_get(a, 0)) + n }\n\
            fn p(k: Int): Int { k + 1 }\n\
            fn worker(ch: Channel[Int]): Int with Suspend {\n\
                var b = bytes_new(4);\n\
                var u = U { buf: bytes_new(3), k: 2 };\n\
                let r1 = f(b, p(10));\n\
                let r2 = fu(u, p(3));\n\
                discard send(ch, r1 + r2);\n\
                r1 + r2\n\
            }\n\
            pub fn main() with Spawn, Suspend {\n\
                let ch = channel(1, Block);\n\
                let h = spawn worker(ch);\n\
                print(recv(ch), h.join());\n\
            }\n";
        let (prog, base_mir) = lowered_src(sm_unique);
        for opt in [false, true] {
            let mut mir = base_mir.clone();
            if opt {
                crate::mir_opt::optimize(&mut mir);
            }
            let c = emit(&prog, &mir).unwrap_or_else(|e| panic!("sm_unique MIR-O{}: {}", opt as u8, e));
            let worker_step = c.split("__worker_step(rt_fhdr* hh) {").nth(1).expect("__worker_step definition");
            let step_end = worker_step.find("\n}\n").expect("end of __worker_step");
            let step_body = &worker_step[..step_end];
            assert_eq!(step_body.matches("rt_bytes_free(").count(), 1, "sm_unique MIR-O{}: only b freed:\n{}", opt as u8, step_body);
            assert_eq!(step_body.matches("cdrop").count(), 1, "sm_unique MIR-O{}: only u dropped:\n{}", opt as u8, step_body);
            let worker_drop = c.split("__worker_drop(rt_fhdr* hh) {").nth(1).expect("__worker_drop definition");
            let drop_end = worker_drop.find("\n}\n").expect("end of __worker_drop");
            let drop_body = &worker_drop[..drop_end];
            assert_eq!(drop_body.matches("rt_bytes_free(").count(), 2, "sm_unique MIR-O{}: cancel drop frees only b and u.buf temp:\n{}", opt as u8, drop_body);
            assert_eq!(drop_body.matches("cdrop").count(), 1, "sm_unique MIR-O{}: cancel drop drops only u:\n{}", opt as u8, drop_body);
        }
    }

    /// B-2023: read-only whole-binder match arms on `borrow` enums (lowered to `builtin:own`) and `own(...)` emit at both MIR levels.
    #[test]
    fn borrow_enum_whole_binder_and_own_builtin_emit_at_both_levels() {
        let int_enum = "enum E { A(Int), B(Int) }\n\
            fn cnt(e: borrow E): Int { match e { E::A(x) => x, E::B(y) => y } }\n\
            fn f(e: borrow E): Int { match e { E::A(x) => x * 10, o => cnt(o) } }\n\
            pub fn main() { let a = E::A(3); let b = E::B(4); print(f(a), f(b)); }\n";
        let str_enum = "enum E { A(Int), B(Str) }\n\
            fn cnt(e: borrow E): Int { match e { E::A(x) => x, E::B(_) => 4 } }\n\
            fn f(e: borrow E): Int { match e { E::A(x) => x * 10, o => cnt(o) } }\n\
            pub fn main() { let a = E::A(3); let b = E::B(\"hi\"); print(f(a), f(b)); }\n";
        let bytes_own = "fn stamp(own b: Bytes): Bytes { bytes_set(b, 0, 5); own(b) }\n\
            pub fn main() { let b = bytes_new(2); let c = stamp(b); print(bytes_len(c), bytes_get_be(c, 0, 1)); }\n";
        let borrow_scalar = "fn pair(a: borrow Int, b: borrow Int): Int { own(a) + own(b) }\n\
            pub fn main() { print(pair(20, 22)); }\n";
        for (name, src) in [("int_enum", int_enum), ("str_enum", str_enum), ("bytes_own", bytes_own), ("borrow_scalar", borrow_scalar)] {
            let (prog, base_mir) = lowered_src(src);
            for opt in [false, true] {
                let mut mir = base_mir.clone();
                if opt {
                    crate::mir_opt::optimize(&mut mir);
                }
                let c = emit(&prog, &mir).unwrap_or_else(|e| panic!("{} MIR-O{}: {}", name, opt as u8, e));
                if name == "bytes_own" {
                    let stamp = c.split("__stamp(").nth(2).expect("__stamp definition");
                    let fn_end = stamp.find("\n}\n").expect("end of __stamp");
                    let fn_body = &stamp[..fn_end];
                    assert!(fn_body.contains("v1.p = NULL;"), "MIR-O{}: own(move b) empties b before drop:\n{}", opt as u8, fn_body);
                }
            }
        }
        // Soundness: a synthetic Copy of an owned Bytes passed to `own` into an owned destination must be refused, not double-freed.
        let (prog, mut mir) = lowered_src("fn f(b: unique Bytes): Bytes { own(b) }\npub fn main() { let b = bytes_new(1); print(bytes_len(f(b))); }\n");
        let f_fn = mir.fns.iter_mut().find(|f| f.name == "f").expect("f");
        let mut flipped = false;
        for b in &mut f_fn.blocks {
            for st in &mut b.stmts {
                if let m::StmtKind::Assign(d, m::Rvalue::Builtin { name, args, .. }) = &mut st.kind {
                    if name == "own" {
                        if let Some(&m::Operand::Move(l)) = args.first() {
                            args[0] = m::Operand::Copy(l);
                            f_fn.locals[*d].class = m::Class::Unique;
                            flipped = true;
                        }
                    }
                }
            }
        }
        assert!(flipped);
        let c = emit(&prog, &mir).expect("copy of owned Bytes into owned local via own emits ownership transfer");
        let f_body = c.split("__f(").nth(2).expect("__f definition");
        let fn_end = f_body.find("\n}\n").expect("end of __f");
        assert!(f_body[..fn_end].contains("v1.p = NULL;"), "own(copy _0) must empty v1 before drop _0:\n{}", &f_body[..fn_end]);
    }

    /// B-1740: `try_recv` and `len` emit at both MIR levels (MIR-O0 and MIR-O1).
    #[test]
    fn try_recv_and_len_emit_at_both_levels() {
        let try_recv_int = "fn poll(ch: Channel[Int]): Int {\n\
                match try_recv(ch) { Some(v) => v, None => -1 }\n\
            }\n\
            pub fn main() with Suspend {\n\
                let ch = channel(2, Block);\n\
                print(poll(ch));\n\
                discard send(ch, 41);\n\
                print(poll(ch));\n\
                print(try_recv(ch));\n\
            }\n";
        let try_recv_u8 = "fn rd(rx: borrow Receiver[UInt8]): Option[UInt8] { try_recv(rx) }\n\
            pub fn main() with Suspend {\n\
                let (tx, rx) = channel(2, Block);\n\
                print(rd(rx));\n\
                discard send(tx, 200);\n\
                print(rd(rx));\n\
            }\n";
        let len_str = "struct S { msg: Str }\n\
            fn measure(s: Str): Int { len(s) }\n\
            pub fn main() with Suspend {\n\
                let ch = channel(2, Block);\n\
                discard send(ch, \"hello\");\n\
                let s = S { msg: recv(ch) };\n\
                print(measure(s.msg), len(\"\"), len(\"héllo\"));\n\
            }\n";
        for (name, src) in [("try_recv_int", try_recv_int), ("try_recv_u8", try_recv_u8), ("len_str", len_str)] {
            let (prog, base_mir) = lowered_src(src);
            for opt in [false, true] {
                let mut mir = base_mir.clone();
                if opt {
                    crate::mir_opt::optimize(&mut mir);
                }
                let c = emit(&prog, &mir).unwrap_or_else(|e| panic!("{} MIR-O{}: {}", name, opt as u8, e));
                if name.starts_with("try_recv") {
                    assert!(c.contains("rt_chan_try_recv("), "{} MIR-O{}: expected rt_chan_try_recv", name, opt as u8);
                } else {
                    assert!(c.contains(".n;"), "{} MIR-O{}: expected .n for len", name, opt as u8);
                }
            }
        }
    }

    /// B-2154: fail-first pin covering all 11 ownership refusal shapes (`ownership:*`, `stmt:Drop:class`, `stmt:SetPath:owning`,
    /// `rvalue:Use:copy-of-owned`) at both MIR levels.
    #[test]
    fn group_ownership_shapes_emit_memory_safe_c_at_both_levels() {
        let maybe_alias = "unique type Box2 { buf: Result[ConvertError, Bytes], k: Int }\n\
            fn sm_mixed(c: Box2, i: Int): Int with Suspend {\n\
                yield();\n\
                let x = if (match i % 2 { 0 => c.buf, _ => Ok(bytes_new(3)) }) is Ok(_) { 1 } else { 0 };\n\
                yield();\n\
                x + c.k\n\
            }\n\
            pub fn main() with Suspend {\n\
                let c = Box2 { buf: Ok(bytes_new(5)), k: 1 };\n\
                var i = 0; var t = 0;\n\
                while i < 4 { t = t + (if (match i % 2 { 0 => c.buf, _ => Ok(bytes_new(3)) }) is Ok(_) { 1 } else { 0 }); i = i + 1; }\n\
                print(t, sm_mixed(Box2 { buf: Ok(bytes_new(5)), k: 1 }, 0), sm_mixed(Box2 { buf: Ok(bytes_new(5)), k: 1 }, 1));\n\
            }\n";
        let set_path = "unique type Box { buf: Bytes, res: Result[ConvertError, Bytes], n: Int }\n\
            pub fn main() {\n\
                let b: unique Box = Box { buf: bytes_new(4), res: Ok(bytes_new(2)), n: 0 };\n\
                var i = 0;\n\
                while i < 3 { b.buf = bytes_new(8); b.res = Ok(bytes_new(3)); i = i + 1; }\n\
                print(bytes_len(b.buf), b.n);\n\
            }\n";
        let drop_class = "sealed trait Shape { fn area(borrow self): Int; }\n\
            unique type Sq { side: Int, data: Bytes }\n\
            struct Circle { r: Int }\n\
            impl Shape for Sq { fn area(borrow self): Int { self.side } }\n\
            impl Shape for Circle { fn area(borrow self): Int { self.r } }\n\
            fn look(d: borrow dyn Shape): Int { d.area() }\n\
            fn take_d(d: dyn Shape): Int { d.area() }\n\
            pub fn main() {\n\
                let u: unique dyn Shape = Sq { side: 3, data: bytes_new(8) };\n\
                let c: dyn Shape = Circle { r: 2 };\n\
                let c2 = c;\n\
                print(look(u), look(c), take_d(c), take_d(c2));\n\
            }\n";
        let copy_of_owned = "enum E1 { Bad }\n\
            impl Error for E1 { code: \"E_1\", retryable: false, personal: false }\n\
            fn mk(n: Int): Result[E1, Bytes] { if n > 0 { Ok(bytes_new(n)) } else { Err(E1::Bad) } }\n\
            pub fn main() {\n\
                let a = match mk(4) { Ok(b) => bytes_len(b), other => { discard other; 0 } };\n\
                let d = match mk(3) { x => match x { Ok(b) => bytes_len(b), Err(_) => 5 } };\n\
                print(a, d);\n\
            }\n";
        for (name, src) in [("maybe_alias", maybe_alias), ("set_path", set_path), ("drop_class", drop_class), ("copy_of_owned", copy_of_owned)] {
            let (prog, base_mir) = lowered_src(src);
            for opt in [false, true] {
                let mut mir = base_mir.clone();
                if opt {
                    crate::mir_opt::optimize(&mut mir);
                }
                emit(&prog, &mir).unwrap_or_else(|e| panic!("{name} MIR-O{}: {}", opt as u8, e));
            }
        }
        // Synthetic MIR shapes for take-out, borrow-to-owner, borrow-returned, borrow-stored, copy-stored, copy-to-owner, copy-returned,
        // and Class::Unknown drop.
        let base_src = "unique type R { buf: Bytes, k: Int }\n\
            fn eat(b: Bytes): Int { bytes_len(b) }\n\
            fn take_takeout(r: R): Bytes { let R { buf, k } = r; let _ = k; buf }\n\
            fn take_ret(b: Bytes): Bytes { b }\n\
            fn take_store(b: Bytes): Option[Bytes] { Some(b) }\n\
            pub fn main() {\n\
                let r = R { buf: bytes_new(4), k: 1 };\n\
                print(eat(take_takeout(r)), bytes_len(take_ret(bytes_new(2))));\n\
                match take_store(bytes_new(3)) { Some(x) => print(bytes_len(x)), None => print(0) };\n\
            }\n";
        let (prog, mut mir) = lowered_src(base_src);
        // Convert Payload in `take_takeout` to Field(Copy(r), "buf") so it models `ownership:take-out` + `ownership:borrow-returned`.
        if let Some(f) = mir.fns.iter_mut().find(|f| f.name == "take_takeout") {
            f.locals[0].class = m::Class::Unknown;
            for b in &mut f.blocks {
                for st in &mut b.stmts {
                    if let m::StmtKind::Assign(_, rv) = &mut st.kind {
                        if let m::Rvalue::Payload { of, idx: 0 } = *rv {
                            *rv = m::Rvalue::Field(m::Operand::Copy(of), "buf".into());
                        }
                    }
                }
            }
        }
        // Convert Move to Copy in `eat` call / `Some` / `return` for copy-to-owner / copy-stored / copy-returned.
        if let Some(f) = mir.fns.iter_mut().find(|f| f.name == "take_ret") {
            if let m::Terminator::Return(m::Operand::Move(l)) = &mut f.blocks[0].term {
                *l = *l; // keep return local
                f.blocks[0].term = m::Terminator::Return(m::Operand::Copy(*l));
            }
        }
        if let Some(f) = mir.fns.iter_mut().find(|f| f.name == "take_store") {
            for st in &mut f.blocks[0].stmts {
                if let m::StmtKind::Assign(_, m::Rvalue::Builtin { name, args, .. }) = &mut st.kind {
                    if name == "Some" {
                        if let Some(&m::Operand::Move(l)) = args.first() {
                            args[0] = m::Operand::Copy(l);
                        }
                    }
                }
            }
        }
        if let Some(f) = mir.fns.iter_mut().find(|f| f.name == "main") {
            for b in &mut f.blocks {
                if let m::Terminator::Call { callee, args, .. } = &mut b.term {
                    if callee == "eat" {
                        if let Some(&m::Operand::Move(l)) = args.first() {
                            args[0] = m::Operand::Copy(l);
                        }
                    }
                }
            }
        }
        emit(&prog, &mir).expect("synthetic ownership shapes must emit without refusal");
    }

    /// B-2155: fail-first pin covering all `local:unknown` corpus shapes so inference settles every reachable local without refusing `local:unknown`.
    #[test]
    fn inference_settles_all_corpus_shapes_without_local_unknown() {
        // 1. Shapes that must emit cleanly at both MIR levels:
        //    - unconstrained channel alone and with recv/print (c528_13, leak492_02)
        //    - unconstrained `var u = None;` (chk448_b923)
        //    - Result with unconstrained Err/Ok arm or print(Ok(..), Err(..)) (mat_1, cgen_s1_display)
        //    - narrower channel element, Ok literal, field store, join result
        let emittable = [
            ("unconstrained_chan_alone", "pub fn main() with Suspend { let c = channel(1, Block); yield(); print(1); }\n"),
            ("unconstrained_chan_recv", "pub fn main() with Spawn, Suspend { let c = channel(1, Block); print(\"w\"); if false { print(recv(c)); } }\n"),
            ("unconstrained_var_none", "pub fn main() { var u = None; print(1); }\n"),
            ("unconstrained_result_err_arm", "impl Error for Str { code: \"E_STR\", retryable: false, personal: false }\npub fn main() { match Ok(3) { Ok(v) => print(v), Err(e) => print(e) } }\n"),
            ("print_ok_and_err_literals", "impl Error for Str { code: \"E_STR\", retryable: false, personal: false }\npub fn main() { print(Ok(5), Err(\"bad\")); }\n"),
            ("narrower_chan_ok_setpath_join", "impl Error for Str { code: \"E_STR\", retryable: false, personal: false }\nstruct S { c: Channel[UInt8] }\nfn g(): Result[Str, UInt8] { Ok(250) }\nfn f(): Int8 with Suspend { -1 }\npub fn main() with Spawn, Suspend { let o: Channel[UInt8] = channel(1, Block); var s = S { c: o }; let c = channel(2, Block); discard send(c, 200); s.c = c; let h = spawn f(); print(recv(s.c), g(), h.join()); }\n"),
            ("borrow_str_add_lit", "fn bak(a: borrow Str): Str { a + \".bak\" }\npub fn main() { print(bak(\"x\")); }\n"),
            ("str_chan_add", "pub fn main() with Suspend { let c = channel(2, Block); discard send(c, \"a\"); let s = recv(c) + \"!\"; print(s); }\n"),
            ("take_var_none_arg", "fn sets(o: var Option[Str], i: Int): Int { o = Some(\"x\"); i }\npub fn main() { var p = None; print(p, sets(p, 1), p); }\n"),
            ("close_resource", "resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }\nimpl Error for AppError { code: \"E\", retryable: false, personal: false }\nenum AppError { Refused }\npub fn main() { let d = Doc { fd: 1 }; discard d.close(); }\n"),
            ("with_close_resource", "resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }\nimpl Error for AppError { code: \"E\", retryable: false, personal: false }\nenum AppError { Refused }\nfn mk(): Result[AppError, Doc] { Ok(Doc { fd: 1 }) }\nfn run(): Result[AppError, Int] { with d = mk()? { Ok(d.fd) } }\npub fn main() { print(run()); }\n"),
            ("race_suspend", "fn a(): Int with Suspend { 1 }\nfn b(): Int with Suspend { 2 }\npub fn main() with Spawn, Suspend { print(race(a, b)); }\n"),
            ("exit_builtin", "pub fn main() { print(1); exit(0); }\n"),
            ("arg_builtin", "pub fn main() { let a = arg(0); print(a); }\n"),
            ("vec_slice", "pub fn main() { let v = [1, 2, 3]; let s = slice(v, 0, 2); print(vec_len(s)); }\n"),
        ];
        for (name, src) in emittable {
            let (prog, base_mir) = lowered_src(src);
            for opt in [false, true] {
                let mut mir = base_mir.clone();
                if opt {
                    crate::mir_opt::optimize(&mut mir);
                }
                emit(&prog, &mir).unwrap_or_else(|e| panic!("{name} MIR-O{}: expected emit, got:\n{e}", opt as u8));
            }
        }

        // 2. Shapes refused by another form must never additionally report `local:unknown`:
        let other_refused = [
            ("bench_builtin", "pub fn main() { __bench(0); }\n", "builtin:__bench"),
            ("runtime_stat_builtin", "pub fn main() with Clock { print(runtime_stat(0)); }\n", "builtin:runtime_stat"),
        ];
        for (name, src, expected) in other_refused {
            let (prog, base_mir) = lowered_src(src);
            for opt in [false, true] {
                let mut mir = base_mir.clone();
                if opt {
                    crate::mir_opt::optimize(&mut mir);
                }
                let e = emit(&prog, &mir).expect_err("expected refusal");
                assert!(!e.contains("local:unknown"), "{name} MIR-O{}: unexpected local:unknown:\n{e}", opt as u8);
                assert!(e.contains(expected), "{name} MIR-O{}: expected {expected}:\n{e}", opt as u8);
            }
        }
    }

    /// B-2153: fail-first pin covering `Vec`, `Bytes` in `Cell`/`Channel`/`Handle`, `Result`/`Option` of `Handle`, counted recursive
    /// nodes (`struct N`, `unique type Nn`, `enum Tree`, `Option[Node]`, `Holder`), and `Cell` of counted types at both MIR levels.
    #[test]
    fn vec_bytes_and_counted_nodes_emit_and_drop_at_both_levels() {
        let vec_local_and_slice = "unique type Vs { items: Vec[Int] }\n\
            fn trim(v: Vec[Int]): Int { let vs = Vs { items: v }; 1 }\n\
            fn worker(ch: Channel[Vec[Int]]): Int with Suspend { let v = recv(ch); let s = slice(v, 0, 1); trim(v) }\n\
            pub fn main() with Spawn, Suspend { let ch = channel(1, Block); let h = spawn worker(ch); print(1); }\n";
        let bytes_in_cell = "unique type U { c: Cell[Bytes], o: Cell[Option[Bytes]], s: Cell[Str], t: Int }\n\
            unique type G { c: Cell[U], k: Int }\n\
            pub fn main() {\n\
                var s = 0;\n\
                arena a {\n\
                    let u = U.new_in(a, t: 1);\n\
                    u.c.set(bytes_new(4));\n\
                    u.o.set(Some(bytes_new(3)));\n\
                    u.s.set(\"ok\");\n\
                    let g = G.new_in(a, c: u, k: 2);\n\
                    s = s + g.k + bytes_len(g.c.get().c.get());\n\
                }\n\
                print(s);\n\
            }\n";
        let bytes_in_chan_and_handle = "unique type R { b: Bytes, k: Int }\n\
            fn worker(ch: Channel[Bytes], ch_r: Channel[R], k: Int): Bytes with Suspend {\n\
                discard send(ch, bytes_new(3 + k));\n\
                discard send(ch_r, R { b: bytes_new(2), k: k });\n\
                bytes_new(4)\n\
            }\n\
            pub fn main() with Spawn, Suspend {\n\
                let ch = channel(2, Block);\n\
                let ch_r = channel(2, Block);\n\
                let h1 = spawn worker(ch, ch_r, 1);\n\
                let h2 = spawn worker(ch, ch_r, 2);\n\
                let b = recv(ch);\n\
                let r = recv(ch_r);\n\
                print(bytes_len(b), r.k, bytes_len(h1.join()));\n\
                let _ = h2;\n\
            }\n";
        let result_of_handle = "impl Error for AppError { code: \"E_APP\", retryable: false, personal: false }\n\
            enum AppError { Bad }\n\
            fn w(): Int with Suspend { yield(); 42 }\n\
            fn go(): Result[AppError, Int] with Spawn, Suspend {\n\
                let r = Ok(spawn w());\n\
                let h = r?;\n\
                Ok(h.join())\n\
            }\n\
            pub fn main() with Spawn, Suspend { print(go()); }\n";
        let counted_nodes = "struct N { v: Int, next: Option[N] }\n\
            enum Tree { Leaf, Branch(Tree, Tree, Int) }\n\
            unique type Nn { buf: Bytes, next: Option[Nn] }\n\
            unique type H { b: Bytes, n: N }\n\
            fn mk(i: Int): N { N { v: i, next: Some(N { v: i + 1, next: None }) } }\n\
            fn sum_t(t: borrow Tree): Int { match t { Tree::Leaf => 0, Tree::Branch(l, r, v) => v + sum_t(l) + sum_t(r) } }\n\
            fn sum_n(o: Option[N]): Int { match o { Some(n) => n.v + sum_n(n.next), None => 0 } }\n\
            fn mknn(i: Int): Nn { Nn { buf: bytes_new(3), next: Some(Nn { buf: bytes_new(2), next: None }) } }\n\
            pub fn main() {\n\
                var x = mk(1);\n\
                x = mk(5);\n\
                discard mk(9);\n\
                let t = Tree::Branch(Tree::Leaf, Tree::Branch(Tree::Leaf, Tree::Leaf, 4), 3);\n\
                let nn = mknn(2);\n\
                let h = H { b: bytes_new(4), n: x };\n\
                print(sum_n(Some(x)), sum_t(t), bytes_len(nn.buf), bytes_len(h.b), h.n.v);\n\
            }\n";
        for (name, src) in [
            ("vec_local_and_slice", vec_local_and_slice),
            ("bytes_in_cell", bytes_in_cell),
            ("bytes_in_chan_and_handle", bytes_in_chan_and_handle),
            ("result_of_handle", result_of_handle),
            ("counted_nodes", counted_nodes),
        ] {
            let (prog, base_mir) = lowered_src(src);
            for opt in [false, true] {
                let mut mir = base_mir.clone();
                if opt {
                    crate::mir_opt::optimize(&mut mir);
                }
                emit(&prog, &mir).unwrap_or_else(|e| panic!("{name} MIR-O{}: expected emit, got:\n{e}", opt as u8));
            }
        }
    }

    /// B-2150: `Rvalue::Static` emits global `g_<name>` reads for scalars, fixed-width ints, floats, bools, and `Str`, and
    /// `Const::Float` emits non-finite floats (`NaN`, `+inf`, `-inf`) via compiler builtins without `<math.h>`.
    #[test]
    fn statics_and_non_finite_float_constants_emit_at_both_levels() {
        let src = "static S_I: Int = -42;\n\
            static S_U8: UInt8 = 200;\n\
            static S_F: Float = -2.5;\n\
            static S_B: Bool = true;\n\
            static S_S: Str = \"hello\";\n\
            fn worker(): Int with Suspend { yield(); S_I + len(S_S) }\n\
            pub fn main() with Suspend {\n\
                let x = if S_B { widen(S_U8) } else { 0 };\n\
                print(x, S_F, worker());\n\
            }\n";
        let (prog, base_mir) = lowered_src(src);
        for opt in [false, true] {
            let mut mir = base_mir.clone();
            if opt {
                crate::mir_opt::optimize(&mut mir);
            }
            let c = emit(&prog, &mir).unwrap_or_else(|e| panic!("MIR-O{}: {e}", opt as u8));
            for sym in ["g_S_I", "g_S_U8", "g_S_F", "g_S_B", "g_S_S"] {
                assert!(c.contains(&format!("const ")), "MIR-O{}: missing static decls", opt as u8);
                assert!(c.contains(&format!("= {sym};")), "MIR-O{}: missing read of {sym}:\n{c}", opt as u8);
            }
        }

        // Non-finite `Const::Float` constants (`NaN`, `INFINITY`, `NEG_INFINITY`).
        let fsrc = "fn vals(a: Float, b: Float, c: Float) { print(a, b, c); }\n\
            pub fn main() { vals(1.0, 2.0, 3.0); }\n";
        let (fprog, mut fmir) = lowered_src(fsrc);
        let main = fmir.fns.iter_mut().find(|f| f.name == "main").expect("main");
        let mut replaced = false;
        for bl in &mut main.blocks {
            if let m::Terminator::Call { callee, args, .. } = &mut bl.term {
                if callee == "vals" && args.len() == 3 {
                    args[0] = m::Operand::Const(m::Const::Float(f64::NAN));
                    args[1] = m::Operand::Const(m::Const::Float(f64::INFINITY));
                    args[2] = m::Operand::Const(m::Const::Float(f64::NEG_INFINITY));
                    replaced = true;
                }
            }
        }
        assert!(replaced, "replaced vals(...) call arguments");
        let fc = emit(&fprog, &fmir).expect("non-finite float constants emit C");
        assert!(fc.contains("__builtin_nan(\"\")"), "missing __builtin_nan:\n{fc}");
        assert!(fc.contains("__builtin_inf()"), "missing __builtin_inf:\n{fc}");
        assert!(fc.contains("(-__builtin_inf())"), "missing (-__builtin_inf()):\n{fc}");
    }

    /// B-2156: `Check::Overflow` with non-arithmetic ops (`Shl`, `Shr`, `BitAnd`) and `Rvalue::Field(Operand::Const(..), f)` emit without
    /// refusing `check:Overflow:op` or `rvalue:Field:const`.
    #[test]
    fn overflow_non_arith_ops_and_field_on_const_emit_without_refusal() {
        let src = "struct P { x: Int }\npub fn main() { let p = P { x: 1 }; print(p.x); }\n";
        let (prog, mut mir) = lowered_src(src);
        let main = mir.fns.iter_mut().find(|f| f.name == "main").expect("main");
        let tmp = main.locals.len();
        main.locals.push(m::Local { name: "t_fc".into(), ty: None, class: m::Class::Plain, user: false });
        main.blocks[0].stmts.insert(
            0,
            m::Stmt {
                line: 2,
                ticks: 0,
                kind: m::StmtKind::Check(m::Check::Overflow {
                    op: BinOp::Shl,
                    ty: IntTy::Int,
                    l: m::Operand::Const(m::Const::Int(1)),
                    r: Some(m::Operand::Const(m::Const::Int(2))),
                }),
            },
        );
        main.blocks[0].stmts.insert(
            1,
            m::Stmt {
                line: 2,
                ticks: 0,
                kind: m::StmtKind::Check(m::Check::Overflow {
                    op: BinOp::BitAnd,
                    ty: IntTy::Int,
                    l: m::Operand::Const(m::Const::Int(1)),
                    r: Some(m::Operand::Const(m::Const::Int(2))),
                }),
            },
        );
        main.blocks[0].stmts.insert(
            2,
            m::Stmt {
                line: 2,
                ticks: 0,
                kind: m::StmtKind::Assign(tmp, m::Rvalue::Field(m::Operand::Const(m::Const::Unit), "x".into())),
            },
        );
        let c = emit(&prog, &mir).expect("must emit without check:Overflow:op or rvalue:Field:const refusal");
        assert!(c.contains("shift out of range"), "missing shift guard:\n{c}");
        assert!(c.contains("field read of a constant"), "missing field-const guard:\n{c}");
    }

    /// B-2145: `suspend:Race` lowers state-machine parking, winner copy, `rt_race_drop` for owning/counted results,
    /// `discard race(...)`, and `facts.spawns` for race branches at both MIR levels.
    #[test]
    fn race_suspend_lowers_with_drop_and_spawns_facts() {
        let src = "unique type N { b: Bytes, next: Option[N] }\n\
            fn ba(): N with Suspend { yield(); N { b: bytes_new(3), next: None } }\n\
            fn bb(): N with Suspend { yield(); yield(); N { b: bytes_new(4), next: None } }\n\
            fn ca(): Int with Spawn, Suspend { let c = channel(1, Block); discard send(c, 5); recv(c) }\n\
            fn cb(): Int with Spawn, Suspend { let c = channel(1, Block); yield(); discard send(c, 6); recv(c) }\n\
            pub fn main() with Spawn, Suspend {\n\
                let n = race(ba, bb);\n\
                discard race(ba, bb);\n\
                let v = race(ca, cb);\n\
                print(bytes_len(n.b), v);\n\
            }\n";
        let (prog, base_mir) = lowered_src(src);
        for opt in [false, true] {
            let mut mir = base_mir.clone();
            if opt {
                crate::mir_opt::optimize(&mut mir);
            }
            let c = emit(&prog, &mir).unwrap_or_else(|e| panic!("MIR-O{}: {e}", opt as u8));
            for needle in ["rt_race_start(2);", "rt_race_set(", "rt_race_drop(", "rt_race_block();", "rt_race_step()", "rt_result_copy("] {
                assert!(c.contains(needle), "MIR-O{}: missing {needle}", opt as u8);
            }
        }
    }

    /// B-2146 / B-2309: `suspend:Io` (`tcp_accept`, `tcp_connect`, `tcp_connect_to`, `tcp_read`, `stdin_read`, `tcp_write`,
    /// `tcp_sendfile`), and supporting host I/O builtins (`tcp_listen`, `tcp_listen_at`, `tcp_peer_ip4`,
    /// `tcp_listener_port`, `net_deadline`, `file_create`, `file_append`, `file_open_read`, `file_unlink`) lower cleanly at both
    /// MIR levels, and `suspend:Io` outside a state machine is refused by name.
    #[test]
    fn io_suspend_and_host_builtins_emit_at_both_levels() {
        let src = "fn server(l: borrow Listener, f: borrow File): Result[IoError, Int] with Net, Suspend {\n\
                let c = tcp_accept(l)?;\n\
                var b = bytes_new(8);\n\
                let r = match tcp_read(c, b, 0, 8) { Ok(v) => v, Err(e) => { discard c.close(); return Err(e); } };\n\
                let w = match tcp_write(c, bytes_from_str(\"ok\"), 0, 2) { Ok(v) => v, Err(e) => { discard c.close(); return Err(e); } };\n\
                let sf = match tcp_sendfile(c, f, 0, 4) { Ok(v) => v, Err(e) => { discard c.close(); return Err(e); } };\n\
                let ip = match tcp_peer_ip4(c) { Ok(v) => v, Err(e) => { discard c.close(); return Err(e); } };\n\
                discard c.close();\n\
                Ok(r + w + sf + ip)\n\
            }\n\
            fn client_ops(port: Int): Result[IoError, Int] with Net, Suspend {\n\
                let c1 = tcp_connect(port)?;\n\
                discard c1.close();\n\
                let c2 = tcp_connect_to(\"127.\" + \"0.0.1\", port)?;\n\
                discard c2.close();\n\
                Ok(1)\n\
            }\n\
            fn file_ops(path: Str): Result[IoError, Unit] with Disk {\n\
                let fw = file_create(path)?;\n\
                let w = file_append(fw, bytes_from_str(\"abcd\"), 0, 4);\n\
                discard fw.close();\n\
                discard w?;\n\
                let fr = file_open_read(path)?;\n\
                discard fr.close();\n\
                file_unlink(path)\n\
            }\n\
            fn run_io(): Result[IoError, Int] with Disk, Net, Suspend {\n\
                print(file_ops(\"b2146_unit.tmp\"));\n\
                var sin = bytes_new(4);\n\
                discard stdin_read(sin, 0, 4);\n\
                net_deadline(25);\n\
                let l1 = tcp_listen(0)?;\n\
                let port = match tcp_listener_port(l1) { Ok(v) => v, Err(e) => { discard l1.close(); return Err(e); } };\n\
                let l2 = match tcp_listen_at(\"127.0.0.1\", 0) { Ok(v) => v, Err(e) => { discard l1.close(); return Err(e); } };\n\
                discard l2.close();\n\
                if false {\n\
                    let fr = match file_open_read(\"b2146_unit.tmp\") { Ok(v) => v, Err(e) => { discard l1.close(); return Err(e); } };\n\
                    discard server(l1, fr);\n\
                    discard fr.close();\n\
                    discard client_ops(port);\n\
                }\n\
                discard l1.close();\n\
                Ok(0)\n\
            }\n\
            pub fn main() with Disk, Net, Suspend {\n\
                print(run_io());\n\
            }\n";
        let (prog, base_mir) = lowered_src(src);
        for opt in [false, true] {
            let mut mir = base_mir.clone();
            if opt {
                crate::mir_opt::optimize(&mut mir);
            }
            let c = emit(&prog, &mir).unwrap_or_else(|e| panic!("MIR-O{}: {e}", opt as u8));
            for needle in [
                "rt_tcp_accept(",
                "rt_tcp_connect(",
                "rt_tcp_connect_to(",
                "rt_tcp_write(",
                "rt_tcp_sendfile(",
                "rt_tcp_read(",
                "rt_stdin_read(",
                "rt_tcp_listen(",
                "rt_tcp_listen_at(",
                "rt_tcp_peer_ip4(",
                "rt_tcp_listener_port(",
                "rt_net_deadline(",
                "rt_file_create(",
                "rt_file_append(",
                "rt_file_open_read(",
                "rt_file_unlink(",
                "return RT_SUSP;",
                "rt_os_cause_of(",
            ] {
                assert!(c.contains(needle), "MIR-O{}: missing {needle}", opt as u8);
            }
        }
        // Verify `suspend:Io` in a plain (non-state-machine) function refuses with `suspend:in-plain`.
        let (pprog, mut pmir) = lowered_src("fn p(): Result[IoError, Conn] { Err(IoError::Failed) }\npub fn main() { print(1); }\n");
        let pfn = pmir.fns.iter_mut().find(|f| f.name == "p").expect("p");
        let arg_local = pfn.locals.len();
        pfn.locals.push(m::Local { name: "l".into(), ty: None, class: m::Class::Plain, user: false });
        let dest_local = pfn.locals.len();
        pfn.locals.push(m::Local { name: "d".into(), ty: None, class: m::Class::Plain, user: false });
        let ret_blk = pfn.blocks.len();
        pfn.blocks.push(m::Block {
            stmts: Vec::new(),
            term: m::Terminator::Return(m::Operand::Move(dest_local)),
            line: 1,
            ticks: 0,
        });
        pfn.blocks[0].term = m::Terminator::Suspend {
            kind: m::SuspendKind::Io,
            dest: dest_local,
            callee: "tcp_accept".into(),
            args: vec![m::Operand::Copy(arg_local)],
            target: ret_blk,
        };
        let err = emit(&pprog, &pmir).expect_err("suspend:Io in plain function must be refused");
        assert!(err.contains("suspend:in-plain"), "expected suspend:in-plain, got:\n{err}");
    }

    #[test]
    fn managed_aggregates_do_not_pin_str_and_spawn_race_attach_cs_drops() {
        let managed_aggregates = "enum ErrS { Msg(Str) }\n\
            impl Error for ErrS { code: \"E_S\", retryable: false, personal: false }\n\
            unique type BoxBytes { s: Str, buf: Bytes }\n\
            unique enum EnumBytes { Pair(Str, Bytes), Empty }\n\
            unique type NodeStr { s: Str, next: Option[NodeStr] }\n\
            unique type CellStr { c: Cell[Bytes], label: Str }\n\
            fn mk(a: Str): Str { \"k_\" + a }\n\
            pub fn main() {\n\
                var b = BoxBytes { s: mk(\"1\"), buf: bytes_new(2) };\n\
                b.s = mk(\"2\");\n\
                let e = EnumBytes::Pair(mk(\"3\"), bytes_new(2));\n\
                let n = NodeStr { s: mk(\"4\"), next: None };\n\
                let r1: Result[ErrS, Bytes] = Ok(bytes_new(2));\n\
                let r2: Result[ErrS, Bytes] = Err(ErrS::Msg(mk(\"5\")));\n\
                let o1: Option[BoxBytes] = Some(BoxBytes { s: mk(\"6\"), buf: bytes_new(1) });\n\
                arena a budget 128 {\n\
                    let cs = CellStr.new_in(a, c: bytes_new(2), label: mk(\"7\"));\n\
                    print(cs.label);\n\
                }\n\
                print(b.s, e is EnumBytes::Pair(_, _), n.s, r1 is Ok(_), r2 is Err(_), o1 is Some(_));\n\
            }\n";
        let (prog, base_mir) = lowered_src(managed_aggregates);
        for opt in [false, true] {
            let mut mir = base_mir.clone();
            if opt {
                crate::mir_opt::optimize(&mut mir);
            }
            let c = emit(&prog, &mir).unwrap_or_else(|e| panic!("managed_aggregates MIR-O{}: {e}", opt as u8));
            let body_start = c.rfind("cm__mk(").expect("cm__mk in C");
            let main_end = c[body_start..].find("\nint main(").expect("int main in C");
            let user_fns = &c[body_start..body_start + main_end];
            assert!(
                !user_fns.contains("rt_str_pin("),
                "MIR-O{}: unexpected rt_str_pin in managed aggregates:\n{user_fns}",
                opt as u8
            );
        }

        let spawn_race_drops = "impl Error for Str { code: \"E_STR\", retryable: false, personal: false }\n\
            fn w_str(t: Str): Str with Suspend { yield(); \"w_\" + t }\n\
            fn w_opt(t: Str): Option[Str] with Suspend { yield(); Some(\"o_\" + t) }\n\
            fn w_res(t: Str): Result[Str, Int] with Suspend { yield(); Err(\"r_\" + t) }\n\
            fn r_a(): Str with Suspend { yield(); \"ra_\" + \"1\" }\n\
            fn r_b(): Str with Suspend { yield(); yield(); \"rb_\" + \"2\" }\n\
            fn ro_a(): Option[Str] with Suspend { yield(); Some(\"oa_\" + \"1\") }\n\
            fn ro_b(): Option[Str] with Suspend { yield(); yield(); Some(\"ob_\" + \"2\") }\n\
            fn rr_a(): Result[Str, Int] with Suspend { yield(); Err(\"ea_\" + \"1\") }\n\
            fn rr_b(): Result[Str, Int] with Suspend { yield(); yield(); Ok(1) }\n\
            pub fn main() with Spawn, Suspend {\n\
                let h1 = spawn w_str(\"a\");\n\
                let h2 = spawn w_opt(\"b\");\n\
                let h3 = spawn w_res(\"c\");\n\
                let _ = h1;\n\
                let _ = h2;\n\
                let _ = h3;\n\
                let s = race(r_a, r_b);\n\
                let o = race(ro_a, ro_b);\n\
                let r = race(rr_a, rr_b);\n\
                print(s, o, r);\n\
            }\n";
        let (sprog, sbase_mir) = lowered_src(spawn_race_drops);
        for opt in [false, true] {
            let mut mir = sbase_mir.clone();
            if opt {
                crate::mir_opt::optimize(&mut mir);
            }
            let c = emit(&sprog, &mir).unwrap_or_else(|e| panic!("spawn_race_drops MIR-O{}: {e}", opt as u8));
            let main_start = c.find("cm__main_step(").or_else(|| c.find("main(")).expect("main function in C");
            let main_body = &c[main_start..];
            let res_drops = main_body.matches("rt_result_drop(").count();
            let race_drops = main_body.matches("rt_race_drop(").count();
            assert_eq!(res_drops, 3, "MIR-O{}: expected 3 rt_result_drop calls (Str, Option[Str], Result[Str, Int]), got {res_drops}:\n{main_body}", opt as u8);
            assert_eq!(race_drops, 3, "MIR-O{}: expected 3 rt_race_drop calls (Str, Option[Str], Result[Str, Int]), got {race_drops}:\n{main_body}", opt as u8);
            assert!(!main_body.contains(", NULL)"), "MIR-O{}: unexpected NULL drop attached to spawn/race:\n{main_body}", opt as u8);
        }
    }

    #[test]
    fn vec_cs_counts_elements_without_pinning() {
        let src = "fn mk(a: Str): Str { \"v_\" + a }\n\
            pub fn main() {\n\
                var v1: Vec[Str] = [mk(\"a\"), mk(\"b\")];\n\
                vec_push(v1, mk(\"c\"));\n\
                v1[0] = mk(\"d\");\n\
                vec_clear(v1);\n\
                let v2: Vec[Str] = vec_fill(3, mk(\"e\"));\n\
                print(vec_len(v1), vec_len(v2), v2[1]);\n\
            }\n";
        let (prog, base_mir) = lowered_src(src);
        for opt in [false, true] {
            let mut mir = base_mir.clone();
            if opt {
                crate::mir_opt::optimize(&mut mir);
            }
            let c = emit(&prog, &mir).unwrap_or_else(|e| panic!("vec_cs MIR-O{}: {e}", opt as u8));
            let body_start = c.rfind("cm__mk(").expect("cm__mk in C");
            let main_end = c[body_start..].find("\nint main(").expect("int main in C");
            let user_fns = &c[body_start..body_start + main_end];
            assert!(!user_fns.contains("rt_str_pin("), "MIR-O{}: unexpected rt_str_pin in Vec[Str]:\n{user_fns}", opt as u8);
            assert!(
                user_fns.contains("rt_str_release_slot(&") && user_fns.contains("rt_free_block("),
                "MIR-O{}: expected element release loops before rt_free_block:\n{user_fns}",
                opt as u8
            );
            assert!(user_fns.contains("for (size_t i_ = 0;"), "MIR-O{}: expected element loop in clear/drop:\n{user_fns}", opt as u8);
        }
    }

    #[test]
    fn synthesized_outline_mir_fn_emits_restrict_var_param_and_compiles_c11() {
        let src = "pub fn main() with Suspend {\n\
                let src_v = [10, 20, 30];\n\
                var dst_v = vec_fill(3, 0);\n\
                yield();\n\
                print(dst_v[0], dst_v[1], dst_v[2], vec_len(src_v));\n\
            }\n";
        let (prog, mut mir) = lowered_src(src);

        let ty_int = std::rc::Rc::new(Type { name: "Int".into(), args: Vec::new(), source: None, region: None });
        let ty_bool = std::rc::Rc::new(Type { name: "Bool".into(), args: Vec::new(), source: None, region: None });
        let ty_unit = std::rc::Rc::new(Type { name: "Unit".into(), args: Vec::new(), source: None, region: None });
        let ty_vec_int = std::rc::Rc::new(Type {
            name: "Vec".into(),
            args: vec![(*ty_int).clone()],
            source: None,
            region: None,
        });

        let helper_name = "__cm_outline_main_0".to_string();
        let helper = m::MirFn {
            name: helper_name.clone(),
            nparams: 3,
            borrowed: vec![true, false, false],
            locals: vec![
                m::Local { name: "p_src".into(), ty: Some(ty_vec_int.clone()), class: m::Class::Borrow, user: true },
                m::Local { name: "p_dst".into(), ty: Some(ty_vec_int.clone()), class: m::Class::Borrow, user: true },
                m::Local { name: "p_n".into(), ty: Some(ty_int.clone()), class: m::Class::Plain, user: true },
                m::Local { name: "i".into(), ty: Some(ty_int.clone()), class: m::Class::Plain, user: false },
                m::Local { name: "cond".into(), ty: Some(ty_bool), class: m::Class::Plain, user: false },
                m::Local { name: "val".into(), ty: Some(ty_int.clone()), class: m::Class::Plain, user: false },
                m::Local { name: "u".into(), ty: Some(ty_unit.clone()), class: m::Class::Plain, user: false },
            ],
            blocks: vec![
                m::Block {
                    stmts: vec![m::Stmt {
                        line: 1,
                        ticks: 0,
                        kind: m::StmtKind::Assign(3, m::Rvalue::Use(m::Operand::Const(m::Const::Int(0)))),
                    }],
                    term: m::Terminator::Goto(1),
                    line: 1,
                    ticks: 0,
                },
                m::Block {
                    stmts: vec![m::Stmt {
                        line: 1,
                        ticks: 0,
                        kind: m::StmtKind::Assign(
                            4,
                            m::Rvalue::Bin {
                                op: BinOp::Lt,
                                ty: IntTy::Int,
                                l: m::Operand::Copy(3),
                                r: m::Operand::Copy(2),
                                checked: false,
                            },
                        ),
                    }],
                    term: m::Terminator::Branch { cond: m::Operand::Copy(4), then: 2, els: 3 },
                    line: 1,
                    ticks: 0,
                },
                m::Block {
                    stmts: vec![
                        m::Stmt {
                            line: 1,
                            ticks: 0,
                            kind: m::StmtKind::Assign(
                                5,
                                m::Rvalue::Builtin {
                                    name: "vec_index".into(),
                                    args: vec![
                                        m::Operand::Copy(0),
                                        m::Operand::Copy(3),
                                        m::Operand::Const(m::Const::Str("src_v".into())),
                                    ],
                                    checked: false,
                                },
                            ),
                        },
                        m::Stmt {
                            line: 1,
                            ticks: 0,
                            kind: m::StmtKind::Mutate {
                                dest: 6,
                                local: 1,
                                path: Vec::new(),
                                name: "vec_set".into(),
                                args: vec![
                                    m::Operand::Copy(3),
                                    m::Operand::Copy(5),
                                    m::Operand::Const(m::Const::Str("\0dst_v".into())),
                                ],
                                checked: true,
                            },
                        },
                        m::Stmt {
                            line: 1,
                            ticks: 0,
                            kind: m::StmtKind::Assign(
                                3,
                                m::Rvalue::Bin {
                                    op: BinOp::Add,
                                    ty: IntTy::Int,
                                    l: m::Operand::Copy(3),
                                    r: m::Operand::Const(m::Const::Int(1)),
                                    checked: false,
                                },
                            ),
                        },
                    ],
                    term: m::Terminator::Goto(1),
                    line: 1,
                    ticks: 0,
                },
                m::Block {
                    stmts: Vec::new(),
                    term: m::Terminator::Return(m::Operand::Const(m::Const::Unit)),
                    line: 1,
                    ticks: 0,
                },
            ],
            facts: crate::mir_hir::FnFacts::default(),
            selects: Vec::new(),
        };

        let main_fn = mir.fns.iter_mut().find(|f| f.name == "main").expect("main MirFn");
        let src_loc = main_fn.locals.iter().position(|l| l.name == "src_v").expect("src_v local");
        let dst_loc = main_fn.locals.iter().position(|l| l.name == "dst_v").expect("dst_v local");
        let tv_dst = main_fn.locals.len();
        main_fn.locals.push(m::Local { name: String::new(), ty: Some(ty_vec_int), class: m::Class::Unique, user: false });
        let call_ret = main_fn.locals.len();
        main_fn.locals.push(m::Local { name: String::new(), ty: Some(ty_unit), class: m::Class::Plain, user: false });
        let yield_target = main_fn
            .blocks
            .iter()
            .find_map(|bl| match &bl.term {
                m::Terminator::Suspend { kind: m::SuspendKind::Yield, target, .. } => Some(*target),
                _ => None,
            })
            .expect("yield suspend target");
        let cont_blk = main_fn.blocks.len();
        let moved_block = std::mem::replace(
            &mut main_fn.blocks[yield_target],
            m::Block {
                stmts: vec![m::Stmt {
                    line: 4,
                    ticks: 0,
                    kind: m::StmtKind::Assign(tv_dst, m::Rvalue::TakeVar(dst_loc)),
                }],
                term: m::Terminator::Call {
                    dest: call_ret,
                    callee: helper_name.clone(),
                    args: vec![
                        m::Operand::Copy(src_loc),
                        m::Operand::Move(tv_dst),
                        m::Operand::Const(m::Const::Int(3)),
                    ],
                    target: cont_blk,
                    tail: false,
                },
                line: 4,
                ticks: 0,
            },
        );
        main_fn.blocks.push(moved_block);
        mir.fns.push(helper);

        let c = emit(&prog, &mir).expect("emit with synthesized helper must succeed");
        assert!(c.contains("rt_calloc_zeroed("), "expected rt_calloc_zeroed for vec_fill(3, 0)");
        let hstart = c.rfind("__cm_outline_main_0(").expect("helper definition in emitted C");
        let hend = c[hstart..].find("\n}\n").expect("end of helper definition");
        let htext = &c[hstart..hstart + hend + 3];
        assert!(htext.contains("* restrict v2"), "expected restrict on var Vec[Int] parameter:\n{htext}");
        assert!(!htext.contains("rt_vec_oob("), "expected unchecked vec_index/vec_set inside helper:\n{htext}");

        let dir = std::env::temp_dir().join(format!("caiman_synth_outline_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let c_path = dir.join("synth_outline.c");
        let bin_path = dir.join("synth_outline_bin");
        std::fs::write(&c_path, &c).expect("write C");
        let cc = std::process::Command::new("cc")
            .args(["-std=c11", "-Wall", "-Werror", "-O2", "-o"])
            .arg(&bin_path)
            .arg(&c_path)
            .arg("-lm")
            .output()
            .expect("invoke cc");
        let cc_err = String::from_utf8_lossy(&cc.stderr).to_string();
        let run = if cc.status.success() {
            Some(std::process::Command::new(&bin_path).output().expect("run compiled binary"))
        } else {
            None
        };
        let _ = std::fs::remove_dir_all(&dir);
        assert!(cc.status.success(), "cc -std=c11 -Wall -Werror failed:\n{cc_err}");
        let run = run.unwrap();
        assert!(run.status.success(), "binary failed: {}", String::from_utf8_lossy(&run.stderr));
        assert_eq!(String::from_utf8_lossy(&run.stdout), "10 20 30 3\n");
    }
}
