//! Lowering of `x is p` and `x is not p` to `match` (R-MAT-6, R-MAT-7; lane 037).
//!
//! It runs after the checker has accepted the program, so every binding of an `is` is known to be in scope where it is
//! used, and the interpreter, the MIR and the C emitter never see an `Is` node: `x is p` is the arm `p =>` of
//! `match x`, by construction.
//!
//! - `x is p` anywhere but a condition: `match x { p => true, _ => false }` (binders replaced by `_`).
//! - `if c1 && x is p(b) && c2 { T } else { E }`: nested `if` and `match`, the failure path of each step being a copy of
//!   `E` (copies share the resolved integer sites of the original, which is sound because they are in the same context).
//! - `while c1 && x is p(b) { B }`: `while true { <the same chain with E = { break; }> }`.
//! - Lane 153 (B-499): a chain of two or more conjuncts whose `else` is not small lowers to one copy of `E`, the join
//!   point: `{ let #join = <the chain, success Some(T), every failure None>; match #join { Some(v) => v, None => E } }`.
//!   A `T` that ends in `return`, `break`, `continue` or `panic` needs no value: the chain is a statement and `E` follows it.
//! - `if x is not p(b) { D }` followed by the rest of the block (the checker proved `D` diverges):
//!   `match x { p(b) => { rest }, _ => { D } }`; with an `else`, `match x { p(b) => { else }, _ => { then } }`.

use crate::parser::{Arm, BinOp, Block, Expr, ExprKind, Pat, Program, Stmt};

thread_local! {
    /// False when a user enum declares `Some` or `None`: the join point builds the prelude `Option`.
    static JOIN_OK: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// An `else` of fewer nodes than this is copied at each failure point; a larger one is emitted once (B-499).
const JOIN_MIN_NODES: usize = 4;

pub fn lower_is(prog: &mut Program) {
    JOIN_OK.with(|j| j.set(!prog.enums.iter().any(|e| e.variants.iter().any(|(v, _)| v == "Some" || v == "None"))));
    for f in &mut prog.fns {
        lower_block(&mut f.body);
    }
    // Lane 515: the other rewrite that runs once, after the checks, on the way to the engines.
    lend_cells_as_var(prog);
}

/// Lane 515 (DECISIONS 117.515 D1): a `borrow` parameter that its function sets a cell through (`types::cell_set_params`) becomes a
/// `var` one, after every check has passed, so the in/out path every engine already has for `var` (the caller's slot goes in and comes
/// back) makes the callee's `set` the caller's. The checker still sees `borrow` (R-VAR-1 keeps `var` free of a `Cell`).
pub fn lend_cells_as_var(prog: &mut Program) {
    let sets = crate::types::cell_set_params(prog);
    for f in &mut prog.fns {
        if let Some(on) = sets.get(&f.name) {
            for (p, _) in f.params.iter_mut().zip(on).filter(|(_, on)| **on) {
                p.ty.name = "var".to_string();
            }
        }
    }
}

fn placeholder() -> Expr {
    Expr { line: 0, kind: ExprKind::Bool(false) }
}

fn boolean(line: usize, v: bool) -> Expr {
    Expr { line, kind: ExprKind::Bool(v) }
}

fn block_of(e: Expr) -> Block {
    Block { stmts: Vec::new(), tail: Some(Box::new(e)) }
}

fn block_expr(b: Block, line: usize) -> Expr {
    Expr { line, kind: ExprKind::Block(b) }
}

fn has_binds(p: &Pat) -> bool {
    match p {
        Pat::Wild | Pat::Lit(..) => false,
        Pat::Bind(_) => true,
        Pat::Variant { binds, .. } => binds.iter().any(|b| b != "_"),
        Pat::Or(_) | Pat::Nest { .. } => unreachable!("patlower.rs leaves flat patterns (lane 153)"),
    }
}

/// The pattern with its binders replaced by `_`: the tag test alone.
fn tag_only(p: &Pat) -> Pat {
    match p {
        Pat::Bind(_) => Pat::Wild,
        Pat::Variant { ty, name, binds } => Pat::Variant { ty: ty.clone(), name: name.clone(), binds: binds.iter().map(|_| "_".to_string()).collect() },
        Pat::Wild => Pat::Wild,
        Pat::Lit(l, s) => Pat::Lit(l.clone(), s.clone()),
        Pat::Or(_) | Pat::Nest { .. } => unreachable!("patlower.rs leaves flat patterns (lane 153)"),
    }
}

fn is_binding_is(e: &Expr) -> bool {
    matches!(&e.kind, ExprKind::Is { pat, negated: false, .. } if has_binds(pat))
}

fn is_narrowing(s: &Stmt) -> bool {
    matches!(s, Stmt::Expr(Expr { kind: ExprKind::If { cond, els: None, .. }, .. })
        if matches!(&cond.kind, ExprKind::Is { pat, negated: true, .. } if has_binds(pat)))
}

/// The conjuncts of `a && b && c`, left to right.
fn conjuncts(e: Expr, out: &mut Vec<Expr>) {
    match e.kind {
        ExprKind::Binary { op: BinOp::And, lhs, rhs, .. } => {
            conjuncts(*lhs, out);
            conjuncts(*rhs, out);
        }
        _ => out.push(e),
    }
}

/// The nodes of an expression.
fn node_count(e: &Expr) -> usize {
    struct Count(usize);
    impl crate::testlower::Visit for Count {
        fn expr(&mut self, _e: &mut Expr) {
            self.0 += 1;
        }
    }
    let mut c = Count(0);
    crate::testlower::walk_expr(&mut e.clone(), &mut c);
    c.0
}

/// Does the expression end in `return`, `break`, `continue` or `panic` on every path, so that it never completes? An
/// `if` with an `else`, or a `match`, whose branches all diverge diverges too (lane 153 fix round, B2-c).
fn diverges(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Block(b) => block_diverges(b),
        ExprKind::Call { name, .. } => name == "panic",
        ExprKind::If { then, els: Some(els), .. } => block_diverges(then) && block_diverges(els),
        ExprKind::Match { arms, .. } => !arms.is_empty() && arms.iter().all(|a| diverges(&a.body)),
        _ => false,
    }
}

fn block_diverges(b: &Block) -> bool {
    match &b.tail {
        Some(t) => diverges(t),
        None => match b.stmts.last() {
            Some(Stmt::Return(..) | Stmt::Break(_) | Stmt::Continue(_)) => true,
            Some(Stmt::Expr(e)) => diverges(e),
            _ => false,
        },
    }
}

/// The names read by the expression (every `Var` node, whatever the scope: an over-approximation).
fn var_names(e: &Expr) -> std::collections::HashSet<String> {
    struct Names(std::collections::HashSet<String>);
    impl crate::testlower::Visit for Names {
        fn expr(&mut self, e: &mut Expr) {
            if let ExprKind::Var(n) = &e.kind {
                self.0.insert(n.clone());
            }
        }
    }
    let mut c = Names(std::collections::HashSet::new());
    crate::testlower::walk_expr(&mut e.clone(), &mut c);
    c.0
}

/// The names the `is` patterns of the chain bind.
fn chain_binders(conj: &[Expr]) -> std::collections::HashSet<String> {
    let mut out = std::collections::HashSet::new();
    for c in conj {
        if let ExprKind::Is { pat, negated: false, .. } = &c.kind {
            match pat {
                Pat::Bind(n) => {
                    out.insert(n.clone());
                }
                Pat::Variant { binds, .. } => out.extend(binds.iter().filter(|b| *b != "_").cloned()),
                _ => {}
            }
        }
    }
    out
}

/// Peels blocks that only wrap a tail expression.
fn peel(e: &Expr) -> &Expr {
    match &e.kind {
        ExprKind::Block(b) if b.stmts.is_empty() && b.tail.is_some() => peel(b.tail.as_deref().expect("checked")),
        _ => e,
    }
}

/// An expression that is a primitive value whatever its operands are: a literal, or an operator over such values and
/// variables (an operator reads Int, Float, Bool and Str values only: no borrow, no owner moves).
fn operand_ok(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::Var(_) => true,
        ExprKind::Binary { lhs, rhs, .. } => operand_ok(lhs) && operand_ok(rhs),
        ExprKind::Neg(a, _) | ExprKind::Not(a) | ExprKind::BitNot(a, _) => operand_ok(a),
        _ => false,
    }
}

/// May the `then` value travel through the `Option` join (B-499)? The lowering runs after the checks, so no types are
/// known: only shapes that are known to be safe in the interpreter, the MIR and the C emitter are accepted (lane 153 fix
/// round). A bare variable that is not bound by the chain may be a borrow (R-VAR-4: the `Some` payload is dropped while
/// the view is live) or an owner moved in `then` and used in `els` (use of a moved local); a call, a method, a field, an
/// index or a slice may return a view. So the value is: a literal, an operator over primitives, or a variable that the
/// chain itself binds (a payload); or the block has no value (unit) and shares no variable with `els`.
fn join_safe(conj: &[Expr], then: &Expr, els: &Expr) -> bool {
    let binders = chain_binders(conj);
    let v = peel(then);
    match &v.kind {
        ExprKind::Block(b) if b.tail.is_none() || matches!(b.tail.as_deref(), Some(Expr { kind: ExprKind::Call { name, .. }, .. }) if name == "print") => {
            let used = var_names(v);
            let other = var_names(els);
            used.iter().all(|n| binders.contains(n) || !other.contains(n))
        }
        ExprKind::Var(n) => binders.contains(n),
        _ => operand_ok(v),
    }
}

fn prelude_call(name: &str, args: Vec<Expr>, line: usize) -> Expr {
    Expr { line, kind: ExprKind::Call { name: name.to_string(), args, inst: crate::parser::inst_site() } }
}

/// `if c1 && .. && cn { then } else { els }` with each `x is p` conjunct a `match` that binds for the rest. With two
/// or more conjuncts and a large `els`, `els` is emitted once (B-499); otherwise it is copied at each failure point.
/// The conjuncts and `then` and `els` are already lowered.
fn chain(conj: Vec<Expr>, then: Expr, els: &Expr, line: usize) -> Expr {
    if conj.len() < 2 || node_count(els) < JOIN_MIN_NODES {
        return chain_copy(conj, then, els, line);
    }
    if diverges(&then) {
        // `then` never completes: a failure falls out of the chain and `els` follows it.
        let unit = block_expr(Block { stmts: Vec::new(), tail: None }, line);
        let step = chain_copy(conj, then, &unit, line);
        return block_expr(Block { stmts: vec![Stmt::Expr(step)], tail: Some(Box::new(els.clone())) }, line);
    }
    if !JOIN_OK.with(|j| j.get()) || !join_safe(&conj, &then, els) {
        return chain_copy(conj, then, els, line);
    }
    let (join, value) = (format!("#join{}", line), format!("#v{}", line));
    let some = prelude_call("Some", vec![then], line);
    let none = prelude_call("None", Vec::new(), line);
    let inner = chain_copy(conj, some, &none, line);
    let arms = vec![
        Arm { pat: Pat::Variant { ty: String::new(), name: "Some".to_string(), binds: vec![value.clone()] }, body: Expr { line, kind: ExprKind::Var(value) }, line },
        Arm { pat: Pat::Variant { ty: String::new(), name: "None".to_string(), binds: Vec::new() }, body: els.clone(), line },
    ];
    let m = Expr { line, kind: ExprKind::Match { scrut: Box::new(Expr { line, kind: ExprKind::Var(join.clone()) }), arms } };
    let bind = Stmt::Let { name: join, ty: None, value: inner, line };
    block_expr(Block { stmts: vec![bind], tail: Some(Box::new(m)) }, line)
}

fn chain_copy(mut conj: Vec<Expr>, then: Expr, els: &Expr, line: usize) -> Expr {
    if conj.is_empty() {
        return then;
    }
    let first = conj.remove(0);
    let inner = chain_copy(conj, then, els, line);
    match first.kind {
        ExprKind::Is { scrut, pat, negated: false } => Expr {
            line: first.line,
            kind: ExprKind::Match {
                scrut,
                arms: vec![Arm { pat, body: inner, line: first.line }, Arm { pat: Pat::Wild, body: els.clone(), line: first.line }],
            },
        },
        _ => Expr { line: first.line, kind: ExprKind::If { cond: Box::new(first), then: block_of(inner), els: Some(block_of(els.clone())) } },
    }
}

pub fn lower_block(b: &mut Block) {
    // `if x is not p(b) { diverges }` narrows: the rest of the block moves into the matching arm.
    if let Some(i) = b.stmts.iter().position(is_narrowing) {
        let rest_stmts = b.stmts.split_off(i + 1);
        let Some(Stmt::Expr(ife)) = b.stmts.pop() else { unreachable!("is_narrowing matched a statement expression") };
        let rest = Block { stmts: rest_stmts, tail: b.tail.take() };
        let line = ife.line;
        let ExprKind::If { cond, then, .. } = ife.kind else { unreachable!("is_narrowing matched an if") };
        let ExprKind::Is { scrut, pat, .. } = cond.kind else { unreachable!("is_narrowing matched an is") };
        let arms = vec![
            Arm { pat, body: block_expr(rest, line), line },
            Arm { pat: Pat::Wild, body: block_expr(then, line), line },
        ];
        b.tail = Some(Box::new(Expr { line, kind: ExprKind::Match { scrut, arms } }));
    }
    for s in &mut b.stmts {
        lower_stmt(s);
    }
    if let Some(t) = &mut b.tail {
        lower_expr(t);
    }
}

fn lower_stmt(s: &mut Stmt) {
    match s {
        Stmt::IndexAssign { index, value, .. } => {
            lower_expr(index);
            lower_expr(value);
        }
        Stmt::Let { value, .. }
        | Stmt::Assign { value, .. }
        | Stmt::LetPair { value, .. }
        | Stmt::LetFields { value, .. }
        | Stmt::Var { value, .. }
        | Stmt::SetVar { value, .. } => lower_expr(value),
        Stmt::Expr(e) | Stmt::Discard(e) | Stmt::Return(e, _) => lower_expr(e),
        Stmt::While { cond, body, line } => {
            lower_block(body);
            let mut conj = Vec::new();
            conjuncts(std::mem::replace(cond, placeholder()), &mut conj);
            lower_conjuncts(&mut conj);
            if conj.iter().any(is_binding_is) {
                let line = *line;
                let leave = block_expr(Block { stmts: vec![Stmt::Break(line)], tail: None }, line);
                let body_expr = block_expr(std::mem::replace(body, Block { stmts: Vec::new(), tail: None }), line);
                let step = chain(conj, body_expr, &leave, line);
                *cond = boolean(line, true);
                *body = Block { stmts: vec![Stmt::Expr(step)], tail: None };
            } else {
                *cond = and_all(conj);
            }
        }
        Stmt::Break(_) | Stmt::Continue(_) => {}
    }
}

fn and_all(mut conj: Vec<Expr>) -> Expr {
    let mut acc = conj.remove(0);
    for c in conj {
        let line = c.line;
        acc = Expr { line, kind: ExprKind::Binary { op: BinOp::And, lhs: Box::new(acc), rhs: Box::new(c), ty: crate::parser::int_site() } };
    }
    acc
}

pub fn lower_expr(e: &mut Expr) {
    let line = e.line;
    match &mut e.kind {
        ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::Var(_) => {}
        ExprKind::Index { base, index } => {
            lower_expr(base);
            lower_expr(index);
        }
        ExprKind::VecLit(elems) => elems.iter_mut().for_each(lower_expr),
        ExprKind::Call { args, .. } | ExprKind::Spawn { args, .. } | ExprKind::Variant { args, .. } | ExprKind::StaticCall { args, .. } => args.iter_mut().for_each(lower_expr),
        ExprKind::Binary { op: BinOp::And, .. } => {
            let mut conj = Vec::new();
            conjuncts(std::mem::replace(e, placeholder()), &mut conj);
            lower_conjuncts(&mut conj);
            *e = if conj.iter().any(is_binding_is) {
                chain(conj, boolean(line, true), &boolean(line, false), line)
            } else {
                and_all(conj)
            };
            e.line = line;
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            lower_expr(lhs);
            lower_expr(rhs);
        }
        ExprKind::Neg(a, _) | ExprKind::Not(a) | ExprKind::BitNot(a, _) | ExprKind::Try(a, _) => lower_expr(a),
        ExprKind::Block(b) | ExprKind::TryBlock(b) => lower_block(b),
        ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => fields.iter_mut().for_each(|(_, a)| lower_expr(a)),
        ExprKind::Field { base, .. } => lower_expr(base),
        ExprKind::Arena { budget, block, .. } => {
            if let Some(b) = budget {
                lower_expr(b);
            }
            lower_block(block);
        }
        ExprKind::With { value, body, .. } => {
            lower_expr(value);
            lower_block(body);
        }
        ExprKind::Decode { arg, .. } => lower_expr(arg),
        ExprKind::Method { recv, args, .. } => {
            lower_expr(recv);
            args.iter_mut().for_each(lower_expr);
        }
        ExprKind::Match { scrut, arms } => {
            lower_expr(scrut);
            arms.iter_mut().for_each(|a| lower_expr(&mut a.body));
            if arms.iter().any(|a| matches!(a.pat, Pat::Lit(..))) {
                *e = lower_lit_match(std::mem::replace(scrut, Box::new(placeholder())), std::mem::take(arms), line);
            }
        }
        ExprKind::Select { arms, .. } => {
            for a in arms.iter_mut() {
                match &mut a.kind {
                    crate::parser::SelectArmKind::Recv { chan, .. } => lower_expr(chan),
                    crate::parser::SelectArmKind::Send { chan, val } => {
                        lower_expr(chan);
                        lower_expr(val);
                    }
                    crate::parser::SelectArmKind::CtxDone { ctx, .. } => lower_expr(ctx),
                    crate::parser::SelectArmKind::After(ms) => lower_expr(ms),
                    crate::parser::SelectArmKind::Default => {}
                }
                lower_expr(&mut a.body);
            }
        }
        ExprKind::Is { scrut, pat, negated } => {
            lower_expr(scrut);
            let (yes, no) = if *negated { (false, true) } else { (true, false) };
            let scrut = std::mem::replace(scrut, Box::new(placeholder()));
            let arms = vec![Arm { pat: tag_only(pat), body: boolean(line, yes), line }, Arm { pat: Pat::Wild, body: boolean(line, no), line }];
            e.kind = ExprKind::Match { scrut, arms };
        }
        ExprKind::If { .. } => lower_if(e),
    }
}

/// `match n { 0 => a, 1 => b, _ => c }` as `{ let #m = n; if #m == 0 { a } else if #m == 1 { b } else { c } }` (the
/// checker proved a final catch-all, or both `true` and `false`). The scrutinee is evaluated once; a binding arm
/// `x => body` is `{ let x = #m; body }`. A literal pattern carries the integer type of the scrutinee in its site.
fn lower_lit_match(scrut: Box<Expr>, arms: Vec<Arm>, line: usize) -> Expr {
    let name = format!("#lit{}", line);
    let var = |l: usize| Expr { line: l, kind: ExprKind::Var(name.clone()) };
    let mut tail: Option<Expr> = None;
    let n = arms.len();
    for (i, arm) in arms.into_iter().enumerate().rev() {
        let Arm { pat, body, line: al } = arm;
        tail = Some(match pat {
            // A catch-all ends the chain.
            Pat::Wild => body,
            Pat::Bind(b) => {
                let bind = Stmt::Let { name: b, ty: None, value: var(al), line: al };
                block_expr(Block { stmts: vec![bind], tail: Some(Box::new(body)) }, al)
            }
            // `true` and `false` both present: the last arm is the else.
            Pat::Lit(..) if i + 1 == n && tail.is_none() => body,
            Pat::Lit(l, site) => {
                let lit = match l {
                    crate::parser::Lit::Int(v) => ExprKind::Int(v, site),
                    crate::parser::Lit::Float(x) => ExprKind::Float(x),
                    crate::parser::Lit::Str(s) => ExprKind::Str(s),
                    crate::parser::Lit::Bool(b) => ExprKind::Bool(b),
                };
                let cond = Expr {
                    line: al,
                    kind: ExprKind::Binary { op: BinOp::Eq, lhs: Box::new(var(al)), rhs: Box::new(Expr { line: al, kind: lit }), ty: crate::parser::int_site() },
                };
                let els = tail.take().expect("a literal arm that is not last has a later arm");
                Expr { line: al, kind: ExprKind::If { cond: Box::new(cond), then: block_of(body), els: Some(block_of(els)) } }
            }
            Pat::Variant { .. } => unreachable!("the checker rejects a variant pattern next to a literal one"),
            Pat::Or(_) | Pat::Nest { .. } => unreachable!("patlower.rs leaves flat patterns (lane 153)"),
        });
    }
    let first = tail.expect("a match has an arm");
    let bind = Stmt::Let { name, ty: None, value: *scrut, line };
    block_expr(Block { stmts: vec![bind], tail: Some(Box::new(first)) }, line)
}

fn lower_if(e: &mut Expr) {
    let line = e.line;
    let ExprKind::If { cond, then, els } = std::mem::replace(&mut e.kind, ExprKind::Bool(false)) else { unreachable!("lower_if takes an if") };
    let (mut then, mut els) = (then, els);
    lower_block(&mut then);
    if let Some(b) = &mut els {
        lower_block(b);
    }
    let cond = *cond;
    // `if x is not p(b) { T } else { E }`: the bindings are those of the `else` block. Without an `else` the `if` is
    // the last item of its block (an earlier one narrows in `lower_block`): only the tag is tested.
    if matches!(&cond.kind, ExprKind::Is { negated: true, pat, .. } if has_binds(pat)) {
        let ExprKind::Is { mut scrut, pat, .. } = cond.kind else { unreachable!() };
        lower_expr(&mut scrut);
        let arms = match els {
            Some(eb) => vec![Arm { pat, body: block_expr(eb, line), line }, Arm { pat: Pat::Wild, body: block_expr(then, line), line }],
            None => vec![
                Arm { pat: tag_only(&pat), body: block_expr(Block { stmts: Vec::new(), tail: None }, line), line },
                Arm { pat: Pat::Wild, body: block_expr(then, line), line },
            ],
        };
        e.kind = ExprKind::Match { scrut, arms };
        return;
    }
    let mut conj = Vec::new();
    conjuncts(cond, &mut conj);
    lower_conjuncts(&mut conj);
    if conj.iter().any(is_binding_is) {
        let els_expr = block_expr(els.unwrap_or(Block { stmts: Vec::new(), tail: None }), line);
        *e = chain(conj, block_expr(then, line), &els_expr, line);
        e.line = line;
    } else {
        e.kind = ExprKind::If { cond: Box::new(and_all(conj)), then, els };
    }
}

/// Lower each conjunct, except that an `x is p(b)` that binds keeps its `Is` form (only its scrutinee is lowered),
/// for `chain` to turn into a `match` around the conjuncts to its right.
fn lower_conjuncts(conj: &mut [Expr]) {
    for c in conj {
        if is_binding_is(c) {
            if let ExprKind::Is { scrut, .. } = &mut c.kind {
                lower_expr(scrut);
            }
        } else {
            lower_expr(c);
        }
    }
}
